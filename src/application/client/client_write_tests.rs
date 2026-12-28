use super::*;
use std::{
    io,
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    task::{Context, Poll},
};
#[cfg(feature = "tls")]
use tokio::io::AsyncReadExt;
use tokio::{io::AsyncWrite, time::timeout};

struct FlushWriter {
    fail: bool,
    flushed: Arc<AtomicBool>,
    dropped: Arc<AtomicBool>,
}

impl AsyncWrite for FlushWriter {
    fn poll_write(
        self: Pin<&mut Self>,
        _: &mut Context<'_>,
        data: &[u8],
    ) -> Poll<io::Result<usize>> {
        Poll::Ready(Ok(data.len()))
    }

    fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.flushed.store(true, Ordering::SeqCst);
        if self.fail {
            Poll::Ready(Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "flush failed",
            )))
        } else {
            Poll::Pending
        }
    }

    fn poll_shutdown(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }
}

impl Drop for FlushWriter {
    fn drop(&mut self) {
        self.dropped.store(true, Ordering::SeqCst);
    }
}

#[tokio::test]
async fn flush_error_ends_writer_and_pending_flush_is_cancellable() {
    for fail in [true, false] {
        let flushed = Arc::new(AtomicBool::new(false));
        let dropped = Arc::new(AtomicBool::new(false));
        let writer = FlushWriter {
            fail,
            flushed: flushed.clone(),
            dropped: dropped.clone(),
        };
        let (tx, mut rx) = mpsc::channel(1);
        tx.send(HandlerResult::new_with_send_to_server(1, "message".into()).unwrap())
            .await
            .unwrap();
        let pump = tokio::spawn(async move {
            write_pump(writer, 9177, 7719, Duration::from_secs(60), false, &mut rx).await
        });
        timeout(Duration::from_secs(2), async {
            while !flushed.load(Ordering::SeqCst) {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("each frame must flush");
        if fail {
            timeout(Duration::from_secs(2), pump)
                .await
                .unwrap()
                .unwrap();
        } else {
            assert!(!pump.is_finished());
            pump.abort();
            assert!(pump.await.unwrap_err().is_cancelled());
        }
        assert!(dropped.load(Ordering::SeqCst));
        assert!(tx.is_closed());
    }
}

#[cfg(feature = "tls")]
#[tokio::test]
async fn tls_single_frame_flushes_after_backpressure_without_another_write() {
    let rcgen::CertifiedKey { cert, signing_key } =
        rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let server = rustls::ServerConfig::builder_with_provider(provider.clone())
        .with_protocol_versions(&[&rustls::version::TLS13])
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(
            vec![cert.der().clone()],
            rustls::pki_types::PrivatePkcs8KeyDer::from(signing_key.serialize_der()).into(),
        )
        .unwrap();
    let mut roots = rustls::RootCertStore::empty();
    roots.add(cert.der().clone()).unwrap();
    let client = rustls::ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])
        .unwrap()
        .with_root_certificates(roots)
        .with_no_client_auth();
    let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(server));
    let connector = tokio_rustls::TlsConnector::from(Arc::new(client));
    let (client_io, server_io) = tokio::io::duplex(256);
    let (client, peer) = tokio::join!(
        connector.connect("localhost".try_into().unwrap(), client_io),
        acceptor.accept(server_io)
    );
    let (_, writer) = tokio::io::split(client.unwrap());
    let mut peer = peer.unwrap();
    let (tx, mut rx) = mpsc::channel(1);
    let message = HandlerResult::new_with_send_to_server(1, vec![7; 1024].into()).unwrap();
    let expected = message.get_response_data().unwrap();
    tx.send(message).await.unwrap();
    let pump = tokio::spawn(async move {
        write_pump(writer, 9177, 7719, Duration::from_secs(60), false, &mut rx).await
    });
    let mut received = vec![0; expected.len()];
    let result = timeout(Duration::from_millis(500), peer.read_exact(&mut received)).await;
    pump.abort();
    let _ = pump.await;
    result
        .expect("single TLS frame must arrive without later writes")
        .unwrap();
    assert_eq!(received, expected);
    drop(tx);
}

