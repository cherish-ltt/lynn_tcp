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
    assert_eq!(config.flush_timeout, Some(Duration::from_secs(30)));
    assert_eq!(config.stream_id, 1);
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

    let routed = multi_stream.clone().with_stream_route(7, 2);
    routed.validate().unwrap();

    let too_many_streams = SpateConfig {
        endpoint: EndpointConfig {
            max_concurrent_streams: 2,
            ..EndpointConfig::default()
        },
        ..SpateConfig::default()
    }
    .with_stream_route(7, 2)
    .with_stream_route(8, 3);
    assert!(too_many_streams.validate().is_err());

    let route_exceeds_single_stream = SpateConfig::default().with_stream_route(7, 2);
    assert!(route_exceeds_single_stream.validate().is_err());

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
    let bad_hello = async {
        let connection = client.connect(addr, 9).await.unwrap();
        let mut stream = connection.open_stream(1).await.unwrap();
        stream.write_all(&vec![b'x'; HELLO.len()]).await.unwrap();
        connection.flush().await.unwrap();
    };
    let accept = async {
        let connection = server.accept().await.unwrap();
        SpateStream::accept(connection, &config, Mode::Plain).await
    };
    let (result, ()) = timeout(Duration::from_secs(2), async {
        tokio::join!(accept, bad_hello)
    })
    .await
    .unwrap();
    let error = match result {
        Err(error) => error,
        Ok(_) => panic!("invalid client HELLO must fail"),
    };
    assert_eq!(error.kind(), std::io::ErrorKind::InvalidData);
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
    use std::{sync::Arc, time::Duration};
    use tokio::{io::AsyncReadExt, sync::mpsc};

    use super::listener::SpateListener;
    use crate::{
        application::server::server_tasks::ServerTasks,
        infrastructure::connection::connection_limiter::ConnectionLimiter,
    };

    async fn raw_connect(
        addr: std::net::SocketAddr,
        cid: u64,
        hello: &[u8],
    ) -> (Endpoint, Connection, Stream) {
        let endpoint = Endpoint::bind_with_config("127.0.0.1:0", fast_config())
            .await
            .unwrap();
        let connection = endpoint.connect(addr, cid).await.unwrap();
        let mut stream = connection.open_stream(1).await.unwrap();
        stream.write_all(hello).await.unwrap();
        connection.flush().await.unwrap();
        let mut echo = [0; HELLO.len()];
        stream.read_exact(&mut echo).await.unwrap();
        assert_eq!(&echo, HELLO);
        (endpoint, connection, stream)
    }

    let config = SpateConfig {
        endpoint: fast_config(),
        flush_timeout: Some(Duration::from_secs(2)),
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
        Some(limiter),
        queue.clone(),
        #[cfg(feature = "spate-tls")]
        acceptor,
        tasks,
        1,
    ));

    // A malformed HELLO fails the handshake and must release every admission permit.
    let endpoint = Endpoint::bind_with_config("127.0.0.1:0", fast_config())
        .await
        .unwrap();
    let bad = endpoint.connect(addr, 11).await.unwrap();
    let mut bad_stream = bad.open_stream(1).await.unwrap();
    bad_stream
        .write_all(&vec![b'x'; HELLO.len()])
        .await
        .unwrap();
    bad.flush().await.unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(queue.is_empty());

    let first = timeout(Duration::from_secs(2), raw_connect(addr, 12, HELLO))
        .await
        .unwrap();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while queue.len() != 1 {
        assert!(tokio::time::Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert_eq!(queue.len(), 1);
    drop(first);
    drop(queue.steal().success().unwrap());
    tokio::time::sleep(Duration::from_millis(20)).await;

    // A partial HELLO holds the only handshake slot until the client completes it.
    let partial_endpoint = Endpoint::bind_with_config("127.0.0.1:0", fast_config())
        .await
        .unwrap();
    let partial_connection = partial_endpoint.connect(addr, 13).await.unwrap();
    let mut partial_stream = partial_connection.open_stream(1).await.unwrap();
    partial_stream.write_all(&HELLO[..3]).await.unwrap();
    partial_connection.flush().await.unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(
        timeout(Duration::from_millis(150), raw_connect(addr, 14, HELLO))
            .await
            .is_err(),
        "second concurrent handshake must be rejected while the slot is held"
    );
    partial_stream.write_all(&HELLO[3..]).await.unwrap();
    partial_connection.flush().await.unwrap();
    let mut echo = [0; HELLO.len()];
    timeout(Duration::from_secs(2), partial_stream.read_exact(&mut echo))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(&echo, HELLO);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while queue.len() != 1 {
        assert!(tokio::time::Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    drop((
        endpoint,
        partial_endpoint,
        partial_connection,
        partial_stream,
    ));
    drop(queue.steal().success().unwrap());
    tokio::time::sleep(Duration::from_millis(20)).await;
    let third = timeout(Duration::from_secs(2), raw_connect(addr, 15, HELLO))
        .await
        .unwrap();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while queue.len() != 1 {
        assert!(tokio::time::Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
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
