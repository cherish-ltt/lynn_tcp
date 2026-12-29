//! Cross-transport blackbox regression tests covering:
//! 1. Configuration diagnostic messages (actual invalid values + valid bounds).
//! 2. Concurrent multi-client round-trips across KCP, Spate, and TLS transports.
//! 3. Feature-gating / dependency contract checks against `Cargo.toml` and `docs/`.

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

async fn start_echo_server(
    config: LynnServerConfig<'static>,
) -> (SocketAddr, JoinHandle<lynn_tcp::Result<()>>) {
    let server = LynnServer::new_with_config(config)
        .await
        .add_router(1, echo)
        .add_router(2, echo);
    let ready = server.startup_handle();
    let task = tokio::spawn(server.start());
    let addr = timeout(Duration::from_secs(5), ready.wait())
        .await
        .expect("server readiness timed out")
        .expect("server startup failed");
    (addr, task)
}

#[test]
fn server_and_client_config_diagnostics_include_actual_values_and_constraints() {
    let err = LynnServerConfigBuilder::new()
        .with_server_max_taskpool_size(0)
        .try_build()
        .err()
        .expect("zero taskpool must fail");
    assert!(
        matches!(&err, LynnError::Config(msg) if msg.contains("got 0") && msg.contains(">= 1")),
        "{err}"
    );

    let err = LynnServerConfigBuilder::new()
        .with_max_receive_bytes_size(0)
        .try_build()
        .err()
        .expect("zero max_receive_bytes_size must fail");
    let msg = err.to_string();
    assert!(
        msg.contains("max_receive_bytes_size") && msg.contains("got 0") && msg.contains(">= 1"),
        "{msg}"
    );

    let err = LynnServerConfigBuilder::new()
        .with_server_system_channel_size(0)
        .try_build()
        .err()
        .expect("zero system channel size must fail");
    let msg = err.to_string();
    assert!(
        msg.contains("system channel size") && msg.contains("got 0") && msg.contains(">= 1"),
        "{msg}"
    );

    let err = LynnServerConfigBuilder::new()
        .with_server_check_heart_interval(0)
        .try_build()
        .err()
        .expect("zero heart interval must fail");
    let msg = err.to_string();
    assert!(
        msg.contains("heart interval") && msg.contains("got 0") && msg.contains(">= 1"),
        "{msg}"
    );

    let err = LynnServerConfigBuilder::new()
        .with_server_single_response_base_bytes(2 * 1024 * 1024)
        .with_server_single_response_max_bytes(1024 * 1024)
        .try_build()
        .err()
        .expect("base > hard must fail");
    let msg = err.to_string();
    assert!(
        msg.contains("base=2097152") && msg.contains("hard=1048576"),
        "{msg}"
    );

    let err = LynnServerConfigBuilder::new()
        .with_server_single_response_base_bytes(1024)
        .with_server_single_response_max_bytes(2048)
        .with_server_global_response_bytes(4096)
        .try_build()
        .err()
        .expect("global < max_frame must fail");
    let msg = err.to_string();
    assert!(
        msg.contains("global=4096") && msg.contains(">= 10485770"),
        "{msg}"
    );

    let err = LynnClientConfigBuilder::new()
        .with_server_check_heart_interval(0)
        .try_build()
        .err()
        .expect("zero client heart interval must fail");
    let msg = err.to_string();
    assert!(
        msg.contains("heart interval") && msg.contains("got 0") && msg.contains(">= 1"),
        "{msg}"
    );
}

#[cfg(feature = "kcp")]
#[test]
fn kcp_config_diagnostics_include_actual_invalid_values() {
    use lynn_tcp::lynn_kcp::{KcpConfig, KcpOptions};

    let bad_mtu = KcpConfig {
        protocol: KcpOptions {
            mtu: 24,
            ..KcpOptions::fast_mode()
        },
        ..KcpConfig::default()
    };
    let err = LynnServerConfigBuilder::new()
        .with_kcp(bad_mtu)
        .try_build()
        .err()
        .expect("mtu=24 must fail");
    assert!(
        matches!(&err, LynnError::Config(m) if m.contains("25..=65507") && m.contains("got 24")),
        "{err}"
    );

    let bad_fastresend = KcpConfig {
        protocol: KcpOptions {
            fastresend: -2,
            ..KcpOptions::fast_mode()
        },
        ..KcpConfig::default()
    };
    let err = LynnServerConfigBuilder::new()
        .with_kcp(bad_fastresend)
        .try_build()
        .err()
        .expect("negative fastresend must fail");
    assert!(
        matches!(&err, LynnError::Config(m) if m.contains("got -2")),
        "{err}"
    );

    let small_rcv = KcpConfig {
        protocol: KcpOptions {
            mtu: 1500,
            rcv_wnd: 4,
            ..KcpOptions::fast_mode()
        },
        ..KcpConfig::default()
    };
    let err = LynnServerConfigBuilder::new()
        .with_kcp(small_rcv)
        .try_build()
        .err()
        .expect("rcv_wnd too small must fail");
    assert!(
        matches!(&err, LynnError::Config(m) if m.contains("got 4") && m.contains("rcv_wnd")),
        "{err}"
    );
}

