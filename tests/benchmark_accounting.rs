#![cfg(all(feature = "client", feature = "server"))]

#[path = "../benches/support/model1.rs"]
mod model1;
#[path = "../benches/support/model2.rs"]
mod model2;

use std::{
    io::{BufRead, BufReader},
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

use lynn_tcp::{
    lynn_client::{LynnClient, LynnClientConfigBuilder},
    lynn_tcp_dependents::HandlerResult,
};
use model2::{Model2Schedule, Model2Window, classify_model2_arrival};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    time::{sleep, timeout},
};

struct BenchEchoChild(Child);

impl Drop for BenchEchoChild {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

async fn read_lynn_frame(socket: &mut TcpStream) -> std::io::Result<([u8; 10], Vec<u8>)> {
    let mut header = [0u8; 10];
    socket.read_exact(&mut header).await?;
    let size = u64::from_le_bytes(header[2..].try_into().unwrap());
    assert!(size <= 4096);
    let mut body = vec![0u8; size as usize];
    socket.read_exact(&mut body).await?;
    Ok((header, body))
}

#[tokio::test]
async fn benchmark_counts_missing_replies_and_rejects_corrupt_payloads() {
    for reply in [None, Some(b'a'), Some(b'b')] {
        timeout(Duration::from_secs(3), async {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let config = LynnClientConfigBuilder::new()
                .with_server_addr(listener.local_addr().unwrap())
                .unwrap()
                .with_reconnect_max_attempts(&1)
                .build();
            let client = LynnClient::new_with_config(config).await.start().await;
            assert!(client.is_connected());
            let server = tokio::spawn(async move {
                let (mut socket, _) = listener.accept().await.unwrap();
                loop {
                    let (header, mut body) = read_lynn_frame(&mut socket).await.unwrap();
                    if body[0] != 1 {
                        continue;
                    }
                    assert_eq!(&body[3..body.len() - 2], b"a");
                    // One late reply: no second request can enter the measurement window.
                    sleep(Duration::from_millis(50)).await;
                    if let Some(byte) = reply {
                        body[3] = byte;
                        socket.write_all(&header).await.unwrap();
                        socket.write_all(&body).await.unwrap();
                    }
                    socket.read_to_end(&mut Vec::new()).await.unwrap();
                    break;
                }
            });
            let request = HandlerResult::new_with_send_to_server(1, vec![b'a'].into()).unwrap();
            let result = tokio::spawn(async move {
                let now = Instant::now();
                model1::model1_client(client, request, 1, now, now + Duration::from_millis(20))
                    .await
            })
            .await
            .unwrap();
            assert_eq!(result.requests, 1);
            assert_eq!(result.responses, u64::from(reply == Some(b'a')));
            assert_eq!(result.rtts_ns.len(), result.responses as usize);
            assert!(!result.failure_in_warmup);
            assert_eq!(
                result.exit,
                match reply {
                    None => "receive_timeout",
                    Some(b'a') => "window_complete",
                    _ => "payload_mismatch",
                }
            );
            server.await.unwrap();
        })
        .await
        .unwrap();
    }
}

#[tokio::test]
async fn benchmark_warmup_disconnect_is_failure_even_with_zero_measured_counts() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let config = LynnClientConfigBuilder::new()
        .with_server_addr(listener.local_addr().unwrap())
        .unwrap()
        .with_reconnect_max_attempts(&1)
        .build();
    let client = LynnClient::new_with_config(config).await.start().await;
    assert!(client.is_connected());
    let server = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        socket.read_u8().await.unwrap();
    });
    let now = Instant::now();
    let result = timeout(
        Duration::from_secs(3),
        model1::model1_client(
            client,
            HandlerResult::new_with_send_to_server(1, vec![b'a'].into()).unwrap(),
            1,
            now + Duration::from_secs(1),
            now + Duration::from_millis(1020),
        ),
    )
    .await
    .unwrap();
    assert_eq!((result.requests, result.responses), (0, 0));
    assert!(result.failure_in_warmup);
    assert_ne!(result.exit, "window_complete");
    assert!(result.rtts_ns.is_empty());
    server.await.unwrap();
}

