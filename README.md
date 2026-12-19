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
    <img src="https://img.shields.io/badge/rust-1.100.1+-orange.svg" alt="rust version"/>
  </a>
</p>
</div>

English | [简体中文](https://github.com/cherish-ltt/lynn_tcp/blob/main/README_ZH.md)

**Lynn_tcp** is a lightweight asynchronous TCP framework built on Tokio, with opt-in KCP, Spate UDP and TLS transports.

It adopts a **DDD (Domain-Driven Design) + Onion Architecture**, separating core domain logic from infrastructure concerns for better maintainability and extensibility.

### v2.8.0 - Event-Driven Reactor, Zero-Copy I/O & Code Slimming

- **Event-Driven Reactor & Lock-Free Dispatch**: Replaces the 512-worker sleep-backoff polling pool with the event-driven `EventManager` dispatcher; converts `Activity` and `LastActive` heartbeats to lock-free atomics (`AtomicUsize` / `AtomicU64`), `ServerTasks` shutdown admission to 16 cache-line-aligned shards, and `RateLimiter` to lock-free `DashMap<IpAddr, VecDeque<Instant>>`. Adds an O(1) frozen flat route table (`0..256`), borrowed `ParamContext<'_>` with inline first-poll synchronous fast path, single-`Arc` `SessionHandle`, and in-place `socket2::SockRef` socket tuning.
- **Full-Duplex `into_split` & Zero-Copy `Bytes` Pipeline**: Splits plain TCP streams via `TcpStream::into_split()` to remove `tokio::io::split`'s shared mutex; upgrades default receive reads to 16 KiB direct `BigBufReader::read_from` producing zero-copy `Bytes` slices throughout `InputBufVO` and `LynnUserSignal::SendResponse`; adds 8 KiB server response slab encoding and `write_coalesced` (64 KiB batch flushing when `write_timeout_secs == 0`) with batched Prometheus increments.
- **Code Slimming & Compatibility**: Removes dead `validation/`, stub `message_codec.rs`, unused `ToLynnError`, production `input_dto_build`, and unused `anyhow`, and consolidates config builders / `LynnStream` / `METRICS` via macros (-14.6% default-feature production LOC). Retains **100% public API compatibility**, all doc-tests, Rust **1.100.1**, `tokio = "=1.54.1"`, `bytes = "=1.12.2"`, optional `kcp-ovo = "=0.11.0"`, and optional `spate-udp = "=0.1.2026121818"`.
- **v2.8.0 Benchmark Highlights (Apple M1 Pro, macOS loopback, 2026-12-19)**: Model 2 (pipelined) reaches **719k / 719k / 962k / 371k resp/s** at 64–4096 clients (**3.76×–11.60×** over the archived `v2.0.0-rc.3` baseline on the same machine, with every 4096-client cell completing cleanly); Model 1 p99 tail latency drops to `3.968 ms` @256c and `14.766 ms` @1024c. See [docs/benchmark/v2.8.0-apple-m1-pro.json](docs/benchmark/v2.8.0-apple-m1-pro.json).

Previous release notes: [v2.7.2 changelog](docs/update_logs/v2.7.2.md), [v2.7.1 changelog](docs/update_logs/v2.7.1.md), [v2.7.0 changelog](docs/update_logs/v2.7.0.md), [v2.6.0 changelog](docs/update_logs/v2.6.0.md), [docs/version.md](docs/version.md).

This release pins Rust **1.100.1**, Tokio/bytes **1.54.1/1.12.2**, optional kcp-ovo **0.11.0** and optional spate-udp **0.1.2026121818**.
TCP stays the default, plain KCP stays unencrypted and unauthenticated, and Spate is an additional opt-in plaintext UDP transport (see [Spate configuration and native limitations](docs/spate.md)); the optional `spate-tls` feature adds TLS 1.3 over Spate (see [Spate+TLS](docs/spate-tls.md)). Existing
handlers and valid frame formats remain supported. Direct users of older upstream KCP
configuration types must upgrade that dependency or use `lynn_kcp::KcpOptions`; see
[KCP migration and scenarios](docs/kcp.md). Upgrades from before v2.4.0 still require removing
duplicate built-in [metrics updates](METRICS.md), and earlier users must apply the
[v2.3.0 return-type changes](docs/update_logs/v2.3.0.md).

---

### Keywords

- **Lightweight**: Concise code that is easy to learn and use
- **Concurrent & Performance**: Built on Tokio's excellent async runtime for high-concurrency multi-user connections
- **Low Latency**: Read-write separation design for minimal latency
- **Security**: Strong typing and memory safety guarantees of Rust
- **Production Ready**: Prometheus metrics, connection limiting, rate limiting, and heartbeat management built-in

> **Tips**: Lynn_tcp is designed for <u>message forwarding</u> and <u>long-lived TCP game servers</u>.
>
> Quickly develop business scenarios with the framework — customize message parsing, encryption, routing, and more.

---

### Architecture

Lynn_tcp v2.0 is organized into three clean layers following the Onion Architecture pattern:

```
┌─────────────────────────────────────┐
│         Interface Layer             │  ← Public API
│   (lynn_server / lynn_client / ...) │
├─────────────────────────────────────┤
│         Application Layer           │  ← Orchestration: server/client startup
│   (LynnServer / LynnClient)         │
├─────────────────────────────────────┤
│          Domain Layer               │  ← Pure business logic
│   (Router / Handler / Model)        │
├─────────────────────────────────────┤
│       Infrastructure Layer          │  ← Concrete implementations
│   (TCP / Metrics / Limiter)         │
└─────────────────────────────────────┘
```

---

### Server Lifecycle

Use `startup_handle()` before consuming the server in `start()` to wait for configuration,
binding, TLS acceptor and worker initialization. `wait()` returns the actual `SocketAddr`,
including a nonzero port when binding `127.0.0.1:0`; TCP, TLS and KCP use the same API.
`ServerStartupError::Failed` reports initialization failure (the original error remains in
`start()`), while `Cancelled` means the owner ended before readiness. Cloned observers retain
the result for late waits and do not keep the server alive. Success describes initialization,
not ongoing health or a completed client handshake. See the runnable `middleware_example`.

```rust,no_run
# use lynn_tcp::lynn_server::LynnServer;
# async fn example() -> Result<(), Box<dyn std::error::Error>> {
let server = LynnServer::new_with_addr("127.0.0.1:0").await;
let ready = server.startup_handle();
let task = tokio::spawn(server.start());
let addr = ready.wait().await?; // Start dependent clients with this address.
task.await??;
# Ok(())
# }
```

For planned shutdown, use `start_with_shutdown(signal, grace).await`. After initialization,
the application signal starts one total grace period and stops new sessions, requests and
background broadcasts and session pushes. Accepted handlers and middleware, including replies to other connections,
finish before writers drain and close TCP/TLS/KCP/KCP+TLS/Spate/Spate+TLS. The result distinguishes `Drained`, `Incomplete`
(a handler/enqueue/transport failure) and `TimedOut`; zero grace forces cancellation. It waits for
cooperative tasks, KCP drivers and Spate completion wrappers to release their resources, but cannot preempt synchronous code
that never yields. KCP keeps its listener until both transport halves and the driver are released.
KCP+TLS sends `close_notify` before acknowledged KCP EOF; Spate+TLS sends `close_notify` before acknowledged Spate FIN.
Pending authentication is cancelled at the boundary.
`Drained` is transport completion, not a business delivery acknowledgement.
See the [shutdown contract](docs/graceful-shutdown.md) and run
`cargo run --example graceful_shutdown --no-default-features --features server`.

Dropping a server or cancelling `LynnServer::start()` / `start_with_shutdown()` cancels its workers, handlers, heartbeat, pending handshakes and active connections. Cancellation is asynchronous and does not drain queued requests/responses or guarantee a graceful TLS shutdown; complete required exchanges before cancelling.

TLS connection setup runs outside business workers, with at most the configured worker count in flight. Excess handshakes are rejected immediately; each retains its global/per-IP connection permits and the existing 10-second handshake timeout. Plain TCP setup is unchanged.

### Quick Start

#### Dependencies

Add to your `Cargo.toml`:

**Default server + client** (optional features remain disabled):

```toml
[dependencies]
lynn_tcp = "=2.8.0"
tokio = { version = "1", features = ["macros", "net", "rt-multi-thread"] }
tracing-subscriber = "0.3"
```

**Server only**:

```toml
[dependencies]
lynn_tcp = { version = "=2.8.0", default-features = false, features = ["server"] }
tokio = { version = "1", features = ["macros", "net", "rt-multi-thread"] }
tracing-subscriber = "0.3"
```

**Client only**:

```toml
[dependencies]
lynn_tcp = { version = "=2.8.0", default-features = false, features = ["client"] }
tokio = { version = "1", features = ["macros", "net", "rt-multi-thread"] }
tracing-subscriber = "0.3"
```

`LynnServer::start().await` returns `lynn_tcp::Result<()>`; propagate or handle startup errors (including bind and TLS initialization failures). Code that expects unit output, such as `JoinHandle<()>`, must adapt to the new result type.

The server taskpool must contain at least one worker; a zero value returns a configuration error before listening. This also applies to the deprecated threadpool setter, without changing other settings where zero disables a limit.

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
    let addr = input_buf_vo.get_input_addr().unwrap();
    println!("📨 Echo from: {}", addr);
    HandlerResult::new_without_send()
}

