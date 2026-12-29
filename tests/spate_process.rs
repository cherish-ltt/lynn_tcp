#![cfg(all(feature = "client", feature = "server", feature = "spate"))]

#[cfg(feature = "spate-tls")]
#[path = "support/tls_certificates.rs"]
#[allow(dead_code)]
mod certificates;

use lynn_tcp::{
    lynn_client::{LynnClient, LynnClientConfigBuilder},
    lynn_spate::SpateConfig,
    lynn_tcp_dependents::{HandlerResult, InputBufVOTrait},
};
use std::{
    io::{BufRead, BufReader},
    path::PathBuf,
    process::{Child, Command, Stdio},
    time::Duration,
};
use tokio::time::{sleep, timeout};

struct Server(Child);
impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

async fn spawn_bench_server(mut command: Command) -> (Server, String) {
    command.stdout(Stdio::piped());
    let mut server = Server(command.spawn().unwrap());
    let stdout = server.0.stdout.take().unwrap();
    let line = timeout(
        Duration::from_secs(10),
        tokio::task::spawn_blocking(move || {
            let mut line = String::new();
            BufReader::new(stdout).read_line(&mut line)?;
            Ok::<_, std::io::Error>(line)
        }),
    )
    .await
    .expect("server readiness deadline")
    .unwrap()
    .unwrap();
    let port: u16 = line
        .trim()
        .strip_prefix("READY ")
        .expect("server exited without READY; check child stderr")
        .parse()
        .unwrap();
    (server, format!("127.0.0.1:{port}"))
}

struct SpateTempCert {
    dir: PathBuf,
    cert_path: PathBuf,
    key_path: PathBuf,
    cert_der: Vec<u8>,
}