#[test]
fn feature_gating_and_docs_match_wave5_slim_client_contract() {
    let manifest = include_str!("../Cargo.toml");
    assert!(
        !manifest.contains("lazy_static"),
        "Cargo.toml must not reintroduce lazy_static"
    );
    assert!(
        manifest.contains("client=[]") || manifest.contains("client = []"),
        "client feature must stay dependency-free of server-only crates"
    );
    let config_doc = include_str!("../docs/configuration.md");
    assert!(
        config_doc.contains("dashmap") && config_doc.contains("crossbeam-deque"),
        "docs/configuration.md should document slim client feature gating"
    );
    let arch_doc = include_str!("../docs/architecture.md");
    assert!(
        arch_doc.contains("LazyLock") && arch_doc.contains("dashmap"),
        "docs/architecture.md should document feature gating and LazyLock"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn tcp_concurrent_clients_roundtrip_and_clean_close() {
    let server_cfg = LynnServerConfigBuilder::new()
        .with_addr("127.0.0.1:0")
        .unwrap()
        .with_server_max_taskpool_size(8)
        .with_connection_rate_limit(0)
        .with_max_connections_per_ip(0)
        .try_build()
        .unwrap();
    let (addr, server) = start_echo_server(server_cfg).await;

    let mut handles = Vec::new();
    for client_id in 0..4u8 {
        handles.push(tokio::spawn(async move {
            let client_cfg = LynnClientConfigBuilder::new()
                .with_server_addr(addr)
                .unwrap()
                .with_server_check_heart_interval(1)
                .with_reconnect_max_attempts(1)
                .with_connect_timeout_secs(5)
                .try_build()
                .unwrap();
            let mut client = timeout(
                Duration::from_secs(5),
                LynnClient::new_with_config(client_cfg).await.try_start(),
            )
            .await
            .expect("tcp client connect timed out")
            .expect("tcp client connect failed");

            for size in [0usize, 128, 16 * 1024] {
                let payload = vec![client_id.wrapping_add(0x10); size];
                client
                    .send_data(
                        HandlerResult::new_with_send_to_server(1, payload.clone().into()).unwrap(),
                    )
                    .await
                    .unwrap();
                let reply = timeout(Duration::from_secs(10), client.get_receive_data())
                    .await
                    .expect("tcp reply timed out")
                    .expect("tcp reply closed");
                assert_eq!(reply.get_all_bytes().as_ref(), payload.as_slice());
            }
            drop(client);
        }));
    }

    for handle in handles {
        handle.await.unwrap();
    }
    server.abort();
    let _ = server.await;
}

#[cfg(feature = "kcp")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kcp_concurrent_clients_large_and_small_frames_and_clean_close() {
    use lynn_tcp::lynn_kcp::KcpConfig;

    let server_cfg = LynnServerConfigBuilder::new()
        .with_addr("127.0.0.1:0")
        .unwrap()
        .with_kcp(KcpConfig::default())
        .with_server_max_taskpool_size(8)
        .with_connection_rate_limit(0)
        .with_max_connections_per_ip(0)
        .try_build()
        .unwrap();
    let (addr, server) = start_echo_server(server_cfg).await;

    let mut handles = Vec::new();
    for client_id in 0..4u8 {
        handles.push(tokio::spawn(async move {
            let client_cfg = LynnClientConfigBuilder::new()
                .with_server_addr(addr)
                .unwrap()
                .with_kcp(KcpConfig::default())
                .with_server_check_heart_interval(1)
                .with_reconnect_max_attempts(1)
                .with_connect_timeout_secs(5)
                .try_build()
                .unwrap();
            let mut client = timeout(
                Duration::from_secs(5),
                LynnClient::new_with_config(client_cfg).await.try_start(),
            )
            .await
            .expect("kcp client connect timed out")
            .expect("kcp client connect failed");

            for size in [0usize, 64, 4096, 32 * 1024] {
                let payload = vec![client_id.wrapping_add(0x20); size];
                client
                    .send_data(
                        HandlerResult::new_with_send_to_server(1, payload.clone().into()).unwrap(),
                    )
                    .await
                    .unwrap();
                let reply = timeout(Duration::from_secs(10), client.get_receive_data())
                    .await
                    .expect("kcp reply timed out")
                    .expect("kcp reply closed");
                assert_eq!(reply.get_all_bytes().as_ref(), payload.as_slice());
            }
            drop(client);
        }));
    }

    for handle in handles {
        handle.await.unwrap();
    }
    server.abort();
    let _ = server.await;
}

#[cfg(feature = "spate")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn spate_multistream_concurrent_clients_roundtrip_and_shutdown() {
    use lynn_tcp::lynn_spate::SpateConfig;

    let mut spate = SpateConfig::default().with_stream_route(2, 4);
    spate.endpoint.max_concurrent_streams = 2;
    spate.endpoint.ack_delay = Duration::from_millis(1);
    spate.endpoint.idle_timeout = Some(Duration::from_secs(5));
    spate.flush_timeout = Some(Duration::from_secs(5));
    spate.handshake_timeout_secs = 5;

    let server_cfg = LynnServerConfigBuilder::new()
        .with_addr("127.0.0.1:0")
        .unwrap()
        .with_spate(spate.clone())
        .with_server_max_taskpool_size(8)
        .with_connection_rate_limit(0)
        .with_max_connections_per_ip(0)
        .try_build()
        .unwrap();
    let (addr, server) = start_echo_server(server_cfg).await;

    let mut handles = Vec::new();
    for client_id in 0..3u8 {
        let client_spate = spate.clone();
        handles.push(tokio::spawn(async move {
            let client_cfg = LynnClientConfigBuilder::new()
                .with_server_addr(addr)
                .unwrap()
                .with_spate(client_spate)
                .with_server_check_heart_interval(1)
                .with_reconnect_max_attempts(1)
                .with_connect_timeout_secs(5)
                .try_build()
                .unwrap();
            let mut client = timeout(
                Duration::from_secs(5),
                LynnClient::new_with_config(client_cfg).await.try_start(),
            )
            .await
            .expect("spate client connect timed out")
            .expect("spate client connect failed");

            for (method, size) in [(1u16, 128usize), (2, 24 * 1024), (1, 1024), (2, 0)] {
                let payload = vec![client_id.wrapping_add(method as u8); size];
                client
                    .send_data(
                        HandlerResult::new_with_send_to_server(method, payload.clone().into())
                            .unwrap(),
                    )
                    .await
                    .unwrap();
                let reply = timeout(Duration::from_secs(10), client.get_receive_data())
                    .await
                    .expect("spate reply timed out")
                    .expect("spate reply closed");
                assert_eq!(reply.get_all_bytes().as_ref(), payload.as_slice());
            }
            drop(client);
        }));
    }

    for handle in handles {
        handle.await.unwrap();
    }
    server.abort();
    let _ = server.await;
}

