#[cfg(feature = "server")]
use super::SpateConfig;
#[cfg(feature = "server")]
use super::tls::build_spate_server_tls;
#[cfg(feature = "client")]
use super::tls::{SpateClientTls, build_spate_client_tls};
#[cfg(all(feature = "client", feature = "server"))]
use super::{Mode, stream::SpateStream};
#[cfg(any(feature = "client", feature = "server"))]
use crate::infrastructure::tls::tls_config::{TlsClientConfig, TlsServerConfig};
#[cfg(all(feature = "client", feature = "server"))]
use spate_udp::Endpoint;
#[cfg(feature = "server")]
use std::time::Duration;
#[cfg(all(feature = "client", feature = "server"))]
use std::{io, net::SocketAddr, sync::Arc};
#[cfg(all(feature = "client", feature = "server"))]
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::UdpSocket,
    time::timeout,
};

#[allow(
    clippy::duplicate_mod,
    reason = "shared TLS test certificate helper is compiled into each transport test module"
)]
#[path = "../../../tests/support/tls_certificates.rs"]
mod certificates;
pub(super) use certificates::Certificates;

#[cfg(feature = "server")]
#[path = "tls_lifecycle_tests.rs"]
mod lifecycle;

#[cfg(all(feature = "client", feature = "server"))]
#[path = "tls_frame_tests.rs"]
mod frames;

#[cfg(all(feature = "client", feature = "server"))]
#[path = "tls_session_tests.rs"]
mod sessions;

#[cfg(feature = "server")]
#[path = "tls_draining_tests.rs"]
mod draining;

#[cfg(all(feature = "client", feature = "server"))]
#[path = "tls_mux_tests.rs"]
mod mux;

#[cfg(feature = "server")]
fn test_config() -> SpateConfig {
    let mut config = SpateConfig::default();
    config.endpoint.ack_delay = Duration::from_millis(1);
    config.flush_timeout = Some(Duration::from_secs(2));
    config
}

#[cfg(all(feature = "client", feature = "server"))]
fn tls_configs(certs: &Certificates) -> (SpateClientTls, Arc<rustls::ServerConfig>) {
    let base = test_config();
    let client = build_spate_client_tls(
        &TlsClientConfig {
            ca_cert_path: Some(certs.ca.clone()),
            ..Default::default()
        },
        "127.0.0.1:1",
        &base.endpoint.alpn_protocols,
    )
    .unwrap();
    let server = build_spate_server_tls(
        &TlsServerConfig::new(&certs.server_cert, &certs.server_key),
        &base.endpoint.alpn_protocols,
    )
    .unwrap();
    (client, server)
}

#[cfg(all(feature = "client", feature = "server"))]
fn server_config_with_tls(server_tls: Arc<rustls::ServerConfig>) -> SpateConfig {
    let mut config = test_config();
    config.endpoint.server_tls = Some(server_tls);
    config
}

#[cfg(all(feature = "client", feature = "server"))]
fn client_config_with_tls(client_tls: &SpateClientTls) -> SpateConfig {
    let mut config = test_config();
    config.endpoint.client_tls = Some(Arc::clone(&client_tls.client_config));
    config.endpoint.server_name = client_tls.server_name.clone();
    config
}

#[cfg(all(feature = "client", feature = "server"))]
async fn tls_pair(
    client: &SpateClientTls,
    server_tls: &Arc<rustls::ServerConfig>,
) -> (SpateStream, SpateStream, Endpoint, SocketAddr) {
    let server_cfg = server_config_with_tls(Arc::clone(server_tls));
    let client_cfg = client_config_with_tls(client);
    let server = Endpoint::bind_with_config(
        "127.0.0.1:0",
        server_cfg.effective_endpoint_config(Mode::Tls),
    )
    .await
    .unwrap();
    let addr = server.local_addr().unwrap();
    let accept = async {
        let connection = server.accept().await.unwrap();
        let peer = connection.peer_addr();
        let stream = SpateStream::accept(connection, &server_cfg, Mode::Tls)
            .await
            .unwrap();
        (stream, peer)
    };
    let connect = SpateStream::connect(addr, &client_cfg, Mode::Tls);
    let ((server_stream, peer), client_stream) = timeout(Duration::from_secs(3), async {
        tokio::join!(accept, connect)
    })
    .await
    .unwrap();
    (client_stream.unwrap(), server_stream, server, peer)
}