#[test]
fn model2_window_classification_boundaries_are_half_open() {
    let t0 = Instant::now();
    let measure_start = t0 + Duration::from_millis(100);
    let deadline = t0 + Duration::from_millis(300);
    let drain_end = deadline + Duration::from_millis(200);

    assert_eq!(
        classify_model2_arrival(t0, measure_start, deadline, drain_end),
        Model2Window::Warmup
    );
    assert_eq!(
        classify_model2_arrival(
            measure_start - Duration::from_nanos(1),
            measure_start,
            deadline,
            drain_end
        ),
        Model2Window::Warmup
    );
    assert_eq!(
        classify_model2_arrival(measure_start, measure_start, deadline, drain_end),
        Model2Window::Measured
    );
    assert_eq!(
        classify_model2_arrival(
            deadline - Duration::from_nanos(1),
            measure_start,
            deadline,
            drain_end
        ),
        Model2Window::Measured
    );
    assert_eq!(
        classify_model2_arrival(deadline, measure_start, deadline, drain_end),
        Model2Window::Drained
    );
    assert_eq!(
        classify_model2_arrival(
            drain_end - Duration::from_nanos(1),
            measure_start,
            deadline,
            drain_end
        ),
        Model2Window::Drained
    );
    assert_eq!(
        classify_model2_arrival(drain_end, measure_start, deadline, drain_end),
        Model2Window::AfterDrain
    );
}

