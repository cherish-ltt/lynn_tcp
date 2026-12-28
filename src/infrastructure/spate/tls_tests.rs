#[cfg(feature = "server")]
use super::SpateConfig;
#[cfg(all(feature = "client", feature = "server"))]
use super::{Mode, stream::SpateStream};
use crate::infrastructure::tls::{
    tls_config::{TlsClientConfig, TlsServerConfig},
    tls_provider::{build_client_tls_mode, build_server_acceptor_mode},
};
#[cfg(all(feature = "client", feature = "server"))]
use spate_udp::Endpoint;
#[cfg(feature = "server")]
use std::time::Duration;
#[cfg(all(feature = "client", feature = "server"))]
use std::{
    io,
    net::SocketAddr,
    pin::Pin,
    sync::{Arc, Mutex},
    task::{Context, Poll},
};
#[cfg(all(feature = "client", feature = "server"))]
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf},
    time::timeout,
};

#[allow(
    clippy::duplicate_mod,
    reason = "shared TLS test certificate helper is compiled into each transport test module"
)]
#[path = "../../../tests/support/tls_certificates.rs"]
mod certificates;
use certificates::Certificates;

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
struct RecordingIo {
    inner: SpateStream,
    written: Arc<Mutex<Vec<u8>>>,
    corrupt: bool,
}

#[cfg(all(feature = "client", feature = "server"))]
impl AsyncRead for RecordingIo {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_read(cx, buf)
    }
}

