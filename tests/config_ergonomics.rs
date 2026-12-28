#![cfg(all(feature = "server", feature = "client"))]

use std::time::Duration;

use lynn_tcp::{
    LynnError,
    lynn_client::{ConnectionState, LynnClient, LynnClientConfig, LynnClientConfigBuilder},
    lynn_server::{
        BackpressurePolicy, LynnServer, LynnServerConfig, LynnServerConfigBuilder,
        ServerStartupError,
    },
    lynn_tcp_dependents::*,
};
use tokio::time::timeout;

async fn echo_handler(input: InputBufVO) -> HandlerResult {
    let addr = input.get_input_addr().expect("client address");
    let data = input.payload_bytes();
    HandlerResult::new_with_send_to_one(1, data, addr).expect("payload fits protocol limit")
}

#[tokio::test]
async fn config_builders_accept_legacy_refs_and_owned_values_and_move_into_tokio_spawn() {
    static LEGACY_MAX_CONN: usize = 1024;
    static LEGACY_POOL: usize = 512;
    static LEGACY_BP: BackpressurePolicy = BackpressurePolicy::Wait;

    // Legacy reference-based calls compile unchanged alongside owned value calls.
    let legacy_server_cfg = LynnServerConfigBuilder::new()
        .with_addr("127.0.0.1:0")
        .unwrap()
        .with_server_max_connections(Some(&LEGACY_MAX_CONN))
        .with_server_max_taskpool_size(&LEGACY_POOL)
        .with_backpressure_policy(&LEGACY_BP)
        .build();
    let _legacy_server = LynnServer::new_with_config(legacy_server_cfg).await;

    // Owned value calls from local variables do not infect `'a` with local borrows,
    // allowing direct transfer into `tokio::spawn` (`'static`).
    let local_pool: usize = 16;
    let local_limit: usize = 64;
    let local_heart: u64 = 2;
    let server_cfg: LynnServerConfig<'static> = LynnServerConfigBuilder::new()
        .with_addr("127.0.0.1:0")
        .unwrap()
        .with_server_max_connections(Some(local_limit))
        .with_server_max_connections(local_limit)
        .with_server_max_taskpool_size(local_pool)
        .with_server_check_heart_interval(local_heart)
        .with_backpressure_policy(BackpressurePolicy::Wait)
        .with_backpressure_timeout_secs(0)
        .try_build()
        .expect("owned server config should validate");

    // Verify both `None::<usize>` and `without_server_max_connections()` compile.
    let _unlimited_a = LynnServerConfigBuilder::new()
        .with_server_max_connections(None::<usize>)
        .try_build()
        .expect("unlimited server config");
    let _unlimited_b = LynnServerConfigBuilder::new()
        .without_server_max_connections()
        .try_build()
        .expect("unlimited server config");

    let server = LynnServer::new_with_config(server_cfg)
        .await
        .add_router(1, echo_handler);
    let ready = server.startup_handle();
    let server_task = tokio::spawn(async move {
        let _ = server.start().await;
    });
    let bound_addr = timeout(Duration::from_secs(3), ready.wait())
        .await
        .expect("server startup timed out")
        .expect("server startup failed");

    let local_channel: usize = 32;
    let client_cfg: LynnClientConfig<'static> = LynnClientConfigBuilder::new()
        .with_server_addr(bound_addr)
        .unwrap()
        .with_server_single_channel_size(local_channel)
        .with_server_check_heart_interval(local_heart)
        .with_reconnect_max_attempts(1)
        .with_connect_timeout_secs(2)
        .try_build()
        .expect("owned client config should validate");

    let reply = tokio::spawn(async move {
        let mut client = LynnClient::new_with_config(client_cfg)
            .await
            .try_start()
            .await
            .expect("client should connect");
        // Non-async `&self` sender convenience method.
        let tx = client.sender().expect("connected client must have sender");
        tx.send(HandlerResult::new_with_send_to_server(1, "hello-spawn".into()).unwrap())
            .await
            .unwrap();
        let resp = timeout(Duration::from_secs(2), client.get_receive_data())
            .await
            .expect("reply timed out")
            .expect("expected reply");
        resp.get_all_bytes()
    })
    .await
    .expect("client task panicked");

    assert_eq!(&reply[..], b"hello-spawn");
    server_task.abort();
    let _ = server_task.await;
}

#[tokio::test]
async fn zero_heartbeat_interval_is_rejected_before_startup_without_panic() {
    // Server: try_build() and start() both reject 0s heartbeat interval, while
    // backpressure_timeout_secs == 0 remains valid (infinite wait).
    assert!(matches!(
        LynnServerConfigBuilder::new()
            .with_addr("127.0.0.1:0")
            .unwrap()
            .with_server_check_heart_interval(0)
            .try_build(),
        Err(LynnError::Config(_))
    ));

    let bad_server_cfg = LynnServerConfigBuilder::new()
        .with_addr("127.0.0.1:0")
        .unwrap()
        .with_server_check_heart_interval(0)
        .build();
    let server = LynnServer::new_with_config(bad_server_cfg).await;
    let ready = server.startup_handle();
    let err = server
        .start()
        .await
        .expect_err("zero server heartbeat must fail before binding");
    assert!(matches!(err, LynnError::Config(_)));
    assert_eq!(ready.wait().await, Err(ServerStartupError::Failed));

    // Client: try_build(), try_start(), and start() all handle 0s heartbeat cleanly.
    assert!(matches!(
        LynnClientConfigBuilder::new()
            .with_server_addr("127.0.0.1:9")
            .unwrap()
            .with_server_check_heart_interval(0)
            .try_build(),
        Err(LynnError::Config(_))
    ));

    let bad_client_cfg = LynnClientConfigBuilder::new()
        .with_server_addr("127.0.0.1:9")
        .unwrap()
        .with_server_check_heart_interval(0)
        .build();
    let err = match LynnClient::new_with_config(bad_client_cfg)
        .await
        .try_start()
        .await
    {
        Ok(_) => panic!("zero client heartbeat must fail in try_start"),
        Err(err) => err,
    };
    assert!(matches!(err, LynnError::Config(_)));

    let bad_client_cfg2 = LynnClientConfigBuilder::new()
        .with_server_addr("127.0.0.1:9")
        .unwrap()
        .with_server_check_heart_interval(0)
        .build();
    let client = LynnClient::new_with_config(bad_client_cfg2)
        .await
        .start()
        .await;
    assert!(!client.is_connected());
    assert!(client.sender().is_none());
}

