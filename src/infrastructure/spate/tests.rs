use std::time::Duration;

use spate_udp::EndpointConfig;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    time::timeout,
};

use super::{HELLO, Mode, SpateConfig};

#[test]
fn defaults_and_validation_cover_stream_routing_and_bounded_flush() {
    let config = SpateConfig::default();
    assert_eq!(config.endpoint.max_concurrent_streams, 1);
    assert!(!config.endpoint.log_migrations);
    assert_eq!(config.endpoint.idle_timeout, Some(Duration::from_secs(60)));
    assert_eq!(config.endpoint.keep_alive_interval, None);
    assert_eq!(config.flush_timeout, Some(Duration::from_secs(30)));
    assert_eq!(config.stream_id, 0);
    assert!(config.stream_routes.is_empty());
    assert_eq!(config.handshake_timeout_secs, 10);
    config.validate().unwrap();

    let multi_stream = SpateConfig {
        endpoint: EndpointConfig {
            max_concurrent_streams: 2,
            ..EndpointConfig::default()
        },
        ..SpateConfig::default()
    };
    multi_stream.validate().unwrap();

    let routed = multi_stream.clone().with_stream_route(7, 4);
    routed.validate().unwrap();

    let too_many_streams = SpateConfig {
        endpoint: EndpointConfig {
            max_concurrent_streams: 2,
            ..EndpointConfig::default()
        },
        ..SpateConfig::default()
    }
    .with_stream_route(7, 4)
    .with_stream_route(8, 8);
    assert!(too_many_streams.validate().is_err());

    let route_exceeds_single_stream = SpateConfig::default().with_stream_route(7, 4);
    assert!(route_exceeds_single_stream.validate().is_err());

    // RFC 9000 §2.1: default stream_id must be a client-initiated bidirectional stream (multiple of 4),
    // and routed streams must be bidirectional (bit 1 unset).
    assert!(SpateConfig::default().with_stream_id(1).validate().is_err());
    assert!(SpateConfig::default().with_stream_id(2).validate().is_err());
    assert!(
        multi_stream
            .clone()
            .with_stream_route(7, 2)
            .validate()
            .is_err()
    );
    assert!(
        multi_stream
            .clone()
            .with_stream_route(7, 3)
            .validate()
            .is_err()
    );
    // Server-initiated bidirectional stream id (bit 0 = 1, bit 1 = 0) is allowed in plain Spate routes.
    multi_stream
        .clone()
        .with_stream_route(7, 1)
        .validate()
        .unwrap();

    let zero_flush = SpateConfig {
        flush_timeout: Some(Duration::ZERO),
        ..SpateConfig::default()
    };
    assert!(zero_flush.validate().is_err());

    let zero_handshake = SpateConfig::default().with_handshake_timeout_secs(0);
    assert!(zero_handshake.validate().is_err());

    let invalid_endpoint = SpateConfig {
        endpoint: EndpointConfig {
            max_connections: 0,
            ..EndpointConfig::default()
        },
        ..SpateConfig::default()
    };
    assert!(invalid_endpoint.validate().is_err());
}

#[cfg(all(feature = "client", feature = "server"))]
async fn pair_with(
    client_config: EndpointConfig,
    server_config: EndpointConfig,
    flush_timeout: Option<Duration>,
) -> (
    super::stream::SpateStream,
    super::stream::SpateStream,
    spate_udp::Endpoint,
) {
    let server_endpoint = spate_udp::Endpoint::bind_with_config("127.0.0.1:0", server_config)
        .await
        .unwrap();
    let addr = server_endpoint.local_addr().unwrap();
    let config = SpateConfig {
        endpoint: client_config,
        flush_timeout,
        ..SpateConfig::default()
    };
    let accept = async {
        let connection = server_endpoint.accept().await.unwrap();
        super::stream::SpateStream::accept(connection, &config, Mode::Plain)
            .await
            .unwrap()
    };
    let connect = async {
        super::stream::SpateStream::connect(addr, &config, Mode::Plain)
            .await
            .unwrap()
    };
    let (server, client) = timeout(Duration::from_secs(3), async {
        tokio::join!(accept, connect)
    })
    .await
    .unwrap();
    (client, server, server_endpoint)
}