#[tokio::test]
async fn model2_timestamps_after_receive_and_separates_drain_from_measured_responses() {
    timeout(Duration::from_secs(5), async {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let config = LynnClientConfigBuilder::new()
            .with_server_addr(listener.local_addr().unwrap())
            .unwrap()
            .with_server_single_channel_size(8)
            .with_reconnect_max_attempts(1)
            .build();
        let client = LynnClient::new_with_config(config).await.start().await;
        assert!(client.is_connected());

        let t0 = Instant::now();
        let measure_start = t0 + Duration::from_millis(120);
        let deadline = t0 + Duration::from_millis(280);
        let drain = Duration::from_millis(250);

        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut held_frames = Vec::new();
            // Collect frames arriving during warmup/measured window and release controlled replies
            // at exact window phases:
            //   - 1 reply during warmup (< measure_start)
            //   - 2 replies during measured window ([measure_start, deadline))
            //   - 3 replies during drain window ([deadline, deadline + drain))
            loop {
                let Ok(Ok((header, body))) =
                    timeout(Duration::from_millis(20), read_lynn_frame(&mut socket)).await
                else {
                    break;
                };
                if body[0] == 1 {
                    held_frames.push((header, body));
                    if held_frames.len() >= 6 {
                        break;
                    }
                }
            }
            assert!(
                held_frames.len() >= 6,
                "expected at least 6 requests queued before releasing replies"
            );

            // 1) Warmup reply (well before measure_start)
            let (h, b) = &held_frames[0];
            socket.write_all(h).await.unwrap();
            socket.write_all(b).await.unwrap();

            // 2) Wait until strictly inside [measure_start, deadline)
            let wait_measure = (measure_start + Duration::from_millis(40))
                .saturating_duration_since(Instant::now());
            sleep(wait_measure).await;
            for (h, b) in &held_frames[1..3] {
                socket.write_all(h).await.unwrap();
                socket.write_all(b).await.unwrap();
            }

            // 3) Wait until strictly inside [deadline, deadline + drain)
            let wait_drain =
                (deadline + Duration::from_millis(40)).saturating_duration_since(Instant::now());
            sleep(wait_drain).await;
            for (h, b) in &held_frames[3..6] {
                socket.write_all(h).await.unwrap();
                socket.write_all(b).await.unwrap();
            }

            // Keep socket open until client finishes drain window.
            let _ = timeout(
                Duration::from_secs(2),
                socket.read_to_end(&mut Vec::new()),
            )
            .await;
        });

        let request = HandlerResult::new_with_send_to_server(1, vec![b'a'; 4].into()).unwrap();
        let res = model2::model2_client(
            client,
            request,
            4,
            Model2Schedule {
                measure_start,
                deadline,
                drain,
            },
        )
        .await;

        assert_eq!(res.exit, "window_complete");
        assert_eq!(
            res.warmup_responses, 1,
            "reply received before measure_start must be accounted as warmup"
        );
        assert_eq!(
            res.responses, 2,
            "only replies received strictly inside [measure_start, deadline) may count toward steady-state responses"
        );
        assert_eq!(
            res.drained_responses, 3,
            "replies received inside [deadline, deadline + drain) must be tracked in drained_responses, not responses"
        );
        assert!(res.total_received() <= res.total_sent());
        assert!(res.succeeded());

        server.await.unwrap();
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn model2_rejects_silent_server_corrupt_payload_and_duplicate_replies() {
    // Case A: silent server (0 replies) must NOT succeed even if sender enqueues requests.
    timeout(Duration::from_secs(3), async {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let config = LynnClientConfigBuilder::new()
            .with_server_addr(listener.local_addr().unwrap())
            .unwrap()
            .with_server_single_channel_size(4)
            .with_reconnect_max_attempts(1)
            .build();
        let client = LynnClient::new_with_config(config).await.start().await;
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let _ = timeout(Duration::from_secs(2), socket.read_to_end(&mut Vec::new())).await;
        });
        let now = Instant::now();
        let request = HandlerResult::new_with_send_to_server(1, vec![b'a'; 8].into()).unwrap();
        let res = model2::model2_client(
            client,
            request,
            8,
            Model2Schedule {
                measure_start: now,
                deadline: now + Duration::from_millis(60),
                drain: Duration::from_millis(60),
            },
        )
        .await;
        assert!(res.requests > 0);
        assert_eq!(res.responses, 0);
        assert_eq!(res.drained_responses, 0);
        assert!(
            !model2::model2_cell_succeeded(1, &[res], true),
            "silent server returning 0 responses must fail model2 cell accounting"
        );
        server.await.unwrap();
    })
    .await
    .unwrap();

    // Case B: corrupt payload must trigger payload_mismatch and fail accounting.
    timeout(Duration::from_secs(3), async {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let config = LynnClientConfigBuilder::new()
            .with_server_addr(listener.local_addr().unwrap())
            .unwrap()
            .with_server_single_channel_size(4)
            .with_reconnect_max_attempts(1)
            .build();
        let client = LynnClient::new_with_config(config).await.start().await;
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            loop {
                let (header, mut body) = read_lynn_frame(&mut socket).await.unwrap();
                if body[0] != 1 {
                    continue;
                }
                body[3] = b'z';
                socket.write_all(&header).await.unwrap();
                socket.write_all(&body).await.unwrap();
                break;
            }
            let _ = timeout(Duration::from_secs(2), socket.read_to_end(&mut Vec::new())).await;
        });
        let now = Instant::now();
        let request = HandlerResult::new_with_send_to_server(1, vec![b'a'; 8].into()).unwrap();
        let res = model2::model2_client(
            client,
            request,
            8,
            Model2Schedule {
                measure_start: now,
                deadline: now + Duration::from_millis(120),
                drain: Duration::from_millis(60),
            },
        )
        .await;
        assert_eq!(res.exit, "payload_mismatch");
        assert!(!res.succeeded());
        server.await.unwrap();
    })
    .await
    .unwrap();

    // Case C: server sending 2 replies per request violates total_received <= total_sent.
    timeout(Duration::from_secs(3), async {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let config = LynnClientConfigBuilder::new()
            .with_server_addr(listener.local_addr().unwrap())
            .unwrap()
            .with_server_single_channel_size(4)
            .with_reconnect_max_attempts(1)
            .build();
        let client = LynnClient::new_with_config(config).await.start().await;
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            loop {
                let Ok(Ok((header, body))) =
                    timeout(Duration::from_millis(200), read_lynn_frame(&mut socket)).await
                else {
                    break;
                };
                if body[0] != 1 {
                    continue;
                }
                // Reply 2 times for every incoming request so total_received > total_sent
                // regardless of how many frames the sender pushes.
                let mut closed = false;
                for _ in 0..2 {
                    if socket.write_all(&header).await.is_err()
                        || socket.write_all(&body).await.is_err()
                    {
                        closed = true;
                        break;
                    }
                }
                if closed {
                    break;
                }
            }
        });
        let now = Instant::now();
        let request = HandlerResult::new_with_send_to_server(1, vec![b'a'; 8].into()).unwrap();
        let res = model2::model2_client(
            client,
            request,
            8,
            Model2Schedule {
                measure_start: now,
                deadline: now + Duration::from_millis(80),
                drain: Duration::from_millis(120),
            },
        )
        .await;
        assert!(
            res.total_received() > res.total_sent(),
            "test setup must produce more received replies ({}) than sent requests ({})",
            res.total_received(),
            res.total_sent()
        );
        assert!(
            !res.succeeded(),
            "duplicate replies exceeding total_sent must fail model2 accounting"
        );
        server.await.unwrap();
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn model2_early_disconnect_during_window_fails_accounting() {
    timeout(Duration::from_secs(3), async {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let config = LynnClientConfigBuilder::new()
            .with_server_addr(listener.local_addr().unwrap())
            .unwrap()
            .with_server_single_channel_size(4)
            .with_reconnect_max_attempts(1)
            .with_reconnect_interval_secs(0)
            .build();
        let client = LynnClient::new_with_config(config).await.start().await;
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let _ = socket.read_u8().await;
            // Immediately close connection AND listener so reconnect cannot succeed.
            drop(socket);
            drop(listener);
        });
        let now = Instant::now();
        let request = HandlerResult::new_with_send_to_server(1, vec![b'a'; 8].into()).unwrap();
        let res = model2::model2_client(
            client,
            request,
            8,
            Model2Schedule {
                measure_start: now + Duration::from_millis(500),
                deadline: now + Duration::from_millis(700),
                drain: Duration::from_millis(100),
            },
        )
        .await;
        assert_ne!(res.exit, "window_complete");
        assert!(res.failure_in_warmup);
        assert!(!res.succeeded());
        server.await.unwrap();
    })
    .await
    .unwrap();
}