pub async fn broadcast_handler(clients_context: ClientsContext) -> HandlerResult {
    let addrs = clients_context.get_all_clients_addrs().await;
    HandlerResult::new_with_send(3, "hello everyone!".into(), addrs).expect("payload fits the protocol limit")
}
```

#### Server with Custom Config

```rust
use lynn_tcp::{lynn_server::*, lynn_tcp_dependents::*};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt::init();

    let config = LynnServerConfigBuilder::new()
        .with_addr("0.0.0.0:9876")?
        .with_server_max_connections(Some(&500))
        .with_server_max_taskpool_size(&256)
        .with_tcp_nodelay(&true)
        .with_tcp_keepalive_enabled(&true)
        .with_tcp_keepalive_time_secs(&120)
        .build();

    LynnServer::new_with_config(config)
        .await
        .add_router(1, my_handler)
        .start()
        .await?;

    Ok(())
}

pub async fn my_handler() -> HandlerResult {
    HandlerResult::new_without_send()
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
            .start()
            .await;

    // Send a message
    client.send_data(
        HandlerResult::new_with_send_to_server(1, "hello".into())?
    ).await?;

    // Receive response
    if let Some(response) = client.get_receive_data().await {
        println!("Received: {:?}", response.get_all_bytes());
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

### Features

| Feature | Description | Default |
|---------|-------------|---------|
| `server` | TCP server with multi-route async handlers, heartbeat, connection management | ✅ |
| `client` | TCP client for sending/receiving messages, automatic reconnection | ✅ |
| `metrics` | Prometheus integration (17 production metrics, HTTP /metrics endpoint) | ✅ (via `server`) |
| `kcp` | Optional plaintext UDP/KCP transport using kcp-ovo 0.11.0 | opt-in |
| `kcp-tls` | TLS 1.3 over KCP; enables `kcp` and `tls`, requires both runtime configurations | opt-in |
| `spate` | Optional plaintext Spate UDP transport using spate-udp 0.1.2026121818; cannot be combined with KCP | opt-in |
| `spate-tls` | TLS 1.3 over Spate UDP; enables `spate` and `tls`, requires both runtime configurations | opt-in |
| `tls` | TLS 1.3 transport encryption for server & client (rustls/ring) | ❌ opt-in |
| `seaorm` | Built-in SeaORM support: `with_db(...)` + `DbConn` state handle | ❌ opt-in |

> **Note**: `metrics` is automatically enabled when `server` is selected. To use it independently: `default-features = false, features = ["metrics"]`. `tls`, `kcp`, `kcp-tls`, `spate`, `spate-tls` and `seaorm` are disabled by default and must be enabled explicitly.

`client` and `server` compile independently, including with `tls`, `kcp`, `kcp-tls`, `spate`, or `spate-tls`. With no features enabled, the crate builds without either transport API. Examples, integration tests, and benchmark targets require their declared roles; CI also retains `kcp,tls` without `kcp-tls`, `client,server,spate,tls` without `spate-tls`, and `client,server,spate,kcp` to verify that unapproved runtime combinations fail explicitly. Spate cannot be combined with KCP; combining Spate with TLS requires `spate-tls`, and no transport mode falls back to another.

The metrics HTTP endpoint accepts TCP-fragmented request lines for `/metrics` and `/health`.
Each request line must end with CRLF within 1024 bytes and 5 seconds; oversized or incomplete
requests close the connection. Unknown paths still return HTTP 404.

---

### Automatic Transport Metrics

With `server` enabled, accepted server connections, active/closed/setup-failed
connections, decoded frames, completed response writes, frame sizes and handler
durations are collected automatically. The byte counters measure successful
server-side frame I/O, including partial writes and framing; TLS and Spate+TLS
count decrypted framework bytes, and all transports exclude handshakes, encryption
overhead, KCP/Spate ACKs, retransmissions, DPLPMTUD probes and TCP/UDP/IP headers.
Clients and the metrics HTTP listener do not contribute to these counters.

Remove manual increments of these built-in counters when upgrading; use separate
application metric names for business events. Process memory, threads, queue size
and OS retransmissions still require an external/manual collector. See
[METRICS.md](METRICS.md) for exact boundaries, cancellation limits and migration.

### Available Configuration (LynnServerConfigBuilder)

| Method | Description | Default |
|--------|-------------|---------|
| `with_addr()` | Server listen address | `0.0.0.0:9177` |
| `with_server_max_connections()` | Max accepted connections, including queued/TLS handshakes and active sessions (`None` = unlimited) | `1000` |
| `with_server_max_taskpool_size()` | Async task pool size (throughput) | `512` |
| `with_server_single_process_permit()` | Max queued/running requests per connection (0 = reject requests) | `14` |
| `with_server_check_heart_interval()` | Heartbeat check interval (s) | `5` |
| `with_server_check_heart_timeout_time()` | Heartbeat timeout (s) | `30` |
| `with_tcp_nodelay()` | TCP_NODELAY (disable Nagle) | `true` |
| `with_tcp_keepalive_enabled()` | TCP keep-alive | `false` |
| `with_tcp_keepalive_time_secs()` | Keep-alive interval (s) | `60` |
| `with_message_header_mark()` | Custom message header mark | `0x23D9` |
| `with_message_tail_mark()` | Custom message tail mark | `0x1E27` |
| `with_max_connections_per_ip()` | Max active connections per IP (0 = disabled) | `10` |
| `with_connection_rate_limit()` | Connection rate (per second; 0 = disabled) | `100` |
| `with_read_timeout_secs()` | Read-idle timeout (s, 0 = disabled) | `0` |
| `with_write_timeout_secs()` | Per-response write and shutdown timeout (s, 0 = disabled) | `0` |
| `with_recv_buffer_size()` | Receive buffer (bytes) | `8192` |
| `with_send_buffer_size()` | Send buffer (bytes) | `8192` |
| `with_kcp()` *(feature `kcp`)* | Select plaintext KCP instead of TCP (see [KCP guide](docs/kcp.md)) | off |
| `with_spate()` *(feature `spate`)* | Select Spate UDP instead of TCP (combine with `with_tls` via `spate-tls`; cannot be combined with KCP) | off |
| `with_tls()` *(feature `tls`)* | Enable TLS 1.3 with a `TlsServerConfig` | off |
| `with_tls_cert_paths()` *(feature `tls`)* | Enable TLS 1.3 from PEM cert/key paths | off |

Reactor workers cap their idle backoff without counter wraparound and resume processing
when work arrives, including after extended idle periods.

I/O timeouts apply to both plain TCP and TLS after the handshake. Any received bytes renew
the read-idle deadline; this is not a total-frame deadline. The write deadline covers a
response and its flush, with a separate deadline for final shutdown. A timeout closes
the connection and reclaims its quota; partially written responses are never retried.
Every response is flushed, including small TLS responses; zero disables the deadline, not flushing.

### Available Configuration (LynnClientConfigBuilder)

| Method | Description | Default |
|--------|-------------|---------|
| `with_server_addr()` | Server address to connect to | — |
| `with_server_single_channel_size()` | Per-connection channel capacity | `64` |
| `with_server_check_heart_interval()` | Heartbeat send interval (s) | `5` |
| `with_message_header_mark()` / `with_message_tail_mark()` | Custom message marks | `9177` / `7719` |
| `with_reconnect_max_attempts()` | Connect attempts per session (initial connect & each reconnect) | `3` |
| `with_reconnect_interval_secs()` | Delay between attempts (s) | `1` |
| `with_connect_timeout_secs()` | Per-attempt connect/TLS-handshake timeout (s) | `3` |
| `with_kcp()` *(feature `kcp`)* | Select plaintext KCP instead of TCP (see [KCP guide](docs/kcp.md)) | off |
| `with_spate()` *(feature `spate`)* | Select Spate UDP instead of TCP (combine with `with_tls` via `spate-tls`; cannot be combined with KCP) | off |
| `with_tls()` *(feature `tls`)* | Enable TLS 1.3 with a `TlsClientConfig` (CA, SNI, mTLS) | off |

The client flushes each frame, so TLS backpressure does not leave the last request waiting
for another message or heartbeat. Write or flush failure ends the connection; partially
sent frames are not retried. Dropping the client can still cancel blocked flushing.

The first connection attempt is immediate. The reconnect interval applies after both
failed attempts and established connections ending, including peers that accept then
immediately close. Zero explicitly disables this delay; dropping the client cancels it.

---

### TCP, KCP Or Spate

TCP remains the default. Enable `kcp`, then use
`LynnServerConfigBuilder::with_kcp(KcpConfig::default())` and
`LynnClientConfigBuilder::with_kcp(KcpConfig::default())`, importing
`lynn_tcp::lynn_kcp::KcpConfig`. Both endpoints reuse the same handlers,
framing, routes and state. A single instance listens on one transport only.

The adapter uses the **low-level Kcp control block**, never the upstream
high-level Stream/Listener API. `KcpConfig::default()` is custom **fast**:
`nodelay=true, interval=10, fastresend=2, nocwnd=true`; new data and ACKs are
flushed immediately, not delayed until the timer. `KcpConfig::normal_mode()`
uses the upstream normal preset (false/100/0/false). Customize low-level
options via `KcpConfig::protocol` and the re-exported `KcpOptions`.

Stream/message mode is independent of fast/normal. This adapter requires
**message mode** for its HELLO/DATA/EOF envelope and explicitly rejects
`stream_mode=true`; it still exposes a byte stream to the framework. Fast
disables congestion-window control, not peer-window or queue bounds, and can
reduce network fairness. See [configuration and migration](docs/kcp.md) and
[historical 0.5.2/0.6.0 measurements](docs/kcp-v0.6.0-validation.md), including the 10%/20%/30%
packet-loss study and acceptance assessment, not a promise of TCP parity.

**Choose by workload:** prefer TCP for loopback/LAN, bulk throughput, or low-loss
traffic; use TCP+TLS when authentication and encryption are required. Consider KCP
fast for latency-sensitive small messages on controlled, lossy UDP paths only after
target-network validation. Historical 0.5.2, 128-byte, 32-client measurements at 20 ms RTT put
KCP at 94.5% of TCP without loss and 2.21/4.40/7.42 times TCP at 10%/20%/30% loss;
clean loopback reached only 29.9%. These are pre-release measurements, not SLA guarantees.
Normal is a conservative comparison preset, not a proven faster or production-safe choice.

```sh
cargo run --example kcp_echo --features kcp
# Isolated client: default-features = false, features = ["client", "kcp"]
# Isolated server: default-features = false, features = ["server", "kcp"]
LYNN_BENCH_TRANSPORT=kcp cargo bench --features kcp --bench benchmark -- --model 1 --clients 32,128
```

Plain KCP is **unencrypted and unauthenticated**. This adapter uses kcp-ovo's
28-byte big-endian header plus a Lynn session handshake/envelope; both peers
must use this adapter, and it is not standard KCP wire compatible. TLS with KCP
requires the explicit `kcp-tls` feature and matching configuration on both peers.
Enabling only `kcp,tls` still rejects that combination; no mode falls back to plaintext.

`KcpConfig::idle_timeout_secs` defaults to 60 and must be nonzero. Drop/abort is
asynchronous and discards queued data; a vanished UDP peer is reclaimed on idle
timeout, not immediately. Frames retain the existing 10 MiB body limit and are
split into bounded KCP messages. `send_data` means local queue acceptance;
KCP flush waits for transport ACKs, **not application delivery**. Complete an
application-level exchange before dropping its owner.

Rust **1.100.1** is required. This project retains exact Tokio/bytes pins at
**1.54.1/1.12.2** (including default TCP builds), although kcp-ovo 0.11.0 now accepts
compatible dependency ranges. The pinned kcp-ovo **0.11.0** retains the fixes for the global allocator conflict
([#36](https://github.com/cherish-ltt/kcp-ovo/issues/36)) and timeout backoff/deadlines
([#38](https://github.com/cherish-ltt/kcp-ovo/issues/38)) plus the 0.11.0 end-of-batch boundary fixes; application-owned allocators
are supported. Upstream still enables Tokio `full`. The adapter now uses borrowed
slices and `Vec<u8>` at upstream byte API boundaries; the custom fast preset is unchanged.
See the [v0.11.0 upgrade validation](docs/kcp-v0.11.0-validation.md) for the current upgrade and the
[v2.4.2 upgrade validation](docs/kcp-v0.8.0-validation.md) for the 0.8.0 API migration.
The [0.5.2/0.6.0 paired retest](docs/kcp-v0.6.0-validation.md) and earlier data remain
historical evidence, with gains and declines preserved. The separate
[KCP/TCP+TLS/KCP+TLS comparison](docs/kcp-tls-performance.md) uses a new development snapshot;
KCP remains optional without a speed guarantee.
Applications passing a separately imported upstream configuration must also upgrade
that dependency to 0.11.0, or use the `lynn_kcp::KcpOptions` re-export to avoid versioned type mismatches.
See [KCP transport contract](docs/kcp.md)
for lifecycle, bounds, metrics, security, interoperability and test details.

#### Spate UDP (feature `spate`)

Spate is an additional **opt-in plaintext UDP transport** built on the pinned
`spate-udp =0.1.2026121818` crate. Enable `spate`, then call
`LynnServerConfigBuilder::with_spate(SpateConfig::default())` and
`LynnClientConfigBuilder::with_spate(SpateConfig::default())`, importing
`lynn_tcp::lynn_spate::SpateConfig` (and `SpateOptions` for the re-exported
`spate_udp::EndpointConfig`). Both endpoints must use this adapter and the same
configuration; handlers, framing, routes, state, middleware and session APIs are
unchanged. A single instance listens on one transport only.

Plain Spate is **unauthenticated**, and it is not compatible with
standard QUIC, KCP or raw upstream high-level API users. HELLO
`\0lynn-spate/1` only confirms adapter readiness, not identity. Use plaintext
Spate only on trusted networks; use `spate-tls` (see below), TCP+TLS or
`kcp-tls` for untrusted networks. `spate` cannot be combined with `kcp`; without
`spate-tls`, combining `with_spate` with TLS is also rejected at runtime with
`LynnError::Config` (`Spate cannot be combined with KCP` /
`Spate cannot be combined with TLS`); there is no automatic fallback to TCP.

```rust
use lynn_tcp::{
    lynn_client::LynnClientConfigBuilder,
    lynn_server::LynnServerConfigBuilder,
    lynn_spate::SpateConfig,
};

let server = LynnServerConfigBuilder::new()
    .with_addr("127.0.0.1:9177")?
    .with_spate(SpateConfig::default())
    .build();
let client = LynnClientConfigBuilder::new()
    .with_server_addr("127.0.0.1:9177")?
    .with_spate(SpateConfig::default())
    .build();
```

`SpateConfig::default()` enforces a single stream (`max_concurrent_streams = 1`,
stream id `1`), disables migration stdout logging (`log_migrations = false`),
sets `idle_timeout = Some(60s)` and bounds `flush`/`shutdown` ACK waits with
`flush_timeout = Some(30s)` (`None` waits forever; zero is rejected). The adapter
replaces upstream's no-op `Stream::poll_flush` with `Connection::flush()` and
drives FIN plus a bounded ACK flush on shutdown. `flush` waits for transport ACKs,
**not application delivery**; missing ACK returns `TimedOut` and terminates the
connection without retrying partially written frames. Server handshakes are
bounded by `server_max_reactor_taskpool_size` and a 10-second deadline;
`EndpointConfig::max_connections` is capped to the configured server connection
limit when `Some(max)` is set (with `None` the upstream default 10,000 still
applies). Drop is asynchronous cancellation.

Native `spate-udp 0.1.2026121818` boundaries remain: **no in-order receive flow control**
(the ready queue uses an unbounded channel; `max_stream_ooo_bytes` bounds only
out-of-order data), **no path validation on connection migration** (and Lynn's
address-keyed online table keeps the original handshake address), **DPLPMTUD
probing cannot be disabled** (default 1337 grows to 4096/9181 after warmup), and
`SessionObserver` only approximates wrapper release (there is no upstream
`wait_closed`, and actor exit/peer ACK is not proven). See
[Spate configuration and native limitations](docs/spate.md) for the full contract.

```sh
cargo run --example spate_echo --features spate
# Isolated client: default-features = false, features = ["client", "spate"]
# Isolated server: default-features = false, features = ["server", "spate"]
LYNN_BENCH_TRANSPORT=spate cargo bench --features spate --bench benchmark -- --model 1 --clients 32,128
```

The [TCP/KCP fast/Spate tc netem baseline comparison (0.1.0)](docs/spate-performance.md),
[spate-udp 0.1.2026121723 upgrade validation](docs/spate-v0.1.2026121723-validation.md) and
[spate-udp 0.1.2026121818 upgrade validation](docs/spate-v0.1.2026121818-validation.md) record
132 paired runs each, including incomplete client windows and qdisc statistics;
results are specific to that environment and workload and do not establish a
universal advantage or TCP/KCP parity. Validate on the target network and retain
failed runs. Rust **1.100.1** and exact Tokio/bytes pins **1.54.1/1.12.2** are
required (also for default TCP builds), with `spate-udp =0.1.2026121818` and
`kcp-ovo =0.11.0` pinned.

### KCP + TLS 1.3 (feature `kcp-tls`)

Enable `features = ["kcp-tls"]` on both endpoints and configure **both** builders
with KCP and TLS. For an isolated role, use `default-features = false` and
`features = ["client", "kcp-tls"]` or `["server", "kcp-tls"]`.
The following snippet builds the paired configuration; certificate files are
loaded when starting each endpoint:

```rust
use lynn_tcp::{
    lynn_client::LynnClientConfigBuilder,
    lynn_kcp::KcpConfig,
    lynn_server::LynnServerConfigBuilder,
    lynn_tls::{TlsClientConfigBuilder, TlsServerConfig},
};

let server = LynnServerConfigBuilder::new()
    .with_addr("127.0.0.1:9177")?
    .with_kcp(KcpConfig::default())
    .with_tls(TlsServerConfig::new("server.pem", "server.key"))
    .build();
let client = LynnClientConfigBuilder::new()
    .with_server_addr("127.0.0.1:9177")?
    .with_kcp(KcpConfig::default())
    .with_tls(TlsClientConfigBuilder::new().with_ca_cert_path("ca.pem").build())
    .build();
```

The server certificate must contain the destination IP SAN, or set an explicit
`server_name` matching its DNS SAN. Optional mTLS reuses `with_client_ca` and a
paired client certificate/key. KCP+TLS rejects `danger_accept_invalid_certs`,
disables session resumption and 0-RTT, and exposes a connected client only after
the server confirms TLS authentication. Handshake work is bounded outside business
workers; one client attempt deadline covers KCP, TLS and the encrypted confirmation.

TLS protects the Lynn business byte stream. **KCP headers, ACKs, HELLO and DATA/EOF
control fields remain unauthenticated** and can still be disrupted; this is not a
DoS defense or proof of application delivery. Both endpoints must use the secure
HELLO mode. See [KCP+TLS configuration, migration and security boundaries](docs/kcp-tls.md).

The [independent-process comparison](docs/kcp-tls-performance.md) records all three
transports, connection setup, allocations, CPU and RSS, including failed rounds.
Its local 18-cell rerun matched 1,622,486 requests and responses; loopback results
and short measurement windows do not establish public-network performance.

### Spate + TLS 1.3 (feature `spate-tls`)

Enable `features = ["spate-tls"]` on both endpoints and configure **both** builders
with Spate and TLS. For an isolated role, use `default-features = false` and
`features = ["client", "spate-tls"]` or `["server", "spate-tls"]`.
The following snippet builds the paired configuration; certificate files are
loaded when starting each endpoint:

```rust
use lynn_tcp::{
    lynn_client::LynnClientConfigBuilder,
    lynn_server::LynnServerConfigBuilder,
    lynn_spate::SpateConfig,
    lynn_tls::{TlsClientConfigBuilder, TlsServerConfig},
};

let server = LynnServerConfigBuilder::new()
    .with_addr("127.0.0.1:9177")?
    .with_spate(SpateConfig::default())
    .with_tls(TlsServerConfig::new("server.pem", "server.key"))
    .build();
let client = LynnClientConfigBuilder::new()
    .with_server_addr("127.0.0.1:9177")?
    .with_spate(SpateConfig::default())
    .with_tls(TlsClientConfigBuilder::new().with_ca_cert_path("ca.pem").build())
    .build();
```

The server certificate must contain the destination IP SAN, or set an explicit
`server_name` matching its DNS SAN. Optional mTLS reuses `with_client_ca` and a
paired client certificate/key. Spate+TLS rejects `danger_accept_invalid_certs`,
disables session resumption and 0-RTT, and exposes a connected client only after
the server confirms TLS authentication. Handshake work is bounded outside business
workers; one client attempt deadline covers Spate HELLO, TLS and the encrypted
confirmation. Both endpoints must use the secure HELLO mode `\0lynn-spate/2`.

TLS protects the Lynn business byte stream. **Spate CIDs, ACKs, retransmissions,
HELLO and TLS readiness control fields remain unauthenticated**, and the native
`spate-udp 0.1.2026121818` boundaries still apply: no in-order receive flow control,
unvalidated connection migration, non-disableable DPLPMTUD probing, and late datagrams
from a closed connection can reopen an inbound route subject to admission quotas.
This is not a DoS defense or proof of application delivery. See
[Spate+TLS configuration, migration and security boundaries](docs/spate-tls.md).

```sh
cargo run --example spate_tls_echo --features spate-tls
```

No separate independent-process performance comparison is included; loopback tests
are not a performance claim relative to TCP+TLS or KCP+TLS.

### TLS 1.3 Encryption (feature `tls`)

TLS is **disabled by default**. Enable the `tls` feature and attach certificates — TLS 1.3 only (rustls + ring):

```toml
[dependencies]
lynn_tcp = { version = "=2.8.0", features = ["tls"] }
```

```rust
use lynn_tcp::{lynn_server::*, lynn_tcp_dependents::*, lynn_tls::*};

// Server: opt in with a certificate chain + private key (PEM files).
let config = LynnServerConfigBuilder::new()
    .with_addr("0.0.0.0:9177")?
    .with_tls_cert_paths("cert.pem", "key.pem") // or: .with_tls(TlsServerConfig::new(...))
    .build();
// Mutual TLS: TlsServerConfig::new("cert.pem", "key.pem").with_client_ca("client_ca.pem")
```

```rust
use lynn_tcp::{lynn_client::*, lynn_tls::*};

// Client: verify the server against a CA trust anchor.
let config = LynnClientConfigBuilder::new()
    .with_server_addr("127.0.0.1:9177")?
    .with_tls(
        TlsClientConfigBuilder::new()
            .with_ca_cert_path("ca.pem")
            .with_server_name("localhost") // optional SNI override
            .build(),
    )
    .build();
```

Miss-configured TLS fails fast (missing files, invalid pairs) and handshake failures simply drop the offending connection. Run the runnable demo: `cargo run --example tls_example --features tls`.

An explicitly configured mTLS client identity is preserved even in development-only
`danger_accept_invalid_certs` mode. Client certificates and private keys must be supplied
together; incomplete or invalid identities fail configuration instead of silently disabling mTLS.

Without `with_server_name`, certificate name verification uses the server's IPv4 or IPv6
address (for example, `[::1]:9177` requires an `::1` IP SAN). An explicit server name takes
precedence; CA trust and name verification remain enabled by default.

---

### Global State (Dependency Injection)

Register any `Send + Sync + 'static` value once and extract it in handler parameters through `AppState<T>` (axum-style). One value per type; several types can coexist. SeaORM users can enable the `seaorm` feature and use `with_db(...)` + `DbConn`:

```rust
use lynn_tcp::{lynn_server::*, lynn_tcp_dependents::*, lynn_state::AppState};

#[tokio::main]
async fn main() -> lynn_tcp::Result<()> {
    LynnServer::new()
        .await
        .with_state(UserRepo::new()) // or .with_db(db) with feature "seaorm"
        .add_router(1, find_user)
        .start()
        .await
}

// `repo` derefs to &UserRepo — no global statics, no manual Arc plumbing.
async fn find_user(repo: AppState<UserRepo>, input: InputBufVO) -> HandlerResult {
    let name = repo.find_user(42);
    HandlerResult::new_with_send(1, name.into(), vec![input.get_input_addr().unwrap()]).expect("payload fits the protocol limit")
}
```

State is resolved per request, so `with_state` may be called before or after `add_router` — just register before `start()`. Run the runnable demo: `cargo run --example state_example`.

---

### Request Middleware

Register global async functions with `with_middleware` and route-specific functions with
`add_router_with_middleware(method_id, handler, MiddlewareChain::new().with(m))`.
Registration order is entry order: `global -> route -> Handler`, then reverse on return.
The consumed `Next` continues at most once; a middleware may short-circuit with an application
response or no-send. Unhandled errors are logged once and dropped without exposing internal
errors or closing a healthy connection.

`MiddlewareRequest` exposes read-only routing, peer and payload data and request-local
`insert/get<T>`. Handlers can extract `RequestContext` alongside existing parameters; this
identity/data is separate from shared `AppState`. `HandlerResult::response_view()` provides
read-only response inspection; replacements retain the existing size checks.

Only matched server business requests enter the chain. An empty chain keeps the existing
Handler path. Processing permits cover the whole chain through reply enqueueing, while
`processing_duration_seconds` still measures only the Handler and parameter extraction.
Timeout cancels its inner future without rolling back side effects or covering queueing/sending.
See the [execution and error contract](docs/middleware.md),
[performance comparison](docs/middleware-performance.md), and run
`cargo run --example middleware_example` for authentication, tracing, timeout and safe error mapping.

---

#### Receive protocol errors

Custom header/tail marks belong to each server instance and apply to both requests and responses. Servers with different marks can run simultaneously or sequentially in the same process without sharing protocol configuration.

`InputBufVOTrait::next_str_with_len` accepts empty and short string fields, consumes only the requested bytes on success, and leaves the cursor unchanged for oversized or out-of-bounds lengths. Field lengths do not inherit the frame's metadata minimum.

`HandlerResult::new_with_send` and `new_with_send_to_server` return `lynn_tcp::Result<HandlerResult>`. Payloads above **10 MiB minus 5 bytes** fail with `LynnError::Protocol` before frame allocation or enqueueing, including direct `get_sender()` sends and server broadcasts. Handle this construction error with `?` or `match`; rejecting a local oversized message does not close existing connections. This changes the constructor return types; update callers accordingly. `new_without_send` and heartbeat behavior are unchanged. Queue acceptance still does not guarantee delivery.

Both client and server reject malformed frame headers, lengths, and trailers and close the affected transport, including TLS. Valid fragmented/coalesced frames remain supported. The receive parser retains at most the 10 MiB frame limit plus the 10-byte header and one 1 KiB socket read; a terminal parse error releases its buffer and rejects further input. This is a per-parser bound, not a process-wide memory quota. Clients retain their configured reconnect policy after a protocol error.

### Background Broadcast

Obtain `let broadcast = server.broadcast_handle()` before `server.start()` consumes the server.
Application-owned background work can call `broadcast.broadcast(method_id, payload: Bytes)`
without receiving a client request. The clonable handle uses that server's frame markers and
works over TCP, TLS, KCP, Spate or Spate+TLS. See [`background_broadcast`](examples/background_broadcast.rs)
(`cargo run --example background_broadcast`) for an application-owned periodic task.

Each call snapshots online connections and makes one non-waiting attempt per bounded write
queue, returning `BroadcastReport { enqueued, full, closed }`. Empty snapshots return zeros;
full or closed queues do not delay healthy targets. Connections changing during the snapshot
may be included or omitted. Counts mean queue acceptance, not socket write completion,
transport acknowledgement or business delivery. Partial success is explicit; the application
decides whether to drop or retry, and retrying the whole broadcast can duplicate delivery.

Calls before startup or after owner cancellation return `LynnError::Server`. The handle does
not retain the server, its tasks or application state. A call racing with shutdown can accept
frames that shutdown later discards. Payloads above 10 MiB minus 5 bytes return
`LynnError::Protocol` before encoding or queueing; empty payloads are valid. Existing Handler
responses retain their waiting backpressure. Automatic sent/byte metrics still count actual
writes; rejected target queues increment dropped messages. The application owns scheduling
and cancellation; the library provides no timer, retry policy or delivery guarantee.

### Original Session Push And Close Observation

`RequestContext::session()` and `MiddlewareRequest::session()` expose a clonable
`SessionHandle` bound before the request was queued. After a handler returns, background
work can call `try_send(method_id, Bytes)` for `Enqueued`, `Full` or `Closed` without waiting
for queue capacity. Identity never follows address reuse or another server instance.
Payload limits, instance frame markers, TCP/TLS/KCP/KCP+TLS/Spate/Spate+TLS writers and send metrics are shared
with ordinary responses; incoming middleware does not run for outgoing pushes. Once server
draining begins, valid-size session pushes return `Closed`; earlier enqueues remain in the drain.

`handle.observer()` provides `SessionId` comparison, `is_closed()` and cancellation-safe,
repeatable `closed().await` without granting send capability. Normal EOF waits for accepted
request chains and responses, then writer shutdown and any KCP driver release; read EOF alone does not signal close.
Handles and observers retain no server owner, transport or AppState. Close is not delivery
confirmation or a guarantee that all handler side effects stopped. Compare session IDs
before removing an application record that a reconnect may have replaced.
For KCP+TLS, observation waits for both TLS halves and the underlying KCP driver;
private pushes use the same authenticated connection. For Spate+TLS, observation waits
for both TLS halves and the Spate completion wrapper (an approximate wrapper release),
and private pushes reuse the same authenticated Spate connection.

Authorize requests before storing private push capability. Return from the handler before
waiting for final close in a background task; waiting while holding a request permit can
deadlock normal EOF draining. See the [complete contract](docs/session-handles.md) and the
bounded [session_push example](examples/session_push.rs), which verifies actual pushes
after registration responses and preserves a replacement record when the old session closes.

### Client Automatic Reconnection

Server connection quotas are returned after disconnect, transport errors, heartbeat eviction, or failed TLS handshakes. Read EOF drains already accepted handlers and their replies before closing the write half; heartbeat eviction still bounds unresponsive sessions. Processing permits cover queued handlers through reply enqueueing, and excess requests are rejected with a warning rather than queued without a limit.

The client supervises its own connection: when it drops, it reconnects automatically — **3 attempts by default**, 1s apart (configurable). User-facing channels survive reconnections, stale queued frames are discarded, and the live state is one call away:

```rust
let mut client = LynnClient::new_with_addr("127.0.0.1:9177").await.start().await;
if !client.is_connected() {
    eprintln!("server unreachable");
}
```

Dropping `LynnClient` cancels its connection, read/write, retry, and heartbeat work. Cloned `get_sender()` handles do not extend the client's lifetime and become closed. Cancellation is asynchronous and does not flush queued messages or guarantee a TLS `close_notify`; finish required exchanges before dropping the owner.

`subscribe_connection_state()` returns a cloned Tokio watch receiver after a successful
start, or `None` before startup / after initial connection failure. It can move to another
task while the owner calls `get_receive_data()`. Read the initial snapshot before waiting:

```rust
let mut state = client.subscribe_connection_state().expect("successful start");
let observer = tokio::spawn(async move {
    loop {
        if state.has_changed().is_err() {
            break;
        }
        let snapshot = *state.borrow_and_update();
        println!("{snapshot:?}");
        if state.changed().await.is_err() {
            println!("connection supervisor ended");
            break;
        }
    }
});
```

`lynn_client::ConnectionState` distinguishes `Connected`, `Reconnecting`, and `Stopped`;
each carries `generation: u64`. The first completed transport initialization is generation 1,
and each successful reconnect increments it. `Reconnecting` and `Stopped` retain the last
connected generation. This is a bounded latest snapshot: slow readers may miss intermediate
states but can detect a replaced connection from its generation. Drop, cancelled startup,
or a repeated `start()` closes the old subscription; channel closure is authoritative even
if its cached value is `Connected`. Subscribe again after restarting; generations are only
comparable within one supervisor lifecycle. Exhausted retries publish `Stopped` and close.
Normal termination closes send admission and the receive producer before publishing `Stopped`;
already buffered incoming messages can still be read.

`Connected` means TCP/TLS/KCP initialization completed, not that business authentication or
subscriptions were restored. State and received frames have no total ordering or per-frame
generation; buffered data can belong to an older connection. Applications coordinate login,
sending, and session recovery. `get_receive_data()` waits through temporary disconnections;
it returns `None` when never started / initially failed, or after the receive channel closes
and buffered messages drain. Run the self-contained state/reconnect/echo example with
`cargo run --example client_connection_state --no-default-features --features client`.

---

### Road Map

#### ✅ Core Features (v1.0.0+)

- ✅ TCP Server with multi-route async handler dispatch
- ✅ TCP Client with message send/receive
- ✅ Custom message header/tail marks
- ✅ Automatic client heartbeat & cleanup
- ✅ Asynchronous task routing service
- ✅ Prometheus + Grafana monitoring (v1.2.5)
- ✅ DDD + Onion Architecture refactoring (v2.0.0)
- ✅ Runnable examples for transport, state, metrics and middleware
- ✅ TLS 1.3 transport encryption for server & client (v2.0.0)
- ✅ Client automatic reconnection with configurable attempts (v2.0.0)
- ✅ Global state injection (`AppState<T>`) + built-in SeaORM support (v2.0.0)
- Global and route-specific asynchronous request middleware

#### 🔜 Planned

| Feature | Target Version | Status |
|---------|---------------|--------|
| Scheduled tasks | TBD | 💡 Idea |

---

### Flow Chart

**v2.x — DDD + Onion Architecture**

[![FlowChart v2](https://github.com/cherish-ltt/lynn_tcp/blob/main/docs/FlowChart-v2.png?raw=true)](https://github.com/cherish-ltt/lynn_tcp/blob/main/docs/FlowChart-v2.png?raw=true)

<details>
<summary>v1.x architecture (historical)</summary>

[![FlowChart](https://github.com/cherish-ltt/lynn_tcp/blob/main/docs/FlowChart.png?raw=true)](https://github.com/cherish-ltt/lynn_tcp/blob/main/docs/FlowChart.png?raw=true)

</details>

---

### Release Notes

See [docs/version.md](https://github.com/cherish-ltt/lynn_tcp/blob/main/docs/version.md) for full version history, and per-version changelogs under [docs/update_logs/](https://github.com/cherish-ltt/lynn_tcp/tree/main/docs/update_logs).

---

### Benchmarks

Starting with v2.0.0-rc.3, Lynn_tcp ships a **standardized, reusable benchmark harness** (`benches/benchmark.rs` + the standalone `bench_echo_server` binary). The server runs as an independent process (like a real deployment), every concurrency level starts from a fresh server process, and each cell measures a fixed window after a discarded warmup. The pre-2.0 tables were produced by an unrecoverable one-off script and have been retired.

**Traffic models**

- **Model 1 — request/response (ping-pong)**: each client keeps exactly one request in flight and measures every round-trip; reports throughput **and** RTT percentiles.
- **Model 2 — concurrent send/receive (pipelined)**: each client runs one sending and one receiving task with a bounded in-flight window (8); reports sustained throughput.

**Standard matrix**: models 1+2 × client concurrency 64 / 256 / 1024 / 4096 (logarithmic 4× steps, covering the latency-bound and saturation regimes), echo payload 128 B, 3 s warmup + 10 s measured per cell.

**Reproduce**

```bash
cargo bench --bench benchmark -- --json results.json
# customize: --model all|1|2  --clients 64,256  --duration 15  --warmup 3  --payload 128
```

**Standard run for a new version / machine (maintainers)**

```bash
git pull && cargo bench --bench benchmark -- --json docs/benchmark/v<version>-<machine>.json
```

Before running, make sure the file-descriptor limit allows the highest concurrency level (`ulimit -n 65535`; the harness also auto-raises it up to the hard limit). Archive the JSON under `docs/benchmark/` named `v<version>-<machine>.json`, then update the results table in **both** READMEs in the same commit (see [AGENTS.md](AGENTS.md) §10.3).

**Results — v2.8.0 — Apple M1 Pro (8 logical cores: 6 performance + 2 efficiency, 16 GB, macOS, loopback) — 2026.12.19**

[raw JSON](docs/benchmark/v2.8.0-apple-m1-pro.json)

| Model | Clients | Payload (B) | Throughput (resp/s) | Avg RTT (ms) | p50 (ms) | p95 (ms) | p99 (ms) |
|:------|--------:|------------:|--------------------:|-------------:|---------:|---------:|---------:|
| 1 (ping-pong) | 64   | 128 | **87,438**  | 0.732  | 0.727  | 0.899  | 1.057   |
| 1 (ping-pong) | 256  | 128 | **86,734**  | 2.952  | 2.928  | 3.323  | 3.968   |
| 1 (ping-pong) | 1024 | 128 | **82,744**  | 12.375 | 12.247 | 13.634 | 14.766  |
| 1 (ping-pong) | 4096 | 128 | **72,386**  | 56.654 | 51.254 | 73.634 | 276.204 |
| 2 (pipelined) | 64   | 128 | **719,284** | —      | —      | —      | —       |
| 2 (pipelined) | 256  | 128 | **719,478** | —      | —      | —      | —       |
| 2 (pipelined) | 1024 | 128 | **961,845** | —      | —      | —      | —       |
| 2 (pipelined) | 4096 | 128 | **370,679** | —      | —      | —      | —       |

> 📊 Loopback single-machine measurements on the same Apple M1 Pro host as v2.0.0-rc.3 (3 s warmup + 10 s measured per cell). Model-2 reaches **961,845 resp/s** at 1024 clients (**6.70×** over v2.0.0-rc.3) and completes 4096 clients cleanly at **370,679 resp/s** (**11.60×** over v2.0.0-rc.3), while Model-1 p99 improves at 256 (`3.968 ms`) and 1024 (`14.766 ms`) clients.

<details>
<summary>Results — v2.0.0-rc.3 — Apple M1 Pro (8 logical cores: 6 performance + 2 efficiency, 16 GB, macOS, loopback) — 2026.09.05</summary>

[raw JSON](docs/benchmark/v2.0.0-rc.3-apple-m1-pro.json)

| Model | Clients | Payload (B) | Throughput (resp/s) | Avg RTT (ms) | p50 (ms) | p95 (ms) | p99 (ms) |
|:------|--------:|------------:|--------------------:|-------------:|---------:|---------:|---------:|
| 1 (ping-pong) | 64   | 128 | **135,473** | 0.472 | 0.439 | 0.791 | 1.046 |
| 1 (ping-pong) | 256  | 128 | **142,735** | 1.793 | 1.634 | 3.295 | 4.435 |
| 1 (ping-pong) | 1024 | 128 | **147,568** | 6.938 | 5.827 | 15.200 | 22.410 |
| 1 (ping-pong) | 4096 | 128 | **138,073** | 29.640 | 28.416 | 35.220 | 64.218 |
| 2 (pipelined) | 64   | 128 | **151,644** | — | — | — | — |
| 2 (pipelined) | 256  | 128 | **191,607** | — | — | — | — |
| 2 (pipelined) | 1024 | 128 | **143,569** | — | — | — | — |
| 2 (pipelined) | 4096 | 128 | **31,956** | — | — | — | — |

> 📊 Numbers are loopback, single-machine measurements where client load generation shares the CPU with the server — treat them as relative comparisons between versions, not absolute capacity. Model-1 RTT grows with concurrency as queues form (classic queueing behavior). Model-2 peaks near 256 clients on this machine; its 4096-client cell was degraded by connection-phase retries (see the requests ≫ responses gap in the JSON), so read that point as a lower bound rather than steady state.

</details>

<details>
<summary>Results — v2.0.0-rc.3 — Debian 13, arm64 (2 cores / 2 GB, loopback) — 2026.09.05</summary>

[raw JSON](docs/benchmark/v2.0.0-rc.3-arm64-2c2g-debian13.json)

| Model | Clients | Payload (B) | Throughput (resp/s) | Avg RTT (ms) | p50 (ms) | p95 (ms) | p99 (ms) |
|:------|--------:|------------:|--------------------:|-------------:|---------:|---------:|---------:|
| 1 (ping-pong) | 64   | 128 | **128,206** | 0.499 | 0.232 | 0.988 | 5.099 |
| 1 (ping-pong) | 256  | 128 | **140,197** | 1.826 | 0.835 | 3.504 | 35.898 |
| 1 (ping-pong) | 1024 | 128 | **140,187** | 7.303 | 2.602 | 45.081 | 55.153 |
| 1 (ping-pong) | 4096 | 128 | **130,003** | 31.445 | 6.305 | 111.846 | 167.948 |
| 2 (pipelined) | 64   | 128 | **35,277** | — | — | — | — |
| 2 (pipelined) | 256  | 128 | **142,922** | — | — | — | — |
| 2 (pipelined) | 1024 | 128 | **360,433** | — | — | — | — |
| 2 (pipelined) | 4096 | 128 | **7,125** | — | — | — | — |

> 📊 Notable: Model-1 throughput is flat from 64 up to 4096 clients on just two cores (128k–140k), though the RTT tail grows sharply once queues form. Model-2 bursts to 360k @1024, but its 4096-client cell collapsed (7,125 resp/s, connection-phase retries) — on a 2 GB host that level is bounded by memory (kernel socket buffers + connection state), so read it as a host resource limit rather than a framework regression.

</details>

<details>
<summary>Fuzzy comparison with v1.1.x / v1.2.x (different harness &amp; hardware — trend-level only)</summary>

> The v1.x numbers were produced by an unrecoverable one-off script on Debian 12 (4-core / 4 GB server); the v2.0 numbers come from the standardized harness above on Apple M1 Pro (8 logical cores / 16 GB). Hardware, OS and methodology all differ — read the tables as trends, not absolutes.

**Model 1 — request/response (resp/s)**

| Clients | v1.1.x | v1.2.x | v2.0.0-rc.3 |
|--------:|-------:|-------:|------------:|
| 256     | 182,879 | 64,630 | **142,735** |
| 1024    | 232,861 | 163,307 | **147,568** |
| 4096    | 160,318 | 124,645 | **138,073** |

**Model 2 — concurrent send/receive (resp/s)**

| Clients | v1.1.x | v1.2.x | v2.0.0-rc.3 |
|--------:|-------:|-------:|------------:|
| 256     | 80,499 | 492,889 | **191,607** |
| 1024    | 23,143 | 158,056 | **143,569** |
| 4096    | 13,557 | 52,163 | **31,956** |

**Takeaways**

- Model-1 stays in the same order of magnitude as v1.x — no recognizable regression — and again degrades least at 4096 clients (peak→4096: −6% versus −36% / −32% for v1.x).
- Model-2 holds 143k–192k through 1024 clients, where v1.1.x had already collapsed to 23k (6.2×). Its 4096-client point in the archived run was degraded by connection-phase retries (requests ≫ responses in the JSON), so read it as a lower bound; the v1.x numbers at that level came from unbounded bursts and are not directly comparable.
- Model-2 semantics differ (v1.x appears to burst without in-flight limits; v2.0 uses a fixed 8-deep pipeline), so treat that table as directional.
- v2.0 additionally reports RTT percentiles, which v1.x never measured.

</details>

---

### FAQ

**Q: Is v2.0.0 backward compatible with v1.x?**

A: Yes. All public API signatures remain unchanged. You only need to update the version in `Cargo.toml`: `lynn_tcp = "2"`.

**Q: Do I need to change my code after upgrading?**

A: No. The refactoring was purely structural — no behavior was modified. Your existing code will compile and run as before.

**Q: Why jump from v1.2.x to v2.0.0?**

A: The DDD + Onion Architecture restructuring represents a significant architectural improvement. The major version bump reflects this depth of change, even though the public API is fully compatible.

**Q: How do I run the examples?**

A: See the [Examples](#examples) section above. Each example can be run with `cargo run --example <name>`.

**Q: How do I enable metrics?**

A: Metrics are automatically enabled with the `server` feature. To run the metrics example: `cargo run --example metrics_example --features metrics`. See [METRICS.md](METRICS.md) for detailed documentation.

**Q: How do I enable TLS?**

A: Enable the `tls` feature and call `.with_tls_cert_paths("cert.pem", "key.pem")` on the server builder and `.with_tls(...)` on the client builder — TLS 1.3 only, off by default. See the [TLS 1.3 Encryption](#tls-13-encryption-feature-tls) section.

**Q: How do I share a database handle with handlers?**

A: Call `.with_state(db)` (or `.with_db(db)` with the `seaorm` feature) on `LynnServer` and take an `AppState<T>` parameter in the handler. See [Global State](#global-state-dependency-injection).

**Q: Does the client reconnect automatically?**

A: Yes. After a disconnect it retries 3 times (1s apart) by default, configurable via `with_reconnect_max_attempts` / `with_reconnect_interval_secs`. Check the live state with `client.is_connected()`.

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
- Keep `README.md` and `README_ZH.md` in sync when changing documentation.

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in Lynn_tcp by you shall be licensed as MIT OR Apache-2.0, without any additional terms or conditions.