fn fast_config() -> EndpointConfig {
    EndpointConfig {
        max_concurrent_streams: 1,
        log_migrations: false,
        ack_delay: Duration::from_millis(1),
        ..EndpointConfig::default()
    }
}

#[cfg(all(feature = "client", feature = "server"))]
#[tokio::test]
async fn flush_waits_for_ack_and_shutdown_sends_fin() {
    let (mut client, mut server, _endpoint) =
        pair_with(fast_config(), fast_config(), Some(Duration::from_secs(2))).await;
    client.write_all(b"hello").await.unwrap();
    timeout(Duration::from_secs(2), client.flush())
        .await
        .unwrap()
        .unwrap();
    let mut hello = [0; 5];
    timeout(Duration::from_secs(2), server.read_exact(&mut hello))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(&hello, b"hello");

    server.write_all(b"reply").await.unwrap();
    timeout(Duration::from_secs(2), server.flush())
        .await
        .unwrap()
        .unwrap();
    let mut reply = [0; 5];
    timeout(Duration::from_secs(2), client.read_exact(&mut reply))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(&reply, b"reply");

    timeout(Duration::from_secs(2), client.shutdown())
        .await
        .unwrap()
        .unwrap();
    let mut rest = Vec::new();
    timeout(Duration::from_secs(2), server.read_to_end(&mut rest))
        .await
        .unwrap()
        .unwrap();
    assert!(rest.is_empty());
    timeout(Duration::from_secs(2), server.shutdown())
        .await
        .unwrap()
        .unwrap();
    let mut end = [0; 1];
    assert_eq!(
        timeout(Duration::from_secs(2), client.read(&mut end))
            .await
            .unwrap()
            .unwrap(),
        0
    );
}

#[cfg(all(feature = "client", feature = "server"))]
#[tokio::test]
async fn unreachable_peer_flush_and_shutdown_time_out() {
    use spate_udp::OutboundFilter;
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };

    let allow = Arc::new(AtomicBool::new(true));
    let filter_allow = allow.clone();
    let filter: OutboundFilter = Arc::new(move |_, _| filter_allow.load(Ordering::Acquire));
    let client_config = EndpointConfig {
        max_concurrent_streams: 1,
        ack_delay: Duration::from_millis(1),
        outbound_filter: Some(filter),
        ..EndpointConfig::default()
    };
    let (mut client, _server, _endpoint) = pair_with(
        client_config,
        fast_config(),
        Some(Duration::from_millis(80)),
    )
    .await;
    allow.store(false, Ordering::Release);
    client.write_all(b"data").await.unwrap();
    let error = match timeout(Duration::from_secs(1), client.flush())
        .await
        .unwrap()
    {
        Err(error) => error,
        Ok(()) => panic!("flush must time out without ACKs"),
    };
    assert_eq!(error.kind(), std::io::ErrorKind::TimedOut);
    let error = match timeout(Duration::from_secs(1), client.shutdown())
        .await
        .unwrap()
    {
        Err(error) => error,
        Ok(()) => panic!("shutdown must time out without ACKs"),
    };
    assert_eq!(error.kind(), std::io::ErrorKind::TimedOut);
}

