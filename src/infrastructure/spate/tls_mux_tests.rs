use std::{collections::BTreeSet, io, sync::Arc, time::Duration};

use spate_udp::Endpoint;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    time::timeout,
};

use super::certificates::Certificates;
use crate::{
    application::server::{lynn_server::ReactorEventSender, server_tasks::ServerTasks},
    infrastructure::{
        spate::{
            Mode, SpateConfig,
            listener::SpateListener,
            stream::SpateStream,
            tls::{build_spate_client_tls, build_spate_server_tls},
            tls_mux::{SpateTlsMuxStream, encode_tls_mux_ready},
        },
        tcp::stream::split_transport,
        tls::tls_config::{TlsClientConfigBuilder, TlsServerConfig},
    },
};

const CUSTOM_HEADER: u16 = 0x2244;
const CUSTOM_TAIL: u16 = 0x6688;

fn mux_config(routes: &[(u16, u64)]) -> SpateConfig {
    let mut config = SpateConfig::default();
    config.endpoint.max_concurrent_streams = 16;
    config.endpoint.ack_delay = Duration::from_millis(1);
    config.flush_timeout = Some(Duration::from_secs(2));
    for &(method, stream_id) in routes {
        config = config.with_stream_route(method, stream_id);
    }
    config
}

fn with_server_tls(mut config: SpateConfig, certs: &Certificates) -> SpateConfig {
    let server_tls = build_spate_server_tls(
        &TlsServerConfig::new(certs.server_cert.clone(), certs.server_key.clone()),
        &config.endpoint.alpn_protocols,
    )
    .unwrap();
    config.endpoint.server_tls = Some(server_tls);
    config
}

fn with_client_tls(
    mut config: SpateConfig,
    certs: &Certificates,
    addr: std::net::SocketAddr,
) -> SpateConfig {
    let client_tls = build_spate_client_tls(
        &TlsClientConfigBuilder::new()
            .with_ca_cert_path(certs.ca.clone())
            .build(),
        &addr.to_string(),
        &config.endpoint.alpn_protocols,
    )
    .unwrap();
    config.endpoint.client_tls = Some(client_tls.client_config);
    config.endpoint.server_name = client_tls.server_name;
    config
}

fn frame(header: u16, tail: u16, constructor: u8, method: u16, payload: &[u8]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(15 + payload.len());
    bytes.extend_from_slice(&header.to_le_bytes());
    bytes.extend_from_slice(&((payload.len() + 5) as u64).to_le_bytes());
    bytes.push(constructor);
    bytes.extend_from_slice(&method.to_le_bytes());
    bytes.extend_from_slice(payload);
    bytes.extend_from_slice(&tail.to_le_bytes());
    bytes
}

async fn establish_mux_pair(
    config: SpateConfig,
    marks: (u16, u16),
) -> (SpateTlsMuxStream, SpateTlsMuxStream, Endpoint) {
    let certs = Certificates::new();
    let server_cfg = with_server_tls(config.clone(), &certs);
    let server_endpoint = Endpoint::bind_with_config(
        "127.0.0.1:0",
        server_cfg.effective_endpoint_config(Mode::TlsMux),
    )
    .await
    .unwrap();
    let addr = server_endpoint.local_addr().unwrap();
    let client_cfg = with_client_tls(config, &certs, addr);

    let accept = async {
        let conn = server_endpoint.accept().await.unwrap();
        SpateTlsMuxStream::accept(conn, &server_cfg, marks)
            .await
            .unwrap()
    };
    let connect = async {
        SpateTlsMuxStream::connect(addr, &client_cfg, marks)
            .await
            .unwrap()
    };
    let (server_stream, client_stream) = timeout(Duration::from_secs(5), async {
        tokio::join!(accept, connect)
    })
    .await
    .unwrap();
    (server_stream, client_stream, server_endpoint)
}

