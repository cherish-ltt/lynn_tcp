#![cfg(all(feature = "server", feature = "client"))]

use std::{
    collections::{BTreeMap, HashSet},
    net::SocketAddr,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use bytes::Bytes;
use lynn_tcp::{
    LynnError,
    lynn_client::{ConnectionState, LynnClient, LynnClientConfig, LynnClientConfigBuilder},
    lynn_server::{
        BackpressurePolicy, LynnServer, LynnServerConfig, LynnServerConfigBuilder,
        ServerStartupError,
    },
    lynn_tcp_dependents::*,
};
use tokio::time::{Instant, timeout};

#[cfg(feature = "spate-tls")]
#[path = "support/tls_certificates.rs"]
#[allow(dead_code)]
mod certificates;

const MAX_PAYLOAD_BYTES: usize = 10 * 1024 * 1024 - 5;

async fn spawn_server(
    server: LynnServer<'static>,
) -> (SocketAddr, tokio::task::JoinHandle<lynn_tcp::Result<()>>) {
    let ready = server.startup_handle();
    let handle = tokio::spawn(async move { server.start().await });
    let addr = timeout(Duration::from_secs(3), ready.wait())
        .await
        .expect("server startup timed out")
        .expect("server startup failed");
    (addr, handle)
}

async fn zero_copy_echo_handler(input: InputBufVO) -> HandlerResult {
    let method_id = input.clone().get_method_id().unwrap_or(1);
    input
        .reply(method_id, input.payload_bytes())
        .expect("echo payload fits protocol limit")
}

async fn slice_state_handler(
    input: InputBufVO,
    counter: AppState<Arc<AtomicUsize>>,
) -> HandlerResult {
    counter.fetch_add(1, Ordering::Relaxed);
    let mut out = Vec::with_capacity(4 + input.payload_slice().len());
    out.extend_from_slice(b"ack:");
    out.extend_from_slice(input.payload_slice());
    input
        .reply(2, Bytes::from(out))
        .expect("ack payload fits protocol limit")
}

async fn send_to_one_handler(input: InputBufVO) -> HandlerResult {
    let addr = input.get_input_addr().expect("peer addr must be present");
    HandlerResult::new_with_send_to_one(3, input.payload_bytes(), addr)
        .expect("payload fits protocol limit")
}

#[tokio::test]
async fn server_and_client_config_builders_validate_valid_and_zero_boundaries() {
    // Valid owned server configuration (moves into 'static without lifetime borrows).
    let server_cfg: LynnServerConfig<'static> = LynnServerConfigBuilder::new()
        .with_addr("127.0.0.1:0")
        .expect("valid bind address")
        .with_server_max_connections(Some(128))
        .with_server_max_connections(256)
        .with_server_max_taskpool_size(16)
        .with_server_single_process_permit(8)
        .with_server_check_heart_interval(2)
        .with_server_check_heart_timeout_time(10)
        .with_max_receive_bytes_size(4096)
        .with_server_system_channel_size(32)
        .with_recv_buffer_size(0)
        .with_send_buffer_size(0)
        .with_backpressure_policy(BackpressurePolicy::Wait)
        .with_backpressure_timeout_secs(0)
        .with_server_single_response_base_bytes(512 * 1024)
        .with_server_single_response_max_bytes(1024 * 1024)
        .with_server_global_response_bytes(16 * 1024 * 1024)
        .try_build()
        .expect("valid owned server config must pass try_build");
    let _server = LynnServer::new_with_config(server_cfg).await;

    // Unlimited connections via both `None::<usize>` and `without_server_max_connections()`.
    let _ = LynnServerConfigBuilder::new()
        .with_server_max_connections(None::<usize>)
        .try_build()
        .expect("None::<usize> must be accepted");
    let _ = LynnServerConfigBuilder::new()
        .without_server_max_connections()
        .try_build()
        .expect("without_server_max_connections must be accepted");

    // Server invalid / zero boundaries must fail in try_build() before binding.
    let server_bad_cases: Vec<(&str, lynn_tcp::Result<LynnServerConfig<'static>>)> = vec![
        (
            "zero heart interval",
            LynnServerConfigBuilder::new()
                .with_server_check_heart_interval(0)
                .try_build(),
        ),
        (
            "zero system channel size",
            LynnServerConfigBuilder::new()
                .with_server_system_channel_size(0)
                .try_build(),
        ),
        (
            "zero max receive bytes",
            LynnServerConfigBuilder::new()
                .with_max_receive_bytes_size(0)
                .try_build(),
        ),
        (
            "zero taskpool size",
            LynnServerConfigBuilder::new()
                .with_server_max_taskpool_size(0)
                .try_build(),
        ),
        (
            "zero response base bytes",
            LynnServerConfigBuilder::new()
                .with_server_single_response_base_bytes(0)
                .try_build(),
        ),
        (
            "hard limit smaller than base limit",
            LynnServerConfigBuilder::new()
                .with_server_single_response_base_bytes(2 * 1024 * 1024)
                .with_server_single_response_max_bytes(1024 * 1024)
                .try_build(),
        ),
        (
            "global budget smaller than one max frame",
            LynnServerConfigBuilder::new()
                .with_server_single_response_base_bytes(64 * 1024)
                .with_server_single_response_max_bytes(128 * 1024)
                .with_server_global_response_bytes(1024 * 1024)
                .try_build(),
        ),
    ];
    for (label, res) in server_bad_cases {
        assert!(
            matches!(res, Err(LynnError::Config(_))),
            "expected LynnError::Config for server case `{label}`"
        );
    }

    // Also verify build() + start() rejects invalid server config before binding.
    let bad_server = LynnServer::new_with_config(
        LynnServerConfigBuilder::new()
            .with_addr("127.0.0.1:0")
            .unwrap()
            .with_server_max_taskpool_size(0)
            .build(),
    )
    .await;
    let ready = bad_server.startup_handle();
    assert!(matches!(
        bad_server.start().await,
        Err(LynnError::Config(_))
    ));
    assert_eq!(ready.wait().await, Err(ServerStartupError::Failed));

    // Valid owned client configuration.
    let client_cfg: LynnClientConfig<'static> = LynnClientConfigBuilder::new()
        .with_server_addr("127.0.0.1:9177")
        .expect("valid server address")
        .with_server_single_channel_size(32)
        .with_server_check_heart_interval(2)
        .with_max_receive_bytes_size(4096)
        .with_reconnect_max_attempts(1)
        .with_reconnect_interval_secs(0)
        .with_connect_timeout_secs(1)
        .try_build()
        .expect("valid owned client config must pass try_build");
    let _client = LynnClient::new_with_config(client_cfg).await;

    // Invalid address on both builders returns InvalidAddress.
    assert!(matches!(
        LynnServerConfigBuilder::new().with_addr("not-an-address"),
        Err(LynnError::InvalidAddress(_))
    ));
    assert!(matches!(
        LynnClientConfigBuilder::new().with_server_addr("not-an-address"),
        Err(LynnError::InvalidAddress(_))
    ));

    // Client invalid / zero boundaries must fail in try_build() and try_start().
    let client_bad_cases: Vec<(&str, LynnClientConfigBuilder<'static>)> = vec![
        (
            "zero heart interval",
            LynnClientConfigBuilder::new().with_server_check_heart_interval(0),
        ),
        (
            "zero single channel size",
            LynnClientConfigBuilder::new().with_server_single_channel_size(0),
        ),
        (
            "zero max receive bytes",
            LynnClientConfigBuilder::new().with_max_receive_bytes_size(0),
        ),
    ];
    for (label, builder) in client_bad_cases {
        assert!(
            matches!(builder.try_build(), Err(LynnError::Config(_))),
            "expected LynnError::Config from try_build for client case `{label}`"
        );
    }

    let bad_client = LynnClient::new_with_config(
        LynnClientConfigBuilder::new()
            .with_server_addr("127.0.0.1:9")
            .unwrap()
            .with_server_single_channel_size(0)
            .build(),
    )
    .await;
    assert!(matches!(
        bad_client.try_start().await,
        Err(LynnError::Config(_))
    ));
}

#[tokio::test]
async fn client_try_start_error_and_concurrent_sender_lifecycle() {
    // 1. Unreachable closed port fails explicitly in try_start().
    let probe = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let closed_addr = probe.local_addr().unwrap();
    drop(probe);

    let unreachable_cfg = LynnClientConfigBuilder::new()
        .with_server_addr(closed_addr)
        .unwrap()
        .with_reconnect_max_attempts(1)
        .with_reconnect_interval_secs(0)
        .with_connect_timeout_secs(1)
        .try_build()
        .unwrap();
    let err = match LynnClient::new_with_config(unreachable_cfg)
        .await
        .try_start()
        .await
    {
        Ok(_) => panic!("connecting to closed port must fail"),
        Err(err) => err,
    };
    assert!(
        matches!(err, LynnError::Io(_) | LynnError::Timeout(_)),
        "expected transport error from try_start, got: {err:?}"
    );

    // 2. Successful try_start() + concurrent multi-task sending via cloned `sender()`.
    let server_cfg = LynnServerConfigBuilder::new()
        .with_addr("127.0.0.1:0")
        .unwrap()
        .with_server_max_taskpool_size(16)
        .with_server_single_process_permit(64)
        .try_build()
        .unwrap();
    let server = LynnServer::new_with_config(server_cfg)
        .await
        .add_router(1, zero_copy_echo_handler);
    let (addr, server_handle) = spawn_server(server).await;

    let client_cfg = LynnClientConfigBuilder::new()
        .with_server_addr(addr)
        .unwrap()
        .with_server_single_channel_size(128)
        .with_reconnect_max_attempts(1)
        .with_connect_timeout_secs(2)
        .try_build()
        .unwrap();
    let mut client = LynnClient::new_with_config(client_cfg)
        .await
        .try_start()
        .await
        .expect("client must connect via try_start");
    assert!(client.is_connected());

    let shared_tx = client
        .sender()
        .expect("connected client must expose synchronous sender()");
    let tasks = 8usize;
    let per_task = 25usize;
    let total = tasks * per_task;

    let mut producers = Vec::with_capacity(tasks);
    let mut expected = HashSet::with_capacity(total);
    for worker_id in 0..tasks {
        for seq in 0..per_task {
            expected.insert(format!("w{worker_id:02}-seq{seq:03}"));
        }
        let tx = shared_tx.clone();
        producers.push(tokio::spawn(async move {
            for seq in 0..per_task {
                let payload = format!("w{worker_id:02}-seq{seq:03}");
                tx.send(
                    HandlerResult::new_with_send_to_server(1, Bytes::from(payload))
                        .expect("payload fits protocol limit"),
                )
                .await
                .expect("sender must accept concurrent messages while client is alive");
            }
        }));
    }

    let mut received = HashSet::with_capacity(total);
    for _ in 0..total {
        let mut resp = timeout(Duration::from_secs(5), client.get_receive_data())
            .await
            .expect("timed out waiting for concurrent echo")
            .expect("client receive channel closed unexpectedly");
        assert_eq!(resp.get_method_id(), Some(1));
        let text = std::str::from_utf8(resp.payload_slice())
            .expect("UTF-8 echo payload")
            .to_string();
        assert!(
            received.insert(text.clone()),
            "duplicate echo payload observed: {text}"
        );
    }
    for producer in producers {
        producer.await.expect("producer task panicked");
    }
    assert_eq!(received, expected);

    // 3. Dropping the LynnClient owner must close cloned senders promptly.
    drop(client);
    timeout(Duration::from_secs(2), shared_tx.closed())
        .await
        .expect("cloned sender must close when client owner is dropped");
    assert!(
        shared_tx
            .send(
                HandlerResult::new_with_send_to_server(1, Bytes::from_static(b"after-drop"))
                    .unwrap()
            )
            .await
            .is_err(),
        "sending through a cloned sender after owner drop must fail"
    );

    server_handle.abort();
    let _ = server_handle.await;
}

#[tokio::test]
async fn zero_copy_reply_and_payload_views_work_across_default_and_custom_marks() {
    let default_server = LynnServer::new_with_config(
        LynnServerConfigBuilder::new()
            .with_addr("127.0.0.1:0")
            .unwrap()
            .try_build()
            .unwrap(),
    )
    .await
    .add_router(1, zero_copy_echo_handler)
    .add_router(3, send_to_one_handler);
    let (default_addr, default_handle) = spawn_server(default_server).await;

    let custom_header: u16 = 0xCAFE;
    let custom_tail: u16 = 0xBEEF;
    let custom_server = LynnServer::new_with_config(
        LynnServerConfigBuilder::new()
            .with_addr("127.0.0.1:0")
            .unwrap()
            .with_message_header_mark(custom_header)
            .with_message_tail_mark(custom_tail)
            .try_build()
            .unwrap(),
    )
    .await
    .add_router(1, zero_copy_echo_handler)
    .add_router(3, send_to_one_handler);
    let (custom_addr, custom_handle) = spawn_server(custom_server).await;

    // Payloads include empty, UTF-8, embedded header/tail mark bytes, and 32 KiB binary data.
    let mark_bytes: Vec<u8> = [
        custom_header.to_le_bytes(),
        custom_tail.to_le_bytes(),
        9177u16.to_le_bytes(),
        7719u16.to_le_bytes(),
    ]
    .concat();
    let large_32k: Vec<u8> = (0..(32 * 1024)).map(|i| (i % 251) as u8).collect();
    let payloads: Vec<Bytes> = vec![
        Bytes::new(),
        Bytes::from_static(b"hello zero-copy reply"),
        Bytes::from(mark_bytes),
        Bytes::from(large_32k),
    ];

    // Verify oversized payload rejection does not tear down a healthy connection.
    assert!(matches!(
        HandlerResult::new_with_send_to_server(1, Bytes::from(vec![0u8; MAX_PAYLOAD_BYTES + 1])),
        Err(LynnError::Protocol(_))
    ));

    let mut default_client = LynnClient::new_with_config(
        LynnClientConfigBuilder::new()
            .with_server_addr(default_addr)
            .unwrap()
            .try_build()
            .unwrap(),
    )
    .await
    .try_start()
    .await
    .expect("default client connect");

    let mut custom_client = LynnClient::new_with_config(
        LynnClientConfigBuilder::new()
            .with_server_addr(custom_addr)
            .unwrap()
            .with_message_header_mark(custom_header)
            .with_message_tail_mark(custom_tail)
            .try_build()
            .unwrap(),
    )
    .await
    .try_start()
    .await
    .expect("custom-mark client connect");

    for method_id in [1u16, 3u16] {
        for payload in &payloads {
            default_client
                .send_data(
                    HandlerResult::new_with_send_to_server(method_id, payload.clone()).unwrap(),
                )
                .await
                .unwrap();
            let mut resp = timeout(Duration::from_secs(3), default_client.get_receive_data())
                .await
                .expect("default client reply timed out")
                .expect("default client closed");
            assert_eq!(resp.get_method_id(), Some(method_id));
            assert_eq!(resp.payload_slice(), payload.as_ref());
            assert_eq!(resp.payload_bytes(), *payload);

            custom_client
                .send_data(
                    HandlerResult::new_with_send_to_server(method_id, payload.clone()).unwrap(),
                )
                .await
                .unwrap();
            let mut custom_resp = timeout(Duration::from_secs(3), custom_client.get_receive_data())
                .await
                .expect("custom client reply timed out")
                .expect("custom client closed");
            assert_eq!(custom_resp.get_method_id(), Some(method_id));
            assert_eq!(custom_resp.payload_slice(), payload.as_ref());
            assert_eq!(custom_resp.payload_bytes(), *payload);
        }
    }

    drop(default_client);
    drop(custom_client);
    default_handle.abort();
    custom_handle.abort();
    let _ = default_handle.await;
    let _ = custom_handle.await;
}

#[tokio::test]
async fn active_business_traffic_and_long_idle_resume_keep_single_generation_alive() {
    let server_cfg = LynnServerConfigBuilder::new()
        .with_addr("127.0.0.1:0")
        .unwrap()
        .with_server_check_heart_interval(1)
        .with_server_check_heart_timeout_time(2)
        .with_max_connections_per_ip(32)
        .try_build()
        .unwrap();
    let server = LynnServer::new_with_config(server_cfg)
        .await
        .add_router(1, zero_copy_echo_handler);
    let (addr, server_handle) = spawn_server(server).await;

    // Case A: Client heartbeat interval (15s) is much longer than server heartbeat timeout (2s).
    // Continuous business frames over >3s must refresh server activity without disconnecting.
    let active_cfg = LynnClientConfigBuilder::new()
        .with_server_addr(addr)
        .unwrap()
        .with_server_check_heart_interval(15)
        .with_reconnect_max_attempts(1)
        .with_connect_timeout_secs(2)
        .try_build()
        .unwrap();
    let mut active_client = LynnClient::new_with_config(active_cfg)
        .await
        .try_start()
        .await
        .expect("active client connect");
    let active_state = active_client
        .subscribe_connection_state()
        .expect("state receiver");
    assert_eq!(
        *active_state.borrow(),
        ConnectionState::Connected { generation: 1 }
    );

    let start = Instant::now();
    let mut seq = 0u32;
    while start.elapsed() < Duration::from_millis(3200) {
        let msg = format!("active-keepalive-{seq}");
        active_client
            .send_data(HandlerResult::new_with_send_to_server(1, Bytes::from(msg.clone())).unwrap())
            .await
            .unwrap();
        let resp = timeout(Duration::from_secs(2), active_client.get_receive_data())
            .await
            .expect("active echo timed out")
            .expect("active client disconnected unexpectedly");
        assert_eq!(resp.payload_slice(), msg.as_bytes());
        seq += 1;
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    assert_eq!(
        *active_state.borrow(),
        ConnectionState::Connected { generation: 1 },
        "active business frames must keep generation 1 alive past server heartbeat timeout"
    );

    // Case B: Connection handles a 32 KiB burst, stays completely idle past server timeout
    // (kept alive by inline client heartbeat while buffers shrink), then resumes mixed frames.
    let idle_cfg = LynnClientConfigBuilder::new()
        .with_server_addr(addr)
        .unwrap()
        .with_server_check_heart_interval(1)
        .with_reconnect_max_attempts(1)
        .with_connect_timeout_secs(2)
        .try_build()
        .unwrap();
    let mut idle_client = LynnClient::new_with_config(idle_cfg)
        .await
        .try_start()
        .await
        .expect("idle client connect");
    let idle_state = idle_client
        .subscribe_connection_state()
        .expect("idle state receiver");
    assert_eq!(
        *idle_state.borrow(),
        ConnectionState::Connected { generation: 1 }
    );

    let warmup_32k = Bytes::from(vec![0xABu8; 32 * 1024]);
    idle_client
        .send_data(HandlerResult::new_with_send_to_server(1, warmup_32k.clone()).unwrap())
        .await
        .unwrap();
    let warmup_resp = timeout(Duration::from_secs(2), idle_client.get_receive_data())
        .await
        .expect("warmup echo timed out")
        .expect("idle client closed during warmup");
    assert_eq!(warmup_resp.payload_bytes(), warmup_32k);

    // Sleep longer than server heartbeat timeout (2s).
    tokio::time::sleep(Duration::from_millis(2700)).await;
    assert!(idle_client.is_connected());
    assert_eq!(
        *idle_state.borrow(),
        ConnectionState::Connected { generation: 1 }
    );

    // Resume with empty, small, and 32 KiB payloads after idle.
    for payload in [
        Bytes::new(),
        Bytes::from_static(b"post-idle-small"),
        Bytes::from(
            (0..(32 * 1024))
                .map(|i| ((i * 7) % 256) as u8)
                .collect::<Vec<u8>>(),
        ),
    ] {
        idle_client
            .send_data(HandlerResult::new_with_send_to_server(1, payload.clone()).unwrap())
            .await
            .unwrap();
        let resp = timeout(Duration::from_secs(3), idle_client.get_receive_data())
            .await
            .expect("post-idle echo timed out")
            .expect("idle client closed after resume");
        assert_eq!(resp.payload_bytes(), payload);
    }
    assert_eq!(
        *idle_state.borrow(),
        ConnectionState::Connected { generation: 1 }
    );

    drop(active_client);
    drop(idle_client);
    server_handle.abort();
    let _ = server_handle.await;
}

#[tokio::test]
async fn high_concurrency_multi_route_stateful_mixed_payload_burst_has_zero_loss() {
    let route2_hits = Arc::new(AtomicUsize::new(0));
    let server_cfg = LynnServerConfigBuilder::new()
        .with_addr("127.0.0.1:0")
        .unwrap()
        .with_server_max_connections(128)
        .with_max_connections_per_ip(128)
        .with_connection_rate_limit(0)
        .with_server_max_taskpool_size(32)
        .with_server_single_process_permit(16)
        .with_server_system_channel_size(16)
        .with_backpressure_policy(BackpressurePolicy::Wait)
        .with_backpressure_timeout_secs(10)
        .try_build()
        .unwrap();

    let server = LynnServer::new_with_config(server_cfg)
        .await
        .with_state(route2_hits.clone())
        .add_router(1, zero_copy_echo_handler)
        .add_router(2, slice_state_handler);
    let (addr, server_handle) = spawn_server(server).await;

    let client_count = 16usize;
    let frames_per_client = 24usize; // 6 rounds x 4 payload sizes (0B, 128B, 1KiB, 32KiB)
    let mut joins = Vec::with_capacity(client_count);

    for cid in 0..client_count {
        joins.push(tokio::spawn(async move {
            let cfg = LynnClientConfigBuilder::new()
                .with_server_addr(addr)
                .unwrap()
                .with_server_single_channel_size(32)
                .with_reconnect_max_attempts(1)
                .with_connect_timeout_secs(3)
                .try_build()
                .unwrap();
            let mut client = LynnClient::new_with_config(cfg)
                .await
                .try_start()
                .await
                .expect("burst client connect");
            let tx = client.sender().expect("burst client sender");

            let mut expected_route1: BTreeMap<usize, Bytes> = BTreeMap::new();
            let mut expected_route2: BTreeMap<usize, Bytes> = BTreeMap::new();
            let mut send_list: Vec<(u16, Bytes)> = Vec::with_capacity(frames_per_client);

            for idx in 0..frames_per_client {
                let method_id = if idx % 3 == 0 { 2u16 } else { 1u16 };
                let payload = match idx % 4 {
                    0 if method_id == 1 => Bytes::new(),
                    0 => Bytes::from(format!("c{cid:02}-empty-{idx:02}")),
                    1 => {
                        let mut v = vec![((cid + idx) % 251) as u8; 128];
                        v[0] = cid as u8;
                        v[1] = idx as u8;
                        Bytes::from(v)
                    },
                    2 => {
                        let mut v = vec![((cid * 3 + idx) % 241) as u8; 1024];
                        v[0] = cid as u8;
                        v[1] = idx as u8;
                        Bytes::from(v)
                    },
                    _ => {
                        let mut v = vec![((cid * 7 + idx) % 239) as u8; 32 * 1024];
                        v[0] = cid as u8;
                        v[1] = idx as u8;
                        Bytes::from(v)
                    },
                };
                if method_id == 1 {
                    expected_route1.insert(idx, payload.clone());
                } else {
                    let mut ack = Vec::with_capacity(4 + payload.len());
                    ack.extend_from_slice(b"ack:");
                    ack.extend_from_slice(&payload);
                    expected_route2.insert(idx, Bytes::from(ack));
                }
                send_list.push((method_id, payload));
            }

            let sender_task = tokio::spawn(async move {
                for (method_id, payload) in send_list {
                    tx.send(
                        HandlerResult::new_with_send_to_server(method_id, payload)
                            .expect("payload fits protocol limit"),
                    )
                    .await
                    .expect("burst send failed");
                }
            });

            // Wait strategy preserves per-connection in-order replies for inline handlers.
            for idx in 0..frames_per_client {
                let mut resp = timeout(Duration::from_secs(10), client.get_receive_data())
                    .await
                    .expect("burst client receive timed out")
                    .expect("burst client closed early");
                let expected_method = if idx % 3 == 0 { 2u16 } else { 1u16 };
                assert_eq!(
                    resp.get_method_id(),
                    Some(expected_method),
                    "client {cid} frame {idx} method mismatch"
                );
                let expected_body = if expected_method == 1 {
                    expected_route1.remove(&idx).unwrap()
                } else {
                    expected_route2.remove(&idx).unwrap()
                };
                assert_eq!(
                    resp.payload_bytes(),
                    expected_body,
                    "client {cid} frame {idx} payload corruption"
                );
            }
            sender_task.await.expect("sender task panicked");
            assert!(expected_route1.is_empty());
            assert!(expected_route2.is_empty());
        }));
    }

    for join in joins {
        join.await.expect("burst client task panicked");
    }

    let expected_route2_total =
        client_count * (0..frames_per_client).filter(|i| i % 3 == 0).count();
    assert_eq!(
        route2_hits.load(Ordering::Relaxed),
        expected_route2_total,
        "AppState counter must match exact route 2 request count"
    );

    server_handle.abort();
    let _ = server_handle.await;
}

#[cfg(feature = "kcp")]
#[tokio::test]
async fn cross_transport_zero_copy_reply_and_try_start_consistency_over_kcp() {
    use lynn_tcp::lynn_kcp::KcpConfig;

    let server_cfg = LynnServerConfigBuilder::new()
        .with_addr("127.0.0.1:0")
        .unwrap()
        .with_kcp(KcpConfig::default())
        .try_build()
        .expect("KCP server config must validate");
    let server = LynnServer::new_with_config(server_cfg)
        .await
        .add_router(1, zero_copy_echo_handler)
        .add_router(3, send_to_one_handler);
    let (addr, server_handle) = spawn_server(server).await;

    let client_cfg = LynnClientConfigBuilder::new()
        .with_server_addr(addr)
        .unwrap()
        .with_kcp(KcpConfig::default())
        .with_reconnect_max_attempts(1)
        .with_connect_timeout_secs(3)
        .try_build()
        .expect("KCP client config must validate");
    let mut client = LynnClient::new_with_config(client_cfg)
        .await
        .try_start()
        .await
        .expect("KCP client try_start must succeed");
    let tx = client.sender().expect("KCP client sender");

    for (method_id, payload) in [
        (1u16, Bytes::new()),
        (1u16, Bytes::from_static(b"kcp-zero-copy-reply")),
        (3u16, Bytes::from(vec![0x5Au8; 8 * 1024])),
    ] {
        tx.send(HandlerResult::new_with_send_to_server(method_id, payload.clone()).unwrap())
            .await
            .unwrap();
        let mut resp = timeout(Duration::from_secs(3), client.get_receive_data())
            .await
            .expect("KCP echo timed out")
            .expect("KCP client closed");
        assert_eq!(resp.get_method_id(), Some(method_id));
        assert_eq!(resp.payload_bytes(), payload);
    }

    drop(client);
    timeout(Duration::from_secs(2), tx.closed())
        .await
        .expect("KCP sender must close on owner drop");
    server_handle.abort();
    let _ = server_handle.await;
}

#[cfg(feature = "spate-tls")]
#[tokio::test]
async fn cross_transport_zero_copy_reply_and_try_start_consistency_over_spate() {
    use lynn_tcp::{
        lynn_spate::SpateConfig,
        lynn_tls::{TlsClientConfig, TlsServerConfig},
    };

    let certs = certificates::Certificates::new();
    let server_cfg = LynnServerConfigBuilder::new()
        .with_addr("127.0.0.1:0")
        .unwrap()
        .with_spate(SpateConfig::default())
        .with_tls(TlsServerConfig::new(&certs.server_cert, &certs.server_key))
        .try_build()
        .expect("Spate-TLS server config must validate");
    let server = LynnServer::new_with_config(server_cfg)
        .await
        .add_router(1, zero_copy_echo_handler)
        .add_router(3, send_to_one_handler);
    let (addr, server_handle) = spawn_server(server).await;

    let client_cfg = LynnClientConfigBuilder::new()
        .with_server_addr(addr)
        .unwrap()
        .with_spate(SpateConfig::default())
        .with_tls(TlsClientConfig {
            ca_cert_path: Some(certs.ca.clone()),
            ..Default::default()
        })
        .with_reconnect_max_attempts(1)
        .with_connect_timeout_secs(3)
        .try_build()
        .expect("Spate-TLS client config must validate");
    let mut client = LynnClient::new_with_config(client_cfg)
        .await
        .try_start()
        .await
        .expect("Spate client try_start must succeed");
    let tx = client.sender().expect("Spate client sender");

    for (method_id, payload) in [
        (1u16, Bytes::new()),
        (1u16, Bytes::from_static(b"spate-zero-copy-reply")),
        (3u16, Bytes::from(vec![0xA5u8; 8 * 1024])),
    ] {
        tx.send(HandlerResult::new_with_send_to_server(method_id, payload.clone()).unwrap())
            .await
            .unwrap();
        let mut resp = timeout(Duration::from_secs(3), client.get_receive_data())
            .await
            .expect("Spate echo timed out")
            .expect("Spate client closed");
        assert_eq!(resp.get_method_id(), Some(method_id));
        assert_eq!(resp.payload_bytes(), payload);
    }

    drop(client);
    timeout(Duration::from_secs(2), tx.closed())
        .await
        .expect("Spate sender must close on owner drop");
    server_handle.abort();
    let _ = server_handle.await;
}
