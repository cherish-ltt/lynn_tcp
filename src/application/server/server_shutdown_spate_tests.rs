use super::*;
use crate::{
    application::server::server_config::LynnServerConfigBuilder,
    domain::handler::request_context::RequestContext,
    domain::model::session::{SessionHandle, SessionSendOutcome},
    domain::state::app_state::AppState,
    infrastructure::spate::SpateConfig,
};
use spate_udp::{Connection, Endpoint, EndpointConfig, Stream};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::UdpSocket,
    sync::{Notify, mpsc, oneshot},
    time::timeout,
};

const HELLO: &[u8] = b"\0lynn-spate/1";

struct RawPeer {
    _endpoint: Endpoint,
    connection: Connection,
    stream: Stream,
}

impl RawPeer {
    async fn connect(addr: SocketAddr) -> Self {
        let endpoint = Endpoint::bind_with_config("127.0.0.1:0", client_config())
            .await
            .unwrap();
        let connection = endpoint.connect(addr, 101).await.unwrap();
        let mut stream = connection.open_stream(1).await.unwrap();
        stream.write_all(HELLO).await.unwrap();
        connection.flush().await.unwrap();
        let mut echo = [0; HELLO.len()];
        stream.read_exact(&mut echo).await.unwrap();
        assert_eq!(&echo, HELLO);
        Self {
            _endpoint: endpoint,
            connection,
            stream,
        }
    }

    async fn send(&mut self) {
        let mut frame = 9177u16.to_le_bytes().to_vec();
        frame.extend_from_slice(&5u64.to_le_bytes());
        frame.extend_from_slice(&[1, 1, 0]);
        frame.extend_from_slice(&7719u16.to_le_bytes());
        self.stream.write_all(&frame).await.unwrap();
        self.connection.flush().await.unwrap();
    }
}

fn client_config() -> EndpointConfig {
    EndpointConfig {
        ack_delay: Duration::from_millis(1),
        ..EndpointConfig::default()
    }
}

fn spate_config() -> SpateConfig {
    let mut config = SpateConfig::default();
    config.endpoint.ack_delay = Duration::from_millis(1);
    config.endpoint.idle_timeout = Some(Duration::from_secs(5));
    config.flush_timeout = Some(Duration::from_secs(3));
    config
}

struct Gate {
    entered: Notify,
    released: Notify,
    registered: mpsc::UnboundedSender<SessionHandle>,
}

async fn delayed(request: RequestContext, gate: AppState<Arc<Gate>>) -> HandlerResult {
    gate.registered.send(request.session().clone()).unwrap();
    gate.entered.notify_one();
    gate.released.notified().await;
    HandlerResult::new_with_send(1, "spate-drained".into(), vec![request.peer_addr()]).unwrap()
}

async fn make_server(gate: Arc<Gate>) -> LynnServer<'static> {
    LynnServer::new_with_config(
        LynnServerConfigBuilder::new()
            .with_addr("127.0.0.1:0")
            .unwrap()
            .with_server_max_taskpool_size(&2)
            .with_spate(spate_config())
            .build(),
    )
    .await
    .with_state(gate)
    .add_router(1, delayed)
}

