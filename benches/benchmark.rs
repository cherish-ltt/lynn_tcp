//! Standardized network benchmark for lynn_tcp (v2.0).
//!
//! Measures end-to-end throughput and latency of a lynn_tcp echo service on
//! the loopback interface. Two traffic models are supported, matching the
//! classic long-connection workloads the framework targets:
//!
//! - **Model 1 — request/response (ping-pong)**: every client keeps exactly
//!   one request in flight; the next request is sent only after the previous
//!   response arrived. Measures throughput *and* round-trip latency
//!   (avg/p50/p95/p99).
//! - **Model 2 — concurrent send/receive (pipelined)**: every client runs two
//!   tasks, one sending requests as fast as the bounded write channel allows,
//!   one receiving responses. Measures sustained throughput only.
//!
//! The server runs in a separate process over `127.0.0.1`; every
//! cell first warms up (not counted), then measures for a fixed window.
//!
//! # Run
//!
//! ```bash
//! # Full standard matrix: models 1+2 × clients 64/256/1024/4096, 3s warmup + 10s measured per cell
//! cargo bench --bench benchmark
//!
//! # Custom run
//! cargo bench --bench benchmark -- --model 1 --clients 64,512 --duration 15 --payload 256 --json results.json
//! ```
//!
//! Results are printed as a Markdown table and (optionally) written as JSON
//! for archival.