async fn establish_raw_client_streams(
    config: &SpateConfig,
    certs: &Certificates,
    marks: (u16, u16),
    stream_ids: &[u64],
    cid: u64,
) -> (
    SpateTlsMuxStream,
    Endpoint,
    std::collections::BTreeMap<u64, spate_udp::Stream>,
    spate_udp::Connection,
    Endpoint,
) {
    let server_cfg = with_server_tls(config.clone(), certs);
    let server_ep = Endpoint::bind_with_config(
        "127.0.0.1:0",
        server_cfg.effective_endpoint_config(Mode::TlsMux),
    )
    .await
    .unwrap();
    let addr = server_ep.local_addr().unwrap();
    let client_cfg = with_client_tls(config.clone(), certs, addr);

    let server_task = tokio::spawn(async move {
        let conn = server_ep.accept().await.unwrap();
        let stream = SpateTlsMuxStream::accept(conn, &server_cfg, marks)
            .await
            .unwrap();
        (stream, server_ep)
    });

    let client_ep = Endpoint::bind_with_config(
        "127.0.0.1:0",
        client_cfg.effective_endpoint_config(Mode::TlsMux),
    )
    .await
    .unwrap();
    let conn = client_ep.connect(addr, cid).await.unwrap();
    let expected: BTreeSet<u64> = stream_ids.iter().copied().collect();
    let ready = encode_tls_mux_ready(&expected);
    let mut streams = std::collections::BTreeMap::new();
    for &id in stream_ids {
        let mut raw = conn.open_stream(id).await.unwrap();
        raw.write_all(Mode::TlsMux.hello()).await.unwrap();
        raw.flush().await.unwrap();
        let mut echo = vec![0; Mode::TlsMux.hello().len()];
        raw.read_exact(&mut echo).await.unwrap();
        assert_eq!(echo.as_slice(), Mode::TlsMux.hello());
        raw.write_all(&ready).await.unwrap();
        raw.flush().await.unwrap();
        let mut server_ready = vec![0; ready.len()];
        raw.read_exact(&mut server_ready).await.unwrap();
        assert_eq!(server_ready, ready);
        streams.insert(id, raw);
    }

    let (server_stream, server_ep) = timeout(Duration::from_secs(3), server_task)
        .await
        .unwrap()
        .unwrap();
    (server_stream, server_ep, streams, conn, client_ep)
}