#[tokio::test]
async fn spate_drains_data_and_eof_while_rejecting_new_sessions() {
    let (registered, mut sessions) = mpsc::unbounded_channel();
    let gate = Arc::new(Gate {
        entered: Notify::new(),
        released: Notify::new(),
        registered,
    });
    let weak = Arc::downgrade(&gate);
    let server = make_server(gate.clone()).await;
    let tasks = server.tasks.clone();
    let ready = server.startup_handle();
    let (stop, signal) = oneshot::channel();
    let task = tokio::spawn(server.start_with_shutdown(
        async {
            let _ = signal.await;
        },
        Duration::from_secs(3),
    ));
    let addr = ready.wait().await.unwrap();
    let mut peer = RawPeer::connect(addr).await;
    peer.send().await;
    timeout(Duration::from_secs(3), gate.entered.notified())
        .await
        .unwrap();
    let session = timeout(Duration::from_secs(3), sessions.recv())
        .await
        .unwrap()
        .unwrap();
    stop.send(()).unwrap();
    tasks.draining().await;
    assert_eq!(
        session.try_send(2, "rejected".into()).unwrap(),
        SessionSendOutcome::Closed
    );
    assert!(!session.observer().is_closed());
    let rejected = timeout(Duration::from_millis(150), async {
        let endpoint = Endpoint::bind_with_config("127.0.0.1:0", client_config())
            .await
            .unwrap();
        let connection = endpoint.connect(addr, 102).await.unwrap();
        let mut stream = connection.open_stream(1).await.unwrap();
        stream.write_all(HELLO).await.unwrap();
        connection.flush().await.unwrap();
        let mut echo = [0; HELLO.len()];
        stream.read_exact(&mut echo).await.unwrap();
    })
    .await;
    assert!(rejected.is_err(), "draining must reject new sessions");
    assert!(!task.is_finished());
    gate.released.notify_one();
    drop(gate);
    let mut received = Vec::new();
    timeout(
        Duration::from_secs(3),
        peer.stream.read_to_end(&mut received),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(&received[13..received.len() - 2], b"spate-drained");
    assert_eq!(
        timeout(Duration::from_secs(3), task)
            .await
            .unwrap()
            .unwrap()
            .unwrap(),
        ShutdownOutcome::Drained
    );
    assert!(session.observer().is_closed());
    assert!(weak.upgrade().is_none());
    timeout(Duration::from_secs(1), tasks.finished())
        .await
        .unwrap();
    drop(UdpSocket::bind(addr).await.unwrap());
}

#[tokio::test]
async fn spate_missing_data_or_eof_ack_uses_the_total_deadline() {
    for awaiting_data in [false, true] {
        let (registered, mut sessions) = mpsc::unbounded_channel();
        let gate = Arc::new(Gate {
            entered: Notify::new(),
            released: Notify::new(),
            registered,
        });
        let weak = Arc::downgrade(&gate);
        let server = make_server(gate.clone()).await;
        let tasks = server.tasks.clone();
        let ready = server.startup_handle();
        let (stop, signal) = oneshot::channel();
        let task = tokio::spawn(server.start_with_shutdown(
            async {
                let _ = signal.await;
            },
            Duration::from_millis(80),
        ));
        let addr = ready.wait().await.unwrap();
        let proxy = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
        let proxy_addr = proxy.local_addr().unwrap();
        let forward = Arc::new(AtomicBool::new(true));
        let forwarding = forward.clone();
        let proxy_task = tokio::spawn(async move {
            let mut buf = [0; 65536];
            let mut client_addr = None;
            loop {
                let (len, source) = proxy.recv_from(&mut buf).await.unwrap();
                if source == addr {
                    if let Some(client_addr) = client_addr {
                        proxy.send_to(&buf[..len], client_addr).await.unwrap();
                    }
                } else {
                    client_addr = Some(source);
                    if forwarding.load(Ordering::Acquire) {
                        proxy.send_to(&buf[..len], addr).await.unwrap();
                    }
                }
            }
        });
        let mut peer = timeout(Duration::from_secs(3), RawPeer::connect(proxy_addr))
            .await
            .unwrap();
        peer.send().await;
        timeout(Duration::from_secs(3), gate.entered.notified())
            .await
            .unwrap();
        let session = timeout(Duration::from_secs(3), sessions.recv())
            .await
            .unwrap()
            .unwrap();
        if !awaiting_data {
            gate.released.notify_one();
            let mut response = [0; 28];
            timeout(
                Duration::from_secs(3),
                peer.stream.read_exact(&mut response),
            )
            .await
            .unwrap()
            .unwrap();
            tasks.requests_finished().await;
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        forward.store(false, Ordering::Release);
        stop.send(()).unwrap();
        tasks.draining().await;
        if awaiting_data {
            gate.released.notify_one();
        }
        drop(gate);
        assert_eq!(
            timeout(Duration::from_secs(2), task)
                .await
                .unwrap()
                .unwrap()
                .unwrap(),
            ShutdownOutcome::TimedOut
        );
        assert!(session.observer().is_closed());
        assert!(weak.upgrade().is_none());
        drop(UdpSocket::bind(addr).await.unwrap());
        proxy_task.abort();
        assert!(proxy_task.await.unwrap_err().is_cancelled());
        drop(peer);
    }
}