#[cfg(all(feature = "client", feature = "server"))]
#[tokio::test]
async fn connect_rejects_invalid_echo_and_bad_client_hello() {
    use super::stream::SpateStream;
    use spate_udp::Endpoint;

    let config = SpateConfig {
        endpoint: fast_config(),
        flush_timeout: Some(Duration::from_secs(2)),
        ..SpateConfig::default()
    };
    let server = Endpoint::bind_with_config("127.0.0.1:0", config.endpoint.clone())
        .await
        .unwrap();
    let addr = server.local_addr().unwrap();
    let bad_echo = tokio::spawn(async move {
        let connection = server.accept().await.unwrap();
        let mut stream = connection.accept_stream().await.unwrap();
        let mut hello = [0; HELLO.len()];
        stream.read_exact(&mut hello).await.unwrap();
        stream.write_all(&vec![b'x'; HELLO.len()]).await.unwrap();
        connection.flush().await.unwrap();
        tokio::time::sleep(Duration::from_millis(200)).await;
    });
    let error = match timeout(
        Duration::from_secs(2),
        SpateStream::connect(addr, &config, Mode::Plain),
    )
    .await
    .unwrap()
    {
        Err(error) => error,
        Ok(_) => panic!("invalid HELLO echo must fail"),
    };
    assert_eq!(error.kind(), std::io::ErrorKind::InvalidData);
    bad_echo.abort();
    let _ = bad_echo.await;

    let server = Endpoint::bind_with_config("127.0.0.1:0", config.endpoint.clone())
        .await
        .unwrap();
    let addr = server.local_addr().unwrap();
    let client = Endpoint::bind_with_config("127.0.0.1:0", config.endpoint.clone())
        .await
        .unwrap();
    let bad_hello = tokio::spawn(async move {
        let connection = client.connect(addr, 9).await.unwrap();
        let mut stream = connection.open_stream(0).await.unwrap();
        stream.write_all(&vec![b'x'; HELLO.len()]).await.unwrap();
        let _ = connection.flush().await;
    });
    let accept = async {
        let connection = server.accept().await.unwrap();
        SpateStream::accept(connection, &config, Mode::Plain).await
    };
    let result = timeout(Duration::from_secs(2), accept).await.unwrap();
    let error = match result {
        Err(error) => error,
        Ok(_) => panic!("invalid client HELLO must fail"),
    };
    assert_eq!(error.kind(), std::io::ErrorKind::InvalidData);
    bad_hello.abort();
    let _ = bad_hello.await;
}

#[cfg(feature = "client")]
#[tokio::test]
async fn connect_times_out_when_peer_never_echoes_hello() {
    use super::stream::SpateStream;

    let peer = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let addr = peer.local_addr().unwrap();
    let config = SpateConfig {
        endpoint: fast_config(),
        flush_timeout: Some(Duration::from_secs(2)),
        ..SpateConfig::default()
    };
    let result = timeout(
        Duration::from_millis(120),
        SpateStream::connect(addr, &config, Mode::Plain),
    )
    .await;
    assert!(result.is_err(), "connect must wait for the HELLO echo");
}

