#![cfg(all(feature = "server", feature = "client", feature = "spate"))]

use std::{net::SocketAddr, time::Duration};

use lynn_tcp::{
    lynn_client::{ConnectionState, LynnClient, LynnClientConfigBuilder},
    lynn_metrics::METRICS,
    lynn_server::{LynnServer, LynnServerConfigBuilder},
    lynn_spate::SpateConfig,
    lynn_state::AppState,
    lynn_tcp_dependents::{HandlerResult, InputBufVO, InputBufVOTrait},
};
use tokio::{
    task::JoinHandle,
    time::{sleep, timeout},
};

static LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[path = "support/delay_relay.rs"]
mod delay_relay;

async fn echo(input: InputBufVO, state: AppState<u8>) -> HandlerResult {
    assert_eq!(*state, 17);
    HandlerResult::new_with_send(
        1,
        input.get_all_bytes().into(),
        vec![input.get_input_addr().unwrap()],
    )
    .unwrap()
}

fn spate_config(idle_timeout: Duration, flush_timeout: Duration) -> SpateConfig {
    let mut config = SpateConfig::default();
    config.endpoint.ack_delay = Duration::from_millis(1);
    config.endpoint.idle_timeout = Some(idle_timeout);
    config.flush_timeout = Some(flush_timeout);
    config
}

async fn start_server(
    config: LynnServerConfigBuilder<'static>,
) -> (SocketAddr, JoinHandle<lynn_tcp::Result<()>>) {
    start_server_with(
        config,
        spate_config(Duration::from_secs(5), Duration::from_secs(5)),
    )
    .await
}

async fn start_server_with(
    config: LynnServerConfigBuilder<'static>,
    spate: SpateConfig,
) -> (SocketAddr, JoinHandle<lynn_tcp::Result<()>>) {
    let probe = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    let addr = probe.local_addr().unwrap();
    drop(probe);
    let config = config
        .with_addr(addr)
        .unwrap()
        .with_spate(spate)
        .with_server_max_taskpool_size(&64)
        .with_server_check_heart_interval(&1)
        .with_server_check_heart_timeout_time(&4)
        .with_connection_rate_limit(&0)
        .with_max_connections_per_ip(&0)
        .build();
    let server = tokio::spawn(
        LynnServer::new_with_config(config)
            .await
            .with_state(17u8)
            .add_router(1, echo)
            .add_router(2, echo)
            .start(),
    );
    sleep(Duration::from_millis(20)).await;
    assert!(!server.is_finished(), "server failed before client startup");
    (addr, server)
}

async fn client_with(addr: SocketAddr, spate: SpateConfig) -> LynnClient<'static> {
    let config = LynnClientConfigBuilder::new()
        .with_server_addr(addr)
        .unwrap()
        .with_spate(spate)
        .with_server_check_heart_interval(&1)
        .with_reconnect_max_attempts(&1)
        .with_connect_timeout_secs(&2)
        .build();
    timeout(
        Duration::from_secs(4),
        LynnClient::new_with_config(config).await.start(),
    )
    .await
    .unwrap()
}

async fn client_with_timeout(
    addr: SocketAddr,
    spate: SpateConfig,
    connect_timeout_secs: &'static u64,
) -> LynnClient<'static> {
    let config = LynnClientConfigBuilder::new()
        .with_server_addr(addr)
        .unwrap()
        .with_spate(spate)
        .with_server_check_heart_interval(&1)
        .with_reconnect_max_attempts(&1)
        .with_connect_timeout_secs(connect_timeout_secs)
        .build();
    timeout(
        Duration::from_secs(*connect_timeout_secs + 2),
        LynnClient::new_with_config(config).await.start(),
    )
    .await
    .unwrap()
}

async fn client(addr: SocketAddr) -> LynnClient<'static> {
    client_with(
        addr,
        spate_config(Duration::from_secs(5), Duration::from_secs(5)),
    )
    .await
}

async fn exchange(client: &mut LynnClient<'_>, method: u16, payload: Vec<u8>) {
    client
        .send_data(HandlerResult::new_with_send_to_server(method, payload.clone().into()).unwrap())
        .await
        .unwrap();
    let reply = timeout(Duration::from_secs(30), client.get_receive_data())
        .await
        .expect("Spate response timed out")
        .unwrap();
    assert_eq!(reply.get_all_bytes().as_ref(), payload.as_slice());
}