#[cfg(all(feature = "client", feature = "server"))]
impl AsyncWrite for RecordingIo {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let mut modified = Vec::new();
        let buf = if self.corrupt && !buf.is_empty() {
            modified.extend_from_slice(buf);
            *modified.last_mut().unwrap() ^= 1;
            modified.as_slice()
        } else {
            buf
        };
        let result = Pin::new(&mut self.inner).poll_write(cx, buf);
        if let Poll::Ready(Ok(n)) = result {
            self.written.lock().unwrap().extend_from_slice(&buf[..n]);
        }
        result
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

#[cfg(all(feature = "client", feature = "server"))]
async fn pair() -> (SpateStream, SpateStream, Endpoint, SocketAddr) {
    let config = test_config();
    let server = Endpoint::bind_with_config("127.0.0.1:0", config.endpoint.clone())
        .await
        .unwrap();
    let addr = server.local_addr().unwrap();
    let accept = async {
        let connection = server.accept().await.unwrap();
        let peer = connection.peer_addr();
        let stream = SpateStream::accept(connection, &config, Mode::Tls)
            .await
            .unwrap();
        (stream, peer)
    };
    let connect = SpateStream::connect(addr, &config, Mode::Tls);
    let ((server_stream, peer), client_stream) = timeout(Duration::from_secs(3), async {
        tokio::join!(accept, connect)
    })
    .await
    .unwrap();
    (client_stream.unwrap(), server_stream, server, peer)
}

#[cfg(all(feature = "client", feature = "server"))]
fn tls_configs(
    certs: &Certificates,
) -> (
    crate::infrastructure::tls::tls_provider::ClientTls,
    tokio_rustls::TlsAcceptor,
) {
    let client = build_client_tls_mode(
        &TlsClientConfig {
            ca_cert_path: Some(certs.ca.clone()),
            ..Default::default()
        },
        "127.0.0.1:1",
        true,
    )
    .unwrap();
    let acceptor = build_server_acceptor_mode(
        &TlsServerConfig::new(&certs.server_cert, &certs.server_key),
        true,
    )
    .unwrap();
    (client, acceptor)
}

#[cfg(all(feature = "client", feature = "server"))]
async fn tls_pair(
    client: &crate::infrastructure::tls::tls_provider::ClientTls,
    acceptor: &tokio_rustls::TlsAcceptor,
) -> (
    tokio_rustls::client::TlsStream<RecordingIo>,
    tokio_rustls::server::TlsStream<
        crate::infrastructure::tcp::stream::TransportFlush<SpateStream>,
    >,
    Endpoint,
    SocketAddr,
) {
    use crate::infrastructure::tcp::stream::TransportFlush;
    let (left, right, endpoint, peer) = pair().await;
    let (left, right) = timeout(Duration::from_secs(3), async {
        tokio::join!(
            client.connector.connect(
                client.server_name.clone(),
                RecordingIo {
                    inner: left,
                    written: Arc::default(),
                    corrupt: false,
                }
            ),
            acceptor.accept(TransportFlush(right))
        )
    })
    .await
    .unwrap();
    (left.unwrap(), right.unwrap(), endpoint, peer)
}

#[cfg(all(feature = "client", feature = "server"))]
#[tokio::test]
async fn tls13_full_handshakes_small_flush_clean_close_and_truncated_eof() {
    let certs = Certificates::new();
    let (connector, acceptor) = tls_configs(&certs);
    for _ in 0..2 {
        let (mut client, mut server, _endpoint, _peer) = tls_pair(&connector, &acceptor).await;
        assert_eq!(
            client.get_ref().1.protocol_version(),
            Some(rustls::ProtocolVersion::TLSv1_3)
        );
        assert_eq!(
            client.get_ref().1.handshake_kind(),
            Some(rustls::HandshakeKind::Full)
        );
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
    let (mut client, mut server, _endpoint, _peer) = tls_pair(&connector, &acceptor).await;
    client.get_mut().0.inner.shutdown().await.unwrap();
    let error = timeout(Duration::from_secs(3), server.read(&mut [0]))
        .await
        .unwrap()
        .unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::UnexpectedEof);
}

#[cfg(all(feature = "client", feature = "server"))]
#[tokio::test]
async fn ciphertext_modification_and_cross_connection_replay_never_yield_plaintext() {
    let certs = Certificates::new();
    let (connector, acceptor) = tls_configs(&certs);
    let (mut client, mut server, _endpoint, _peer) = tls_pair(&connector, &acceptor).await;
    client.get_ref().0.written.lock().unwrap().clear();
    client
        .write_all(b"authenticated-business-frame")
        .await
        .unwrap();
    client.flush().await.unwrap();
    let mut bytes = [0; 28];
    server.read_exact(&mut bytes).await.unwrap();
    let ciphertext = client.get_ref().0.written.lock().unwrap().clone();
    assert!(ciphertext.len() > bytes.len());
    drop((client, server));
    for corrupt in [false, true] {
        let (mut client, mut server, _endpoint, _peer) = tls_pair(&connector, &acceptor).await;
        if corrupt {
            client.get_mut().0.corrupt = true;
            client.write_all(b"modified business data").await.unwrap();
            client.flush().await.unwrap();
        } else {
            client
                .get_mut()
                .0
                .inner
                .write_all(&ciphertext)
                .await
                .unwrap();
            client.get_mut().0.inner.flush().await.unwrap();
        }
        let mut output = Vec::new();
        assert!(
            timeout(Duration::from_secs(3), server.read_to_end(&mut output))
                .await
                .unwrap()
                .is_err()
        );
        assert!(
            output.is_empty(),
            "unauthenticated TLS records must yield no business bytes"
        );
    }
}

#[tokio::test]
async fn secure_config_disables_tickets_and_rejects_insecure_and_partial_identity() {
    let certs = Certificates::new();
    let server = build_server_acceptor_mode(
        &TlsServerConfig::new(&certs.server_cert, &certs.server_key),
        true,
    )
    .unwrap();
    assert_eq!(server.config().send_tls13_tickets, 0);
    assert_eq!(server.config().max_tls13_tickets, 0);
    assert_eq!(server.config().max_early_data_size, 0);
    assert!(!server.config().send_half_rtt_data);
    assert!(!server.config().session_storage.can_cache());
    let mut config = TlsClientConfig {
        ca_cert_path: Some(certs.ca.clone()),
        ..Default::default()
    };
    let client = build_client_tls_mode(&config, "127.0.0.1:1", true).unwrap();
    assert!(!client.connector.config().enable_early_data);
    config.danger_accept_invalid_certs = true;
    assert!(build_client_tls_mode(&config, "127.0.0.1:1", true).is_err());
    config.danger_accept_invalid_certs = false;
    config.client_cert_path = Some(certs.client_cert.clone());
    assert!(build_client_tls_mode(&config, "127.0.0.1:1", true).is_err());
    config.client_cert_path = None;
    config.client_key_path = Some(certs.client_key.clone());
    assert!(build_client_tls_mode(&config, "127.0.0.1:1", true).is_err());
    config.client_key_path = None;
    config.ca_cert_path = None;
    assert!(build_client_tls_mode(&config, "127.0.0.1:1", true).is_err());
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
    let (connector, acceptor) = tls_configs(&certs);
    let (client, server, endpoint, peer) = tls_pair(&connector, &acceptor).await;
    let server_addr = endpoint.local_addr().unwrap();
    // Spate buffers in-order stream data without receive flow control, so a
    // stalled reader does not apply backpressure; cancellation must still
    // release both UDP endpoints.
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