#[tokio::test]
async fn client_scratch_shrinks_after_large_frame_or_burst_when_queue_empties() {
    let mut writer = tokio::io::sink();
    let (tx, mut rx) = mpsc::channel(128);
    let mut deferred = None;
    let mut scratch = BytesMut::new();
    assert_eq!(scratch.capacity(), 0);

    // Large 128 KiB frame followed by empty queue shrinks `scratch` back to 0 B.
    let large = HandlerResult::new_with_send_to_server(1, vec![b'a'; 128 * 1024].into()).unwrap();
    let outcome = write_client_batch(
        &mut writer,
        large,
        9177,
        7719,
        &mut rx,
        &mut deferred,
        &mut scratch,
    )
    .await
    .unwrap();
    assert!(outcome.wrote);
    assert!(!outcome.closed);
    assert!(deferred.is_none());
    assert_eq!(scratch.capacity(), 0);

    // Burst of 70 x 1 KiB frames keeps `scratch` while more frames remain queued, then shrinks on empty.
    for _ in 0..70 {
        tx.try_send(HandlerResult::new_with_send_to_server(1, vec![b'b'; 1024].into()).unwrap())
            .unwrap();
    }
    let first = rx.try_recv().unwrap();
    let outcome = write_client_batch(
        &mut writer,
        first,
        9177,
        7719,
        &mut rx,
        &mut deferred,
        &mut scratch,
    )
    .await
    .unwrap();
    assert!(outcome.wrote);
    assert!(!outcome.closed);
    assert!(!rx.is_empty() || deferred.is_some());
    assert!(
        scratch.capacity() > MAX_IDLE_CLIENT_SCRATCH_CAPACITY
            && scratch.capacity() < MAX_CLIENT_BATCH_BYTES * 2,
        "burst should keep reusable scratch below 128 KiB while queue is non-empty, got {}",
        scratch.capacity()
    );

    loop {
        let next = match deferred.take() {
            Some(frame) => frame,
            None => match rx.try_recv() {
                Ok(frame) => frame,
                Err(_) => break,
            },
        };
        write_client_batch(
            &mut writer,
            next,
            9177,
            7719,
            &mut rx,
            &mut deferred,
            &mut scratch,
        )
        .await
        .unwrap();
    }
    assert!(rx.is_empty());
    assert!(deferred.is_none());
    assert_eq!(scratch.capacity(), 0);
}

#[tokio::test]
async fn write_client_batch_defers_oversized_next_frame_without_exceeding_batch_cap() {
    let (tx, mut rx) = mpsc::channel(8);
    let mut deferred = None;
    let mut scratch = BytesMut::new();

    // Small 100 B frame followed by a 128 KiB frame: first batch must NOT absorb
    // the oversized frame, keeping the first write strictly within MAX_CLIENT_BATCH_BYTES.
    let small = HandlerResult::new_with_send_to_server(1, vec![b's'; 100].into()).unwrap();
    let small_len = small.encoded_len().unwrap();
    let huge = HandlerResult::new_with_send_to_server(2, vec![b'h'; 128 * 1024].into()).unwrap();
    let huge_len = huge.encoded_len().unwrap();
    tx.try_send(huge).unwrap();

    let mut batch1 = Vec::new();
    let outcome = write_client_batch(
        &mut batch1,
        small,
        9177,
        7719,
        &mut rx,
        &mut deferred,
        &mut scratch,
    )
    .await
    .unwrap();
    assert!(outcome.wrote);
    assert_eq!(batch1.len(), small_len);
    assert!(batch1.len() <= MAX_CLIENT_BATCH_BYTES);
    assert!(
        deferred.is_some(),
        "oversized next frame must be deferred to its own batch"
    );

    let mut batch2 = Vec::new();
    let next = deferred.take().unwrap();
    let outcome2 = write_client_batch(
        &mut batch2,
        next,
        9177,
        7719,
        &mut rx,
        &mut deferred,
        &mut scratch,
    )
    .await
    .unwrap();
    assert!(outcome2.wrote);
    assert_eq!(batch2.len(), huge_len);
    assert!(deferred.is_none());
}

