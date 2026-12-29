#![cfg(all(feature = "client", feature = "server", feature = "spate-tls"))]

#[path = "support/tls_certificates.rs"]
#[allow(dead_code)]
mod certificates;

use lynn_tcp::{
    lynn_client::{LynnClient, LynnClientConfigBuilder},
    lynn_spate::SpateConfig,
    lynn_tcp_dependents::{HandlerResult, InputBufVOTrait},
    lynn_tls::TlsClientConfig,
};
use std::{
    io::{BufRead, BufReader},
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

/// Verifies that TCP, Spate-TLS, and KCP all work across independent OS processes
/// without handler changes.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn independent_server_process_supports_tcp_spate_tls_and_kcp_without_handler_changes() {
    let certs = certificates::Certificates::new();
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
        if transport == "spate" {
            command
                .env("LYNN_BENCH_TLS_CERT", &certs.server_cert)
                .env("LYNN_BENCH_TLS_KEY", &certs.server_key);
        }
        let (mut server, addr) = spawn_bench_server(command).await;
        let mut tasks = tokio::task::JoinSet::new();
        for id in 0..16u8 {
            let addr = addr.clone();
            let ca = certs.ca.clone();
            tasks.spawn(async move {
                let mut peer = timeout(Duration::from_secs(10), async {
                    loop {
                        let config = LynnClientConfigBuilder::new()
                            .with_server_addr(&addr)
                            .unwrap()
                            .with_reconnect_max_attempts(&1);
                        let config = match transport {
                            "spate" => config.with_spate(SpateConfig::default()).with_tls(
                                TlsClientConfig {
                                    ca_cert_path: Some(ca.clone()),
                                    ..Default::default()
                                },
                            ),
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
