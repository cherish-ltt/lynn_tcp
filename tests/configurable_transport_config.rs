#![cfg(all(feature = "server", feature = "client"))]

use std::{net::SocketAddr, time::Duration};

use lynn_tcp::{
    LynnError,
    lynn_client::{LynnClient, LynnClientConfigBuilder},
    lynn_server::{LynnServer, LynnServerConfig, LynnServerConfigBuilder},
    lynn_tcp_dependents::{HandlerResult, InputBufVO, InputBufVOTrait},
};
use tokio::{task::JoinHandle, time::timeout};

#[cfg(feature = "tls")]
#[path = "support/tls_certificates.rs"]
#[allow(
    dead_code,
    reason = "shared certificate helper exposes fields used by other integration tests"
)]
mod certificates;

async fn echo(mut input: InputBufVO) -> HandlerResult {
    let method = input.get_method_id().unwrap_or(1);
    let payload = input.get_all_bytes();
    HandlerResult::new_with_send(
        method,
        payload.into(),
        vec![input.get_input_addr().unwrap()],
    )
    .unwrap()
}

async fn start_server(
    config: LynnServerConfig<'static>,
) -> (SocketAddr, JoinHandle<lynn_tcp::Result<()>>) {
    let server = LynnServer::new_with_config(config)
        .await
        .add_router(1, echo)
        .add_router(2, echo);
    let ready = server.startup_handle();
    let task = tokio::spawn(server.start());
    let addr = match timeout(Duration::from_secs(5), ready.wait()).await {
        Ok(Ok(addr)) => addr,
        Ok(Err(error)) => panic!("server failed to start: {error:?}"),
        Err(_) => panic!("server readiness timed out"),
    };
    (addr, task)
}