#[cfg(feature = "server")]
#[tokio::test]
async fn listener_bounds_handshakes_and_releases_failed_permits() {
    use spate_udp::{Connection, Endpoint, Stream};
    use std::{net::SocketAddr, sync::Arc};

    use super::listener::SpateListener;
    use crate::{
        application::server::server_tasks::ServerTasks,
        infrastructure::connection::connection_limiter::ConnectionLimiter,
    };

    const LIMIT: Duration = Duration::from_secs(2);
    const PREFIX: usize = 3;

    async fn send_hello(addr: SocketAddr, cid: u64, data: &[u8]) -> (Endpoint, Connection, Stream) {
        let endpoint = Endpoint::bind_with_config("127.0.0.1:0", fast_config())
            .await
            .unwrap();
        let connection = endpoint.connect(addr, cid).await.unwrap();
        let mut stream = connection.open_stream(0).await.unwrap();
        stream.write_all(data).await.unwrap();
        connection.flush().await.unwrap();
        (endpoint, connection, stream)
    }

    async fn raw_connect(addr: SocketAddr, cid: u64) -> (Endpoint, Connection, Stream) {
        let (endpoint, connection, mut stream) = send_hello(addr, cid, HELLO).await;
        let mut echo = [0; HELLO.len()];
        stream.read_exact(&mut echo).await.unwrap();
        assert_eq!(&echo, HELLO);
        (endpoint, connection, stream)
    }

    let config = SpateConfig {
        // 在拒绝 HELLO 前确认控制帧，避免其重传用旧 CID 重新占用唯一的握手槽。
        endpoint: EndpointConfig {
            ack_batch_threshold: 1,
            ..fast_config()
        },
        flush_timeout: Some(LIMIT),
        ..SpateConfig::default()
    };
    let listener = SpateListener::bind("127.0.0.1:0", config, Some(1), Mode::Plain)
        .await
        .unwrap();
    let addr = listener.local_addr().unwrap();
    let queue = crate::application::server::lynn_server::ReactorEventSender::new();
    let limiter = Arc::new(ConnectionLimiter::new(0, 1));
    let (_owner, tasks) = ServerTasks::new();
    #[cfg(feature = "spate-tls")]
    let acceptor = Arc::new(crate::infrastructure::tcp::stream::StreamAcceptor::Plain);
    let task = tokio::spawn(listener.run(
        Some(1),
        Some(limiter.clone()),
        queue.clone(),
        #[cfg(feature = "spate-tls")]
        acceptor,
        tasks.clone(),
        1,
    ));

    // 传输 ACK 不代表已准入。先发前缀，等唯一的每 IP 许可被占用后再补齐 HELLO。
    let begin_handshake = async |cid, hello: &[u8]| {
        timeout(LIMIT, async {
            let peer = send_hello(addr, cid, &hello[..PREFIX]).await;
            while let Some(permit) = limiter.acquire(addr.ip()).await {
                drop(permit);
                tokio::task::yield_now().await;
            }
            peer
        })
        .await
        .expect("partial HELLO must acquire admission")
    };
    let wait_finished = async || {
        timeout(LIMIT, tasks.finished())
            .await
            .expect("handshake task must release its resources");
    };

    let invalid = [b'x'; HELLO.len()];
    let (endpoint, bad, mut bad_stream) = begin_handshake(11, &invalid).await;
    bad_stream.write_all(&invalid[PREFIX..]).await.unwrap();
    timeout(LIMIT, bad.flush()).await.unwrap().unwrap();
    wait_finished().await;
    assert!(queue.is_empty());
    assert!(limiter.acquire(addr.ip()).await.is_some());
    drop((endpoint, bad, bad_stream));

    let first = timeout(LIMIT, raw_connect(addr, 12)).await.unwrap();
    wait_finished().await;
    assert_eq!(queue.len(), 1);
    drop(first);
    drop(queue.steal().success().unwrap());

    let (partial_endpoint, partial_connection, mut partial_stream) =
        begin_handshake(13, HELLO).await;
    assert!(
        timeout(Duration::from_millis(150), raw_connect(addr, 14))
            .await
            .is_err(),
        "second concurrent handshake must be rejected while the slot is held"
    );
    partial_stream.write_all(&HELLO[PREFIX..]).await.unwrap();
    timeout(LIMIT, partial_connection.flush())
        .await
        .unwrap()
        .unwrap();
    let mut echo = [0; HELLO.len()];
    timeout(LIMIT, partial_stream.read_exact(&mut echo))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(&echo, HELLO);
    wait_finished().await;
    assert_eq!(queue.len(), 1);
    drop((partial_endpoint, partial_connection, partial_stream));
    drop(queue.steal().success().unwrap());

    let third = timeout(LIMIT, raw_connect(addr, 15)).await.unwrap();
    wait_finished().await;
    assert_eq!(queue.len(), 1);
    drop(third);
    task.abort();
    let _ = task.await;
}