#[tokio::test]
async fn single_stream_with_high_max_concurrent_streams_uses_v2_and_clamps_endpoint() {
    let mut wide_single = SpateConfig::default();
    wide_single.endpoint.max_concurrent_streams = 256;
    wide_single.endpoint.ack_delay = Duration::from_millis(1);
    wide_single.flush_timeout = Some(Duration::from_secs(2));
    assert_eq!(wide_single.tls_mode(), Mode::Tls);
    assert_eq!(
        wide_single
            .effective_endpoint_config(Mode::Tls)
            .max_concurrent_streams,
        1
    );

    // Interoperates with a standard single-stream /2 server over native QUIC TLS 1.3.
    let certs = Certificates::new();
    let standard = with_server_tls(SpateConfig::default(), &certs);
    let server_endpoint =
        Endpoint::bind_with_config("127.0.0.1:0", standard.effective_endpoint_config(Mode::Tls))
            .await
            .unwrap();
    let addr = server_endpoint.local_addr().unwrap();
    let client_cfg = with_client_tls(wide_single.clone(), &certs, addr);

    let accept = async {
        let conn = server_endpoint.accept().await.unwrap();
        let mut tls = SpateStream::accept(conn, &standard, Mode::Tls)
            .await
            .unwrap();
        let mut buf = [0u8; 5];
        tls.read_exact(&mut buf).await.unwrap();
        assert_eq!(&buf, b"hello");
        tls.write_all(b"world").await.unwrap();
        tls.flush().await.unwrap();
        tls.shutdown().await.unwrap();
        let mut eof = [0u8; 1];
        assert_eq!(tls.read(&mut eof).await.unwrap(), 0);
    };
    let connect = async {
        let mut tls = SpateStream::connect(addr, &client_cfg, Mode::Tls)
            .await
            .unwrap();
        tls.write_all(b"hello").await.unwrap();
        tls.flush().await.unwrap();
        let mut buf = [0u8; 5];
        tls.read_exact(&mut buf).await.unwrap();
        assert_eq!(&buf, b"world");
        tls.shutdown().await.unwrap();
        let mut eof = [0u8; 1];
        assert_eq!(tls.read(&mut eof).await.unwrap(), 0);
    };
    timeout(Duration::from_secs(5), async {
        tokio::join!(accept, connect);
    })
    .await
    .unwrap();

    // Server clamped to max_concurrent_streams=1 rejects a peer attempting a second stream.
    let clamped_cfg = with_server_tls(wide_single.clone(), &certs);
    let clamped_server = Endpoint::bind_with_config(
        "127.0.0.1:0",
        clamped_cfg.effective_endpoint_config(Mode::Tls),
    )
    .await
    .unwrap();
    let clamped_addr = clamped_server.local_addr().unwrap();
    let probe_cfg = with_client_tls(wide_single, &certs, clamped_addr);
    let probe = Endpoint::bind_with_config("127.0.0.1:0", probe_cfg.endpoint.clone())
        .await
        .unwrap();
    let conn = probe.connect(clamped_addr, 42).await.unwrap();
    let mut s1 = conn.open_stream(0).await.unwrap();
    s1.write_all(Mode::Tls.hello()).await.unwrap();
    let mut s2 = conn.open_stream(4).await.unwrap();
    s2.write_all(b"extra").await.unwrap();
    let server_conn = timeout(Duration::from_secs(2), clamped_server.accept())
        .await
        .unwrap()
        .unwrap();
    let first = timeout(Duration::from_secs(2), server_conn.accept_stream())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(first.stream_id(), 0);
    assert!(
        timeout(Duration::from_millis(150), server_conn.accept_stream())
            .await
            .is_err(),
        "clamped /2 server endpoint must not accept a second stream"
    );
}