async fn inactive() {
    timeout(Duration::from_secs(8), async {
        while METRICS.connections.active.get() != 0.0 {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn routes_state_empty_large_frames_and_multiple_clients_are_isolated() {
    let _lock = LOCK.lock().await;
    let (addr, server) = start_server(LynnServerConfigBuilder::new()).await;
    let mut a = client(addr).await;
    let mut b = client(addr).await;
    assert!(a.is_connected() && b.is_connected());
    for size in [
        0,
        1,
        1371,
        16384,
        300_000,
        1024 * 1024,
        10 * 1024 * 1024 - 5,
    ] {
        exchange(&mut a, 1, vec![0x51; size]).await;
        exchange(&mut b, 2, vec![0x62; 13]).await;
    }
    assert_eq!(METRICS.connections.active.get(), 2.0);
    drop(a);
    exchange(&mut b, 1, b"survivor".to_vec()).await;
    drop(b);
    inactive().await;
    server.abort();
    let _ = server.await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn owner_drop_releases_udp_listener_and_sessions_even_with_cloned_sender() {
    let _lock = LOCK.lock().await;
    let (addr, server) = start_server(LynnServerConfigBuilder::new()).await;
    let mut peer = client(addr).await;
    assert!(peer.is_connected());
    exchange(&mut peer, 1, b"before drop".to_vec()).await;
    let sender = peer.get_sender().await.unwrap();
    drop(peer);
    timeout(Duration::from_secs(1), sender.closed())
        .await
        .unwrap();
    server.abort();
    let _ = server.await;
    inactive().await;
    timeout(Duration::from_secs(2), async {
        loop {
            if let Ok(socket) = tokio::net::UdpSocket::bind(addr).await {
                drop(socket);
                break;
            }
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn connection_limit_is_reclaimed_after_idle_and_unreachable_peer_is_not_connected() {
    let _lock = LOCK.lock().await;
    let (addr, server) = start_server_with(
        LynnServerConfigBuilder::new().with_server_max_connections(Some(&1)),
        spate_config(Duration::from_secs(2), Duration::from_secs(5)),
    )
    .await;
    let mut first = client(addr).await;
    assert!(first.is_connected());
    exchange(&mut first, 1, b"first".to_vec()).await;
    let rejected = client(addr).await;
    assert!(!rejected.is_connected());
    drop(first);
    drop(rejected);
    inactive().await;
    let mut next = client(addr).await;
    assert!(next.is_connected());
    exchange(&mut next, 1, b"replacement".to_vec()).await;
    drop(next);
    server.abort();
    let _ = server.await;
    inactive().await;
    assert!(!client(addr).await.is_connected());
}

#[tokio::test]
async fn invalid_config_and_udp_bind_errors_are_explicit() {
    let _lock = LOCK.lock().await;
    let occupied = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let config = LynnServerConfigBuilder::new()
        .with_addr(occupied.local_addr().unwrap())
        .unwrap()
        .with_spate(spate_config(Duration::from_secs(5), Duration::from_secs(5)))
        .build();
    assert!(
        matches!(LynnServer::new_with_config(config).await.start().await, Err(lynn_tcp::LynnError::Io(e)) if e.kind() == std::io::ErrorKind::AddrInUse)
    );
    let invalid = SpateConfig {
        handshake_timeout_secs: 0,
        ..SpateConfig::default()
    };
    let config = LynnServerConfigBuilder::new()
        .with_addr("127.0.0.1:0")
        .unwrap()
        .with_spate(invalid.clone())
        .build();
    assert!(matches!(
        LynnServer::new_with_config(config).await.start().await,
        Err(lynn_tcp::LynnError::Config(_))
    ));
    let config = LynnClientConfigBuilder::new()
        .with_server_addr("127.0.0.1:9177")
        .unwrap()
        .with_spate(invalid.clone())
        .with_reconnect_max_attempts(&1)
        .build();
    assert!(
        !LynnClient::new_with_config(config)
            .await
            .start()
            .await
            .is_connected()
    );
    let mut invalid_endpoint = SpateConfig::default();
    invalid_endpoint.endpoint.max_connections = 0;
    let config = LynnServerConfigBuilder::new()
        .with_addr("127.0.0.1:0")
        .unwrap()
        .with_spate(invalid_endpoint)
        .build();
    assert!(matches!(
        LynnServer::new_with_config(config).await.start().await,
        Err(lynn_tcp::LynnError::Config(_))
    ));

    #[cfg(feature = "kcp")]
    {
        let config = LynnServerConfigBuilder::new()
            .with_addr("127.0.0.1:0")
            .unwrap()
            .with_spate(spate_config(Duration::from_secs(5), Duration::from_secs(5)))
            .with_kcp(lynn_tcp::lynn_kcp::KcpConfig::default())
            .build();
        let error = LynnServer::new_with_config(config)
            .await
            .start()
            .await
            .unwrap_err();
        assert!(
            matches!(&error, lynn_tcp::LynnError::Config(message) if message == "Spate cannot be combined with KCP")
        );
        let config = LynnClientConfigBuilder::new()
            .with_server_addr("127.0.0.1:9177")
            .unwrap()
            .with_spate(spate_config(Duration::from_secs(5), Duration::from_secs(5)))
            .with_kcp(lynn_tcp::lynn_kcp::KcpConfig::default())
            .with_reconnect_max_attempts(&1)
            .build();
        assert!(
            !LynnClient::new_with_config(config)
                .await
                .start()
                .await
                .is_connected()
        );
    }

    #[cfg(all(feature = "tls", not(feature = "spate-tls")))]
    {
        let config = LynnServerConfigBuilder::new()
            .with_addr("127.0.0.1:0")
            .unwrap()
            .with_spate(spate_config(Duration::from_secs(5), Duration::from_secs(5)))
            .with_tls_cert_paths("absent-cert", "absent-key")
            .build();
        let error = LynnServer::new_with_config(config)
            .await
            .start()
            .await
            .unwrap_err();
        assert!(
            matches!(&error, lynn_tcp::LynnError::Config(message) if message == "Spate cannot be combined with TLS")
        );
        let config = LynnClientConfigBuilder::new()
            .with_server_addr("127.0.0.1:9177")
            .unwrap()
            .with_spate(spate_config(Duration::from_secs(5), Duration::from_secs(5)))
            .with_tls(lynn_tcp::lynn_tls::TlsClientConfig::default())
            .with_reconnect_max_attempts(&1)
            .build();
        assert!(
            !LynnClient::new_with_config(config)
                .await
                .start()
                .await
                .is_connected()
        );
    }

    #[cfg(all(feature = "kcp", feature = "tls"))]
    {
        let config = LynnServerConfigBuilder::new()
            .with_addr("127.0.0.1:0")
            .unwrap()
            .with_spate(spate_config(Duration::from_secs(5), Duration::from_secs(5)))
            .with_kcp(lynn_tcp::lynn_kcp::KcpConfig::default())
            .with_tls_cert_paths("absent-cert", "absent-key")
            .build();
        assert!(matches!(
            LynnServer::new_with_config(config).await.start().await,
            Err(lynn_tcp::LynnError::Config(_))
        ));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn malformed_framework_input_releases_session_and_allows_next_connection() {
    let _lock = LOCK.lock().await;
    let (addr, server) =
        start_server(LynnServerConfigBuilder::new().with_server_max_connections(Some(&1))).await;
    let closed = METRICS.connections.closed_total.get();
    let received = METRICS.messages.received_total.get();
    let config = LynnClientConfigBuilder::new()
        .with_server_addr(addr)
        .unwrap()
        .with_spate(spate_config(Duration::from_secs(5), Duration::from_secs(5)))
        .with_message_header_mark(&0)
        .with_reconnect_interval_secs(&60)
        .build();
    let peer = LynnClient::new_with_config(config).await.start().await;
    timeout(Duration::from_secs(3), async {
        while METRICS.connections.closed_total.get() == closed {
            sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("malformed heartbeat frame must close without waiting for Spate idle timeout");
    assert_eq!(METRICS.messages.received_total.get(), received);
    drop(peer);
    let mut next = timeout(Duration::from_secs(8), async {
        loop {
            let candidate = client(addr).await;
            if candidate.is_connected() {
                return candidate;
            }
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    assert!(next.is_connected());
    exchange(&mut next, 1, b"after protocol error".to_vec()).await;
    drop(next);
    server.abort();
    let _ = server.await;
    inactive().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn deterministic_udp_loss_duplication_delay_and_reordering_preserve_data() {
    let _lock = LOCK.lock().await;
    let (addr, server) = start_server(LynnServerConfigBuilder::new()).await;
    let relay = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let relay_addr = relay.local_addr().unwrap();
    let proxy = tokio::spawn(async move {
        let mut client = None;
        let mut bytes = [0; 65536];
        let mut count = 0;
        let mut delayed: Vec<(Vec<u8>, SocketAddr)> = Vec::new();
        let mut tick = tokio::time::interval(Duration::from_millis(3));
        loop {
            tokio::select! {
                _ = tick.tick() => {
                    for (packet, target) in delayed.drain(..).rev() {
                        relay.send_to(&packet, target).await.unwrap();
                    }
                },
                result = relay.recv_from(&mut bytes) => {
                    let (n, source) = result.unwrap();
                    let target = if source == addr { client.unwrap() } else { client = Some(source); addr };
                    count += 1;
                    if count % 13 == 0 { continue; }
                    if count % 5 == 0 {
                        assert!(delayed.len() < 512);
                        delayed.push((bytes[..n].to_vec(), target));
                    } else {
                        relay.send_to(&bytes[..n], target).await.unwrap();
                    }
                    if count % 11 == 0 {
                        relay.send_to(&bytes[..n], target).await.unwrap();
                    }
                }
            }
        }
    });
    let mut relay_config = spate_config(Duration::from_secs(5), Duration::from_secs(5));
    relay_config.endpoint.rto = Duration::from_millis(100);
    let mut peer = client_with(relay_addr, relay_config).await;
    assert!(peer.is_connected());
    for index in 0..10 {
        exchange(
            &mut peer,
            1,
            vec![index; if index % 2 == 0 { 65536 } else { 17 }],
        )
        .await;
    }
    drop(peer);
    proxy.abort();
    let _ = proxy.await;
    server.abort();
    let _ = server.await;
    inactive().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn client_reconnects_after_server_restart_and_sender_does_not_retain_old_session() {
    let _lock = LOCK.lock().await;
    let (addr, server) = start_server(LynnServerConfigBuilder::new()).await;
    let config = LynnClientConfigBuilder::new()
        .with_server_addr(addr)
        .unwrap()
        .with_spate(spate_config(
            Duration::from_secs(2),
            Duration::from_millis(500),
        ))
        .with_server_check_heart_interval(&1)
        .with_reconnect_max_attempts(&10)
        .with_reconnect_interval_secs(&1)
        .with_connect_timeout_secs(&2)
        .build();
    let mut peer = LynnClient::new_with_config(config).await.start().await;
    assert!(peer.is_connected());
    let mut state = peer.subscribe_connection_state().unwrap();
    assert_eq!(
        *state.borrow_and_update(),
        ConnectionState::Connected { generation: 1 }
    );
    exchange(&mut peer, 1, b"before".to_vec()).await;
    server.abort();
    let _ = server.await;
    timeout(Duration::from_secs(6), async {
        state
            .wait_for(|value| *value == ConnectionState::Reconnecting { generation: 1 })
            .await
            .unwrap();
        while peer.is_connected() {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    inactive().await;
    let config = LynnServerConfigBuilder::new()
        .with_addr(addr)
        .unwrap()
        .with_spate(spate_config(Duration::from_secs(5), Duration::from_secs(5)))
        .with_connection_rate_limit(&0)
        .with_max_connections_per_ip(&0)
        .build();
    let replacement = tokio::spawn(
        LynnServer::new_with_config(config)
            .await
            .with_state(17u8)
            .add_router(1, echo)
            .start(),
    );
    timeout(Duration::from_secs(8), async {
        state
            .wait_for(|value| *value == ConnectionState::Connected { generation: 2 })
            .await
            .unwrap();
        while !peer.is_connected() {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    exchange(&mut peer, 1, b"after".to_vec()).await;
    drop(peer);
    replacement.abort();
    let _ = replacement.await;
    inactive().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_spate_requests_have_exact_payloads_and_server_metrics() {
    let _lock = LOCK.lock().await;
    let received = METRICS.messages.received_total.get();
    let sent = METRICS.messages.sent_total.get();
    let total = METRICS.connections.total.get();
    let closed = METRICS.connections.closed_total.get();
    let (addr, server) = start_server(LynnServerConfigBuilder::new()).await;
    let mut tasks = tokio::task::JoinSet::new();
    let release = std::sync::Arc::new(tokio::sync::Barrier::new(33));
    for id in 0..32 {
        let release = release.clone();
        tasks.spawn(async move {
            let config = LynnClientConfigBuilder::new()
                .with_server_addr(addr)
                .unwrap()
                .with_spate(spate_config(Duration::from_secs(5), Duration::from_secs(5)))
                .with_server_check_heart_interval(&3600)
                .with_reconnect_max_attempts(&1)
                .with_connect_timeout_secs(&5)
                .build();
            let mut peer = LynnClient::new_with_config(config).await.start().await;
            assert!(peer.is_connected());
            for sequence in 0..25 {
                exchange(&mut peer, 1, vec![id, sequence]).await;
            }
            release.wait().await;
        });
    }
    timeout(Duration::from_secs(30), async {
        while METRICS.messages.sent_total.get() != sent + 800.0 {
            sleep(Duration::from_millis(5)).await;
        }
        release.wait().await;
        while let Some(task) = tasks.join_next().await {
            task.unwrap();
        }
    })
    .await
    .unwrap();
    inactive().await;
    assert_eq!(METRICS.connections.total.get(), total + 32.0);
    assert_eq!(METRICS.connections.closed_total.get(), closed + 32.0);
    assert_eq!(METRICS.messages.received_total.get(), received + 832.0);
    assert_eq!(METRICS.messages.sent_total.get(), sent + 800.0);
    server.abort();
    let _ = server.await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ipv6_custom_marks_and_local_oversize_rejection_keep_connection_usable() {
    let _lock = LOCK.lock().await;
    let probe = std::net::UdpSocket::bind("[::1]:0").unwrap();
    let addr = probe.local_addr().unwrap();
    drop(probe);
    let config = LynnServerConfigBuilder::new()
        .with_addr(addr)
        .unwrap()
        .with_spate(spate_config(Duration::from_secs(5), Duration::from_secs(5)))
        .with_message_header_mark(&1234)
        .with_message_tail_mark(&4321)
        .build();
    let server = tokio::spawn(
        LynnServer::new_with_config(config)
            .await
            .with_state(17u8)
            .add_router(1, echo)
            .start(),
    );
    let config = LynnClientConfigBuilder::new()
        .with_server_addr(addr)
        .unwrap()
        .with_spate(spate_config(Duration::from_secs(5), Duration::from_secs(5)))
        .with_message_header_mark(&1234)
        .with_message_tail_mark(&4321)
        .build();
    let mut peer = LynnClient::new_with_config(config).await.start().await;
    assert!(peer.is_connected());
    assert!(
        HandlerResult::new_with_send_to_server(1, vec![0; 10 * 1024 * 1024 - 4].into()).is_err()
    );
    exchange(&mut peer, 1, b"still healthy".to_vec()).await;
    drop(peer);
    server.abort();
    let _ = server.await;
    inactive().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn per_ip_connection_limit_rejects_second_client_until_first_closes() {
    let _lock = LOCK.lock().await;
    let probe = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    let addr = probe.local_addr().unwrap();
    drop(probe);
    // Keep server idle_timeout strictly above both the 1s client heartbeat and
    // the rejected client's 1s connect timeout so `first` cannot idle out while
    // `rejected` is still retransmitting.
    let config = LynnServerConfigBuilder::new()
        .with_addr(addr)
        .unwrap()
        .with_spate(spate_config(Duration::from_secs(2), Duration::from_secs(5)))
        .with_server_max_taskpool_size(&64)
        .with_connection_rate_limit(&0)
        .with_max_connections_per_ip(&1)
        .build();
    let server = tokio::spawn(
        LynnServer::new_with_config(config)
            .await
            .with_state(17u8)
            .add_router(1, echo)
            .start(),
    );
    sleep(Duration::from_millis(20)).await;
    let mut first = client(addr).await;
    assert!(first.is_connected());
    exchange(&mut first, 1, b"first".to_vec()).await;
    let rejected = client_with_timeout(
        addr,
        spate_config(Duration::from_secs(5), Duration::from_secs(5)),
        &1,
    )
    .await;
    assert!(!rejected.is_connected());
    // Drop the rejected client before closing `first` and verify `first` still
    // owns the sole per-IP slot so late retransmits from `rejected` cannot
    // reclaim the slot right as `first` closes.
    drop(rejected);
    exchange(&mut first, 1, b"still-alive".to_vec()).await;
    drop(first);
    inactive().await;
    let mut next = client(addr).await;
    assert!(next.is_connected());
    exchange(&mut next, 1, b"next".to_vec()).await;
    drop(next);
    server.abort();
    let _ = server.await;
    inactive().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn client_publishes_stopped_after_reconnect_attempts_exhaust() {
    let _lock = LOCK.lock().await;
    let (addr, server) = start_server(LynnServerConfigBuilder::new()).await;
    let config = LynnClientConfigBuilder::new()
        .with_server_addr(addr)
        .unwrap()
        .with_spate(spate_config(
            Duration::from_secs(2),
            Duration::from_millis(500),
        ))
        .with_server_check_heart_interval(&1)
        .with_reconnect_max_attempts(&1)
        .with_reconnect_interval_secs(&1)
        .with_connect_timeout_secs(&1)
        .build();
    let mut peer = LynnClient::new_with_config(config).await.start().await;
    assert!(peer.is_connected());
    let mut state = peer.subscribe_connection_state().unwrap();
    assert_eq!(
        *state.borrow_and_update(),
        ConnectionState::Connected { generation: 1 }
    );
    let sender = peer.get_sender().await.unwrap();
    server.abort();
    let _ = server.await;
    timeout(Duration::from_secs(6), async {
        state
            .wait_for(|value| *value == ConnectionState::Stopped { generation: 1 })
            .await
            .unwrap();
    })
    .await
    .unwrap();
    assert_eq!(*state.borrow(), ConnectionState::Stopped { generation: 1 });
    assert!(
        timeout(Duration::from_secs(2), state.changed())
            .await
            .unwrap()
            .is_err()
    );
    timeout(Duration::from_secs(2), sender.closed())
        .await
        .unwrap();
    drop(peer);
    inactive().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pipelined_small_frames_use_transport_window_on_delayed_link() {
    let _lock = LOCK.lock().await;
    let (addr, server) = start_server(LynnServerConfigBuilder::new()).await;
    let (relay_addr, relay) = delay_relay::start(addr, Duration::from_millis(60)).await;
    let mut peer = client(relay_addr).await;
    assert!(peer.is_connected());
    exchange(&mut peer, 1, b"warmup".to_vec()).await;
    let payloads: Vec<Vec<u8>> = (0..5).map(|index| vec![index as u8; 1024]).collect();
    let started = std::time::Instant::now();
    for payload in &payloads {
        peer.send_data(HandlerResult::new_with_send_to_server(1, payload.clone().into()).unwrap())
            .await
            .unwrap();
    }
    for payload in &payloads {
        let reply = timeout(Duration::from_secs(5), peer.get_receive_data())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(reply.get_all_bytes().as_ref(), payload.as_slice());
    }
    let elapsed = started.elapsed();
    assert!(
        elapsed < Duration::from_millis(450),
        "five 1024B echo frames over a 120ms RTT link took {elapsed:?}; stop-and-wait would need about 600ms"
    );
    drop(peer);
    relay.abort();
    let _ = relay.await;
    server.abort();
    let _ = server.await;
    inactive().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn high_latency_burst_waits_without_dropping() {
    let _lock = LOCK.lock().await;
    let (addr, server) = start_server(LynnServerConfigBuilder::new()).await;
    let (relay_addr, relay) = delay_relay::start(addr, Duration::from_millis(100)).await;
    let mut peer = client(relay_addr).await;
    assert!(peer.is_connected());
    exchange(&mut peer, 1, b"warmup".to_vec()).await;
    let before = METRICS.messages.dropped_total.get();
    let payloads: Vec<Vec<u8>> = (0..1000).map(|index| vec![index as u8; 64]).collect();
    for payload in &payloads {
        peer.send_data(HandlerResult::new_with_send_to_server(1, payload.clone().into()).unwrap())
            .await
            .unwrap();
    }
    for payload in &payloads {
        let reply = timeout(Duration::from_secs(20), peer.get_receive_data())
            .await
            .expect("Spate burst response timed out")
            .unwrap();
        assert_eq!(reply.get_all_bytes().as_ref(), payload.as_slice());
    }
    assert_eq!(METRICS.messages.dropped_total.get(), before);
    drop(peer);
    relay.abort();
    let _ = relay.await;
    server.abort();
    let _ = server.await;
    inactive().await;
}