#[cfg(feature = "spate-tls")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn spate_tls_mux_concurrent_clients_roundtrip() {
    use lynn_tcp::{
        lynn_spate::SpateConfig,
        lynn_tls::{TlsClientConfigBuilder, TlsServerConfig},
    };

    let certs = certificates::Certificates::new();
    let mut spate = SpateConfig::default().with_stream_route(2, 4);
    spate.endpoint.max_concurrent_streams = 2;
    spate.endpoint.ack_delay = Duration::from_millis(1);
    spate.endpoint.idle_timeout = Some(Duration::from_secs(5));
    spate.flush_timeout = Some(Duration::from_secs(5));
    spate.handshake_timeout_secs = 5;

    let server_cfg = LynnServerConfigBuilder::new()
        .with_addr("127.0.0.1:0")
        .unwrap()
        .with_spate(spate.clone())
        .with_tls(TlsServerConfig::new(&certs.server_cert, &certs.server_key))
        .with_server_max_taskpool_size(8)
        .with_connection_rate_limit(0)
        .with_max_connections_per_ip(0)
        .try_build()
        .unwrap();
    let (addr, server) = start_echo_server(server_cfg).await;

    let mut handles = Vec::new();
    for client_id in 0..2u8 {
        let client_spate = spate.clone();
        let ca_path = certs.ca.clone();
        handles.push(tokio::spawn(async move {
            let client_tls = TlsClientConfigBuilder::new()
                .with_ca_cert_path(&ca_path)
                .with_server_name("localhost")
                .build();
            let client_cfg = LynnClientConfigBuilder::new()
                .with_server_addr(addr)
                .unwrap()
                .with_spate(client_spate)
                .with_tls(client_tls)
                .with_server_check_heart_interval(1)
                .with_reconnect_max_attempts(1)
                .with_connect_timeout_secs(5)
                .try_build()
                .unwrap();
            let mut client = timeout(
                Duration::from_secs(5),
                LynnClient::new_with_config(client_cfg).await.try_start(),
            )
            .await
            .expect("spate-tls client connect timed out")
            .expect("spate-tls client connect failed");

            for (method, size) in [(1u16, 64usize), (2, 16 * 1024), (1, 0)] {
                let payload = vec![client_id.wrapping_add(0x40); size];
                client
                    .send_data(
                        HandlerResult::new_with_send_to_server(method, payload.clone().into())
                            .unwrap(),
                    )
                    .await
                    .unwrap();
                let reply = timeout(Duration::from_secs(10), client.get_receive_data())
                    .await
                    .expect("spate-tls reply timed out")
                    .expect("spate-tls reply closed");
                assert_eq!(reply.get_all_bytes().as_ref(), payload.as_slice());
            }
            drop(client);
        }));
    }

    for handle in handles {
        handle.await.unwrap();
    }
    server.abort();
    let _ = server.await;
}