#[tokio::test]
async fn mode_mismatch_and_stream_set_superset_subset_fail_deterministically() {
    let certs = Certificates::new();

    // Case 1: /2 server vs /3 client fails.
    let v2_cfg = with_server_tls(SpateConfig::default(), &certs);
    let ep = Endpoint::bind_with_config("127.0.0.1:0", v2_cfg.effective_endpoint_config(Mode::Tls))
        .await
        .unwrap();
    let addr = ep.local_addr().unwrap();
    let v3_cfg = with_client_tls(mux_config(&[(2, 4)]), &certs, addr);
    let server_task = tokio::spawn(async move {
        let conn = ep.accept().await.unwrap();
        SpateStream::accept(conn, &v2_cfg, Mode::Tls).await
    });
    let client_res = timeout(
        Duration::from_secs(3),
        SpateTlsMuxStream::connect(addr, &v3_cfg, (CUSTOM_HEADER, CUSTOM_TAIL)),
    )
    .await
    .unwrap();
    assert!(client_res.is_err());
    assert!(server_task.await.unwrap().is_err());

    // Case 2: Superset race — server expects {0, 4}, client opens {0, 4, 8}.
    let server_cfg = with_server_tls(mux_config(&[(2, 4)]), &certs);
    let ep = Endpoint::bind_with_config("127.0.0.1:0", server_cfg.endpoint.clone())
        .await
        .unwrap();
    let addr = ep.local_addr().unwrap();
    let client_cfg = with_client_tls(mux_config(&[(2, 4), (3, 8)]), &certs, addr);
    let server_task = tokio::spawn(async move {
        let conn = ep.accept().await.unwrap();
        SpateTlsMuxStream::accept(conn, &server_cfg, (CUSTOM_HEADER, CUSTOM_TAIL)).await
    });
    let client_res = timeout(
        Duration::from_secs(3),
        SpateTlsMuxStream::connect(addr, &client_cfg, (CUSTOM_HEADER, CUSTOM_TAIL)),
    )
    .await
    .unwrap();
    let server_res = timeout(Duration::from_secs(3), server_task)
        .await
        .unwrap()
        .unwrap();
    assert!(client_res.is_err(), "superset client must fail");
    let server_err = server_res.err().expect("superset server must fail");
    assert_eq!(server_err.kind(), io::ErrorKind::InvalidData);
    assert!(
        server_err.to_string().contains("mismatch")
            || server_err.to_string().contains("unexpected"),
        "diagnostic should explain set difference: {server_err}"
    );

    // Case 3: Subset — server expects {0, 4, 8}, client opens {0, 4}.
    let server_cfg = with_server_tls(mux_config(&[(2, 4), (3, 8)]), &certs);
    let ep = Endpoint::bind_with_config("127.0.0.1:0", server_cfg.endpoint.clone())
        .await
        .unwrap();
    let addr = ep.local_addr().unwrap();
    let client_cfg = with_client_tls(mux_config(&[(2, 4)]), &certs, addr);
    let server_task = tokio::spawn(async move {
        let conn = ep.accept().await.unwrap();
        SpateTlsMuxStream::accept(conn, &server_cfg, (CUSTOM_HEADER, CUSTOM_TAIL)).await
    });
    let client_res = timeout(
        Duration::from_secs(3),
        SpateTlsMuxStream::connect(addr, &client_cfg, (CUSTOM_HEADER, CUSTOM_TAIL)),
    )
    .await
    .unwrap();
    let server_res = timeout(Duration::from_secs(3), server_task)
        .await
        .unwrap()
        .unwrap();
    assert!(client_res.is_err(), "subset client must fail");
    assert!(server_res.is_err(), "subset server must fail");
}

#[tokio::test]
async fn runtime_extra_stream_after_handshake_is_rejected() {
    let certs = Certificates::new();
    let config = mux_config(&[(2, 4)]);
    let (mut server_stream, _server_ep, established, conn, _client_ep) =
        establish_raw_client_streams(&config, &certs, (CUSTOM_HEADER, CUSTOM_TAIL), &[0, 4], 777)
            .await;

    // Open an unauthorized extra stream after handshake completed.
    let mut extra = conn.open_stream(96).await.unwrap();
    extra.write_all(b"sneaky").await.unwrap();
    extra.flush().await.unwrap();

    let mut buf = [0u8; 64];
    let err = timeout(Duration::from_secs(3), server_stream.read(&mut buf))
        .await
        .unwrap()
        .unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    assert!(err.to_string().contains("unexpected extra Spate stream 96"));
    drop(established);
}

