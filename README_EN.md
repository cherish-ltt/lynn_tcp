<div align="center">
<img src="docs/logo.png" alt="lynn_tcp logo" width="280"/>
<h1>Lynn_tcp</h1>
<p>
  <a href="https://github.com/cherish-ltt/lynn_tcp/actions/workflows/rust-ci.yml">
    <img src="https://img.shields.io/github/actions/workflow/status/cherish-ltt/lynn_tcp/rust-ci.yml?branch=main" alt="Build Status"/>
  </a>
  <a href="https://crates.io/crates/lynn_tcp">
    <img src="https://img.shields.io/crates/v/lynn_tcp.svg" alt="crates.io version"/>
  </a>
  <a href="https://docs.rs/lynn_tcp">
    <img src="https://docs.rs/lynn_tcp/badge.svg" alt="documentation"/>
  </a>
  <a href="https://github.com/cherish-ltt/lynn_tcp/blob/main/LICENSE-MIT">
    <img src="https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue.svg" alt="license: MIT OR Apache-2.0"/>
  </a>
  <a href="https://www.rust-lang.org">
    <img src="https://img.shields.io/badge/rust-1.101.0+-orange.svg" alt="rust version"/>
  </a>
</p>
</div>

English | [简体中文](https://github.com/cherish-ltt/lynn_tcp/blob/main/README.md)

**Lynn_tcp** is a lightweight asynchronous TCP framework built on Tokio, with opt-in KCP, Spate UDP and TLS transports.

It adopts a **DDD (Domain-Driven Design) + Onion Architecture**, separating core domain logic from infrastructure concerns for better maintainability and extensibility.

v2.17.0 delivers zero-debt DDD/Onion architecture enforcement (`0/0`), Wave 1–6 hot-path throughput and per-connection memory optimizations, value-based config builders with zero-copy `InputBufVO::reply`, feature-gated minimal client dependencies, and upgrades of optional `kcp-ovo` to `=0.16.0` and `spate-udp` to `=0.5.2026122910` (standard QUIC v1 + TLS 1.3). See the [v2.17.0 changelog](docs/update_logs/v2.17.0.md) and [version history](docs/version.md).

---

### Keywords

- **Lightweight**: Concise code that is easy to learn and use
- **Concurrent & Performance**: Built on Tokio's excellent async runtime for high-concurrency multi-user connections
- **Low Latency**: Read-write separation design for minimal latency
- **Security**: Strong typing and memory safety guarantees of Rust
- **Production Ready**: Prometheus metrics, connection limiting, rate limiting, and heartbeat management built-in
- **Backpressure Protection**: Processing permits and response byte budgets support waiting, dynamic borrowing, and timeout protection against burst loss or unbounded memory

> **Tips**: Lynn_tcp is designed for <u>message forwarding</u> and <u>long-lived TCP game servers</u>.
>
> Quickly develop business scenarios with the framework — customize message parsing, encryption, routing, and more.

---

### Architecture

[![FlowChart v2](docs/FlowChart-v2.png)](docs/architecture.md)

See [Architecture & Lifecycle](docs/architecture.md) for details.

---

### Quick Start

Add to your `Cargo.toml` (optional features remain disabled by default):

```toml
[dependencies]
lynn_tcp = "=2.17.0"
tokio = { version = "1", features = ["macros", "net", "rt-multi-thread"] }
tracing-subscriber = "0.3"
```

For server-only and client-only dependency configurations, see [Quick Start](docs/quickstart.md). Topic documents are maintained in Chinese.

#### Minimal Server

```rust
use lynn_tcp::{lynn_server::*, lynn_tcp_dependents::*};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt::init();

    LynnServer::new()
        .await
        .add_router(1, ping_handler)
        .add_router(2, echo_handler)
        .add_router(3, broadcast_handler)
        .start()
        .await?;

    Ok(())
}

pub async fn ping_handler() -> HandlerResult {
    println!("📡 Ping received");
    HandlerResult::new_without_send()
}

pub async fn echo_handler(input_buf_vo: InputBufVO) -> HandlerResult {
    println!(
        "📨 Echo from {}: {} bytes",
        input_buf_vo.get_input_addr().unwrap(),
        input_buf_vo.payload_slice().len()
    );
    input_buf_vo
        .reply(2, input_buf_vo.payload_bytes())
        .expect("payload fits the protocol limit")
}

pub async fn broadcast_handler(clients_context: ClientsContext) -> HandlerResult {
    let addrs = clients_context.get_all_clients_addrs().await;
    HandlerResult::new_with_send(3, "hello everyone!".into(), addrs).expect("payload fits the protocol limit")
}
```

#### Minimal Client

```rust
use lynn_tcp::{
    lynn_client::LynnClient,
    lynn_tcp_dependents::*,
};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt::init();

    let mut client = LynnClient::new_with_addr("127.0.0.1:9177")
        .await
        .try_start()
        .await?;

    // Send a message (or clone a non-async sender handle via `client.sender()`)
    client
        .send_data(HandlerResult::new_with_send_to_server(2, "hello".into())?)
        .await?;

    // Receive response
    if let Some(response) = client.get_receive_data().await {
        println!("Received: {:?}", response.payload_slice());
    }

    Ok(())
}
```

---

### Examples

All examples are located in the [`examples/`](examples/) directory. Run them with:

| Example | Command | Description |
|---------|---------|-------------|
| `basic_server` | `cargo run --example basic_server` | Default server with 3 handler signatures |
| `custom_config_server` | `cargo run --example custom_config_server` | Server with custom Builder configuration |
| `custom_protocol` | `cargo run --example custom_protocol` | Custom message header/tail marks |
| `echo_server_client` | `cargo run --example echo_server_client` | **Full request-response cycle** (Client ↔ Server) |
| `multi_route_service` | `cargo run --example multi_route_service` | **Multi-route dispatch and verification** |
| `custom_protocol_full` | `cargo run --example custom_protocol_full` | Custom protocol with client support |
| `state_example` | `cargo run --example state_example` | **Global state injection** (`AppState<T>`) |
| `middleware_example` | `cargo run --example middleware_example` | Request authentication, context injection, timeout and error mapping |
| `session_push` | `cargo run --example session_push` | Register, return, push to the original session and await final close |
| `kcp_echo` | `cargo run --example kcp_echo --features kcp` | Plaintext KCP echo (UDP, trusted networks) |
| `spate_echo` | `cargo run --example spate_echo --features spate` | Plaintext Spate UDP echo (trusted networks only) |
| `spate_tls_echo` | `cargo run --example spate_tls_echo --features spate-tls` | **TLS 1.3 over Spate UDP** echo |
| `tls_example` | `cargo run --example tls_example --features tls` | **TLS 1.3 encrypted** server ↔ client |
| `metrics_example` | `cargo run --example metrics_example --features metrics` | Prometheus metrics integration |

The **`echo_server_client`** and **`multi_route_service`** examples are the best starting points for understanding Client ↔ Server communication.

---

### Documentation

| Topic | Document |
|------|----------|
| Quick start (dependencies, minimal examples, custom config) | [docs/quickstart.md](docs/quickstart.md) |
| Features and configuration (feature table, builders, backpressure, timeouts, reconnect) | [docs/configuration.md](docs/configuration.md) |
| Architecture and lifecycle (onion layers, server lifecycle, flow chart, roadmap) | [docs/architecture.md](docs/architecture.md) |
| TLS 1.3 transport encryption | [docs/tls.md](docs/tls.md) |
| KCP transport | [docs/kcp.md](docs/kcp.md) |
| KCP + TLS 1.3 | [docs/kcp-tls.md](docs/kcp-tls.md) |
| Spate UDP transport | [docs/spate.md](docs/spate.md) |
| Spate UDP + TLS 1.3 | [docs/spate-tls.md](docs/spate-tls.md) |
| Global state (dependency injection) | [docs/state.md](docs/state.md) |
| Request middleware | [docs/middleware.md](docs/middleware.md) |
| Background broadcast | [docs/background-broadcast.md](docs/background-broadcast.md) |
| Original-session push and close observation | [docs/session-handles.md](docs/session-handles.md) |
| Client automatic reconnection | [docs/client-reconnect.md](docs/client-reconnect.md) |
| Protocol parsing and length boundaries | [docs/protocol-errors.md](docs/protocol-errors.md) |
| Timed server draining | [docs/graceful-shutdown.md](docs/graceful-shutdown.md) |
| Monitoring and metrics | [METRICS.md](METRICS.md) |
| Benchmarks | [docs/benchmarks.md](docs/benchmarks.md) |
| FAQ | [docs/faq.md](docs/faq.md) |
| Version history and changelogs | [docs/version.md](docs/version.md) / [docs/update_logs/](docs/update_logs/) |
| Performance comparisons and validation archives | [TCP / KCP / Spate (Plain & TLS) Comparison](docs/transport-performance.md) |

---

### License

This project is dual-licensed under either of:

- MIT license ([LICENSE-MIT](LICENSE-MIT))
- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE))

at your option.

### Contribution

- Run `prek run --all-files` and resolve both warnings and errors. Use plain section comments and provide a `reason` for retained Clippy suppressions.

- Please read [AGENTS.md](AGENTS.md) first — it is the project's development constitution, defining commit conventions, CI standards, formatting/lint rules, testing requirements (coverage ≥ 80% via `cargo-llvm-cov`), and the release workflow. All pull requests and code reviews are checked against it.
- Before submitting, run locally: `cargo fmt --all`, `cargo clippy --all-targets -- -D warnings`, `cargo test`.
- Keep `README.md` and `README_EN.md` in sync when changing documentation, and follow the unified `docs/` document template.

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in Lynn_tcp by you shall be licensed as MIT OR Apache-2.0, without any additional terms or conditions.