#[cfg(all(feature = "client", feature = "server"))]
#[tokio::test]
async fn tls13_full_handshakes_small_flush_and_clean_close() {
    let certs = Certificates::new();
    let (client_tls, server_tls) = tls_configs(&certs);
    for _ in 0..2 {
        let (mut client, mut server, _endpoint, _peer) = tls_pair(&client_tls, &server_tls).await;
        timeout(Duration::from_secs(3), async {
            client.write_all(b"one").await.unwrap();
            client.flush().await.unwrap();
            let mut bytes = [0; 3];
            server.read_exact(&mut bytes).await.unwrap();
            assert_eq!(&bytes, b"one");
            client.shutdown().await.unwrap();
            assert_eq!(server.read(&mut bytes).await.unwrap(), 0);
            server.shutdown().await.unwrap();
            assert_eq!(client.read(&mut bytes).await.unwrap(), 0);
        })
        .await
        .unwrap();
    }
}

#[cfg(all(feature = "client", feature = "server"))]
#[tokio::test]
async fn ciphertext_modification_and_cross_connection_replay_never_yield_plaintext() {
    let certs = Certificates::new();
    let (client_tls, server_tls) = tls_configs(&certs);
    let server_cfg = server_config_with_tls(Arc::clone(&server_tls));
    let client_cfg = client_config_with_tls(&client_tls);

    let server = Endpoint::bind_with_config(
        "127.0.0.1:0",
        server_cfg.effective_endpoint_config(Mode::Tls),
    )
    .await
    .unwrap();
    let server_addr = server.local_addr().unwrap();

    // Relay UDP datagrams between client and server to capture 1-RTT ciphertext.
    let relay = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
    let relay_addr = relay.local_addr().unwrap();
    let captured = Arc::new(std::sync::Mutex::new(Vec::<Vec<u8>>::new()));
    let captured_task = Arc::clone(&captured);
    let relay_task = {
        let relay = Arc::clone(&relay);
        tokio::spawn(async move {
            let mut client_addr = None;
            let mut buf = [0u8; 65536];
            loop {
                let Ok((n, from)) = relay.recv_from(&mut buf).await else {
                    break;
                };
                if from == server_addr {
                    if let Some(target) = client_addr {
                        let _ = relay.send_to(&buf[..n], target).await;
                    }
                } else {
                    client_addr = Some(from);
                    captured_task.lock().unwrap().push(buf[..n].to_vec());
                    let _ = relay.send_to(&buf[..n], server_addr).await;
                }
            }
        })
    };

    let accept = async {
        let conn = server.accept().await.unwrap();
        SpateStream::accept(conn, &server_cfg, Mode::Tls)
            .await
            .unwrap()
    };
    let (mut server_stream, client_stream) = timeout(Duration::from_secs(3), async {
        tokio::join!(
            accept,
            SpateStream::connect(relay_addr, &client_cfg, Mode::Tls)
        )
    })
    .await
    .unwrap();
    let mut client_stream = client_stream.unwrap();
    captured.lock().unwrap().clear();
    let secret = b"authenticated-business-frame";
    client_stream.write_all(secret).await.unwrap();
    client_stream.flush().await.unwrap();
    let mut recv = vec![0u8; secret.len()];
    timeout(Duration::from_secs(3), server_stream.read_exact(&mut recv))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(&recv, secret);

    let datagrams = captured.lock().unwrap().clone();
    assert!(!datagrams.is_empty());
    assert!(
        datagrams
            .iter()
            .all(|d| !d.windows(secret.len()).any(|w| w == secret)),
        "wire UDP datagrams must not contain plaintext payload"
    );
    drop((client_stream, server_stream));
    relay_task.abort();

    // Open a second authenticated connection and inject both replayed and bit-flipped
    // datagrams from the first connection directly into the server socket.
    let accept2 = async {
        let conn = server.accept().await.unwrap();
        SpateStream::accept(conn, &server_cfg, Mode::Tls)
            .await
            .unwrap()
    };
    let (mut server_stream2, client_stream2) = timeout(Duration::from_secs(3), async {
        tokio::join!(
            accept2,
            SpateStream::connect(server_addr, &client_cfg, Mode::Tls)
        )
    })
    .await
    .unwrap();
    let _client_stream2 = client_stream2.unwrap();
    let attacker = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    for pkt in &datagrams {
        let _ = attacker.send_to(pkt, server_addr).await;
        let mut corrupted = pkt.clone();
        if let Some(last) = corrupted.last_mut() {
            *last ^= 0x01;
        }
        let _ = attacker.send_to(&corrupted, server_addr).await;
    }
    let mut probe = [0u8; 64];
    assert!(
        timeout(Duration::from_millis(80), server_stream2.read(&mut probe))
            .await
            .is_err(),
        "replayed or corrupted QUIC UDP datagrams must never yield plaintext"
    );
}