#[tokio::test]
async fn heartbeat_always_routes_to_default_stream_and_custom_marks_and_shrink_work() {
    // Route method_id 0 to stream 8; heartbeat (constructor_id=2, method_id=0) must still stay on default stream 0.
    let config = mux_config(&[(0, 8), (2, 4)]);
    let marks = (CUSTOM_HEADER, CUSTOM_TAIL);
    let (mut server, mut client, _ep) = establish_mux_pair(config, marks).await;

    let hb = frame(CUSTOM_HEADER, CUSTOM_TAIL, 2, 0, b"");
    let m0 = frame(CUSTOM_HEADER, CUSTOM_TAIL, 1, 0, b"method0");
    let m2 = frame(CUSTOM_HEADER, CUSTOM_TAIL, 1, 2, b"method2");
    let big_payload = vec![0x5Au8; 256 * 1024];
    let big = frame(CUSTOM_HEADER, CUSTOM_TAIL, 1, 2, &big_payload);

    client.write_all(&hb).await.unwrap();
    client.write_all(&m0).await.unwrap();
    client.write_all(&m2).await.unwrap();
    client.write_all(&big).await.unwrap();
    client.flush().await.unwrap();

    let total_len = hb.len() + m0.len() + m2.len() + big.len();
    let mut received = Vec::with_capacity(total_len);
    let mut chunk = vec![0u8; 16 * 1024];
    timeout(Duration::from_secs(5), async {
        while received.len() < total_len {
            let n = server.read(&mut chunk).await.unwrap();
            assert!(n > 0);
            received.extend_from_slice(&chunk[..n]);
        }
    })
    .await
    .unwrap();
    assert_eq!(received.len(), total_len);
    assert!(
        server.max_peer_buffer_capacity() <= 64 * 1024,
        "large frame read buffer must shrink once drained, got {}",
        server.max_peer_buffer_capacity()
    );

    // Clean shutdown across all streams returns Ok(0) on peer.
    timeout(Duration::from_secs(3), client.shutdown())
        .await
        .unwrap()
        .unwrap();
    let mut eof = [0u8; 16];
    let n = timeout(Duration::from_secs(3), server.read(&mut eof))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(n, 0);
}

#[tokio::test]
async fn partial_frame_on_one_stream_does_not_block_complete_frame_on_another_and_invalid_marks_fail()
 {
    let certs = Certificates::new();
    let config = mux_config(&[(2, 4)]);
    let marks = (CUSTOM_HEADER, CUSTOM_TAIL);
    let (mut server_stream, _server_ep, mut streams, _conn, _client_ep) =
        establish_raw_client_streams(&config, &certs, marks, &[0, 4], 888).await;

    // Send only half of a frame on stream 0.
    let f1 = frame(CUSTOM_HEADER, CUSTOM_TAIL, 1, 1, b"stream-one-data");
    let s1 = streams.get_mut(&0).unwrap();
    s1.write_all(&f1[..8]).await.unwrap();
    s1.flush().await.unwrap();

    // Send a complete frame on stream 4 — it must be delivered without waiting for stream 0.
    let f2 = frame(CUSTOM_HEADER, CUSTOM_TAIL, 1, 2, b"stream-two-ok");
    let s2 = streams.get_mut(&4).unwrap();
    s2.write_all(&f2).await.unwrap();
    s2.flush().await.unwrap();

    let mut received = vec![0u8; f2.len()];
    timeout(
        Duration::from_secs(3),
        server_stream.read_exact(&mut received),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(received, f2);

    // Now send an invalid header mark on stream 4 — whole connection must fail immediately.
    let bad = frame(0x9999, CUSTOM_TAIL, 1, 2, b"bad");
    s2.write_all(&bad[..2]).await.unwrap();
    s2.flush().await.unwrap();

    let mut buf = [0u8; 32];
    let err = timeout(Duration::from_secs(3), server_stream.read(&mut buf))
        .await
        .unwrap()
        .unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    assert!(err.to_string().contains("invalid frame header"));
}

#[tokio::test]
async fn half_close_stalling_times_out_with_bounded_deadline() {
    let certs = Certificates::new();
    let mut config = mux_config(&[(2, 4)]);
    config.flush_timeout = Some(Duration::from_millis(250));
    let marks = (CUSTOM_HEADER, CUSTOM_TAIL);
    let (mut server_stream, _server_ep, mut streams, _conn, _client_ep) =
        establish_raw_client_streams(&config, &certs, marks, &[0, 4], 999).await;

    // Cleanly close stream 0 only, keep stream 4 open forever.
    streams.get_mut(&0).unwrap().shutdown().await.unwrap();

    let mut buf = [0u8; 32];
    let err = timeout(Duration::from_secs(2), server_stream.read(&mut buf))
        .await
        .unwrap()
        .unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::UnexpectedEof);
    assert!(err.to_string().contains("half-close timed out"));
}

