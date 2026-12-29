#![cfg(all(feature = "client", feature = "server", feature = "spate"))]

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

struct SpateTempCert {
    dir: PathBuf,
    cert_path: PathBuf,
    key_path: PathBuf,
    cert_der: Vec<u8>,
}

impl SpateTempCert {
    fn new() -> Self {
        let certified = rcgen::generate_simple_self_signed(vec![
            "localhost".to_owned(),
            "127.0.0.1".to_owned(),
            "::1".to_owned(),
        ])
        .unwrap();
        let cert_der = certified.cert.der().to_vec();
        let key_der = certified.signing_key.serialize_der();
        let dir = std::env::temp_dir().join(format!(
            "lynn-spate-process-{}-{}",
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

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn independent_server_process_supports_tcp_spate_and_kcp_without_handler_changes() {
    let transports = vec![("tcp", "fast"), ("spate", "fast")];
    #[cfg(feature = "kcp")]
    let transports = {
        let mut transports = transports;
        transports.extend([("kcp", "fast"), ("kcp", "normal")]);
        transports
    };
    let spate_cert = SpateTempCert::new();
    for (transport, mode) in transports {
        let mut command = Command::new(env!("CARGO_BIN_EXE_bench_echo_server"));
        command
            .env("LYNN_BENCH_TRANSPORT", transport)
            .env("LYNN_BENCH_KCP_MODE", mode)
            .stdout(Stdio::piped());
        if transport == "spate" {
            command
                .env("LYNN_BENCH_SPATE_CERT_DER", &spate_cert.cert_path)
                .env("LYNN_BENCH_SPATE_KEY_DER", &spate_cert.key_path);
        }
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
        let addr = format!("127.0.0.1:{port}");
        let mut tasks = tokio::task::JoinSet::new();
        for id in 0..16u8 {
            let addr = addr.clone();
            let spate_cert_der = spate_cert.cert_der.clone();
            tasks.spawn(async move {
                let mut peer = timeout(Duration::from_secs(10), async {
                    loop {
                        let config = LynnClientConfigBuilder::new()
                            .with_server_addr(&addr)
                            .unwrap()
                            .with_reconnect_max_attempts(&1);
                        let config = match transport {
                            "spate" => {
                                let mut spate = SpateConfig::default();
                                spate.endpoint = spate
                                    .endpoint
                                    .with_client_root_certs_der(&[spate_udp::CertificateDer::from(
                                        spate_cert_der.clone(),
                                    )])
                                    .unwrap();
                                config.with_spate(spate)
                            },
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
