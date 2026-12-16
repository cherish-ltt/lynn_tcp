#![cfg(all(feature = "server", feature = "client", feature = "spate"))]

use std::{sync::Arc, time::Duration};

use lynn_tcp::{
    lynn_client::{LynnClient, LynnClientConfigBuilder},
    lynn_middleware::RequestContext,
    lynn_server::{
        LynnServer, LynnServerConfigBuilder, SessionHandle, SessionSendOutcome, ShutdownOutcome,
    },
    lynn_spate::SpateConfig,
    lynn_state::AppState,
    lynn_tcp_dependents::{HandlerResult, InputBufVOTrait},
};
use tokio::{
    net::UdpSocket,
    sync::{Notify, mpsc, oneshot},
    time::{sleep, timeout},
};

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

fn spate_config() -> SpateConfig {
    let mut config = SpateConfig::default();
    config.endpoint.ack_delay = Duration::from_millis(1);
    config.endpoint.idle_timeout = Some(Duration::from_secs(5));
    config.flush_timeout = Some(Duration::from_secs(2));
    config
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn spate_server_drains_in_flight_response_and_rejects_new_clients() {
    let (registered, mut sessions) = mpsc::unbounded_channel();
    let gate = Arc::new(Gate {
        entered: Notify::new(),
        released: Notify::new(),
        registered,
    });
    let server = LynnServer::new_with_config(
        LynnServerConfigBuilder::new()
            .with_addr("127.0.0.1:0")
            .unwrap()
            .with_server_max_taskpool_size(&2)
            .with_connection_rate_limit(&0)
            .with_max_connections_per_ip(&0)
            .with_spate(spate_config())
            .build(),
    )
    .await
    .with_state(gate.clone())
    .add_router(1, delayed);
    let ready = server.startup_handle();
    let (stop, signal) = oneshot::channel();
    let task = tokio::spawn(server.start_with_shutdown(
        async {
            let _ = signal.await;
        },
        Duration::from_secs(3),
    ));
    let addr = timeout(Duration::from_secs(3), ready.wait())
        .await
        .unwrap()
        .unwrap();
    let client_config = LynnClientConfigBuilder::new()
        .with_server_addr(addr)
        .unwrap()
        .with_spate(spate_config())
        .with_server_check_heart_interval(&3600)
        .with_reconnect_max_attempts(&1)
        .with_connect_timeout_secs(&1)
        .build();
    let mut client = timeout(
        Duration::from_secs(4),
        LynnClient::new_with_config(client_config).await.start(),
    )
    .await
    .unwrap();
    assert!(client.is_connected());
    client
        .send_data(HandlerResult::new_with_send_to_server(1, "payload".into()).unwrap())
        .await
        .unwrap();
    timeout(Duration::from_secs(3), gate.entered.notified())
        .await
        .unwrap();
    let session = timeout(Duration::from_secs(3), sessions.recv())
        .await
        .unwrap()
        .unwrap();
    stop.send(()).unwrap();
    timeout(Duration::from_secs(2), async {
        loop {
            if session.try_send(2, "rejected".into()).unwrap() == SessionSendOutcome::Closed {
                break;
            }
            sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    assert!(!session.observer().is_closed());

    let rejected = tokio::spawn(async move {
        let config = LynnClientConfigBuilder::new()
            .with_server_addr(addr)
            .unwrap()
            .with_spate(spate_config())
            .with_server_check_heart_interval(&3600)
            .with_reconnect_max_attempts(&1)
            .with_connect_timeout_secs(&1)
            .build();
        let client = LynnClient::new_with_config(config).await.start().await;
        client.is_connected()
    });
    assert!(
        !timeout(Duration::from_secs(4), rejected)
            .await
            .unwrap()
            .unwrap(),
        "new client must be rejected during draining"
    );

    gate.released.notify_one();
    let response = timeout(Duration::from_secs(3), async {
        loop {
            let response = client.get_receive_data().await.unwrap();
            if response.get_all_bytes().as_ref() == b"spate-drained" {
                return response;
            }
        }
    })
    .await
    .unwrap();
    assert_eq!(response.get_all_bytes().as_ref(), b"spate-drained");
    assert_eq!(
        timeout(Duration::from_secs(3), task)
            .await
            .unwrap()
            .unwrap()
            .unwrap(),
        ShutdownOutcome::Drained
    );
    assert!(session.observer().is_closed());
    assert_eq!(
        session.try_send(2, "closed".into()).unwrap(),
        SessionSendOutcome::Closed
    );
    drop(client);
    timeout(Duration::from_secs(2), async {
        loop {
            if let Ok(socket) = UdpSocket::bind(addr).await {
                drop(socket);
                break;
            }
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
}
