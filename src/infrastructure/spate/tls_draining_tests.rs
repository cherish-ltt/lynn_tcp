#[cfg(feature = "client")]
use super::frames::{connect, frame};
use super::{Certificates, test_config};
use crate::{infrastructure::spate::Mode, lynn_tls::TlsServerConfig};
use spate_udp::Endpoint;
use std::{sync::Arc, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::UdpSocket,
    time::timeout,
};

#[cfg(feature = "server")]
use crate::{
    application::server::server_tasks::ServerTasks,
    infrastructure::{
        connection::connection_limiter::ConnectionLimiter,
        spate::{listener::SpateListener, tls::build_spate_server_tls},
    },
};
#[cfg(feature = "client")]
use crate::{
    infrastructure::{
        spate::tls::{SpateClientTls, build_spate_client_tls},
        tls::tls_config::TlsClientConfig,
    },
    lynn_middleware::RequestContext,
    lynn_server::{
        LynnServer, LynnServerConfigBuilder, SessionHandle, SessionSendOutcome, ShutdownOutcome,
    },
    lynn_state::AppState,
    lynn_tcp_dependents::HandlerResult,
};
#[cfg(feature = "client")]
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(feature = "client")]
use tokio::sync::{Notify, mpsc, oneshot};

const LIMIT: Duration = Duration::from_secs(3);

async fn assert_udp_addr_free(addr: std::net::SocketAddr) {
    timeout(LIMIT, async {
        loop {
            match UdpSocket::bind(addr).await {
                Ok(socket) => break drop(socket),
                Err(error) if error.kind() == std::io::ErrorKind::AddrInUse => {
                    tokio::task::yield_now().await;
                },
                Err(error) => panic!("listener rebind failed: {error}"),
            }
        }
    })
    .await
    .unwrap();
}

#[cfg(feature = "client")]
struct Gate {
    registered: mpsc::UnboundedSender<SessionHandle>,
    released: Notify,
}

#[cfg(feature = "client")]
fn connector(certs: &Certificates) -> SpateClientTls {
    let default_alpn = test_config().endpoint.alpn_protocols;
    build_spate_client_tls(
        &TlsClientConfig {
            ca_cert_path: Some(certs.ca.clone()),
            client_cert_path: Some(certs.client_cert.clone()),
            client_key_path: Some(certs.client_key.clone()),
            ..Default::default()
        },
        "127.0.0.1:1",
        &default_alpn,
    )
    .unwrap()
}

#[cfg(feature = "client")]
async fn server(certs: &Certificates, gate: Arc<Gate>) -> LynnServer<'static> {
    async fn delayed(request: RequestContext, gate: AppState<Arc<Gate>>) -> HandlerResult {
        gate.registered.send(request.session().clone()).unwrap();
        gate.released.notified().await;
        HandlerResult::new_with_send(1, "drained response".into(), vec![request.peer_addr()])
            .unwrap()
    }
    LynnServer::new_with_config(
        LynnServerConfigBuilder::new()
            .with_addr("127.0.0.1:0")
            .unwrap()
            .with_spate(test_config())
            .with_tls(
                TlsServerConfig::new(&certs.server_cert, &certs.server_key)
                    .with_client_ca(&certs.ca),
            )
            .with_server_max_taskpool_size(&2)
            .with_server_max_connections(Some(&2))
            .with_max_connections_per_ip(&2)
            .with_connection_rate_limit(&0)
            .build(),
    )
    .await
    .with_state(gate)
    .add_router(1, delayed)
}

#[cfg(feature = "client")]
#[tokio::test]
async fn mtls_drain_finishes_pushes_response_and_close_while_cancelling_half_handshake() {
    let certs = Certificates::new();
    let (registered, mut registrations) = mpsc::unbounded_channel();
    let gate = Arc::new(Gate {
        registered,
        released: Notify::new(),
    });
    let weak = Arc::downgrade(&gate);
    let server = server(&certs, gate.clone()).await;
    let ready = server.startup_handle();
    let broadcast = server.broadcast_handle();
    let (stop, signal) = oneshot::channel();
    let (observed, draining) = oneshot::channel();
    let task = tokio::spawn(server.start_with_shutdown(
        async {
            signal.await.unwrap();
            // On this current-thread runtime, the drain boundary executes before the receiver runs.
            observed.send(()).unwrap();
        },
        LIMIT,
    ));
    let addr = timeout(LIMIT, ready.wait()).await.unwrap().unwrap();
    let mut peer = connect(addr, &connector(&certs)).await;
    timeout(LIMIT, async {
        peer.write_all(&frame(b"register")).await.unwrap();
        peer.flush().await.unwrap();
    })
    .await
    .unwrap();
    let session = timeout(LIMIT, registrations.recv()).await.unwrap().unwrap();

    let mut pending_config = test_config();
    let pending_tls = connector(&certs);
    pending_config.endpoint.client_tls = Some(pending_tls.client_config);
    pending_config.endpoint.server_name = pending_tls.server_name;
    let pending_endpoint =
        Endpoint::bind_with_config("127.0.0.1:0", pending_config.endpoint.clone())
            .await
            .unwrap();
    let pending_connection = pending_endpoint.connect(addr, 61).await.unwrap();
    let mut pending = pending_connection.open_stream(0).await.unwrap();
    pending.write_all(b"\0lyn").await.unwrap();
    pending_connection.flush().await.unwrap();

    assert_eq!(
        session.try_send(1, "private before".into()).unwrap(),
        SessionSendOutcome::Enqueued
    );
    assert_eq!(
        broadcast
            .broadcast(1, "broadcast before".into())
            .unwrap()
            .enqueued,
        1
    );
    stop.send(()).unwrap();
    timeout(LIMIT, draining).await.unwrap().unwrap();
    assert_eq!(
        session.try_send(1, "after boundary".into()).unwrap(),
        SessionSendOutcome::Closed
    );
    assert!(!session.observer().is_closed());
    assert!(broadcast.broadcast(1, "after boundary".into()).is_err());
    assert!(!task.is_finished());
    gate.released.notify_one();
    drop(gate);

    let mut received = Vec::new();
    timeout(LIMIT, peer.read_to_end(&mut received))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        received,
        [
            frame(b"private before"),
            frame(b"broadcast before"),
            frame(b"drained response")
        ]
        .concat()
    );
    assert_eq!(
        timeout(LIMIT, task).await.unwrap().unwrap().unwrap(),
        ShutdownOutcome::Drained
    );
    assert!(session.observer().is_closed());
    assert!(weak.upgrade().is_none());
    assert_udp_addr_free(addr).await;
    drop((peer, pending, pending_connection, pending_endpoint));
}