impl SpateTempCert {
    fn new(tag: &str) -> Self {
        let certified = rcgen::generate_simple_self_signed(vec![
            "localhost".to_owned(),
            "127.0.0.1".to_owned(),
            "::1".to_owned(),
        ])
        .unwrap();
        let cert_der = certified.cert.der().to_vec();
        let key_der = certified.signing_key.serialize_der();
        let dir = std::env::temp_dir().join(format!(
            "lynn-spate-process-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let cert_path = dir.join("spate-cert.der");
        let key_path = dir.join("spate-key.der");
        std::fs::write(&cert_path, &cert_der).unwrap();
        std::fs::write(&key_path, &key_der).unwrap();
        Self {
            dir,
            cert_path,
            key_path,
            cert_der,
        }
    }
}

impl Drop for SpateTempCert {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// Verifies that TCP, plain Spate (zero-config default, NO shared DER/cert workaround),
/// and KCP all work across independent OS processes without handler changes.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn independent_server_process_supports_tcp_spate_and_kcp_without_handler_changes() {
    let transports = vec![("tcp", "fast"), ("spate", "fast")];
    #[cfg(feature = "kcp")]
    let transports = {
        let mut transports = transports;
        transports.extend([("kcp", "fast"), ("kcp", "normal")]);
        transports
    };
    for (transport, mode) in transports {
        let mut command = Command::new(env!("CARGO_BIN_EXE_bench_echo_server"));
        command
            .env("LYNN_BENCH_TRANSPORT", transport)
            .env("LYNN_BENCH_KCP_MODE", mode);
        let (mut server, addr) = spawn_bench_server(command).await;
        let mut tasks = tokio::task::JoinSet::new();
        for id in 0..16u8 {
            let addr = addr.clone();
            tasks.spawn(async move {
                let mut peer = timeout(Duration::from_secs(10), async {
                    loop {
                        let config = LynnClientConfigBuilder::new()
                            .with_server_addr(&addr)
                            .unwrap()
                            .with_reconnect_max_attempts(&1);
                        let config = match transport {
                            "spate" => config.with_spate(SpateConfig::default()),
                            #[cfg(feature = "kcp")]
                            "kcp" => config.with_kcp(if mode == "normal" {
                                lynn_tcp::lynn_kcp::KcpConfig::normal_mode()
                            } else {
                                lynn_tcp::lynn_kcp::KcpConfig::default()
                            }),
                            _ => config,
                        };
                        let peer = LynnClient::new_with_config(config.build())
                            .await
                            .start()
                            .await;
                        if peer.is_connected() {
                            break peer;
                        }
                        sleep(Duration::from_millis(20)).await;
                    }
                })
                .await
                .unwrap();
                for sequence in 0..50u8 {
                    let payload = vec![id, sequence, 0, 255];
                    peer.send_data(
                        HandlerResult::new_with_send_to_server(1, payload.clone().into()).unwrap(),
                    )
                    .await
                    .unwrap();
                    let response = timeout(Duration::from_secs(10), peer.get_receive_data())
                        .await
                        .unwrap()
                        .unwrap();
                    assert_eq!(response.get_all_bytes().as_ref(), payload);
                }
            });
        }
        timeout(Duration::from_secs(40), async {
            while let Some(task) = tasks.join_next().await {
                task.unwrap();
            }
        })
        .await
        .unwrap();
        assert!(server.0.try_wait().unwrap().is_none());
        println!("{transport}/{mode}: independent process, 16 clients, 800 exact responses");
    }
}

/// Verifies that when plain Spate callers explicitly configure `EndpointConfig::client_tls`,
/// strict certificate verification is preserved (trusted cert succeeds, untrusted cert fails).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cross_process_plain_spate_respects_explicit_client_tls_verification() {
    let server_cert = SpateTempCert::new("explicit-srv");
    let wrong_cert = SpateTempCert::new("explicit-wrong");

    let mut command = Command::new(env!("CARGO_BIN_EXE_bench_echo_server"));
    command
        .env("LYNN_BENCH_TRANSPORT", "spate")
        .env("LYNN_BENCH_SPATE_CERT_DER", &server_cert.cert_path)
        .env("LYNN_BENCH_SPATE_KEY_DER", &server_cert.key_path);
    let (mut server, addr) = spawn_bench_server(command).await;

    // 1. Explicit client_tls trusting the server certificate succeeds.
    let mut trusted_spate = SpateConfig::default();
    trusted_spate.endpoint = trusted_spate
        .endpoint
        .with_client_root_certs_der(&[spate_udp::CertificateDer::from(
            server_cert.cert_der.clone(),
        )])
        .unwrap();
    let mut client = LynnClient::new_with_config(
        LynnClientConfigBuilder::new()
            .with_server_addr(&addr)
            .unwrap()
            .with_spate(trusted_spate)
            .with_connect_timeout_secs(&3)
            .with_reconnect_max_attempts(&1)
            .build(),
    )
    .await
    .start()
    .await;
    assert!(client.is_connected(), "explicit trusted cert must connect");
    client
        .send_data(
            HandlerResult::new_with_send_to_server(1, b"explicit-ok".to_vec().into()).unwrap(),
        )
        .await
        .unwrap();
    let reply = timeout(Duration::from_secs(5), client.get_receive_data())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(reply.get_all_bytes().as_ref(), b"explicit-ok");
    drop(client);

    // 2. Explicit client_tls trusting an unrelated certificate MUST fail verification.
    let mut untrusted_spate = SpateConfig::default();
    untrusted_spate.endpoint = untrusted_spate
        .endpoint
        .with_client_root_certs_der(&[spate_udp::CertificateDer::from(wrong_cert.cert_der.clone())])
        .unwrap();
    let rejected = LynnClient::new_with_config(
        LynnClientConfigBuilder::new()
            .with_server_addr(&addr)
            .unwrap()
            .with_spate(untrusted_spate)
            .with_connect_timeout_secs(&2)
            .with_reconnect_max_attempts(&1)
            .build(),
    )
    .await
    .start()
    .await;
    assert!(
        !rejected.is_connected(),
        "explicit untrusted client_tls must NOT bypass verification"
    );
    assert!(server.0.try_wait().unwrap().is_none());
}

#[cfg(feature = "spate-tls")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cross_process_spate_tls_one_way_ip_san_and_custom_sni() {
    use lynn_tcp::lynn_tls::TlsClientConfig;

    let certs = certificates::Certificates::new();
    let other_certs = certificates::Certificates::new();

    let mut command = Command::new(env!("CARGO_BIN_EXE_bench_echo_server"));
    command
        .env("LYNN_BENCH_TRANSPORT", "spate")
        .env("LYNN_BENCH_TLS_CERT", &certs.server_cert)
        .env("LYNN_BENCH_TLS_KEY", &certs.server_key);
    let (mut server, addr) = spawn_bench_server(command).await;