#[cfg(all(feature = "client", feature = "server"))]
#[tokio::test]
async fn connection_flush_hands_bytes_to_transport_without_waiting_for_ack() {
    use crate::infrastructure::tcp::stream::{FlushToTransport, LynnStream};
    use spate_udp::OutboundFilter;
    use std::{
        pin::Pin,
        sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        },
        task::{Context, Poll, Waker},
    };
    use tokio::io::AsyncWrite;

    let allow = Arc::new(AtomicBool::new(true));
    let filter_allow = allow.clone();
    let filter: OutboundFilter = Arc::new(move |_, _| filter_allow.load(Ordering::Acquire));
    let client_config = EndpointConfig {
        max_concurrent_streams: 1,
        ack_delay: Duration::from_millis(1),
        outbound_filter: Some(filter),
        ..EndpointConfig::default()
    };
    let (mut client, _server, _endpoint) = pair_with(
        client_config,
        fast_config(),
        Some(Duration::from_millis(80)),
    )
    .await;
    allow.store(false, Ordering::Release);
    client.write_all(b"data").await.unwrap();
    let waker = Waker::noop();
    let mut cx = Context::from_waker(waker);
    assert!(matches!(
        Pin::new(&mut client).poll_flush_buffered(&mut cx),
        Poll::Ready(Ok(()))
    ));
    assert!(matches!(
        Pin::new(&mut client).poll_flush(&mut cx),
        Poll::Pending
    ));
    let mut stream = LynnStream::Spate(Box::new(client));
    assert!(matches!(
        Pin::new(&mut stream).poll_flush(&mut cx),
        Poll::Ready(Ok(()))
    ));
    let error = match timeout(Duration::from_secs(1), stream.shutdown())
        .await
        .unwrap()
    {
        Err(error) => error,
        Ok(()) => panic!("shutdown must still wait for transport ACKs"),
    };
    assert_eq!(error.kind(), std::io::ErrorKind::TimedOut);
}

#[cfg(all(feature = "client", feature = "server"))]
#[tokio::test]
async fn connection_flush_dispatches_mux_frames_without_waiting_for_ack() {
    use crate::infrastructure::tcp::stream::LynnStream;
    use std::{
        pin::Pin,
        task::{Context, Poll, Waker},
    };
    use tokio::io::AsyncWrite;

    fn frame(payload: &[u8]) -> Vec<u8> {
        let mut bytes = 9177u16.to_le_bytes().to_vec();
        bytes.extend_from_slice(&(payload.len() as u64 + 5).to_le_bytes());
        bytes.extend_from_slice(&[1, 1, 0]);
        bytes.extend_from_slice(payload);
        bytes.extend_from_slice(&7719u16.to_le_bytes());
        bytes
    }

    let endpoint = EndpointConfig {
        max_concurrent_streams: 2,
        log_migrations: false,
        ack_delay: Duration::from_millis(1),
        ..EndpointConfig::default()
    };
    let server_endpoint = spate_udp::Endpoint::bind_with_config("127.0.0.1:0", endpoint.clone())
        .await
        .unwrap();
    let addr = server_endpoint.local_addr().unwrap();
    let config = SpateConfig {
        endpoint,
        flush_timeout: Some(Duration::from_secs(2)),
        ..SpateConfig::default()
    };
    let accept = async {
        let connection = server_endpoint.accept().await.unwrap();
        super::stream::SpateStream::accept(connection, &config, Mode::Plain)
            .await
            .unwrap()
    };
    let connect = async {
        super::stream::SpateStream::connect(addr, &config, Mode::Plain)
            .await
            .unwrap()
    };
    let (mut server, client) = timeout(Duration::from_secs(3), async {
        tokio::join!(accept, connect)
    })
    .await
    .unwrap();
    let mut stream = LynnStream::Spate(Box::new(client));
    let expected = frame(b"mux");
    stream.write_all(&expected).await.unwrap();
    let waker = Waker::noop();
    let mut cx = Context::from_waker(waker);
    assert!(matches!(
        Pin::new(&mut stream).poll_flush(&mut cx),
        Poll::Ready(Ok(()))
    ));
    let mut received = vec![0; expected.len()];
    timeout(Duration::from_secs(2), server.read_exact(&mut received))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(received, expected);
}