#[tokio::test]
async fn client_try_start_preserves_transport_error_when_unreachable() {
    // Bind and immediately drop a listener to obtain a closed local port.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let closed_addr = listener.local_addr().unwrap();
    drop(listener);

    let cfg = LynnClientConfigBuilder::new()
        .with_server_addr(closed_addr)
        .unwrap()
        .with_reconnect_max_attempts(1)
        .with_connect_timeout_secs(1)
        .try_build()
        .unwrap();

    let err = match LynnClient::new_with_config(cfg).await.try_start().await {
        Ok(_) => panic!("connecting to closed port must fail"),
        Err(err) => err,
    };
    assert!(
        matches!(err, LynnError::Io(_) | LynnError::Timeout(_)),
        "try_start must preserve underlying transport error, got: {err:?}"
    );
}

async fn start_echo_server(bind_addr: std::net::SocketAddr) -> tokio::task::JoinHandle<()> {
    let cfg = LynnServerConfigBuilder::new()
        .with_addr(bind_addr)
        .unwrap()
        .with_server_check_heart_interval(1)
        .with_server_check_heart_timeout_time(2)
        .try_build()
        .unwrap();
    let server = LynnServer::new_with_config(cfg)
        .await
        .add_router(1, echo_handler);
    let ready = server.startup_handle();
    let handle = tokio::spawn(async move {
        let _ = server.start().await;
    });
    timeout(Duration::from_secs(3), ready.wait())
        .await
        .expect("server ready timed out")
        .expect("server failed to start");
    handle
}

#[tokio::test]
async fn idle_client_stays_alive_across_server_timeout_and_reconnects_with_heartbeat() {
    // Bind once to reserve an ephemeral port for server restart/reconnect verification.
    let probe = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = probe.local_addr().unwrap();
    drop(probe);

    let server_1 = start_echo_server(addr).await;

    let client_cfg = LynnClientConfigBuilder::new()
        .with_server_addr(addr)
        .unwrap()
        .with_server_check_heart_interval(1)
        .with_reconnect_max_attempts(5)
        .with_reconnect_interval_secs(1)
        .with_connect_timeout_secs(2)
        .try_build()
        .unwrap();

    let mut client = LynnClient::new_with_config(client_cfg)
        .await
        .try_start()
        .await
        .expect("client connect");
    let mut state_rx = client
        .subscribe_connection_state()
        .expect("state subscription");
    assert_eq!(
        *state_rx.borrow_and_update(),
        ConnectionState::Connected { generation: 1 }
    );

    // Stay completely idle longer than the 2s server heartbeat timeout:
    // inline client heartbeats must keep the session alive.
    tokio::time::sleep(Duration::from_millis(2600)).await;
    assert!(client.is_connected());
    client
        .send_data(HandlerResult::new_with_send_to_server(1, "after-idle".into()).unwrap())
        .await
        .unwrap();
    let resp = timeout(Duration::from_secs(2), client.get_receive_data())
        .await
        .expect("echo after idle timed out")
        .expect("expected echo after idle");
    assert_eq!(&resp.get_all_bytes()[..], b"after-idle");

    // Tear down server #1 and restart server #2 on the same address; verify client
    // reconnects to generation 2 and continues inline heartbeat keepalive.
    server_1.abort();
    let _ = server_1.await;
    let server_2 = start_echo_server(addr).await;

    timeout(Duration::from_secs(5), async {
        loop {
            state_rx.changed().await.expect("state channel open");
            if matches!(
                *state_rx.borrow(),
                ConnectionState::Connected { generation } if generation >= 2
            ) {
                break;
            }
        }
    })
    .await
    .expect("client should reconnect to generation 2");

    tokio::time::sleep(Duration::from_millis(2600)).await;
    assert!(client.is_connected());
    client
        .send_data(HandlerResult::new_with_send_to_server(1, "after-reconnect".into()).unwrap())
        .await
        .unwrap();
    let resp2 = timeout(Duration::from_secs(2), client.get_receive_data())
        .await
        .expect("echo after reconnect timed out")
        .expect("expected echo after reconnect");
    assert_eq!(&resp2.get_all_bytes()[..], b"after-reconnect");

    let sender = client.sender().unwrap();
    drop(client);
    timeout(Duration::from_secs(2), sender.closed())
        .await
        .expect("dropping client must close write channel promptly");

    server_2.abort();
    let _ = server_2.await;
}