#[test]
fn model2_cell_succeeded_enforces_client_count_and_server_stop() {
    let healthy = model2::Model2ClientResult {
        requests: 100,
        responses: 95,
        warmup_requests: 20,
        warmup_responses: 20,
        drained_responses: 5,
        exit: "window_complete",
        failure_in_warmup: false,
    };
    assert!(healthy.succeeded());
    assert!(model2::model2_cell_succeeded(
        1,
        std::slice::from_ref(&healthy),
        true
    ));
    assert!(!model2::model2_cell_succeeded(
        1,
        std::slice::from_ref(&healthy),
        false
    ));
    assert!(!model2::model2_cell_succeeded(
        2,
        std::slice::from_ref(&healthy),
        true
    ));

    // Over-counting responses beyond total sent must fail even if exit == window_complete.
    let inflated = model2::Model2ClientResult {
        responses: 105,
        ..healthy.clone()
    };
    assert!(!inflated.succeeded());
    assert!(!model2::model2_cell_succeeded(1, &[inflated], true));

    // Zero measured responses must fail at cell level even if requests > 0 and drained_responses > 0.
    let zero_measured = model2::Model2ClientResult {
        responses: 0,
        drained_responses: 100,
        ..healthy
    };
    assert!(!model2::model2_cell_succeeded(1, &[zero_measured], true));
}

#[tokio::test]
async fn bench_echo_server_supports_port_flag_and_zero_copy_echo_roundtrip() {
    timeout(Duration::from_secs(10), async {
        let mut child = BenchEchoChild(
            Command::new(env!("CARGO_BIN_EXE_bench_echo_server"))
                .args(["--port", "0"])
                .stdout(Stdio::piped())
                .spawn()
                .unwrap(),
        );
        let stdout = child.0.stdout.take().unwrap();
        let line = tokio::task::spawn_blocking(move || {
            let mut line = String::new();
            BufReader::new(stdout).read_line(&mut line)?;
            Ok::<_, std::io::Error>(line)
        })
        .await
        .unwrap()
        .unwrap();
        let port: u16 = line
            .trim()
            .strip_prefix("READY ")
            .expect("bench_echo_server must emit READY <port>")
            .parse()
            .unwrap();
        assert!(port > 0);

        let config = LynnClientConfigBuilder::new()
            .with_server_addr(format!("127.0.0.1:{port}"))
            .unwrap()
            .with_server_single_channel_size(8)
            .with_reconnect_max_attempts(1)
            .build();
        let client = LynnClient::new_with_config(config).await.start().await;
        assert!(client.is_connected());

        let now = Instant::now();
        let request = HandlerResult::new_with_send_to_server(1, vec![b'a'; 128].into()).unwrap();
        let res = model2::model2_client(
            client,
            request,
            128,
            Model2Schedule {
                measure_start: now + Duration::from_millis(50),
                deadline: now + Duration::from_millis(250),
                drain: Duration::from_millis(150),
            },
        )
        .await;
        assert_eq!(res.exit, "window_complete");
        assert!(res.requests > 0);
        assert!(res.responses > 0);
        assert!(res.total_received() <= res.total_sent());
        assert!(res.succeeded());
    })
    .await
    .unwrap();
}