    // 1. Cross-process one-way Spate-TLS verified by IP SAN (127.0.0.1).
    let mut ip_client = LynnClient::new_with_config(
        LynnClientConfigBuilder::new()
            .with_server_addr(&addr)
            .unwrap()
            .with_spate(SpateConfig::default())
            .with_tls(TlsClientConfig {
                ca_cert_path: Some(certs.ca.clone()),
                ..Default::default()
            })
            .with_connect_timeout_secs(&5)
            .with_reconnect_max_attempts(&1)
            .build(),
    )
    .await
    .start()
    .await;
    assert!(
        ip_client.is_connected(),
        "cross-process IP SAN TLS must connect"
    );
    ip_client
        .send_data(HandlerResult::new_with_send_to_server(1, b"ip-san-ok".to_vec().into()).unwrap())
        .await
        .unwrap();
    let reply = timeout(Duration::from_secs(5), ip_client.get_receive_data())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(reply.get_all_bytes().as_ref(), b"ip-san-ok");
    drop(ip_client);

    // 2. Cross-process one-way Spate-TLS verified by custom DNS SNI ("localhost").
    let mut sni_client = LynnClient::new_with_config(
        LynnClientConfigBuilder::new()
            .with_server_addr(&addr)
            .unwrap()
            .with_spate(SpateConfig::default())
            .with_tls(TlsClientConfig {
                ca_cert_path: Some(certs.ca.clone()),
                server_name: Some("localhost".into()),
                ..Default::default()
            })
            .with_connect_timeout_secs(&5)
            .with_reconnect_max_attempts(&1)
            .build(),
    )
    .await
    .start()
    .await;
    assert!(
        sni_client.is_connected(),
        "cross-process custom SNI TLS must connect"
    );
    sni_client
        .send_data(
            HandlerResult::new_with_send_to_server(1, b"dns-sni-ok".to_vec().into()).unwrap(),
        )
        .await
        .unwrap();
    let reply = timeout(Duration::from_secs(5), sni_client.get_receive_data())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(reply.get_all_bytes().as_ref(), b"dns-sni-ok");
    drop(sni_client);

    // 3. Mismatched SNI must be rejected across processes.
    let bad_sni = LynnClient::new_with_config(
        LynnClientConfigBuilder::new()
            .with_server_addr(&addr)
            .unwrap()
            .with_spate(SpateConfig::default())
            .with_tls(TlsClientConfig {
                ca_cert_path: Some(certs.ca.clone()),
                server_name: Some("wrong.example.test".into()),
                ..Default::default()
            })
            .with_connect_timeout_secs(&2)
            .with_reconnect_max_attempts(&1)
            .build(),
    )
    .await
    .start()
    .await;
    assert!(
        !bad_sni.is_connected(),
        "wrong SNI must fail cross-process TLS"
    );

    // 4. Untrusted CA must be rejected across processes.
    let bad_ca = LynnClient::new_with_config(
        LynnClientConfigBuilder::new()
            .with_server_addr(&addr)
            .unwrap()
            .with_spate(SpateConfig::default())
            .with_tls(TlsClientConfig {
                ca_cert_path: Some(other_certs.ca.clone()),
                ..Default::default()
            })
            .with_connect_timeout_secs(&2)
            .with_reconnect_max_attempts(&1)
            .build(),
    )
    .await
    .start()
    .await;
    assert!(
        !bad_ca.is_connected(),
        "untrusted CA must fail cross-process TLS"
    );
    assert!(server.0.try_wait().unwrap().is_none());
}