use std::{
    fmt::Write as _,
    net::SocketAddr,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use lynn_tcp::{
    bytes::Bytes,
    lynn_client::{LynnClient, LynnClientConfigBuilder},
    lynn_tcp_dependents::HandlerResult,
};

#[path = "support/model1.rs"]
mod model1;
#[path = "support/model2.rs"]
mod model2;
use model1::{ClientResult, DRAIN, model1_client};
use model2::{Model2ClientResult, Model2Schedule, model2_cell_succeeded, model2_client};

const METHOD_ID: u16 = 1;
/// Per-connection write channel capacity (bounds in-flight pipelined requests).
const CLIENT_CHANNEL_SIZE: usize = 8;
/// Connection attempts per client (benchmarks must fail fast, not reconnect).
const CONNECT_ATTEMPTS: usize = 1;

// CLI

struct Args {
    models: Vec<u8>,
    client_levels: Vec<usize>,
    duration: Duration,
    warmup: Duration,
    payload: usize,
    json: Option<String>,
}

impl Default for Args {
    fn default() -> Self {
        Self {
            models: vec![1, 2],
            client_levels: vec![64, 256, 1024, 4096],
            duration: Duration::from_secs(10),
            warmup: Duration::from_secs(3),
            payload: 128,
            json: None,
        }
    }
}

const USAGE: &str = "lynn_tcp benchmark
Usage: cargo bench --bench benchmark -- [OPTIONS]

Options:
  --model <all|1|2>          Traffic model(s) to run            [default: all]
  --clients <LIST>           Comma separated concurrency levels  [default: 64,256,1024,4096]
  --duration <SECS>          Measured window per cell            [default: 10]
  --warmup <SECS>            Warmup window per cell (uncounted)  [default: 3]
  --payload <BYTES>          Request/response payload size       [default: 128]
  --json <PATH>              Write results as JSON to PATH
  -h, --help                 Print this help";

fn parse_args() -> Result<Args, String> {
    let mut args = Args::default();
    let mut it = std::env::args().skip(1);
    while let Some(arg) = it.next() {
        match arg.as_str() {
            // `cargo bench` appends this flag to harness-less benchmarks.
            "--bench" => {},
            "--model" => {
                let v = it.next().ok_or("missing value for --model")?;
                args.models = match v.as_str() {
                    "all" => vec![1, 2],
                    "1" => vec![1],
                    "2" => vec![2],
                    other => return Err(format!("unknown model '{other}' (use all|1|2)")),
                };
            },
            "--clients" => {
                let v = it.next().ok_or("missing value for --clients")?;
                let mut levels = Vec::new();
                for part in v.split(',') {
                    let n: usize = part
                        .trim()
                        .parse()
                        .map_err(|_| format!("invalid client count '{part}'"))?;
                    if n == 0 {
                        return Err("client counts must be > 0".into());
                    }
                    levels.push(n);
                }
                if levels.is_empty() {
                    return Err("--clients needs at least one value".into());
                }
                args.client_levels = levels;
            },
            "--duration" => args.duration = parse_secs(&it.next(), "--duration")?,
            "--warmup" => args.warmup = parse_secs(&it.next(), "--warmup")?,
            "--payload" => {
                let v = it.next().ok_or("missing value for --payload")?;
                args.payload = v.parse().map_err(|_| format!("invalid payload '{v}'"))?;
                if args.payload == 0 {
                    return Err("--payload must be > 0".into());
                }
            },
            "--json" => args.json = Some(it.next().ok_or("missing value for --json")?),
            "-h" | "--help" => {
                println!("{USAGE}");
                std::process::exit(0);
            },
            other => return Err(format!("unknown argument '{other}'\n\n{USAGE}")),
        }
    }
    Ok(args)
}

fn parse_secs(value: &Option<String>, flag: &str) -> Result<Duration, String> {
    let v = value.clone().ok_or(format!("missing value for {flag}"))?;
    let secs: u64 = v.parse().map_err(|_| format!("invalid seconds '{v}'"))?;
    if secs == 0 {
        return Err(format!("{flag} must be > 0"));
    }
    Ok(Duration::from_secs(secs))
}

// harness plumbing

/// One completed benchmark cell.
struct CellResult {
    model: u8,
    clients: usize,
    payload: usize,
    requests: u64,
    responses: u64,
    /// Valid replies received during `[deadline, deadline + DRAIN)` (model 2 only).
    /// Recorded for total-delivery auditing; excluded from steady-state `responses`
    /// and `throughput_rps`.
    drained_responses: u64,
    /// Warmup requests enqueued before `measure_start` (model 2 only).
    warmup_requests: u64,
    /// Warmup responses received before `measure_start` (model 2 only).
    warmup_responses: u64,
    /// Round-trip latencies in nanoseconds (model 1 only).
    rtts_ns: Vec<u64>,
    client_results: Vec<ClientResult>,
    model2_results: Vec<Model2ClientResult>,
    server_stop_succeeded: bool,
    connection_setup_ms: f64,
}

impl CellResult {
    fn succeeded(&self) -> bool {
        if !self.server_stop_succeeded {
            return false;
        }
        if self.model == 1 {
            return self.client_results.len() == self.clients
                && self.client_results.iter().all(|client| {
                    client.exit == "window_complete"
                        && client.requests > 0
                        && client.requests == client.responses
                });
        }
        model2_cell_succeeded(
            self.clients,
            &self.model2_results,
            self.server_stop_succeeded,
        )
    }

    fn throughput_rps(&self, duration: Duration) -> f64 {
        self.responses as f64 / duration.as_secs_f64()
    }

    fn latency_ms_report(&self) -> (Option<f64>, Option<u64>, Option<u64>, Option<u64>) {
        if self.rtts_ns.is_empty() {
            return (None, None, None, None);
        }
        let mut sorted = self.rtts_ns.clone();
        sorted.sort_unstable();
        let p = |frac: f64| sorted[((sorted.len() - 1) as f64 * frac) as usize];
        let avg = sorted.iter().sum::<u64>() as f64 / sorted.len() as f64;
        (
            Some(avg / 1e6),
            Some(p(0.50) / 1_000),
            Some(p(0.95) / 1_000),
            Some(p(0.99) / 1_000),
        )
    }
}

/// Raises the soft file-descriptor limit when needed so high-concurrency
/// cells do not fail on conservative defaults.
fn raise_fd_limit() {
    const TARGET: libc::rlim_t = 32_768;
    unsafe {
        let mut rl: libc::rlimit = std::mem::zeroed();
        if libc::getrlimit(libc::RLIMIT_NOFILE, &mut rl) != 0 {
            return;
        }
        if rl.rlim_cur >= TARGET {
            return;
        }
        rl.rlim_cur = rl.rlim_max.min(TARGET);
        if libc::setrlimit(libc::RLIMIT_NOFILE, &rl) == 0 {
            println!(" raised fd soft limit to {}", rl.rlim_cur);
        }
    }
}

/// A benchmark server child process: one fresh server per cell, so cells
/// are fully isolated (no leftover connections, queued events, or busy
/// scheduler threads from previous cells can pollute a measurement).
struct BenchServer {
    addr: SocketAddr,
    child: std::process::Child,
}

impl Drop for BenchServer {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl BenchServer {
    fn stop(&mut self) -> std::io::Result<()> {
        if std::env::var_os("LYNN_BENCH_SERVER_STATS").is_none() {
            return Ok(());
        }
        use std::io::Write as _;
        self.child
            .stdin
            .take()
            .ok_or_else(|| std::io::Error::other("missing server control pipe"))?
            .write_all(b"STOP\n")?;
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if let Some(status) = self.child.try_wait()? {
                return if status.success() {
                    Ok(())
                } else {
                    Err(std::io::Error::other(format!("server exited: {status}")))
                };
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        Err(std::io::Error::other("server shutdown deadline exceeded"))
    }
}

/// Polls until the server accepts TCP connections.
async fn wait_server(addr: SocketAddr) {
    #[cfg(feature = "kcp")]
    if std::env::var("LYNN_BENCH_TRANSPORT").as_deref() == Ok("kcp") {
        drop(connect_client(addr).await);
        return;
    }
    #[cfg(feature = "spate")]
    if std::env::var("LYNN_BENCH_TRANSPORT").as_deref() == Ok("spate") {
        drop(connect_client(addr).await);
        return;
    }
    for _ in 0..400 {
        if tokio::net::TcpStream::connect(addr).await.is_ok() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("echo server never became reachable at {addr}");
}

#[cfg(feature = "spate")]
struct BenchSpateCert {
    dir: std::path::PathBuf,
    cert_path: std::path::PathBuf,
    key_path: std::path::PathBuf,
    cert_der: Vec<u8>,
}

#[cfg(feature = "spate")]
impl Drop for BenchSpateCert {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

#[cfg(feature = "spate")]
static BENCH_SPATE_CERT: std::sync::OnceLock<BenchSpateCert> = std::sync::OnceLock::new();

#[cfg(feature = "spate")]
fn bench_spate_cert() -> &'static BenchSpateCert {
    BENCH_SPATE_CERT.get_or_init(|| {
        let certified = rcgen::generate_simple_self_signed(vec![
            "localhost".to_owned(),
            "127.0.0.1".to_owned(),
            "::1".to_owned(),
        ])
        .expect("generate benchmark Spate cert");
        let cert_der = certified.cert.der().to_vec();
        let key_der = certified.signing_key.serialize_der();
        let dir = std::env::temp_dir().join(format!(
            "lynn-bench-spate-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).expect("create benchmark Spate cert dir");
        let cert_path = dir.join("spate-cert.der");
        let key_path = dir.join("spate-key.der");
        std::fs::write(&cert_path, &cert_der).expect("write benchmark Spate cert");
        std::fs::write(&key_path, &key_der).expect("write benchmark Spate key");
        BenchSpateCert {
            dir,
            cert_path,
            key_path,
            cert_der,
        }
    })
}

/// Spawns the echo server (`bench_echo_server` binary) as an independent
/// process and waits for its `READY <port>` announcement.
fn spawn_echo_server(max_connections: usize) -> Result<BenchServer, String> {
    let _ = max_connections; // the server binary owns its capacity settings
    let exe = std::env::var_os("LYNN_BENCH_SERVER")
        .unwrap_or_else(|| env!("CARGO_BIN_EXE_bench_echo_server").into());
    let mut command = std::process::Command::new(exe);
    command
        .stdout(std::process::Stdio::piped())
        .stdin(std::process::Stdio::piped());
    #[cfg(feature = "spate")]
    if std::env::var("LYNN_BENCH_TRANSPORT").as_deref() == Ok("spate")
        && std::env::var_os("LYNN_BENCH_SPATE_CERT_DER").is_none()
    {
        let cert = bench_spate_cert();
        command
            .env("LYNN_BENCH_SPATE_CERT_DER", &cert.cert_path)
            .env("LYNN_BENCH_SPATE_KEY_DER", &cert.key_path);
    }
    let mut child = command
        .spawn()
        .map_err(|error| format!("spawn bench_echo_server failed: {error}"))?;
    let Some(stdout) = child.stdout.take() else {
        return Err("bench_echo_server did not expose stdout".to_string());
    };
    let mut ready_line = String::new();
    {
        use std::io::BufRead as _;
        let mut reader = std::io::BufReader::new(stdout);
        reader
            .read_line(&mut ready_line)
            .map_err(|error| format!("read READY line from server failed: {error}"))?;
    }
    let port: u16 = ready_line
        .trim()
        .strip_prefix("READY ")
        .and_then(|rest| rest.parse().ok())
        .ok_or_else(|| format!("unexpected server handshake line: '{ready_line}'"))?;
    let addr: SocketAddr = format!("127.0.0.1:{port}")
        .parse()
        .map_err(|error| format!("invalid server address 127.0.0.1:{port}: {error}"))?;
    Ok(BenchServer { addr, child })
}

async fn connect_client(addr: SocketAddr) -> LynnClient<'static> {
    // Connection storms can overflow the listen backlog or exhaust ephemeral
    // ports; retries are included in connection_setup_ms, outside the traffic window.
    for attempt in 0..5 {
        let config = LynnClientConfigBuilder::new()
            .with_server_addr(addr)
            .expect("valid addr")
            .with_server_single_channel_size(CLIENT_CHANNEL_SIZE)
            .with_reconnect_max_attempts(CONNECT_ATTEMPTS);
        #[cfg(feature = "kcp")]
        let config = if std::env::var("LYNN_BENCH_TRANSPORT").as_deref() == Ok("kcp") {
            config.with_kcp(match std::env::var("LYNN_BENCH_KCP_MODE").as_deref() {
                Ok("normal") => lynn_tcp::lynn_kcp::KcpConfig::normal_mode(),
                Ok("fast") | Err(_) => lynn_tcp::lynn_kcp::KcpConfig::default(),
                _ => panic!("LYNN_BENCH_KCP_MODE must be fast or normal"),
            })
        } else {
            config
        };
        #[cfg(feature = "spate")]
        let config = if std::env::var("LYNN_BENCH_TRANSPORT").as_deref() == Ok("spate") {
            let mut spate = lynn_tcp::lynn_spate::SpateConfig::default();
            let cert_der = if let Ok(path) = std::env::var("LYNN_BENCH_SPATE_CERT_DER") {
                std::fs::read(&path).expect("read LYNN_BENCH_SPATE_CERT_DER")
            } else {
                bench_spate_cert().cert_der.clone()
            };
            spate.endpoint = spate
                .endpoint
                .with_client_root_certs_der(&[spate_udp::CertificateDer::from(cert_der)])
                .expect("valid Spate client root cert");
            config.with_spate(spate)
        } else {
            config
        };
        #[cfg(feature = "tls")]
        let config = if let Ok(ca) = std::env::var("LYNN_BENCH_TLS_CA") {
            let mut tls = lynn_tcp::lynn_tls::TlsClientConfigBuilder::new().with_ca_cert_path(ca);
            if let Ok(name) = std::env::var("LYNN_BENCH_TLS_NAME") {
                tls = tls.with_server_name(name);
            }
            config.with_tls(tls.build())
        } else {
            config
        };
        let config = config.build();
        let client = LynnClient::new_with_config(config).await.start().await;
        if client.is_connected() {
            return client;
        }
        tokio::time::sleep(Duration::from_millis(200 * (attempt as u64 + 1))).await;
    }
    panic!("benchmark client failed to connect to {addr} after 5 attempts");
}

/// Connects `clients` benchmark clients in bounded batches, so the connect
/// storm does not overflow the server's accept backlog.
async fn connect_clients(addr: SocketAddr, clients: usize) -> Vec<LynnClient<'static>> {
    const BATCH: usize = 64;
    let mut connected = Vec::with_capacity(clients);
    let mut remaining = clients;
    while remaining > 0 {
        let batch = remaining.min(BATCH);
        remaining -= batch;
        let handles: Vec<_> = (0..batch)
            .map(|_| tokio::spawn(connect_client(addr)))
            .collect();
        for handle in handles {
            connected.push(handle.await.expect("client task panicked"));
        }
    }
    connected
}

fn build_request(payload: usize) -> HandlerResult {
    HandlerResult::new_with_send_to_server(METHOD_ID, Bytes::from(vec![b'a'; payload]))
        .expect("payload fits the protocol limit")
}

// model 1: ping-pong

async fn run_model1_cell(addr: SocketAddr, clients: usize, args: &Args) -> CellResult {
    let connecting = Instant::now();
    let mut connected = connect_clients(addr, clients).await;
    let connection_setup_ms = connecting.elapsed().as_secs_f64() * 1000.0;
    let request = build_request(args.payload);
    let t0 = Instant::now();
    let measure_start = t0 + args.warmup;
    let deadline = t0 + args.warmup + args.duration;

    let handles: Vec<_> = connected
        .drain(..)
        .map(|client| {
            tokio::spawn(model1_client(
                client,
                request.clone(),
                args.payload,
                measure_start,
                deadline,
            ))
        })
        .collect();

    let mut result = CellResult {
        model: 1,
        clients,
        payload: args.payload,
        requests: 0,
        responses: 0,
        drained_responses: 0,
        warmup_requests: 0,
        warmup_responses: 0,
        rtts_ns: Vec::new(),
        client_results: Vec::with_capacity(clients),
        model2_results: Vec::new(),
        server_stop_succeeded: true,
        connection_setup_ms,
    };
    for handle in handles {
        let mut client = match handle.await {
            Ok(client) => client,
            Err(error) => {
                eprintln!("model1 client task failed: {error}");
                ClientResult {
                    requests: 0,
                    responses: 0,
                    rtts_ns: Vec::new(),
                    exit: "task_failed",
                    failure_in_warmup: false,
                }
            },
        };
        result.responses += client.responses;
        result.requests += client.requests;
        result.rtts_ns.append(&mut client.rtts_ns);
        result.client_results.push(client);
    }
    result
}

// model 2: concurrent send/receive

async fn run_model2_cell(addr: SocketAddr, clients: usize, args: &Args) -> CellResult {
    let connecting = Instant::now();
    let mut connected = connect_clients(addr, clients).await;
    let connection_setup_ms = connecting.elapsed().as_secs_f64() * 1000.0;
    let request = build_request(args.payload);
    let t0 = Instant::now();
    let schedule = Model2Schedule {
        measure_start: t0 + args.warmup,
        deadline: t0 + args.warmup + args.duration,
        drain: DRAIN,
    };

    let handles: Vec<_> = connected
        .drain(..)
        .map(|client| {
            tokio::spawn(model2_client(
                client,
                request.clone(),
                args.payload,
                schedule,
            ))
        })
        .collect();

    let mut result = CellResult {
        model: 2,
        clients,
        payload: args.payload,
        requests: 0,
        responses: 0,
        drained_responses: 0,
        warmup_requests: 0,
        warmup_responses: 0,
        rtts_ns: Vec::new(),
        client_results: Vec::new(),
        model2_results: Vec::with_capacity(clients),
        server_stop_succeeded: true,
        connection_setup_ms,
    };
    for handle in handles {
        let client = match handle.await {
            Ok(client) => client,
            Err(error) => {
                eprintln!("model2 client task failed: {error}");
                Model2ClientResult {
                    requests: 0,
                    responses: 0,
                    warmup_requests: 0,
                    warmup_responses: 0,
                    drained_responses: 0,
                    exit: "task_failed",
                    failure_in_warmup: false,
                }
            },
        };
        result.requests += client.requests;
        result.responses += client.responses;
        result.drained_responses += client.drained_responses;
        result.warmup_requests += client.warmup_requests;
        result.warmup_responses += client.warmup_responses;
        result.model2_results.push(client);
    }
    result
}

// reporting

fn print_markdown(results: &[CellResult], args: &Args) {
    println!();
    println!(
        "| Model | Clients | Payload (B) | Requests | Responses | Throughput (resp/s) | Avg RTT (ms) | p50 (ms) | p95 (ms) | p99 (ms) |"
    );
    println!(
        "|:------|--------:|------------:|---------:|----------:|--------------------:|-------------:|---------:|---------:|---------:|"
    );
    for r in results {
        let (avg, p50, p95, p99) = r.latency_ms_report();
        let ms = |v: Option<u64>| {
            v.map_or_else(|| "—".to_string(), |v| format!("{:.3}", v as f64 / 1e3))
        };
        let avg = avg.map_or_else(|| "—".to_string(), |v| format!("{v:.3}"));
        let name = if r.model == 1 {
            "1 (ping-pong)"
        } else {
            "2 (pipelined)"
        };
        println!(
            "| {name} | {} | {} | {} | {} | {:.0} | {avg} | {} | {} | {} |",
            r.clients,
            r.payload,
            r.requests,
            r.responses,
            r.throughput_rps(args.duration),
            ms(p50),
            ms(p95),
            ms(p99),
        );
    }
    println!();
}

fn write_json(path: &str, results: &[CellResult], args: &Args) -> std::io::Result<()> {
    let transport = std::env::var("LYNN_BENCH_TRANSPORT").unwrap_or_else(|_| "tcp".into());
    let kcp_mode = std::env::var("LYNN_BENCH_KCP_MODE").unwrap_or_else(|_| "fast".into());
    let tls = std::env::var_os("LYNN_BENCH_TLS_CA").is_some();
    let cores = std::thread::available_parallelism().map_or(0, |n| n.get());
    let mut out = String::with_capacity(1024 + results.len() * 256);
    let _ = writeln!(
        out,
        "{{\n  \"meta\": {{\n    \"crate_version\": \"{}\",\n    \"os\": \"{}\",\n    \"arch\": \"{}\",\n    \"transport\": \"{transport}\",\n    \"kcp_mode\": \"{kcp_mode}\",\n    \"request_counter\": \"successful local enqueue counted by send start time; model-1 and model-2 replies payload-checked; model-2 steady-state responses counted strictly within [measure_start, deadline) by post-receive timestamp with drain replies tracked separately\",\n    \"logical_cores\": {cores},\n    \"topology\": \"loopback, echo server in an independent process (bench_echo_server binary)\",\n    \"payload_bytes\": {},\n    \"warmup_secs\": {},\n    \"duration_secs\": {},\n    \"client_channel_size\": {CLIENT_CHANNEL_SIZE},\n    \"unix_timestamp\": {}\n  }},\n  \"results\": [",
        env!("CARGO_PKG_VERSION"),
        std::env::consts::OS,
        std::env::consts::ARCH,
        args.payload,
        args.warmup.as_secs(),
        args.duration.as_secs(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0),
    );
    for (index, r) in results.iter().enumerate() {
        let client_outcomes = if r.model == 1 {
            r.client_results
                .iter()
                .map(|client| {
                    format!(
                        "{{\"requests\":{},\"responses\":{},\"exit\":\"{}\",\"failure_in_warmup\":{}}}",
                        client.requests, client.responses, client.exit, client.failure_in_warmup
                    )
                })
                .collect::<Vec<_>>()
                .join(",")
        } else {
            r.model2_results
                .iter()
                .map(|client| {
                    format!(
                        "{{\"requests\":{},\"responses\":{},\"drained_responses\":{},\"warmup_requests\":{},\"warmup_responses\":{},\"exit\":\"{}\",\"failure_in_warmup\":{}}}",
                        client.requests,
                        client.responses,
                        client.drained_responses,
                        client.warmup_requests,
                        client.warmup_responses,
                        client.exit,
                        client.failure_in_warmup
                    )
                })
                .collect::<Vec<_>>()
                .join(",")
        };
        let (avg, p50, p95, p99) = r.latency_ms_report();
        let latency_json = match (avg, p50, p95, p99) {
            (Some(avg), Some(p50), Some(p95), Some(p99)) => {
                format!(
                    "{{\"avg_ms\": {avg:.3}, \"p50_ms\": {}, \"p95_ms\": {}, \"p99_ms\": {}}}",
                    p50 as f64 / 1e3,
                    p95 as f64 / 1e3,
                    p99 as f64 / 1e3
                )
            },
            _ => "null".to_string(),
        };
        let _ = writeln!(
            out,
            "    {{\"model\": {}, \"clients\": {}, \"tls\": {tls}, \"connection_setup_ms\": {}, \"requests\": {}, \"responses\": {}, \"drained_responses\": {}, \"warmup_requests\": {}, \"warmup_responses\": {}, \"throughput_rps\": {:.1}, \"latency\": {}, \"success\": {}, \"server_stop_succeeded\": {}, \"client_outcomes\": [{}]}}{}",
            r.model,
            r.clients,
            r.connection_setup_ms,
            r.requests,
            r.responses,
            r.drained_responses,
            r.warmup_requests,
            r.warmup_responses,
            r.throughput_rps(args.duration),
            latency_json,
            r.succeeded(),
            r.server_stop_succeeded,
            client_outcomes,
            if index + 1 == results.len() { "" } else { "," },
        );
    }
    let _ = writeln!(out, "  ]\n}}");
    std::fs::write(path, out)
}

// main

#[tokio::main]
async fn main() {
    let transport = std::env::var("LYNN_BENCH_TRANSPORT").unwrap_or_else(|_| "tcp".into());
    assert!(
        transport == "tcp" || transport == "kcp" || transport == "spate",
        "LYNN_BENCH_TRANSPORT must be tcp, kcp or spate"
    );
    #[cfg(not(feature = "kcp"))]
    assert!(transport != "kcp", "rebuild with --features kcp");
    #[cfg(not(feature = "spate"))]
    assert!(transport != "spate", "rebuild with --features spate");
    #[cfg(not(feature = "tls"))]
    assert!(
        std::env::var_os("LYNN_BENCH_TLS_CA").is_none(),
        "rebuild with --features tls"
    );
    println!("transport: {transport}");
    let args = match parse_args() {
        Ok(args) => args,
        Err(err) => {
            eprintln!("{err}");
            std::process::exit(2);
        },
    };

    // Logging is off by default: tracing log storms (e.g. broken-pipe errors
    // from torn-down connections) serialize on the stdout lock and would
    // poison the measurement. Set LYNN_BENCH_LOGS=1 to debug.
    if std::env::var("LYNN_BENCH_LOGS").is_ok() {
        let _ = lynn_tcp::tracing_subscriber::fmt::try_init();
    }
    println!("lynn_tcp benchmark v{}", env!("CARGO_PKG_VERSION"));
    println!(
        "models {:?} | clients {:?} | payload {} B | warmup {}s | duration {}s",
        args.models,
        args.client_levels,
        args.payload,
        args.warmup.as_secs(),
        args.duration.as_secs()
    );
    raise_fd_limit();

    let max_clients = args.client_levels.iter().copied().max().unwrap_or(1);
    let server_capacity = max_clients * 2;

    let mut results = Vec::with_capacity(args.models.len() * args.client_levels.len());
    for &model in &args.models {
        for &clients in &args.client_levels {
            print!(
                "running model {model} with {clients} clients (warmup {}s + measured {}s)... ",
                args.warmup.as_secs(),
                args.duration.as_secs()
            );
            let started = Instant::now();
            let Ok(mut server) = spawn_echo_server(server_capacity) else {
                eprintln!("benchmark setup failed");
                std::process::exit(1);
            };
            let addr = server.addr;
            wait_server(addr).await;
            let mut result = if model == 1 {
                run_model1_cell(addr, clients, &args).await
            } else {
                run_model2_cell(addr, clients, &args).await
            };
            if let Err(error) = server.stop() {
                result.server_stop_succeeded = false;
                eprintln!("benchmark server shutdown failed: {error}");
            }
            // Dropping the handle kills the server child process, giving
            // every cell a pristine server.
            drop(server);
            if model == 2 {
                let completed = result
                    .model2_results
                    .iter()
                    .filter(|client| client.exit == "window_complete")
                    .count();
                let disconnected = result.clients.saturating_sub(completed);
                if disconnected > 0 {
                    println!(
                        "{:.0} resp/s ({} responses + {} drained in {}s, {}/{} clients completed, {} disconnected, cell took {:.1}s)",
                        result.throughput_rps(args.duration),
                        result.responses,
                        result.drained_responses,
                        args.duration.as_secs(),
                        completed,
                        result.clients,
                        disconnected,
                        started.elapsed().as_secs_f64()
                    );
                } else {
                    println!(
                        "{:.0} resp/s ({} responses + {} drained in {}s, cell took {:.1}s)",
                        result.throughput_rps(args.duration),
                        result.responses,
                        result.drained_responses,
                        args.duration.as_secs(),
                        started.elapsed().as_secs_f64()
                    );
                }
            } else {
                println!(
                    "{:.0} resp/s ({} responses in {}s, cell took {:.1}s)",
                    result.throughput_rps(args.duration),
                    result.responses,
                    args.duration.as_secs(),
                    started.elapsed().as_secs_f64()
                );
            }
            results.push(result);
            if let Some(path) = &args.json
                && let Err(error) = write_json(path, &results, &args)
            {
                eprintln!("failed to write JSON to {path}: {error}");
                std::process::exit(1);
            }
        }
    }

    print_markdown(&results, &args);
    if let Some(path) = &args.json {
        println!("JSON results written to {path}");
    }
    if results.iter().any(|result| !result.succeeded()) {
        eprintln!("benchmark failed: incomplete client window or server shutdown failure");
        std::process::exit(1);
    }
}