#[tokio::test]
async fn listener_uses_single_handshake_permit_for_tls_mux_and_observer_tracks_drop() {
    let certs = Certificates::new();
    let mut config = mux_config(&[(2, 4), (3, 8)]);
    config.handshake_timeout_secs = 1;
    let server_cfg = with_server_tls(config.clone(), &certs);
    let listener = SpateListener::bind_with_marks(
        "127.0.0.1:0",
        server_cfg,
        Some(4),
        Mode::TlsMux,
        (CUSTOM_HEADER, CUSTOM_TAIL),
    )
    .await
    .unwrap();
    let addr = listener.local_addr().unwrap();
    let queue = ReactorEventSender::new();
    let (_owner, tasks) = ServerTasks::new();
    let listener_task = tokio::spawn(listener.run(
        Some(4),
        None,
        queue.clone(),
        tasks.clone(),
        1, // single handshake permit must suffice for a 3-stream TLS-mux handshake
    ));

    let client_cfg = with_client_tls(config.clone(), &certs, addr);
    let client = timeout(
        Duration::from_secs(3),
        SpateTlsMuxStream::connect(addr, &client_cfg, (CUSTOM_HEADER, CUSTOM_TAIL)),
    )
    .await
    .unwrap()
    .unwrap();

    // Verify observer waits until both halves of SpateTlsMuxStream are dropped.
    let (server_stream, _client2, _ep) =
        establish_mux_pair(config, (CUSTOM_HEADER, CUSTOM_TAIL)).await;
    let (read_half, write_half, observer) = split_transport(
        crate::infrastructure::tcp::stream::LynnStream::SpateTlsMux(Box::new(server_stream)),
        tasks.connection(),
    );
    assert!(!observer.is_closed());
    drop(read_half);
    assert!(!observer.is_closed());
    drop(write_half);
    observer.closed().await;
    assert!(observer.is_closed());

    drop(client);
    listener_task.abort();
    let _ = listener_task.await;
}

#[tokio::test]
async fn incomplete_frame_at_eof_and_invalid_tail_fail() {
    let certs = Certificates::new();
    let config = mux_config(&[(2, 4)]);
    let marks = (CUSTOM_HEADER, CUSTOM_TAIL);

    // 1) Incomplete frame followed by clean stream FIN -> UnexpectedEof.
    {
        let (mut server_stream, _server_ep, mut streams, _conn, _ep) =
            establish_raw_client_streams(&config, &certs, marks, &[0, 4], 555).await;
        let partial = frame(CUSTOM_HEADER, CUSTOM_TAIL, 1, 2, b"half");
        let s2 = streams.get_mut(&4).unwrap();
        s2.write_all(&partial[..12]).await.unwrap();
        s2.flush().await.unwrap();
        s2.shutdown().await.unwrap();
        let mut buf = [0u8; 32];
        let err = timeout(Duration::from_secs(3), server_stream.read(&mut buf))
            .await
            .unwrap()
            .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::UnexpectedEof);
    }

    // 2) Invalid tail mark -> InvalidData.
    {
        let (mut server_stream, _server_ep, mut streams, _conn, _ep) =
            establish_raw_client_streams(&config, &certs, marks, &[0, 4], 556).await;
        let bad_tail = frame(CUSTOM_HEADER, 0xDEAD, 1, 2, b"badtail");
        let s2 = streams.get_mut(&4).unwrap();
        s2.write_all(&bad_tail).await.unwrap();
        s2.flush().await.unwrap();
        let mut buf = [0u8; 32];
        let err = timeout(Duration::from_secs(3), server_stream.read(&mut buf))
            .await
            .unwrap()
            .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        assert!(err.to_string().contains("invalid frame trailer"));
    }
}