#[tokio::test(start_paused = true)]
async fn write_pump_sends_idle_heartbeat_periodically() {
    use tokio::io::AsyncReadExt;

    let (client_io, mut server_io) = tokio::io::duplex(1024);
    let (_tx, mut rx) = mpsc::channel(4);
    let pump = tokio::spawn(async move {
        write_pump(client_io, 9177, 7719, Duration::from_secs(2), true, &mut rx).await
    });

    // Freshly connected idle peer immediately receives the initial heartbeat frame.
    let mut initial = [0u8; 15];
    server_io
        .read_exact(&mut initial)
        .await
        .expect("initial idle heartbeat frame");
    assert_eq!(initial[10], 2, "initial heartbeat constructor_id must be 2");

    // Advance just before the next heartbeat: nothing should be written yet.
    tokio::time::advance(Duration::from_millis(1900)).await;
    tokio::task::yield_now().await;
    let mut probe = [0u8; 15];
    assert!(
        timeout(Duration::from_millis(50), server_io.read_exact(&mut probe))
            .await
            .is_err(),
        "heartbeat must not fire before heartbeat_interval elapses"
    );

    // Advance across the 2s boundary: periodic heartbeat frame arrives.
    tokio::time::advance(Duration::from_millis(100)).await;
    server_io
        .read_exact(&mut probe)
        .await
        .expect("periodic idle heartbeat frame");
    assert_eq!(probe[10], 2, "heartbeat constructor_id must be 2");

    // Advance another full 2s idle period: next heartbeat arrives.
    tokio::time::advance(Duration::from_secs(2)).await;
    let mut probe2 = [0u8; 15];
    server_io
        .read_exact(&mut probe2)
        .await
        .expect("second periodic idle heartbeat frame");
    assert_eq!(probe2[10], 2, "second heartbeat constructor_id must be 2");

    pump.abort();
    let _ = pump.await;
}

#[tokio::test(start_paused = true)]
async fn write_pump_defers_heartbeat_during_active_traffic() {
    use tokio::io::AsyncReadExt;

    let (client_io, mut server_io) = tokio::io::duplex(4096);
    let (tx, mut rx) = mpsc::channel(16);
    let pump = tokio::spawn(async move {
        write_pump(client_io, 9177, 7719, Duration::from_secs(2), true, &mut rx).await
    });

    // Consume the one-time initial connect heartbeat frame.
    let mut initial_hb = [0u8; 15];
    server_io.read_exact(&mut initial_hb).await.unwrap();
    assert_eq!(initial_hb[10], 2);

    // Send 6 business frames spaced 1s apart (total 6s = 3x heartbeat_interval).
    // Every single frame on the wire during active traffic must be a business
    // frame (constructor_id == 1), with zero redundant heartbeat frames injected.
    let expected_frame = HandlerResult::new_with_send_to_server(7, "ping".into())
        .unwrap()
        .get_response_data()
        .unwrap();
    for _ in 0..6 {
        tokio::time::advance(Duration::from_secs(1)).await;
        tx.send(HandlerResult::new_with_send_to_server(7, "ping".into()).unwrap())
            .await
            .unwrap();
        let mut buf = vec![0u8; expected_frame.len()];
        server_io.read_exact(&mut buf).await.unwrap();
        assert_eq!(
            buf[10], 1,
            "active business stream must not inject heartbeat frames"
        );
        assert_eq!(buf, expected_frame);
    }

    // Stop sending business traffic and wait one full heartbeat interval:
    // exactly one heartbeat frame must now be sent to keep the idle connection alive.
    tokio::time::advance(Duration::from_secs(2)).await;
    let mut hb = [0u8; 15];
    server_io.read_exact(&mut hb).await.unwrap();
    assert_eq!(hb[10], 2, "idle connection must resume heartbeat keepalive");

    pump.abort();
    let _ = pump.await;
}