#[tokio::test]
async fn secure_config_disables_tickets_and_rejects_insecure_and_partial_identity() {
    let certs = Certificates::new();
    let default_alpn = vec![
        spate_udp::DEFAULT_ALPN_SPATE.to_vec(),
        spate_udp::DEFAULT_ALPN_H3.to_vec(),
    ];
    #[cfg(feature = "server")]
    {
        let server = build_spate_server_tls(
            &TlsServerConfig::new(&certs.server_cert, &certs.server_key),
            &default_alpn,
        )
        .unwrap();
        assert_eq!(server.send_tls13_tickets, 0);
        assert_eq!(server.max_tls13_tickets, 0);
        assert_eq!(server.max_early_data_size, 0);
        assert!(!server.send_half_rtt_data);
        assert!(!server.session_storage.can_cache());
        assert_eq!(server.alpn_protocols, default_alpn);
    }
    #[cfg(feature = "client")]
    {
        let mut config = TlsClientConfig {
            ca_cert_path: Some(certs.ca.clone()),
            ..Default::default()
        };
        let client = build_spate_client_tls(&config, "127.0.0.1:1", &default_alpn).unwrap();
        assert!(!client.client_config.enable_early_data);
        assert_eq!(client.server_name, "127.0.0.1");
        assert_eq!(client.client_config.alpn_protocols, default_alpn);

        config.danger_accept_invalid_certs = true;
        assert!(build_spate_client_tls(&config, "127.0.0.1:1", &default_alpn).is_err());
        config.danger_accept_invalid_certs = false;
        config.client_cert_path = Some(certs.client_cert.clone());
        assert!(build_spate_client_tls(&config, "127.0.0.1:1", &default_alpn).is_err());
        config.client_cert_path = None;
        config.client_key_path = Some(certs.client_key.clone());
        assert!(build_spate_client_tls(&config, "127.0.0.1:1", &default_alpn).is_err());
        config.client_key_path = None;
        config.ca_cert_path = None;
        assert!(build_spate_client_tls(&config, "127.0.0.1:1", &default_alpn).is_err());
    }
}

#[cfg(all(feature = "client", feature = "server"))]
async fn assert_socket_released(addr: SocketAddr) {
    timeout(Duration::from_secs(3), async {
        loop {
            match tokio::net::UdpSocket::bind(addr).await {
                Ok(socket) => break drop(socket),
                Err(error) if error.kind() == io::ErrorKind::AddrInUse => {
                    tokio::task::yield_now().await;
                },
                Err(error) => panic!("unexpected UDP bind error after Spate TLS stopped: {error}"),
            }
        }
    })
    .await
    .expect("cancelled Spate TLS streams must release their UDP sockets");
}

#[cfg(all(feature = "client", feature = "server"))]
#[tokio::test]
async fn cancelling_tls_streams_releases_both_udp_endpoints() {
    let certs = Certificates::new();
    let (client_tls, server_tls) = tls_configs(&certs);
    let (client, server, endpoint, peer) = tls_pair(&client_tls, &server_tls).await;
    let server_addr = endpoint.local_addr().unwrap();
    let writer = tokio::spawn(async move {
        let mut client = client;
        let chunk = [17; 64 * 1024];
        while client.write_all(&chunk).await.is_ok() {}
        drop(client);
        std::future::pending::<()>().await;
    });
    tokio::time::sleep(Duration::from_millis(25)).await;
    drop(server);
    drop(endpoint);
    writer.abort();
    assert!(matches!(writer.await, Err(error) if error.is_cancelled()));
    assert_socket_released(peer).await;
    assert_socket_released(server_addr).await;
}