#[tokio::test]
async fn shutdown_timeout_fails_cleanly_and_subsequent_polls_never_panic() {
    let certs = Certificates::new();
    let mut config = mux_config(&[(2, 4)]);
    config.flush_timeout = Some(Duration::from_millis(150));
    let marks = (CUSTOM_HEADER, CUSTOM_TAIL);
    let server_cfg = with_server_tls(config.clone(), &certs);
    let server_ep = Endpoint::bind_with_config(
        "127.0.0.1:0",
        server_cfg.effective_endpoint_config(Mode::TlsMux),
    )
    .await
    .unwrap();
    let server_addr = server_ep.local_addr().unwrap();

    // Place a UDP relay between client and server so we can blackhole datagrams after
    // handshake without triggering OS ICMP Port Unreachable (ConnectionAborted).
    let relay = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let relay_addr = relay.local_addr().unwrap();
    let drop_packets = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let drop_flag = Arc::clone(&drop_packets);
    let relay_task = tokio::spawn(async move {
        let mut client_addr = None;
        let mut buf = [0u8; 65536];
        loop {
            let Ok((n, src)) = relay.recv_from(&mut buf).await else {
                break;
            };
            let dst = if src == server_addr {
                match client_addr {
                    Some(addr) => addr,
                    None => continue,
                }
            } else {
                client_addr = Some(src);
                server_addr
            };
            if drop_flag.load(std::sync::atomic::Ordering::Acquire) {
                continue;
            }
            let _ = relay.send_to(&buf[..n], dst).await;
        }
    });

    let client_cfg = with_client_tls(config, &certs, relay_addr);

    let accept = async {
        let conn = server_ep.accept().await.unwrap();
        SpateTlsMuxStream::accept(conn, &server_cfg, marks)
            .await
            .unwrap()
    };
    let connect = async {
        SpateTlsMuxStream::connect(relay_addr, &client_cfg, marks)
            .await
            .unwrap()
    };
    let (_server, mut client) = timeout(Duration::from_secs(5), async {
        tokio::join!(accept, connect)
    })
    .await
    .unwrap();

    // Blackhole all subsequent UDP datagrams so Connection::flush() during shutdown times out.
    drop_packets.store(true, std::sync::atomic::Ordering::Release);

    // First shutdown must hit TimedOut cleanly rather than hanging.
    let err = timeout(Duration::from_secs(2), client.shutdown())
        .await
        .unwrap()
        .unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::TimedOut);

    // Re-polling shutdown, read, and write after a failed shutdown must return an error
    // immediately without panicking on a completed future.
    let err2 = timeout(Duration::from_secs(1), client.shutdown())
        .await
        .unwrap()
        .unwrap_err();
    assert_eq!(err2.kind(), io::ErrorKind::InvalidData);

    let mut read_buf = [0u8; 16];
    let read_err = timeout(Duration::from_secs(1), client.read(&mut read_buf))
        .await
        .unwrap()
        .unwrap_err();
    assert_eq!(read_err.kind(), io::ErrorKind::InvalidData);

    let f = frame(CUSTOM_HEADER, CUSTOM_TAIL, 1, 1, b"after-fail");
    let write_err = timeout(Duration::from_secs(1), client.write(&f))
        .await
        .unwrap()
        .unwrap_err();
    assert_eq!(write_err.kind(), io::ErrorKind::InvalidData);

    relay_task.abort();
    let _ = relay_task.await;
}