#[cfg(feature = "spate")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn spate_independent_server_cert_contexts_connect_by_default_and_reject_mismatched_explicit_trust()
 {
    use lynn_tcp::lynn_spate::SpateConfig;

    let cert_a = rcgen::generate_simple_self_signed(vec![
        "localhost".into(),
        "127.0.0.1".into(),
        "::1".into(),
    ])
    .unwrap();
    let cert_b = rcgen::generate_simple_self_signed(vec![
        "localhost".into(),
        "127.0.0.1".into(),
        "::1".into(),
    ])
    .unwrap();

    // Server uses an explicit certificate completely distinct from the process-local DEFAULT_TLS.
    let mut server_spate = SpateConfig::default();
    server_spate.endpoint = server_spate
        .endpoint
        .with_server_cert_der(
            vec![spate_udp::CertificateDer::from(cert_a.cert.der().to_vec())],
            spate_udp::PrivateKeyDer::Pkcs8(spate_udp::PrivatePkcs8KeyDer::from(
                cert_a.signing_key.serialize_der(),
            )),
        )
        .unwrap();
    let server_cfg = LynnServerConfigBuilder::new()
        .with_addr("127.0.0.1:0")
        .unwrap()
        .with_spate(server_spate)
        .with_server_max_taskpool_size(4)
        .with_connection_rate_limit(0)
        .with_max_connections_per_ip(0)
        .try_build()
        .unwrap();
    let (addr, server) = start_echo_server(server_cfg).await;

    // 1. Default plain Spate client connects to an unrelated server certificate context.
    let mut default_client = timeout(
        Duration::from_secs(5),
        LynnClient::new_with_config(
            LynnClientConfigBuilder::new()
                .with_server_addr(addr)
                .unwrap()
                .with_spate(SpateConfig::default())
                .with_reconnect_max_attempts(1)
                .with_connect_timeout_secs(5)
                .try_build()
                .unwrap(),
        )
        .await
        .try_start(),
    )
    .await
    .expect("plain spate default connect timed out")
    .expect("plain spate default must connect across independent certificate contexts");

    default_client
        .send_data(
            HandlerResult::new_with_send_to_server(1, b"indep-plain".to_vec().into()).unwrap(),
        )
        .await
        .unwrap();
    let reply = timeout(Duration::from_secs(5), default_client.get_receive_data())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(reply.get_all_bytes().as_ref(), b"indep-plain");
    drop(default_client);

    // 2. Explicit client_tls pinning cert_b MUST fail against server presenting cert_a.
    let mut wrong_pin = SpateConfig::default();
    wrong_pin.endpoint = wrong_pin
        .endpoint
        .with_client_root_certs_der(&[spate_udp::CertificateDer::from(cert_b.cert.der().to_vec())])
        .unwrap();
    let rejected = LynnClient::new_with_config(
        LynnClientConfigBuilder::new()
            .with_server_addr(addr)
            .unwrap()
            .with_spate(wrong_pin)
            .with_reconnect_max_attempts(1)
            .with_connect_timeout_secs(2)
            .try_build()
            .unwrap(),
    )
    .await
    .try_start()
    .await;
    assert!(
        rejected.is_err(),
        "explicit client_tls pinned to an unrelated cert must reject the connection"
    );

    server.abort();
    let _ = server.await;
}

