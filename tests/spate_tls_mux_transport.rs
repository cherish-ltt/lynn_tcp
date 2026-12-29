#![cfg(all(feature = "server", feature = "client", feature = "spate-tls"))]

use std::{
    net::SocketAddr,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use lynn_tcp::{
    lynn_client::{ConnectionState, LynnClient, LynnClientConfigBuilder},
    lynn_metrics::METRICS,
    lynn_middleware::RequestContext,
    lynn_server::{
        BroadcastHandle, LynnServer, LynnServerConfigBuilder, SessionHandle, SessionSendOutcome,
        ShutdownOutcome,
    },
    lynn_spate::SpateConfig,
    lynn_state::AppState,
    lynn_tcp_dependents::{HandlerResult, InputBufVO, InputBufVOTrait},
    lynn_tls::{TlsClientConfigBuilder, TlsServerConfig},
};
use tokio::{
    net::UdpSocket,
    sync::oneshot,
    task::JoinHandle,
    time::{Instant, sleep, timeout},
};

#[path = "support/tls_certificates.rs"]
mod certificates;
use certificates::Certificates;

#[path = "support/delay_relay.rs"]
mod delay_relay;

static METRICS_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

const CUSTOM_HEADER: u16 = 0x3141;
const CUSTOM_TAIL: u16 = 0x5926;

fn mux_spate_config() -> SpateConfig {
    let mut config = SpateConfig::default();
    config.endpoint.max_concurrent_streams = 8;
    config.endpoint.ack_delay = Duration::from_millis(1);
    config.endpoint.idle_timeout = Some(Duration::from_secs(2));
    config.flush_timeout = Some(Duration::from_secs(2));
    // Route method 0 to stream 12 to prove heartbeat (constructor_id=2, method_id=0)
    // still stays on default stream 0.
    config
        .with_stream_route(0, 12)
        .with_stream_route(2, 4)
        .with_stream_route(3, 8)
}

#[derive(Clone)]
struct SharedState {
    calls: Arc<AtomicUsize>,
    saved_session: Arc<Mutex<Option<SessionHandle>>>,
}

async fn route_echo(
    mut input: InputBufVO,
    request: RequestContext,
    state: AppState<SharedState>,
) -> HandlerResult {
    state.calls.fetch_add(1, Ordering::SeqCst);
    let mut guard = state.saved_session.lock().unwrap();
    if guard.is_none() {
        *guard = Some(request.session().clone());
    }
    let method = input.get_method_id().unwrap_or(1);
    HandlerResult::new_with_send(
        method,
        input.get_all_bytes().into(),
        vec![request.peer_addr()],
    )
    .unwrap()
}

async fn start_mux_server(
    addr: &str,
    spate: SpateConfig,
    tls: TlsServerConfig,
    marks: Option<(&'static u16, &'static u16)>,
    state: SharedState,
) -> (
    SocketAddr,
    BroadcastHandle,
    oneshot::Sender<()>,
    JoinHandle<lynn_tcp::Result<ShutdownOutcome>>,
) {
    let mut builder = LynnServerConfigBuilder::new()
        .with_addr(addr)
        .unwrap()
        .with_spate(spate)
        .with_tls(tls)
        .with_server_max_taskpool_size(&4)
        .with_server_max_connections(Some(&8))
        .with_connection_rate_limit(&0)
        .with_max_connections_per_ip(&0);
    if let Some((h, t)) = marks {
        builder = builder
            .with_message_header_mark(h)
            .with_message_tail_mark(t);
    }
    let server = LynnServer::new_with_config(builder.build())
        .await
        .with_state(state)
        .add_router(1, route_echo)
        .add_router(2, route_echo)
        .add_router(3, route_echo);
    let ready = server.startup_handle();
    let broadcast = server.broadcast_handle();
    let (stop_tx, stop_rx) = oneshot::channel();
    let task = tokio::spawn(server.start_with_shutdown(
        async move {
            let _ = stop_rx.await;
        },
        Duration::from_secs(5),
    ));
    let bound = timeout(Duration::from_secs(5), ready.wait())
        .await
        .unwrap()
        .unwrap();
    (bound, broadcast, stop_tx, task)
}

#[tokio::test]
async fn multi_stream_tls_routes_custom_marks_state_broadcast_large_frame_session_and_metrics() {
    let _guard = METRICS_LOCK.lock().await;
    let certs = Certificates::new();
    let state = SharedState {
        calls: Arc::new(AtomicUsize::new(0)),
        saved_session: Arc::new(Mutex::new(None)),
    };
    let spate = mux_spate_config();
    let tls = TlsServerConfig::new(certs.server_cert.clone(), certs.server_key.clone());

    static HEADER: u16 = CUSTOM_HEADER;
    static TAIL: u16 = CUSTOM_TAIL;
    static HEARTBEAT_SECS: u64 = 60;
    let (addr, broadcast, stop_tx, server_task) = start_mux_server(
        "127.0.0.1:0",
        spate.clone(),
        tls,
        Some((&HEADER, &TAIL)),
        state.clone(),
    )
    .await;

    let client_cfg = LynnClientConfigBuilder::new()
        .with_server_addr(addr)
        .unwrap()
        .with_spate(spate)
        .with_tls(
            TlsClientConfigBuilder::new()
                .with_ca_cert_path(certs.ca.clone())
                .build(),
        )
        .with_message_header_mark(&HEADER)
        .with_message_tail_mark(&TAIL)
        .with_server_check_heart_interval(&HEARTBEAT_SECS)
        .with_reconnect_max_attempts(&1)
        .build();
    let warmup_messages = METRICS.messages.received_total.get();
    let mut client = LynnClient::new_with_config(client_cfg).await.start().await;
    assert!(client.is_connected());

    // Warmup request + wait for the immediate initial client heartbeat so exact metric deltas stay clean.
    client
        .send_data(HandlerResult::new_with_send_to_server(1, b"warmup".as_slice().into()).unwrap())
        .await
        .unwrap();
    let _ = timeout(Duration::from_secs(5), client.get_receive_data())
        .await
        .unwrap()
        .unwrap();
    timeout(Duration::from_secs(3), async {
        while METRICS.messages.received_total.get() < warmup_messages + 2.0 {
            sleep(Duration::from_millis(1)).await;
        }
    })
    .await
    .unwrap();
    let calls_before = state.calls.load(Ordering::SeqCst);

    // Measure exact plaintext metrics across multiple encrypted streams (empty + small + near-10 MiB).
    let rx_before = METRICS.network.bytes_received_total.get();
    let tx_before = METRICS.network.bytes_sent_total.get();
    let msgs_sent_before = METRICS.messages.sent_total.get();

    let empty = Vec::<u8>::new();
    let small_m1 = b"stream-default-route-1".to_vec();
    let small_m2 = b"stream-2-routed".to_vec();
    let large_m3 = vec![0xABu8; 10 * 1024 * 1024 - 5];

    for (method, payload) in [
        (1u16, empty.clone()),
        (1, small_m1.clone()),
        (2, small_m2.clone()),
        (3, large_m3.clone()),
    ] {
        client
            .send_data(HandlerResult::new_with_send_to_server(method, payload.into()).unwrap())
            .await
            .unwrap();
    }

    let mut received = Vec::new();
    for _ in 0..4 {
        let mut frame = timeout(Duration::from_secs(10), client.get_receive_data())
            .await
            .unwrap()
            .unwrap();
        let method = frame.get_method_id().unwrap();
        received.push((method, frame.get_all_bytes().to_vec()));
    }
    assert_eq!(state.calls.load(Ordering::SeqCst) - calls_before, 4);
    assert!(received.contains(&(1, empty.clone())));
    assert!(received.contains(&(1, small_m1.clone())));
    assert!(received.contains(&(2, small_m2.clone())));
    assert!(received.contains(&(3, large_m3.clone())));

    // Plaintext frame bytes = sum(payload.len() + 15) across all 4 frames.
    let expected_bytes: usize = [0, small_m1.len(), small_m2.len(), large_m3.len()]
        .into_iter()
        .map(|len| len + 15)
        .sum();
    assert_eq!(
        METRICS.network.bytes_received_total.get() - rx_before,
        expected_bytes as f64
    );
    assert_eq!(
        METRICS.network.bytes_sent_total.get() - tx_before,
        expected_bytes as f64
    );
    assert_eq!(METRICS.messages.sent_total.get() - msgs_sent_before, 4.0);

    // Broadcast delivery over multi-stream TLS.
    let delivered = broadcast
        .broadcast_wait(
            2,
            b"broadcast-mux".as_slice().into(),
            Duration::from_secs(5),
        )
        .await
        .unwrap();
    assert_eq!(delivered.enqueued, 1);
    let mut bcast_frame = timeout(Duration::from_secs(5), client.get_receive_data())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(bcast_frame.get_method_id().unwrap(), 2);
    assert_eq!(bcast_frame.get_all_bytes().as_ref(), b"broadcast-mux");

    // SessionHandle private push & close observation.
    let session = state.saved_session.lock().unwrap().take().unwrap();
    let observer = session.observer();
    assert!(!observer.is_closed());
    let push_outcome = session
        .try_send(3, b"private-push-s3".as_slice().into())
        .unwrap();
    assert_eq!(push_outcome, SessionSendOutcome::Enqueued);
    let mut push_frame = timeout(Duration::from_secs(5), client.get_receive_data())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(push_frame.get_method_id().unwrap(), 3);
    assert_eq!(push_frame.get_all_bytes().as_ref(), b"private-push-s3");

    drop(client);
    timeout(Duration::from_secs(5), observer.closed())
        .await
        .unwrap();
    assert!(observer.is_closed());

    let _ = stop_tx.send(());
    let outcome = timeout(Duration::from_secs(5), server_task)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(outcome, ShutdownOutcome::Drained);
}

#[tokio::test]
async fn mtls_intermediate_chain_ipv6_and_negative_auth() {
    let _guard = METRICS_LOCK.lock().await;
    let certs = Certificates::with_intermediate();
    let other_certs = Certificates::new();
    let spate = mux_spate_config();
    let state = SharedState {
        calls: Arc::new(AtomicUsize::new(0)),
        saved_session: Arc::new(Mutex::new(None)),
    };
    let tls = TlsServerConfig::new(certs.server_cert.clone(), certs.server_key.clone())
        .with_client_ca(certs.ca.clone());

    let (addr, _broadcast, stop_tx, server_task) =
        start_mux_server("[::1]:0", spate.clone(), tls, None, state.clone()).await;

    static ATTEMPTS: usize = 1;
    static TIMEOUT: u64 = 3;
    // 1) Valid mTLS over IPv6 with intermediate chain succeeds.
    let valid_client_cfg = LynnClientConfigBuilder::new()
        .with_server_addr(addr)
        .unwrap()
        .with_spate(spate.clone())
        .with_tls(
            TlsClientConfigBuilder::new()
                .with_ca_cert_path(certs.ca.clone())
                .with_client_auth(certs.client_cert.clone(), certs.client_key.clone())
                .build(),
        )
        .with_connect_timeout_secs(&TIMEOUT)
        .with_reconnect_max_attempts(&ATTEMPTS)
        .build();
    let mut client = LynnClient::new_with_config(valid_client_cfg)
        .await
        .start()
        .await;
    assert!(client.is_connected());
    client
        .send_data(
            HandlerResult::new_with_send_to_server(2, b"ipv6-mtls".as_slice().into()).unwrap(),
        )
        .await
        .unwrap();
    let resp = timeout(Duration::from_secs(5), client.get_receive_data())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(resp.get_all_bytes().as_ref(), b"ipv6-mtls");
    let observer = state
        .saved_session
        .lock()
        .unwrap()
        .take()
        .unwrap()
        .observer();
    drop(client);
    timeout(Duration::from_secs(5), observer.closed())
        .await
        .unwrap();

    // 2) Missing client certificate fails mTLS and never reaches handler.
    let calls_before = state.calls.load(Ordering::SeqCst);
    let no_auth_cfg = LynnClientConfigBuilder::new()
        .with_server_addr(addr)
        .unwrap()
        .with_spate(spate.clone())
        .with_tls(
            TlsClientConfigBuilder::new()
                .with_ca_cert_path(certs.ca.clone())
                .build(),
        )
        .with_connect_timeout_secs(&TIMEOUT)
        .with_reconnect_max_attempts(&ATTEMPTS)
        .build();
    let bad_client = LynnClient::new_with_config(no_auth_cfg).await.start().await;
    assert!(!bad_client.is_connected());

    // 3) Wrong CA fails.
    let wrong_ca_cfg = LynnClientConfigBuilder::new()
        .with_server_addr(addr)
        .unwrap()
        .with_spate(spate.clone())
        .with_tls(
            TlsClientConfigBuilder::new()
                .with_ca_cert_path(other_certs.ca.clone())
                .with_client_auth(certs.client_cert.clone(), certs.client_key.clone())
                .build(),
        )
        .with_connect_timeout_secs(&TIMEOUT)
        .with_reconnect_max_attempts(&ATTEMPTS)
        .build();
    let bad_ca_client = LynnClient::new_with_config(wrong_ca_cfg)
        .await
        .start()
        .await;
    assert!(!bad_ca_client.is_connected());

    // 4) Wrong server_name fails.
    let wrong_name_cfg = LynnClientConfigBuilder::new()
        .with_server_addr(addr)
        .unwrap()
        .with_spate(spate.clone())
        .with_tls(
            TlsClientConfigBuilder::new()
                .with_ca_cert_path(certs.ca.clone())
                .with_server_name("wrong.example.test")
                .with_client_auth(certs.client_cert.clone(), certs.client_key.clone())
                .build(),
        )
        .with_connect_timeout_secs(&TIMEOUT)
        .with_reconnect_max_attempts(&ATTEMPTS)
        .build();
    let bad_name_client = LynnClient::new_with_config(wrong_name_cfg)
        .await
        .start()
        .await;
    assert!(!bad_name_client.is_connected());

    // 5) Missing intermediate in client cert fails mTLS.
    let leaf_only_cfg = LynnClientConfigBuilder::new()
        .with_server_addr(addr)
        .unwrap()
        .with_spate(spate.clone())
        .with_tls(
            TlsClientConfigBuilder::new()
                .with_ca_cert_path(certs.ca.clone())
                .with_client_auth(certs.client_leaf.clone(), certs.client_key.clone())
                .build(),
        )
        .with_connect_timeout_secs(&TIMEOUT)
        .with_reconnect_max_attempts(&ATTEMPTS)
        .build();
    let bad_leaf_client = LynnClient::new_with_config(leaf_only_cfg)
        .await
        .start()
        .await;
    assert!(!bad_leaf_client.is_connected());
    assert_eq!(state.calls.load(Ordering::SeqCst), calls_before);

    let _ = stop_tx.send(());
    let outcome = timeout(Duration::from_secs(8), server_task)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(outcome, ShutdownOutcome::Drained);

    // 6) Server presenting leaf-only or expired cert is rejected by client.
    for bad_server_cert in [certs.server_leaf.clone(), certs.expired_cert.clone()] {
        let bad_state = SharedState {
            calls: Arc::new(AtomicUsize::new(0)),
            saved_session: Arc::new(Mutex::new(None)),
        };
        let (bad_addr, _b, bad_stop, bad_task) = start_mux_server(
            "127.0.0.1:0",
            spate.clone(),
            TlsServerConfig::new(bad_server_cert, certs.server_key.clone()),
            None,
            bad_state.clone(),
        )
        .await;
        let cfg = LynnClientConfigBuilder::new()
            .with_server_addr(bad_addr)
            .unwrap()
            .with_spate(spate.clone())
            .with_tls(
                TlsClientConfigBuilder::new()
                    .with_ca_cert_path(certs.ca.clone())
                    .build(),
            )
            .with_connect_timeout_secs(&TIMEOUT)
            .with_reconnect_max_attempts(&ATTEMPTS)
            .build();
        let c = LynnClient::new_with_config(cfg).await.start().await;
        assert!(!c.is_connected());
        assert_eq!(bad_state.calls.load(Ordering::SeqCst), 0);
        let _ = bad_stop.send(());
        let _ = timeout(Duration::from_secs(8), bad_task).await;
    }
}

#[tokio::test]
async fn lossy_reordering_relay_and_delayed_pipelined_flush_succeed() {
    let _guard = METRICS_LOCK.lock().await;
    let certs = Certificates::new();
    let spate = mux_spate_config();
    let state = SharedState {
        calls: Arc::new(AtomicUsize::new(0)),
        saved_session: Arc::new(Mutex::new(None)),
    };
    let tls = TlsServerConfig::new(certs.server_cert.clone(), certs.server_key.clone());
    let (server_addr, _broadcast, stop_tx, server_task) =
        start_mux_server("127.0.0.1:0", spate.clone(), tls, None, state.clone()).await;

    // 1) Deterministic loss + duplication + reordering relay during multi-stream TLS handshake & data.
    let relay = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let relay_addr = relay.local_addr().unwrap();
    let relay_task = tokio::spawn(async move {
        let mut client = None;
        let mut buf = [0u8; 65536];
        let mut seq = 0usize;
        let mut held: Option<(Vec<u8>, SocketAddr)> = None;
        loop {
            let Ok((n, src)) = relay.recv_from(&mut buf).await else {
                break;
            };
            let dst = if src == server_addr {
                match client {
                    Some(c) => c,
                    None => continue,
                }
            } else {
                client = Some(src);
                server_addr
            };
            seq += 1;
            let packet = buf[..n].to_vec();
            if seq % 11 == 0 {
                continue;
            }
            if seq % 5 == 0 && held.is_none() {
                held = Some((packet, dst));
                continue;
            }
            let _ = relay.send_to(&packet, dst).await;
            if seq % 7 == 0 {
                let _ = relay.send_to(&packet, dst).await;
            }
            if let Some((prev, prev_dst)) = held.take() {
                let _ = relay.send_to(&prev, prev_dst).await;
            }
        }
    });

    static CONNECT_TIMEOUT: u64 = 10;
    let client_cfg = LynnClientConfigBuilder::new()
        .with_server_addr(relay_addr)
        .unwrap()
        .with_spate(spate.clone())
        .with_tls(
            TlsClientConfigBuilder::new()
                .with_ca_cert_path(certs.ca.clone())
                .build(),
        )
        .with_connect_timeout_secs(&CONNECT_TIMEOUT)
        .with_reconnect_max_attempts(&1)
        .build();
    let mut client = LynnClient::new_with_config(client_cfg).await.start().await;
    assert!(client.is_connected());
    for method in [1u16, 2, 3] {
        let payload = format!("lossy-m{method}");
        client
            .send_data(
                HandlerResult::new_with_send_to_server(method, payload.into_bytes().into())
                    .unwrap(),
            )
            .await
            .unwrap();
    }
    for _ in 0..3 {
        let resp = timeout(Duration::from_secs(10), client.get_receive_data())
            .await
            .unwrap()
            .unwrap();
        assert!(resp.get_all_bytes().starts_with(b"lossy-m"));
    }
    let first_observer = state
        .saved_session
        .lock()
        .unwrap()
        .take()
        .unwrap()
        .observer();
    drop(client);
    relay_task.abort();
    let _ = relay_task.await;
    timeout(Duration::from_secs(5), first_observer.closed())
        .await
        .unwrap();

    // 2) Delayed link: 8 cross-stream small frames must NOT take 8 * RTT (~1.28s), proving
    //    buffered flush does not invoke per-frame Connection::flush().
    let one_way = Duration::from_millis(80);
    let (delay_addr, delay_task) = delay_relay::start(server_addr, one_way).await;
    let delayed_cfg = LynnClientConfigBuilder::new()
        .with_server_addr(delay_addr)
        .unwrap()
        .with_spate(spate)
        .with_tls(
            TlsClientConfigBuilder::new()
                .with_ca_cert_path(certs.ca.clone())
                .build(),
        )
        .with_connect_timeout_secs(&CONNECT_TIMEOUT)
        .with_reconnect_max_attempts(&1)
        .build();
    let mut delayed_client = LynnClient::new_with_config(delayed_cfg).await.start().await;
    assert!(delayed_client.is_connected());

    let start = Instant::now();
    for i in 0..8u16 {
        let method = (i % 3) + 1;
        delayed_client
            .send_data(
                HandlerResult::new_with_send_to_server(method, format!("pipe-{i}").into()).unwrap(),
            )
            .await
            .unwrap();
    }
    for _ in 0..8 {
        let _ = timeout(Duration::from_secs(5), delayed_client.get_receive_data())
            .await
            .unwrap()
            .unwrap();
    }
    let elapsed = start.elapsed();
    assert!(
        elapsed < Duration::from_millis(900),
        "cross-stream pipelined flush took {elapsed:?}, expected < 900ms (non-N*RTT)"
    );

    let _ = stop_tx.send(());
    let outcome = timeout(Duration::from_secs(8), server_task)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(outcome, ShutdownOutcome::Drained);

    drop(delayed_client);
    delay_task.abort();
    let _ = delay_task.await;
}

#[tokio::test]
async fn client_state_generations_reconnect_and_server_drain_cancels_half_handshake() {
    let _guard = METRICS_LOCK.lock().await;
    let certs = Certificates::new();
    let spate = mux_spate_config();
    let state = SharedState {
        calls: Arc::new(AtomicUsize::new(0)),
        saved_session: Arc::new(Mutex::new(None)),
    };
    let tls = TlsServerConfig::new(certs.server_cert.clone(), certs.server_key.clone());
    let (addr, _broadcast, stop_tx, server_task) =
        start_mux_server("127.0.0.1:0", spate.clone(), tls, None, state).await;

    static RETRIES: usize = 2;
    static INTERVAL: u64 = 0;
    static CONNECT_TIMEOUT: u64 = 1;
    let client_cfg = LynnClientConfigBuilder::new()
        .with_server_addr(addr)
        .unwrap()
        .with_spate(spate.clone())
        .with_tls(
            TlsClientConfigBuilder::new()
                .with_ca_cert_path(certs.ca.clone())
                .build(),
        )
        .with_reconnect_max_attempts(&RETRIES)
        .with_reconnect_interval_secs(&INTERVAL)
        .with_connect_timeout_secs(&CONNECT_TIMEOUT)
        .build();
    let client = LynnClient::new_with_config(client_cfg).await.start().await;
    assert!(client.is_connected());
    let mut state_rx = client.subscribe_connection_state().unwrap();
    assert_eq!(
        *state_rx.borrow(),
        ConnectionState::Connected { generation: 1 }
    );

    // Start an incomplete half-handshake peer (completes QUIC TLS with the test CA,
    // opens only stream 0, and stalls before sending HELLO).
    let stall_ep_cfg = spate
        .endpoint
        .clone()
        .with_server_name("127.0.0.1")
        .with_client_root_certs_der(&[spate_udp::CertificateDer::from(certs.ca_der.clone())])
        .unwrap();
    let stall_ep = spate_udp::Endpoint::bind_with_config("127.0.0.1:0", stall_ep_cfg)
        .await
        .unwrap();
    let stall_conn = stall_ep.connect(addr, 12345).await.unwrap();
    let _stall_s1 = stall_conn.open_stream(0).await.unwrap();
    sleep(Duration::from_millis(50)).await;

    // Server drain must cancel the pending half-handshake and cleanly close the live mux session.
    let _ = stop_tx.send(());
    let outcome = timeout(Duration::from_secs(5), server_task)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(outcome, ShutdownOutcome::Drained);

    // Client transitions through Reconnecting and eventually Stopped after retries exhaust.
    timeout(Duration::from_secs(6), async {
        loop {
            if matches!(
                *state_rx.borrow(),
                ConnectionState::Stopped { generation: 1 }
            ) {
                break;
            }
            if state_rx.changed().await.is_err() {
                break;
            }
        }
    })
    .await
    .unwrap();
    assert_eq!(
        *state_rx.borrow(),
        ConnectionState::Stopped { generation: 1 }
    );
    assert!(!client.is_connected());
    drop(stall_conn);
    drop(stall_ep);
}