#[cfg(feature = "spate-tls")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cross_process_spate_tls_mtls_accepts_valid_and_rejects_missing_or_untrusted_client_cert() {
    use lynn_tcp::lynn_tls::TlsClientConfig;

    let certs = certificates::Certificates::new();
    let other_certs = certificates::Certificates::new();

    let mut command = Command::new(env!("CARGO_BIN_EXE_bench_echo_server"));
    command
        .env("LYNN_BENCH_TRANSPORT", "spate")
        .env("LYNN_BENCH_TLS_CERT", &certs.server_cert)
        .env("LYNN_BENCH_TLS_KEY", &certs.server_key)
        .env("LYNN_BENCH_TLS_CLIENT_CA", &certs.ca);
    let (mut server, addr) = spawn_bench_server(command).await;

    // 1. Valid client certificate succeeds across processes.
    let mut valid = LynnClient::new_with_config(
        LynnClientConfigBuilder::new()
            .with_server_addr(&addr)
            .unwrap()
            .with_spate(SpateConfig::default())
            .with_tls(TlsClientConfig {
                ca_cert_path: Some(certs.ca.clone()),
                client_cert_path: Some(certs.client_cert.clone()),
                client_key_path: Some(certs.client_key.clone()),
                ..Default::default()
            })
            .with_connect_timeout_secs(&5)
            .with_reconnect_max_attempts(&1)
            .build(),
    )
    .await
    .start()
    .await;
    assert!(valid.is_connected(), "valid mTLS client cert must connect");
    valid
        .send_data(HandlerResult::new_with_send_to_server(1, b"mtls-ok".to_vec().into()).unwrap())
        .await
        .unwrap();
    let reply = timeout(Duration::from_secs(5), valid.get_receive_data())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(reply.get_all_bytes().as_ref(), b"mtls-ok");
    drop(valid);

    // 2. Missing client certificate MUST be rejected.
    let missing_cert = LynnClient::new_with_config(
        LynnClientConfigBuilder::new()
            .with_server_addr(&addr)
            .unwrap()
            .with_spate(SpateConfig::default())
            .with_tls(TlsClientConfig {
                ca_cert_path: Some(certs.ca.clone()),
                ..Default::default()
            })
            .with_connect_timeout_secs(&2)
            .with_reconnect_max_attempts(&1)
            .build(),
    )
    .await
    .start()
    .await;
    assert!(
        !missing_cert.is_connected(),
        "missing client cert must be rejected by mTLS server"
    );

    // 3. Client certificate signed by an untrusted CA MUST be rejected.
    let wrong_client_cert = LynnClient::new_with_config(
        LynnClientConfigBuilder::new()
            .with_server_addr(&addr)
            .unwrap()
            .with_spate(SpateConfig::default())
            .with_tls(TlsClientConfig {
                ca_cert_path: Some(certs.ca.clone()),
                client_cert_path: Some(other_certs.client_cert.clone()),
                client_key_path: Some(other_certs.client_key.clone()),
                ..Default::default()
            })
            .with_connect_timeout_secs(&2)
            .with_reconnect_max_attempts(&1)
            .build(),
    )
    .await
    .start()
    .await;
    assert!(
        !wrong_client_cert.is_connected(),
        "client cert from untrusted CA must be rejected by mTLS server"
    );
    assert!(server.0.try_wait().unwrap().is_none());
}

#[cfg(feature = "spate-tls")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cross_process_spate_tls_mux_stream_routes_concurrent_round_trips() {
    use lynn_tcp::lynn_tls::TlsClientConfig;

    let certs = certificates::Certificates::new();

    let mut command = Command::new(env!("CARGO_BIN_EXE_bench_echo_server"));
    command
        .env("LYNN_BENCH_TRANSPORT", "spate")
        .env("LYNN_BENCH_TLS_CERT", &certs.server_cert)
        .env("LYNN_BENCH_TLS_KEY", &certs.server_key)
        .env("LYNN_BENCH_SPATE_STREAM_ROUTES", "2=4,3=8");
    let (mut server, addr) = spawn_bench_server(command).await;

    let mut tasks = tokio::task::JoinSet::new();
    for client_id in 0..8u8 {
        let addr = addr.clone();
        let ca = certs.ca.clone();
        tasks.spawn(async move {
            let mut spate = SpateConfig::default()
                .with_stream_route(2, 4)
                .with_stream_route(3, 8);
            spate.endpoint.max_concurrent_streams = 16;
            let mut client = LynnClient::new_with_config(
                LynnClientConfigBuilder::new()
                    .with_server_addr(&addr)
                    .unwrap()
                    .with_spate(spate)
                    .with_tls(TlsClientConfig {
                        ca_cert_path: Some(ca),
                        ..Default::default()
                    })
                    .with_connect_timeout_secs(&5)
                    .with_reconnect_max_attempts(&1)
                    .build(),
            )
            .await
            .start()
            .await;
            assert!(
                client.is_connected(),
                "cross-process Spate-TLS mux client {client_id} must connect"
            );
            for seq in 0..24u8 {
                let method = match seq % 3 {
                    0 => 1u16,
                    1 => 2u16,
                    _ => 3u16,
                };
                let payload = vec![client_id, seq, method as u8, 0xA5];
                client
                    .send_data(
                        HandlerResult::new_with_send_to_server(method, payload.clone().into())
                            .unwrap(),
                    )
                    .await
                    .unwrap();
                let mut reply = timeout(Duration::from_secs(5), client.get_receive_data())
                    .await
                    .unwrap()
                    .unwrap();
                assert_eq!(reply.get_method_id().unwrap(), method);
                assert_eq!(reply.get_all_bytes().as_ref(), payload);
            }
        });
    }
    timeout(Duration::from_secs(30), async {
        while let Some(task) = tasks.join_next().await {
            task.unwrap();
        }
    })
    .await
    .unwrap();
    assert!(server.0.try_wait().unwrap().is_none());
}