#[tokio::test]
async fn half_close_deadline_cannot_be_bypassed_by_continuous_frames_on_open_stream() {
    let certs = Certificates::new();
    let mut config = mux_config(&[(2, 4)]);
    config.flush_timeout = Some(Duration::from_millis(200));
    let marks = (CUSTOM_HEADER, CUSTOM_TAIL);
    let (mut server_stream, _server_ep, mut streams, _conn, _client_ep) =
        establish_raw_client_streams(&config, &certs, marks, &[0, 4], 1001).await;

    // Cleanly close stream 0 while continuously sending valid complete frames on stream 4
    // beyond the 200ms flush_timeout window.
    streams.get_mut(&0).unwrap().shutdown().await.unwrap();
    let mut s2 = streams.remove(&4).unwrap();
    let spammer = tokio::spawn(async move {
        let payload = frame(CUSTOM_HEADER, CUSTOM_TAIL, 1, 2, b"keep-open");
        for _ in 0..40 {
            if s2.write_all(&payload).await.is_err() || s2.flush().await.is_err() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        s2
    });

    // Server keeps reading continuously; it must still fail with UnexpectedEof shortly after
    // the 200ms half-close deadline despite continuous frames arriving on stream 4.
    let mut buf = [0u8; 64];
    let err = timeout(Duration::from_secs(2), async {
        loop {
            match server_stream.read(&mut buf).await {
                Ok(0) => panic!("unexpected clean EOF while stream 4 stayed open"),
                Ok(_) => continue,
                Err(error) => break error,
            }
        }
    })
    .await
    .expect("half-close deadline must not be bypassed by continuous frames");
    assert_eq!(err.kind(), io::ErrorKind::UnexpectedEof);
    assert!(err.to_string().contains("half-close timed out"));

    spammer.abort();
    let _ = spammer.await;
}

#[tokio::test]
async fn tls_mux_raw_read_budget_yields_to_small_frame_and_holds_zero_idle_buffer() {
    let certs = Certificates::new();
    let config = mux_config(&[(2, 4)]);
    let (mut server_stream, _server_ep, mut streams, _conn, _client_ep) =
        establish_raw_client_streams(&config, &certs, (CUSTOM_HEADER, CUSTOM_TAIL), &[0, 4], 808)
            .await;

    // Freshly established TLS-mux peers must hold zero heap buffer capacity.
    assert_eq!(server_stream.max_peer_buffer_capacity(), 0);

    // Send 160 KiB (> READ_PEER_RAW_BUDGET = 64 KiB) of a 256 KiB encrypted frame on stream 0
    // without completing it, alongside a complete small encrypted frame on stream 4.
    let large_frame = frame(CUSTOM_HEADER, CUSTOM_TAIL, 1, 1, &vec![0x5Au8; 256 * 1024]);
    let small_frame = frame(CUSTOM_HEADER, CUSTOM_TAIL, 1, 2, b"tls-small-frame");
    let split_at = 160 * 1024;

    {
        let s1 = streams.get_mut(&0).unwrap();
        s1.write_all(&large_frame[..split_at]).await.unwrap();
        s1.flush().await.unwrap();
    }
    {
        let s2 = streams.get_mut(&4).unwrap();
        s2.write_all(&small_frame).await.unwrap();
        s2.flush().await.unwrap();
    }

    // Stream 4's small frame must arrive immediately without waiting for stream 0's large frame.
    let mut got_small = vec![0u8; small_frame.len()];
    timeout(
        Duration::from_secs(3),
        server_stream.read_exact(&mut got_small),
    )
    .await
    .expect("small TLS frame on stream 4 must not be starved by partial large frame on stream 0")
    .unwrap();
    assert_eq!(got_small, small_frame);

    // Complete stream 0's large frame; continuation scheduling must deliver it intact.
    {
        let s1 = streams.get_mut(&0).unwrap();
        s1.write_all(&large_frame[split_at..]).await.unwrap();
        s1.flush().await.unwrap();
    }

    let mut got_large = vec![0u8; large_frame.len()];
    timeout(
        Duration::from_secs(5),
        server_stream.read_exact(&mut got_large),
    )
    .await
    .expect("remaining bytes of large TLS frame must be delivered via continuation wake")
    .unwrap();
    assert_eq!(got_large, large_frame);

    // After draining and polling once while idle, all peer buffers must drop to 0 capacity.
    let mut probe = [0u8; 16];
    let _ = timeout(Duration::from_millis(20), server_stream.read(&mut probe)).await;
    assert_eq!(
        server_stream.max_peer_buffer_capacity(),
        0,
        "idle TLS-mux peers must not retain heap buffers"
    );
}