#[cfg(feature = "spate-tls")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn spate_tls_independent_ca_isolation_rejects_cross_ca_and_missing_mtls_identity() {
    use lynn_tcp::{
        lynn_spate::SpateConfig,
        lynn_tls::{TlsClientConfigBuilder, TlsServerConfig},
    };

    let ca_a = certificates::Certificates::new();
    let ca_b = certificates::Certificates::new();

    let server_cfg = LynnServerConfigBuilder::new()
        .with_addr("127.0.0.1:0")
        .unwrap()
        .with_spate(SpateConfig::default())
        .with_tls(
            TlsServerConfig::new(&ca_a.server_cert, &ca_a.server_key).with_client_ca(&ca_a.ca),
        )
        .with_server_max_taskpool_size(4)
        .with_connection_rate_limit(0)
        .with_max_connections_per_ip(0)
        .try_build()
        .unwrap();
    let (addr, server) = start_echo_server(server_cfg).await;

    // 1. Valid CA A + client identity from CA A connects and exchanges data.
    let mut ok_client = timeout(
        Duration::from_secs(5),
        LynnClient::new_with_config(
            LynnClientConfigBuilder::new()
                .with_server_addr(addr)
                .unwrap()
                .with_spate(SpateConfig::default())
                .with_tls(
                    TlsClientConfigBuilder::new()
                        .with_ca_cert_path(&ca_a.ca)
                        .with_client_auth(&ca_a.client_cert, &ca_a.client_key)
                        .build(),
                )
                .with_reconnect_max_attempts(1)
                .with_connect_timeout_secs(5)
                .try_build()
                .unwrap(),
        )
        .await
        .try_start(),
    )
    .await
    .expect("valid spate-tls mTLS timed out")
    .expect("valid spate-tls mTLS must succeed");
    ok_client
        .send_data(HandlerResult::new_with_send_to_server(1, b"ca-a-ok".to_vec().into()).unwrap())
        .await
        .unwrap();
    let reply = timeout(Duration::from_secs(5), ok_client.get_receive_data())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(reply.get_all_bytes().as_ref(), b"ca-a-ok");
    drop(ok_client);

    // 2. Client trusting CA B must fail against server presenting CA A cert.
    let wrong_ca = LynnClient::new_with_config(
        LynnClientConfigBuilder::new()
            .with_server_addr(addr)
            .unwrap()
            .with_spate(SpateConfig::default())
            .with_tls(
                TlsClientConfigBuilder::new()
                    .with_ca_cert_path(&ca_b.ca)
                    .with_client_auth(&ca_a.client_cert, &ca_a.client_key)
                    .build(),
            )
            .with_reconnect_max_attempts(1)
            .with_connect_timeout_secs(2)
            .try_build()
            .unwrap(),
    )
    .await
    .try_start()
    .await;
    assert!(wrong_ca.is_err(), "untrusted server CA must fail");

    // 3. Client trusting CA A but presenting no client cert must fail mTLS.
    let no_client_cert = LynnClient::new_with_config(
        LynnClientConfigBuilder::new()
            .with_server_addr(addr)
            .unwrap()
            .with_spate(SpateConfig::default())
            .with_tls(
                TlsClientConfigBuilder::new()
                    .with_ca_cert_path(&ca_a.ca)
                    .build(),
            )
            .with_reconnect_max_attempts(1)
            .with_connect_timeout_secs(2)
            .try_build()
            .unwrap(),
    )
    .await
    .try_start()
    .await;
    assert!(
        no_client_cert.is_err(),
        "missing mTLS client cert must fail"
    );

    server.abort();
    let _ = server.await;
}