#[cfg(feature = "client")]
#[tokio::test]
async fn mtls_missing_response_ack_times_out_and_releases_session_before_returning() {
    let certs = Certificates::new();
    let (registered, mut registrations) = mpsc::unbounded_channel();
    let gate = Arc::new(Gate {
        registered,
        released: Notify::new(),
    });
    let weak = Arc::downgrade(&gate);
    let server = server(&certs, gate.clone()).await;
    let ready = server.startup_handle();
    let (stop, signal) = oneshot::channel();
    let (observed, draining) = oneshot::channel();
    let task = tokio::spawn(server.start_with_shutdown(
        async {
            signal.await.unwrap();
            observed.send(()).unwrap();
        },
        Duration::from_millis(250),
    ));
    let addr = timeout(LIMIT, ready.wait()).await.unwrap().unwrap();
    let proxy = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let proxy_addr = proxy.local_addr().unwrap();
    let forward = Arc::new(AtomicBool::new(true));
    let forwarding = forward.clone();
    let relay = tokio::spawn(async move {
        let mut buffer = [0; 65536];
        let mut client = None;
        loop {
            let (length, source) = proxy.recv_from(&mut buffer).await.unwrap();
            if source == addr {
                proxy
                    .send_to(&buffer[..length], client.unwrap())
                    .await
                    .unwrap();
            } else {
                client = Some(source);
                if forwarding.load(Ordering::Acquire) {
                    proxy.send_to(&buffer[..length], addr).await.unwrap();
                }
            }
        }
    });
    let mut peer = connect(proxy_addr, &connector(&certs)).await;
    timeout(LIMIT, async {
        peer.write_all(&frame(b"register")).await.unwrap();
        peer.flush().await.unwrap();
    })
    .await
    .unwrap();
    let session = timeout(LIMIT, registrations.recv()).await.unwrap().unwrap();
    forward.store(false, Ordering::Release);
    gate.released.notify_one();
    drop(gate);
    let expected = frame(b"drained response");
    let mut received = vec![0; expected.len()];
    timeout(LIMIT, peer.read_exact(&mut received))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(received, expected);
    stop.send(()).unwrap();
    timeout(LIMIT, draining).await.unwrap().unwrap();
    assert_eq!(
        session.try_send(1, "after boundary".into()).unwrap(),
        SessionSendOutcome::Closed
    );
    assert!(!session.observer().is_closed());
    assert_eq!(
        timeout(LIMIT, task).await.unwrap().unwrap().unwrap(),
        ShutdownOutcome::TimedOut
    );
    assert!(session.observer().is_closed());
    assert!(weak.upgrade().is_none());
    assert_udp_addr_free(addr).await;
    relay.abort();
    assert!(relay.await.unwrap_err().is_cancelled());
    drop(peer);
}

#[cfg(feature = "server")]
#[tokio::test]
async fn draining_without_owner_cancellation_reclaims_unauthenticated_driver_and_permits() {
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
    let (_owner, tasks) = ServerTasks::new();
    let queue = crate::application::server::lynn_server::ReactorEventSender::new();
    let limiter = Arc::new(ConnectionLimiter::new(0, 1));
    let task = tokio::spawn(listener.run(
        Some(1),
        Some(limiter.clone()),
        queue.clone(),
        tasks.clone(),
        1,
    ));
    let client_ep_cfg = test_config()
        .endpoint
        .with_server_name("127.0.0.1")
        .with_client_root_certs_der(&[spate_udp::CertificateDer::from(certs.ca_der.clone())])
        .unwrap();
    let endpoint = Endpoint::bind_with_config("127.0.0.1:0", client_ep_cfg)
        .await
        .unwrap();
    let connection = endpoint.connect(addr, 62).await.unwrap();
    let mut stream = connection.open_stream(0).await.unwrap();
    stream.write_all(b"\0lyn").await.unwrap();
    connection.flush().await.unwrap();
    timeout(LIMIT, async {
        while let Some(permit) = limiter.acquire(addr.ip()).await {
            drop(permit);
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert!(queue.is_empty());
    tasks.begin_draining();
    timeout(LIMIT, tasks.drained()).await.unwrap();
    timeout(LIMIT, tasks.finished()).await.unwrap();
    assert!(limiter.acquire(addr.ip()).await.is_some());
    assert!(queue.is_empty());
    assert!(!tasks.has_failed());
    assert!(!task.is_finished());
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    assert_udp_addr_free(addr).await;
    drop((stream, connection, endpoint));
}
