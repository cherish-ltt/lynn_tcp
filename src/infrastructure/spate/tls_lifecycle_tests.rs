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
            spate::{listener::SpateListener, tls::build_spate_server_tls},
            tls::tls_config::TlsServerConfig,
        },
    };

    async fn raw_partial_hello(
        addr: std::net::SocketAddr,
        cid: u64,
        config: &SpateConfig,
        ca_der: &[u8],
    ) -> (Endpoint, spate_udp::Connection, spate_udp::Stream) {
        let ep_cfg = config
            .endpoint
            .clone()
            .with_server_name("127.0.0.1")
            .with_client_root_certs_der(&[spate_udp::CertificateDer::from(ca_der.to_vec())])
            .unwrap();
        let endpoint = Endpoint::bind_with_config("127.0.0.1:0", ep_cfg)
            .await
            .unwrap();
        let connection = endpoint.connect(addr, cid).await.unwrap();
        let mut stream = connection.open_stream(0).await.unwrap();
        stream.write_all(b"\0lyn").await.unwrap();
        connection.flush().await.unwrap();
        (endpoint, connection, stream)
    }

    let certs = Certificates::new();
    let mut config = test_config();
    let server_tls = build_spate_server_tls(
        &TlsServerConfig::new(&certs.server_cert, &certs.server_key),
        &config.endpoint.alpn_protocols,
    )
    .unwrap();
    config.endpoint.server_tls = Some(server_tls);
    let listener = SpateListener::bind("127.0.0.1:0", config.clone(), Some(1), Mode::Tls)
        .await
        .unwrap();
    let addr = listener.local_addr().unwrap();
    let (owner, tasks) = ServerTasks::new();
    let queue = crate::application::server::lynn_server::ReactorEventSender::new();
    let limiter = Arc::new(ConnectionLimiter::new(0, 1));
    let listener_task = tasks.spawn(listener.run(
        Some(1),
        Some(limiter.clone()),
        queue.clone(),
        tasks.clone(),
        1,
    ));
    let first = timeout(
        Duration::from_secs(2),
        raw_partial_hello(addr, 1, &config, &certs.ca_der),
    )
    .await
    .unwrap();
    timeout(Duration::from_secs(2), async {
        while let Some(permit) = limiter.acquire(addr.ip()).await {
            drop(permit);
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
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

    let replacement = timeout(
        Duration::from_secs(2),
        raw_partial_hello(addr, 2, &config, &certs.ca_der),
    )
    .await
    .unwrap();
    timeout(Duration::from_secs(2), async {
        while let Some(permit) = limiter.acquire(addr.ip()).await {
            drop(permit);
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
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
        infrastructure::tls::tls_config::TlsClientConfig,
    };

    let certs = Certificates::new();
    let (_, server_tls) = super::tls_configs(&certs);
    for complete_quic in [false, true] {
        if complete_quic {
            let server_cfg = super::server_config_with_tls(Arc::clone(&server_tls));
            let server = Endpoint::bind_with_config(
                "127.0.0.1:0",
                server_cfg.effective_endpoint_config(Mode::Tls),
            )
            .await
            .unwrap();
            let addr = server.local_addr().unwrap();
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
            let connection = timeout(Duration::from_secs(2), server.accept())
                .await
                .unwrap()
                .unwrap();
            let peer = connection.peer_addr();
            let mut stream = timeout(Duration::from_secs(2), connection.accept_stream())
                .await
                .unwrap()
                .unwrap();
            let expected = Mode::Tls.hello();
            let mut hello = vec![0; expected.len()];
            timeout(Duration::from_secs(2), stream.read_exact(&mut hello))
                .await
                .expect("client must reach HELLO exchange after QUIC TLS handshake")
                .unwrap();
            assert_eq!(hello, expected);
            assert!(!start.is_finished());
            start.abort();
            assert!(matches!(start.await, Err(error) if error.is_cancelled()));
            assert_client_socket_released(peer).await;
            drop((stream, connection, server));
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
    let (_, server_tls) = super::tls_configs(&certs);
    let server_cfg = super::server_config_with_tls(server_tls);
    let server = Endpoint::bind_with_config(
        "127.0.0.1:0",
        server_cfg.effective_endpoint_config(Mode::Tls),
    )
    .await
    .unwrap();
    let addr = server.local_addr().unwrap();
    let mut client_spate = test_config();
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
    let mut stream = timeout(Duration::from_secs(2), connection.accept_stream())
        .await
        .unwrap()
        .unwrap();
    let expected = Mode::Tls.hello();
    let mut hello = vec![0; expected.len()];
    timeout(Duration::from_secs(2), stream.read_exact(&mut hello))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(hello, expected);
    stream.write_all(expected).await.unwrap();
    connection.flush().await.unwrap();
    assert!(
        timeout(Duration::from_millis(25), &mut start)
            .await
            .is_err(),
        "QUIC TLS + HELLO alone must not expose a Connected client before TLS_READY"
    );
    timeout(Duration::from_secs(2), async {
        stream.write_all(TLS_READY).await.unwrap();
        connection.flush().await.unwrap();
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
    drop((stream, connection, server));
}

#[cfg(feature = "client")]
#[tokio::test]
async fn client_connect_deadline_is_shared_by_spate_tls_and_confirmation() {
    use crate::{
        application::client::{client_config::LynnClientConfigBuilder, lynn_client::LynnClient},
        infrastructure::tls::tls_config::TlsClientConfig,
    };
    use tokio::time::{Instant, advance, pause, resume};

    let certs = Certificates::new();
    let (_, server_tls) = super::tls_configs(&certs);
    let server_cfg = super::server_config_with_tls(server_tls);
    let server = Endpoint::bind_with_config(
        "127.0.0.1:0",
        server_cfg.effective_endpoint_config(Mode::Tls),
    )
    .await
    .unwrap();
    let addr = server.local_addr().unwrap();
    let mut client_spate = test_config();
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

    let mut stream = timeout(Duration::from_secs(2), connection.accept_stream())
        .await
        .unwrap()
        .unwrap();
    let expected = Mode::Tls.hello();
    let mut hello = vec![0; expected.len()];
    timeout(Duration::from_secs(2), stream.read_exact(&mut hello))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(hello, expected);
    stream.write_all(expected).await.unwrap();
    connection.flush().await.unwrap();
    pause();
    advance(Duration::from_secs(4)).await;
    resume();
    assert!(
        !start.is_finished(),
        "QUIC TLS + HELLO still requires encrypted server TLS_READY confirmation"
    );
    // QUIC TLS and HELLO have consumed eight seconds of the same ten-second attempt.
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
    drop((stream, connection, server));
}
