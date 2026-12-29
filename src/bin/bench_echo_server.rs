//! Standalone echo server used by the `benchmark` harness.
//!
//! Runs a lynn_tcp echo service as an independent process (like a real
//! deployment), so the load-generating benchmark client cannot interfere
//! with the server's scheduler. Prints `READY <port>` on stdout once the
//! listener is up; the benchmark harness kills the process after each cell.
//!
//! # Run (standalone)
//!
//! ```bash
//! cargo run --release --bin bench_echo_server -- --port 9177
//! ```

use lynn_tcp::{
    lynn_server::{LynnServer, LynnServerConfigBuilder},
    lynn_tcp_dependents::{HandlerResult, InputBufVO, InputBufVOTrait},
};

const METHOD_ID: u16 = 1;
const MAX_CONNECTIONS: usize = 32768;
const TASKPOOL: usize = 128;
/// The default per-IP connection limit (10) and rate limit (100/s) make
/// loopback load tests impossible; both are disabled here.
const UNLIMITED_PER_IP: usize = 0;
const UNLIMITED_RATE: u64 = 0;

async fn echo_handler(input_buf_vo: InputBufVO) -> HandlerResult {
    let method_id = input_buf_vo.clone().get_method_id().unwrap_or(METHOD_ID);
    input_buf_vo
        .reply(method_id, input_buf_vo.payload_bytes())
        .expect("payload fits the protocol limit")
}

fn parse_port<I>(args: I) -> u16
where
    I: IntoIterator<Item = String>,
{
    let mut it = args.into_iter().skip(1);
    while let Some(arg) = it.next() {
        if arg == "--port" {
            return it
                .next()
                .and_then(|v| v.parse().ok())
                .expect("valid port after --port");
        }
        if let Some(rest) = arg.strip_prefix("--port=") {
            return rest.parse().expect("valid port after --port=");
        }
        if let Ok(port) = arg.parse() {
            return port;
        }
    }
    0
}

fn main() {
    let transport = std::env::var("LYNN_BENCH_TRANSPORT").unwrap_or_else(|_| "tcp".into());
    let kcp = transport == "kcp";
    let spate = transport == "spate";
    #[cfg(not(feature = "kcp"))]
    assert!(!kcp, "rebuild with --features kcp");
    #[cfg(not(feature = "spate"))]
    assert!(!spate, "rebuild with --features spate");
    let tls_cert = std::env::var("LYNN_BENCH_TLS_CERT").ok();
    let tls_key = std::env::var("LYNN_BENCH_TLS_KEY").ok();
    assert_eq!(
        tls_cert.is_some(),
        tls_key.is_some(),
        "configure both TLS certificate and key"
    );
    #[cfg(not(feature = "tls"))]
    assert!(tls_cert.is_none(), "rebuild with --features tls");
    let port = parse_port(std::env::args());
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(4)
        .enable_all()
        .build()
        .expect("server runtime");
    runtime.block_on(async move {
        let addr = format!("127.0.0.1:{port}");
        let config = LynnServerConfigBuilder::new()
            .with_addr(&addr)
            .expect("valid addr")
            .with_server_max_connections(MAX_CONNECTIONS)
            .with_server_max_taskpool_size(TASKPOOL)
            .with_max_connections_per_ip(UNLIMITED_PER_IP)
            .with_connection_rate_limit(UNLIMITED_RATE);
        #[cfg(feature = "kcp")]
        let config = if kcp {
            config.with_kcp(match std::env::var("LYNN_BENCH_KCP_MODE").as_deref() {
                Ok("normal") => lynn_tcp::lynn_kcp::KcpConfig::normal_mode(),
                Ok("fast") | Err(_) => lynn_tcp::lynn_kcp::KcpConfig::default(),
                _ => panic!("LYNN_BENCH_KCP_MODE must be fast or normal"),
            })
        } else {
            config
        };
        #[cfg(feature = "spate")]
        let config = if spate {
            let mut spate_config = lynn_tcp::lynn_spate::SpateConfig::default();
            if let Ok(routes) = std::env::var("LYNN_BENCH_SPATE_STREAM_ROUTES") {
                let mut route_count = 1usize;
                for pair in routes.split(',').filter(|s| !s.trim().is_empty()) {
                    let (method, stream_id) = pair
                        .split_once('=')
                        .expect("LYNN_BENCH_SPATE_STREAM_ROUTES entries must be method=stream_id");
                    let method: u16 = method.trim().parse().expect("valid method id");
                    let stream_id: u64 = stream_id.trim().parse().expect("valid stream id");
                    spate_config = spate_config.with_stream_route(method, stream_id);
                    route_count += 1;
                }
                spate_config.endpoint.max_concurrent_streams = spate_config
                    .endpoint
                    .max_concurrent_streams
                    .max(route_count);
            }
            if let (Ok(cert_path), Ok(key_path)) = (
                std::env::var("LYNN_BENCH_SPATE_CERT_DER"),
                std::env::var("LYNN_BENCH_SPATE_KEY_DER"),
            ) {
                let cert_bytes = std::fs::read(&cert_path).expect("read LYNN_BENCH_SPATE_CERT_DER");
                let key_bytes = std::fs::read(&key_path).expect("read LYNN_BENCH_SPATE_KEY_DER");
                spate_config.endpoint = spate_config
                    .endpoint
                    .with_server_cert_der(
                        vec![spate_udp::CertificateDer::from(cert_bytes)],
                        spate_udp::PrivateKeyDer::Pkcs8(spate_udp::PrivatePkcs8KeyDer::from(
                            key_bytes,
                        )),
                    )
                    .expect("valid Spate server DER cert/key");
            }
            config.with_spate(spate_config)
        } else {
            config
        };
        #[cfg(feature = "tls")]
        let config = match (tls_cert, tls_key) {
            (Some(cert), Some(key)) => {
                let mut tls_cfg = lynn_tcp::lynn_tls::TlsServerConfig::new(cert, key);
                if let Ok(client_ca) = std::env::var("LYNN_BENCH_TLS_CLIENT_CA") {
                    tls_cfg = tls_cfg.with_client_ca(client_ca);
                }
                config.with_tls(tls_cfg)
            },
            _ => config,
        };
        let config = config.build();
        let server = LynnServer::new_with_config(config)
            .await
            .add_router(METHOD_ID, echo_handler)
            .add_router(2, echo_handler)
            .add_router(3, echo_handler);
        let ready = server.startup_handle();
        let task = tokio::spawn(server.start());
        let addr = ready.wait().await.expect("server initialization");
        println!("READY {}", addr.port());
        use std::io::Write as _;
        std::io::stdout().flush().expect("flush READY line");

        task.await
            .expect("server task failed")
            .expect("server failed");
    });
}