async fn exchange(client: &mut LynnClient<'_>, method: u16, payload: Vec<u8>) {
    client
        .send_data(HandlerResult::new_with_send_to_server(method, payload.clone().into()).unwrap())
        .await
        .unwrap();
    let reply = timeout(Duration::from_secs(10), client.get_receive_data())
        .await
        .expect("response timed out")
        .unwrap();
    assert_eq!(reply.get_all_bytes().as_ref(), payload.as_slice());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tcp_receive_and_channel_sizes_are_configurable() {
    static SERVER_MAX_RECEIVE: usize = 2048;
    static SERVER_CHANNEL: usize = 2;
    static CLIENT_MAX_RECEIVE: usize = 1024;
    static CLIENT_CHANNEL: usize = 4;
    let config = LynnServerConfigBuilder::new()
        .with_addr("127.0.0.1:0")
        .unwrap()
        .with_max_receive_bytes_size(&SERVER_MAX_RECEIVE)
        .with_server_system_channel_size(&SERVER_CHANNEL)
        .with_server_max_taskpool_size(&4)
        .with_connection_rate_limit(&0)
        .with_max_connections_per_ip(&0)
        .build();
    let (addr, server) = start_server(config).await;
    let client_config = LynnClientConfigBuilder::new()
        .with_server_addr(addr)
        .unwrap()
        .with_server_single_channel_size(&CLIENT_CHANNEL)
        .with_max_receive_bytes_size(&CLIENT_MAX_RECEIVE)
        .with_server_check_heart_interval(&1)
        .with_reconnect_max_attempts(&1)
        .with_connect_timeout_secs(&2)
        .build();
    let mut client = timeout(
        Duration::from_secs(4),
        LynnClient::new_with_config(client_config).await.start(),
    )
    .await
    .unwrap();
    assert!(client.is_connected(), "custom TCP client failed to connect");
    for size in [0usize, 100, 64 * 1024, 300_000] {
        exchange(&mut client, 1, vec![0x31; size]).await;
    }
    drop(client);
    server.abort();
    let _ = server.await;
}

#[tokio::test]
async fn zero_server_receive_and_channel_sizes_are_rejected() {
    static ZERO: usize = 0;
    let configs = [
        (
            LynnServerConfigBuilder::new()
                .with_addr("127.0.0.1:0")
                .unwrap()
                .with_max_receive_bytes_size(&ZERO)
                .build(),
            "max_receive_bytes_size",
        ),
        (
            LynnServerConfigBuilder::new()
                .with_addr("127.0.0.1:0")
                .unwrap()
                .with_server_system_channel_size(&ZERO)
                .build(),
            "system channel size",
        ),
    ];
    for (config, needle) in configs {
        let result = timeout(
            Duration::from_secs(3),
            LynnServer::new_with_config(config).await.start(),
        )
        .await
        .expect("zero size must fail before serving");
        match result {
            Err(LynnError::Config(message)) => assert!(message.contains(needle), "{message}"),
            other => panic!("expected config error containing {needle}, got {other:?}"),
        }
    }
}

#[tokio::test]
async fn zero_client_channel_size_fails_without_panicking() {
    static ZERO: usize = 0;
    let config = LynnClientConfigBuilder::new()
        .with_server_addr("127.0.0.1:9")
        .unwrap()
        .with_server_single_channel_size(&ZERO)
        .build();
    let client = timeout(
        Duration::from_secs(2),
        LynnClient::new_with_config(config).await.start(),
    )
    .await
    .unwrap();
    assert!(!client.is_connected());
}

#[cfg(feature = "spate-tls")]
mod spate_tests {
    use super::*;
    use lynn_tcp::{
        lynn_spate::SpateConfig,
        lynn_tls::{TlsClientConfig, TlsServerConfig},
    };

    fn multi_stream_config() -> SpateConfig {
        let mut config = SpateConfig::default()
            .with_stream_id(4)
            .with_stream_route(2, 8);
        config.endpoint.max_concurrent_streams = 2;
        config.endpoint.ack_delay = Duration::from_millis(1);
        config.endpoint.idle_timeout = Some(Duration::from_secs(5));
        config.flush_timeout = Some(Duration::from_secs(5));
        config.handshake_timeout_secs = 5;
        config
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn multi_stream_routing_and_custom_stream_id_roundtrip() {
        let certs = certificates::Certificates::new();
        let spate = multi_stream_config();
        let server_config = LynnServerConfigBuilder::new()
            .with_addr("127.0.0.1:0")
            .unwrap()
            .with_spate(spate.clone())
            .with_tls(TlsServerConfig::new(&certs.server_cert, &certs.server_key))
            .with_server_max_taskpool_size(&4)
            .with_connection_rate_limit(&0)
            .with_max_connections_per_ip(&0)
            .build();
        let (addr, server) = start_server(server_config).await;
        let client_config = LynnClientConfigBuilder::new()
            .with_server_addr(addr)
            .unwrap()
            .with_spate(spate)
            .with_tls(TlsClientConfig {
                ca_cert_path: Some(certs.ca.clone()),
                ..Default::default()
            })
            .with_server_check_heart_interval(&1)
            .with_reconnect_max_attempts(&1)
            .with_connect_timeout_secs(&3)
            .build();
        let mut client = timeout(
            Duration::from_secs(5),
            LynnClient::new_with_config(client_config).await.start(),
        )
        .await
        .unwrap();
        assert!(
            client.is_connected(),
            "multi-stream Spate-TLS client failed to connect"
        );
        for (method, size) in [(1u16, 0usize), (1, 100_000), (2, 37), (2, 300_000), (1, 17)] {
            exchange(&mut client, method, vec![method as u8; size]).await;
        }
        drop(client);
        server.abort();
        let _ = server.await;
    }

    #[tokio::test]
    async fn tls_rejects_more_than_16_streams_and_exceeding_max_concurrent_streams() {
        let certs = certificates::Certificates::new();
        let mut too_many = SpateConfig::default();
        too_many.endpoint.max_concurrent_streams = 32;
        for method in 1..=16u16 {
            too_many = too_many.with_stream_route(method, u64::from(method) * 4);
        }
        let config = LynnServerConfigBuilder::new()
            .with_addr("127.0.0.1:0")
            .unwrap()
            .with_spate(too_many)
            .with_tls(TlsServerConfig::new(
                certs.server_cert.clone(),
                certs.server_key.clone(),
            ))
            .build();
        let result = timeout(
            Duration::from_secs(3),
            LynnServer::new_with_config(config).await.start(),
        )
        .await
        .expect("invalid Spate TLS config must fail immediately");
        match result {
            Err(LynnError::Config(message)) => assert_eq!(
                message,
                "TLS over Spate supports at most 16 distinct stream ids, got 17"
            ),
            other => panic!("expected Spate TLS config error, got {other:?}"),
        }

        let mut under_cap = SpateConfig::default().with_stream_route(2, 4);
        under_cap.endpoint.max_concurrent_streams = 1;
        let config = LynnServerConfigBuilder::new()
            .with_addr("127.0.0.1:0")
            .unwrap()
            .with_spate(under_cap)
            .with_tls(TlsServerConfig::new(
                certs.server_cert.clone(),
                certs.server_key.clone(),
            ))
            .build();
        let result = timeout(
            Duration::from_secs(3),
            LynnServer::new_with_config(config).await.start(),
        )
        .await
        .expect("invalid Spate TLS stream cap must fail immediately");
        match result {
            Err(LynnError::Config(message)) => {
                assert!(message.contains("distinct stream ids but max_concurrent_streams is 1"));
            },
            other => panic!("expected Spate stream cap config error, got {other:?}"),
        }
    }
}

#[cfg(feature = "kcp")]
mod kcp_tests {
    use super::*;
    use lynn_tcp::lynn_kcp::{KcpConfig, KcpOptions};

    fn custom_config() -> KcpConfig {
        KcpConfig {
            idle_timeout_secs: 5,
            protocol: KcpOptions {
                mtu: 1500,
                interval: 20,
                nodelay: true,
                fastresend: 2,
                nocwnd: true,
                snd_wnd: 8,
                rcv_wnd: 16,
                ..KcpOptions::fast_mode()
            },
            chunk_size: 4096,
            buffer_size: 32 * 1024,
            packet_queue_size: 8,
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn custom_protocol_and_queue_settings_roundtrip() {
        let server_config = LynnServerConfigBuilder::new()
            .with_addr("127.0.0.1:0")
            .unwrap()
            .with_kcp(custom_config())
            .with_server_max_taskpool_size(&4)
            .with_connection_rate_limit(&0)
            .with_max_connections_per_ip(&0)
            .build();
        let (addr, server) = start_server(server_config).await;
        let client_config = LynnClientConfigBuilder::new()
            .with_server_addr(addr)
            .unwrap()
            .with_kcp(custom_config())
            .with_server_check_heart_interval(&1)
            .with_reconnect_max_attempts(&1)
            .with_connect_timeout_secs(&3)
            .build();
        let mut client = timeout(
            Duration::from_secs(5),
            LynnClient::new_with_config(client_config).await.start(),
        )
        .await
        .unwrap();
        assert!(client.is_connected(), "custom KCP client failed to connect");
        for size in [0usize, 100, 4096, 4097, 200_000] {
            exchange(&mut client, 1, vec![0x52; size]).await;
        }
        drop(client);
        server.abort();
        let _ = server.await;
    }

    #[tokio::test]
    async fn invalid_protocol_limits_are_rejected() {
        let small_window = KcpConfig {
            protocol: KcpOptions {
                mtu: 1500,
                rcv_wnd: 4,
                ..KcpOptions::fast_mode()
            },
            ..KcpConfig::default()
        };
        let too_many_fragments = KcpConfig {
            protocol: KcpOptions {
                mtu: 1500,
                ..KcpOptions::fast_mode()
            },
            chunk_size: 500_000,
            ..KcpConfig::default()
        };
        let bad_mtu = KcpConfig {
            protocol: KcpOptions {
                mtu: 24,
                ..KcpOptions::fast_mode()
            },
            ..KcpConfig::default()
        };
        let zero_queue = KcpConfig {
            packet_queue_size: 0,
            ..KcpConfig::default()
        };
        for (kcp, needle) in [
            (small_window, "rcv_wnd"),
            (too_many_fragments, "255"),
            (bad_mtu, "mtu"),
            (zero_queue, "packet_queue_size"),
        ] {
            let config = LynnServerConfigBuilder::new()
                .with_addr("127.0.0.1:0")
                .unwrap()
                .with_kcp(kcp)
                .build();
            let result = timeout(
                Duration::from_secs(3),
                LynnServer::new_with_config(config).await.start(),
            )
            .await
            .expect("invalid KCP config must fail immediately");
            match result {
                Err(LynnError::Config(message)) => {
                    assert!(message.contains(needle), "{message}")
                },
                other => panic!("expected KCP config error containing {needle}, got {other:?}"),
            }
        }
    }
}

#[cfg(feature = "tls")]
mod tls_tests {
    use super::*;
    use lynn_tcp::lynn_tls::{TlsClientConfigBuilder, TlsServerConfig};
    use tokio::{io::AsyncReadExt, net::TcpStream};

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn rustls_options_and_handshake_timeout_are_configurable() {
        let certs = certificates::Certificates::new();
        let server_tls = TlsServerConfig::new(&certs.server_cert, &certs.server_key)
            .with_handshake_timeout_secs(5)
            .with_alpn_protocols(vec![b"lynn/1".to_vec()])
            .with_max_fragment_size(512)
            .with_ignore_client_order(true)
            .with_tls13_tickets(0)
            .with_max_tls13_tickets(0)
            .with_max_early_data_size(0)
            .with_half_rtt_data(false);
        let config = LynnServerConfigBuilder::new()
            .with_addr("127.0.0.1:0")
            .unwrap()
            .with_tls(server_tls)
            .with_server_max_taskpool_size(&4)
            .with_connection_rate_limit(&0)
            .with_max_connections_per_ip(&0)
            .build();
        let (addr, server) = start_server(config).await;
        let client_tls = TlsClientConfigBuilder::new()
            .with_ca_cert_path(&certs.ca)
            .with_server_name("localhost")
            .with_alpn_protocols(vec![b"lynn/1".to_vec()])
            .with_max_fragment_size(512)
            .with_enable_sni(true)
            .with_early_data(false)
            .with_session_resumption(false)
            .build();
        let client_config = LynnClientConfigBuilder::new()
            .with_server_addr(addr)
            .unwrap()
            .with_tls(client_tls)
            .with_server_check_heart_interval(&1)
            .with_reconnect_max_attempts(&1)
            .with_connect_timeout_secs(&3)
            .build();
        let mut client = timeout(
            Duration::from_secs(5),
            LynnClient::new_with_config(client_config).await.start(),
        )
        .await
        .unwrap();
        assert!(client.is_connected(), "custom TLS client failed to connect");
        exchange(&mut client, 1, vec![0x5a; 8192]).await;
        drop(client);
        server.abort();
        let _ = server.await;

        let timeout_server = TlsServerConfig::new(&certs.server_cert, &certs.server_key)
            .with_handshake_timeout_secs(1);
        let config = LynnServerConfigBuilder::new()
            .with_addr("127.0.0.1:0")
            .unwrap()
            .with_tls(timeout_server)
            .with_server_max_taskpool_size(&4)
            .with_connection_rate_limit(&0)
            .with_max_connections_per_ip(&0)
            .build();
        let (addr, server) = start_server(config).await;
        let mut raw = TcpStream::connect(addr).await.unwrap();
        let started = std::time::Instant::now();
        let mut probe = [0u8; 1];
        let read = timeout(Duration::from_secs(4), raw.read(&mut probe))
            .await
            .expect("silent TLS handshake was not closed by configured timeout")
            .unwrap();
        assert_eq!(read, 0);
        assert!(
            started.elapsed() >= Duration::from_millis(800),
            "handshake closed too early: {:?}",
            started.elapsed()
        );
        assert!(
            started.elapsed() < Duration::from_secs(3),
            "handshake timeout was not applied: {:?}",
            started.elapsed()
        );
        server.abort();
        let _ = server.await;
    }

    #[tokio::test]
    async fn invalid_options_fail_startup() {
        let certs = certificates::Certificates::new();
        let cases = [
            (
                TlsServerConfig::new(&certs.server_cert, &certs.server_key)
                    .with_handshake_timeout_secs(0),
                "handshake_timeout_secs",
            ),
            (
                TlsServerConfig::new(&certs.server_cert, &certs.server_key)
                    .with_max_fragment_size(16),
                "max_fragment_size",
            ),
        ];
        for (tls, needle) in cases {
            let config = LynnServerConfigBuilder::new()
                .with_addr("127.0.0.1:0")
                .unwrap()
                .with_tls(tls)
                .build();
            let result = timeout(
                Duration::from_secs(3),
                LynnServer::new_with_config(config).await.start(),
            )
            .await
            .expect("invalid TLS config must fail immediately");
            match result {
                Err(LynnError::Config(message)) => {
                    assert!(message.contains(needle), "{message}")
                },
                other => panic!("expected TLS config error containing {needle}, got {other:?}"),
            }
        }
    }
}
