use super::{Certificates, test_config};
use crate::infrastructure::spate::Mode;
#[cfg(feature = "server")]
use crate::infrastructure::spate::SpateConfig;
use spate_udp::Endpoint;
use std::{sync::Arc, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    time::timeout,
};

#[cfg(feature = "server")]
#[tokio::test]
async fn active_half_handshake_has_total_deadline_and_recycles_admission() {
    use crate::{
        application::server::server_tasks::ServerTasks,
        infrastructure::{
            connection::connection_limiter::ConnectionLimiter,
            spate::listener::SpateListener,
            tcp::stream::StreamAcceptor,
            tls::{tls_config::TlsServerConfig, tls_provider::build_server_acceptor_mode},
        },
    };

    async fn raw_hello(
        addr: std::net::SocketAddr,
        cid: u64,
        config: &SpateConfig,
    ) -> (Endpoint, spate_udp::Connection, spate_udp::Stream) {
        let endpoint = Endpoint::bind_with_config("127.0.0.1:0", config.endpoint.clone())
            .await
            .unwrap();
        let connection = endpoint.connect(addr, cid).await.unwrap();
        let mut stream = connection.open_stream(1).await.unwrap();
        let hello = Mode::Tls.hello();
        stream.write_all(hello).await.unwrap();
        connection.flush().await.unwrap();
        let mut echo = vec![0; hello.len()];
        stream.read_exact(&mut echo).await.unwrap();
        assert_eq!(echo, hello);
        (endpoint, connection, stream)
    }

    let certs = Certificates::new();
    let config = test_config();
    let listener = SpateListener::bind("127.0.0.1:0", config.clone(), Some(1), Mode::Tls)
        .await
        .unwrap();
    let addr = listener.local_addr().unwrap();
    let acceptor = build_server_acceptor_mode(
        &TlsServerConfig::new(&certs.server_cert, &certs.server_key),
        true,
    )
    .unwrap();
    let (owner, tasks) = ServerTasks::new();
    let queue = crate::application::server::lynn_server::ReactorEventSender::new();
    let limiter = Arc::new(ConnectionLimiter::new(0, 1));
    let listener_task = tasks.spawn(listener.run(
        Some(1),
        Some(limiter.clone()),
        queue.clone(),
        Arc::new(StreamAcceptor::SpateTls(Arc::new(acceptor))),
        tasks.clone(),
        1,
    ));
    let first = timeout(Duration::from_secs(2), raw_hello(addr, 1, &config))
        .await
        .unwrap();
    assert!(limiter.acquire(addr.ip()).await.is_none());
    let started = tokio::time::Instant::now();
    timeout(Duration::from_secs(12), async {
        loop {
            if let Some(permit) = limiter.acquire(addr.ip()).await {
                drop(permit);
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("TLS deadline must expire even while the Spate connection stays active");
    assert!(started.elapsed() >= Duration::from_secs(9));
    assert!(
        queue.is_empty(),
        "unauthenticated streams are never dispatched"
    );
    drop(first);

    let replacement = timeout(Duration::from_secs(2), raw_hello(addr, 2, &config))
        .await
        .unwrap();
    assert!(limiter.acquire(addr.ip()).await.is_none());
    drop(owner);
    listener_task.await.unwrap();
    drop(replacement);
    timeout(Duration::from_secs(2), async {
        while limiter.acquire(addr.ip()).await.is_none() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("owner cancellation must release half-handshake admission");
}

#[cfg(feature = "client")]
async fn assert_client_socket_released(peer: std::net::SocketAddr) {
    super::assert_socket_released(peer).await;
}

#[cfg(feature = "client")]
#[tokio::test]
async fn cancelling_client_start_in_spate_or_tls_handshake_releases_udp_socket() {
    use crate::{
        application::client::{client_config::LynnClientConfigBuilder, lynn_client::LynnClient},
        infrastructure::{spate::stream::SpateStream, tls::tls_config::TlsClientConfig},
    };

    let certs = Certificates::new();
    for complete_spate in [false, true] {
        if complete_spate {
            let config = test_config();
            let server = Endpoint::bind_with_config("127.0.0.1:0", config.endpoint.clone())
                .await
                .unwrap();
            let addr = server.local_addr().unwrap();
            let client_config = LynnClientConfigBuilder::new()
                .with_server_addr(addr)
                .unwrap()
                .with_spate(config.clone())
                .with_tls(TlsClientConfig {
                    ca_cert_path: Some(certs.ca.clone()),
                    ..Default::default()
                })
                .with_connect_timeout_secs(&60)
                .build();
            let client = LynnClient::new_with_config(client_config).await;
            let start = tokio::spawn(client.start());
            let connection = timeout(Duration::from_secs(2), server.accept())
                .await
                .unwrap()
                .unwrap();
            let peer = connection.peer_addr();
            let mut stream = SpateStream::accept(connection, config.flush_timeout, Mode::Tls)
                .await
                .unwrap();
            timeout(Duration::from_secs(2), stream.read_exact(&mut [0; 5]))
                .await
                .expect("client must reach the pending TLS handshake")
                .unwrap();
            assert!(!start.is_finished());
            start.abort();
            assert!(matches!(start.await, Err(error) if error.is_cancelled()));
            assert_client_socket_released(peer).await;
            drop(stream);
            drop(server);
        } else {
            let socket = Arc::new(tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap());
            let addr = socket.local_addr().unwrap();
            let client_config = LynnClientConfigBuilder::new()
                .with_server_addr(addr)
                .unwrap()
                .with_spate(test_config())
                .with_tls(TlsClientConfig {
                    ca_cert_path: Some(certs.ca.clone()),
                    ..Default::default()
                })
                .with_connect_timeout_secs(&60)
                .build();
            let client = LynnClient::new_with_config(client_config).await;
            let start = tokio::spawn(client.start());
            let mut bytes = [0; 65536];
            let (_, peer) = timeout(Duration::from_secs(2), socket.recv_from(&mut bytes))
                .await
                .unwrap()
                .unwrap();
            assert!(!start.is_finished());
            start.abort();
            assert!(matches!(start.await, Err(error) if error.is_cancelled()));
            assert_client_socket_released(peer).await;
            drop(socket);
        }
    }
}

#[cfg(feature = "client")]
#[tokio::test]
async fn client_state_waits_for_encrypted_confirmation_and_ends_on_owner_drop() {
    use crate::{
        infrastructure::{spate::TLS_READY, tls::tls_config::TlsClientConfig},
        lynn_client::{ConnectionState, LynnClient, LynnClientConfigBuilder},
    };

    let certs = Certificates::new();
    let (_, acceptor) = super::tls_configs(&certs);
    let config = test_config();
    let server = Endpoint::bind_with_config("127.0.0.1:0", config.endpoint.clone())
        .await
        .unwrap();
    let addr = server.local_addr().unwrap();
    let mut client_spate = config.clone();
    // The virtual clock jumps 4s between handshake stages; keep the per-flush
    // timeout above the connect deadline so only the shared attempt timeout fires.
    client_spate.flush_timeout = Some(Duration::from_secs(30));
    let client_config = LynnClientConfigBuilder::new()
        .with_server_addr(addr)
        .unwrap()
        .with_spate(client_spate)
        .with_tls(TlsClientConfig {
            ca_cert_path: Some(certs.ca.clone()),
            ..Default::default()
        })
        .with_server_check_heart_interval(&3600)
        .build();
    let client = LynnClient::new_with_config(client_config).await;
    assert!(client.subscribe_connection_state().is_none());
    let mut start = tokio::spawn(client.start());
    let connection = timeout(Duration::from_secs(2), server.accept())
        .await
        .unwrap()
        .unwrap();
    let peer = connection.peer_addr();
    let stream = super::SpateStream::accept(connection, config.flush_timeout, Mode::Tls)
        .await
        .unwrap();
    let mut stream = timeout(Duration::from_secs(2), acceptor.accept(stream))
        .await
        .unwrap()
        .unwrap();
    assert!(
        timeout(Duration::from_millis(25), &mut start)
            .await
            .is_err(),
        "TLS completion alone must not expose a Connected client"
    );
    timeout(Duration::from_secs(2), async {
        stream.write_all(TLS_READY).await.unwrap();
        stream.flush().await.unwrap();
    })
    .await
    .unwrap();
    let mut client = timeout(Duration::from_secs(2), start)
        .await
        .unwrap()
        .unwrap();
    let mut state = client.subscribe_connection_state().unwrap();
    assert_eq!(
        *state.borrow_and_update(),
        ConnectionState::Connected { generation: 1 }
    );
    assert!(client.is_connected());
    let sender = client.get_sender().await.unwrap();
    drop(client);
    assert!(
        timeout(Duration::from_secs(2), state.changed())
            .await
            .unwrap()
            .is_err()
    );
    timeout(Duration::from_secs(2), sender.closed())
        .await
        .unwrap();
    assert_client_socket_released(peer).await;
    drop(stream);
    drop(server);
}

#[cfg(feature = "client")]
#[tokio::test]
async fn client_connect_deadline_is_shared_by_spate_tls_and_confirmation() {
    use crate::{
        application::client::{client_config::LynnClientConfigBuilder, lynn_client::LynnClient},
        infrastructure::{spate::stream::SpateStream, tls::tls_config::TlsClientConfig},
    };
    use tokio::{
        io::{AsyncBufReadExt, BufReader},
        time::{Instant, advance, pause, resume},
    };

    let certs = Certificates::new();
    let (_, acceptor) = super::tls_configs(&certs);
    let config = test_config();
    let server = Endpoint::bind_with_config("127.0.0.1:0", config.endpoint.clone())
        .await
        .unwrap();
    let addr = server.local_addr().unwrap();
    let mut client_spate = config.clone();
    // The virtual clock jumps 4s between handshake stages; keep the per-flush
    // timeout above the connect deadline so only the shared attempt timeout fires.
    client_spate.flush_timeout = Some(Duration::from_secs(30));
    let client_config = LynnClientConfigBuilder::new()
        .with_server_addr(addr)
        .unwrap()
        .with_spate(client_spate)
        .with_tls(TlsClientConfig {
            ca_cert_path: Some(certs.ca.clone()),
            ..Default::default()
        })
        .with_connect_timeout_secs(&10)
        .with_reconnect_max_attempts(&1)
        .build();
    let client = LynnClient::new_with_config(client_config).await;
    let started = Instant::now();
    let start = tokio::spawn(client.start());
    let connection = timeout(Duration::from_secs(2), server.accept())
        .await
        .unwrap()
        .unwrap();
    let peer = connection.peer_addr();
    pause();
    advance(Duration::from_secs(4)).await;
    resume();
    assert!(!start.is_finished());

    let stream = SpateStream::accept(connection, config.flush_timeout, Mode::Tls)
        .await
        .unwrap();
    let mut stream = BufReader::new(stream);
    let client_hello = timeout(Duration::from_secs(2), stream.fill_buf())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(client_hello.first(), Some(&22));
    pause();
    advance(Duration::from_secs(4)).await;
    resume();
    assert!(!start.is_finished());

    let stream = timeout(Duration::from_secs(2), acceptor.accept(stream))
        .await
        .unwrap()
        .unwrap();
    assert!(
        !start.is_finished(),
        "TLS completion still requires encrypted server confirmation"
    );
    // Spate HELLO and TLS have consumed eight seconds of the same ten-second attempt.
    pause();
    advance(Duration::from_secs(3)).await;
    resume();
    let mut client = timeout(Duration::from_secs(1), start)
        .await
        .expect("confirmation must use the original deadline, not a renewed stage timeout")
        .unwrap();
    assert!(started.elapsed() >= Duration::from_secs(10));
    assert!(!client.is_connected());
    assert!(client.subscribe_connection_state().is_none());
    assert!(client.get_sender().await.is_none());
    assert_client_socket_released(peer).await;
    drop(stream);
    drop(server);
}
