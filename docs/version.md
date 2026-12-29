# Version Note

### v2.17.1

#### v2.17.1

Release notes dated 2026-12-29. This patch release fixes the cross-process `IO error: invalid peer certificate: BadSignature` handshake failure introduced in `v2.17.0` on `spate-udp =0.5.2026122910`, eliminates redundant outer `tokio-rustls` double-TLS wrapping in `spate-tls` by wiring `TlsServerConfig` / `TlsClientConfig` directly into native QUIC TLS 1.3, enables zero-config cross-process connectivity for plain `spate`, and adds true cross-process regression tests. MSRV (`1.101.0`) and all pinned dependency versions remain unchanged. See the [full changelog](update_logs/v2.17.1.md).

1.fix & perf — native QUIC TLS 1.3 wiring for `spate-tls` and cross-process plain `spate`

- **Direct `spate-tls` QUIC TLS 1.3 wiring (single-layer encryption)**: adds `src/infrastructure/spate/tls.rs` to compile `TlsServerConfig` / `TlsClientConfig` (certificates, keys, CA roots, mTLS `client_ca_path`, IP SAN / custom DNS `server_name`, ALPN, `max_fragment_size`, `enable_sni`, handshake timeout, and strict TLS 1.3 no-0-RTT/no-tickets constraints) directly into `spate_udp::EndpointConfig` (`aws-lc-rs`). Removes outer `tokio-rustls` wrapping (`LynnStream::SpateTls`, `StreamAcceptor::SpateTls`, and per-stream `TlsStream` in `SpateTlsMuxStream`), so both single-stream (`/2`) and multi-stream (`/3`) perform a single native QUIC TLS 1.3 handshake and single-layer AEAD encryption, with `/2` reusing the lock-free `into_split` full-duplex fast path.
- **Cross-process plain `spate` usability**: when plain `spate` (`\0lynn-spate/1`) has no explicit `endpoint.client_tls`, attaches a cached unauthenticated QUIC TLS 1.3 client config matching `endpoint.alpn_protocols` so independent processes connect out of the box (strictly preserving certificate verification whenever `endpoint.client_tls` is explicitly configured).

2.test & docs — cross-process regression coverage & documentation sync

- Removes the shared DER env-var workaround from `tests/spate_process.rs` and adds real cross-process end-to-end tests for zero-config plain `spate`, explicit-trust plain `spate` (positive + negative), `spate-tls` one-way TLS (IP SAN, custom DNS SNI, wrong SNI / untrusted CA rejection), `spate-tls` mTLS (valid, missing, and untrusted client cert), and `spate-tls` multi-stream `stream_routes` (`/3`).
- Adds independent certificate-context & CA-isolation blackbox tests in `tests/cross_transport_diagnostics_blackbox.rs` and syncs `docs/spate.md`, `docs/spate-tls.md`, `docs/configuration.md`, `docs/quickstart.md`, `docs/kcp.md`, `docs/tls.md`, and bilingual READMEs.

3.compatibility

- **Source-compatible** with `v2.17.0` across all public builders and configs.
- **`spate-tls` wire change**: removes the redundant outer `tokio-rustls` layer; upgrade both `spate-tls` peers to `v2.17.1`. Plain `spate`, TCP, TLS, KCP, and KCP+TLS remain wire-compatible.

### v2.17.0

#### v2.17.0

Release notes dated 2026-12-29. Consolidating 20 merged PRs since `v2.16.1` (PR #132–#151), this minor release brings four major milestones: **zero cross-layer DDD/Onion architecture debt** (`0/0` static boundary enforcement), **Wave 1–6 end-to-end throughput and per-connection memory optimization**, **ergonomic value-based builders / zero-copy replies / feature-gated minimal client dependencies**, and **dual UDP transport upgrades (`kcp-ovo =0.16.0`, `spate-udp =0.5.2026122910` on standard QUIC v1 + TLS 1.3)**. It also standardizes the `docs/update_logs/unreleased.md` -> `docs/update_logs/vX.Y.Z.md` changelog workflow in `AGENTS.md`. MSRV remains Rust `1.101.0`. See the [full changelog](update_logs/v2.17.0.md).

1.refactor — zero DDD/Onion architecture reverse dependencies (PR #132 / #138 / #141)

- Codifies DDD + Onion architecture boundaries in `AGENTS.md` and adds lexical/syntax static boundary tests in `tests/architecture_boundaries.rs`.
- Eliminates all 11 reverse dependencies from `src/infrastructure/` to `application` (extracting `ListenerBindConfig` and `infrastructure::connection::lifecycle`, removing dead `EventType::ExecuteTask`) and all 9 reverse dependencies in `src/domain/` (moving `DurationGuard` / `lynn_user.rs` to application and adding `session_port.rs`), permanently locking both allowlists to `&[]`.

2.perf — Wave 1–6 hot-path throughput, memory & resilience optimization (PR #133 / #134 / #135 / #136 / #140 / #142 / #143 / #146 / #147 / #148 / #149)

- **Idle memory & compact futures**: shrinks idle `BigBufReader`, `encode_buf`, and client `scratch` to zero; compresses `run_writer_loop` Future (`3,112 B -> 328 B`), `read_connection` Future (`1,656 B -> 752 B`), and client `connection_supervisor` Future, bringing 1,024 idle connections Server RSS down to ~`12.02 MiB` (`9.22 KiB/conn`).
- **Transport & framing hot paths**: replaces per-connection `Box<dyn>` with static `TransportReadHalf` / `TransportWriteHalf` enums, adds `writev` zero-copy coalescing (also under `write_timeout_secs > 0`), switches single-stream Spate to lock-free `Stream::into_split()`, unlocks kernel TCP auto-tuning (`SO_RCVBUF`/`SO_SNDBUF` default `0`), eliminates ping-pong 4 KiB/8 KiB slab churn via stack-probed exact single-frame allocation, and adds a plain-TCP accept fast path.
- **Server routing, backpressure & middleware**: borrowed frozen route lookup without `Arc::clone`, per-batch `SemaphorePermit<'_>` reuse, zero-clone single-target enqueue, bucketed backpressure wakeups (`GlobalFull` / per-connection / `75%` borrow threshold), reserve-before-encode for `SessionHandle` / `BroadcastHandle`, single-timer `wait_with_heartbeat`, heap-free `SessionId`, thread-local middleware duration batching, and zero-clone middleware dispatch.
- **Client & UDP transports**: bounded offset retry on transient `ENOBUFS` in client `write_pump`; rolling `BytesMut` slab zero-alloc KCP ingress, zero-copy `kcp.recv()` handoff, deduplicated ACK watches, and fast-path `poll_flush`/`poll_shutdown`; removal of per-connection 16 KiB scratch in Spate `MuxState` / `SpateTlsMuxStream` with `VecDeque<Bytes>` output and per-round fairness budget.

3.feat, docs & fix — ergonomics, diagnostics, blackbox tests & benchmark accounting (PR #133 / #137 / #139 / #144 / #147)

- Value-based `LynnServerConfigBuilder` / `LynnClientConfigBuilder` (`impl Borrow<T>`, 100% compatible with legacy `&T` call sites and `'static` movable), `try_build()`, `without_server_max_connections()`, pre-start validation rejecting zero heartbeat intervals with detailed diagnostics, `LynnClient::try_start()` / `sender()`, and inlined client heartbeat inside `write_pump`.
- Zero-copy `InputBufVO::{payload_bytes, payload_slice, reply}` with stack-inlined single-target `HandlerResult`, plus fix for active business frames refreshing server heartbeat activity.
- Fixes `benches/benchmark.rs` Model 2 window timestamping/drain accounting and adds `tests/config_ergonomics.rs`, `tests/usability_and_resilience_blackbox.rs`, and `tests/cross_transport_diagnostics_blackbox.rs`.

4.build — feature-gated optional dependencies & UDP transport upgrades (PR #145 / #150 / #151)

- Gates `crossbeam-deque`, `dashmap`, `socket2`, and `prometheus` behind `server` / `metrics` features (zero server deps for `client`-only builds) and replaces `lazy_static` with `std::sync::LazyLock`.
- Upgrades `kcp-ovo` to `=0.16.0` (wire-compatible 24-byte little-endian KCP, payload pool, two-stage idle shrink, and ring-bitmap `AckSet`).
- Upgrades `spate-udp` to `=0.5.2026122910` and `rustls` to `=0.23.49`: upgrades Spate underneath to standard **QUIC v1 + TLS 1.3** (`aws-lc-rs`), adapts RFC 9000 §2.1 stream-ID parity (`SpateConfig::default().stream_id` changed `1 -> 0`), passes explicit `CryptoProvider` to `WebPkiClientVerifier`, and adds cross-process DER certificate wiring in tests/benchmarks.

5.compatibility

- **Breaking Spate wire protocol & stream IDs (`spate` / `spate-tls` only)**: `spate-udp 0.5.x` (QUIC v1) is not wire-compatible with `0.4.x` (`v2.16.x`); upgrade both peers together, use RFC 9000 bidirectional stream IDs (`0, 4, 8...` for client-initiated streams), and configure explicit TLS certificates/trust roots for cross-process Spate deployments.
- **TCP / TLS / KCP / KCP+TLS**: wire- and source-compatible with `v2.16.x`. Direct `kcp-ovo` users should upgrade to `=0.16.0` or use `lynn_kcp::KcpOptions`. Zero heartbeat intervals are now rejected before startup instead of panicking in background tasks.

### v2.16.1

#### v2.16.1

Release notes dated 2026-12-28. This patch release upgrades the optional `spate-udp` transport dependency from `=0.4.2026122706` to **`=0.4.2026122716`** (PR #130), bringing upstream RACK-TLP reordering/jitter tolerance with closed-loop spurious retransmission rollback, event-driven ACK pacing with coalesced flow-control frames, client-socket rejection of late control packets reopening inbound routes, DPLPMTUD 1500B Internet MTU probing (`1437B` / `1417B` fallback -> `4096B` -> `9181B` with `failed_ceiling`), and BBRv2 shallow-queue tail-drop mitigation. Default TCP, TLS, KCP, `kcp-tls`, MSRV (`1.101.0`), and all other pinned dependencies remain unchanged. See the [full changelog](update_logs/v2.16.1.md).

1.build — upgrade `spate-udp` to `=0.4.2026122716` (PR #130)

- Pins `spate-udp = "=0.4.2026122716"` in `Cargo.toml` / `Cargo.lock` with no production adapter changes required (`SpateConfig.endpoint` / `lynn_spate::SpateOptions` continue passing through `spate_udp::EndpointConfig` unchanged).
- Sets `ack_batch_threshold = 1` on the single-slot test server in `src/infrastructure/spate/tls_frame_tests.rs` so dropping a connection on an invalid frame cannot leave it unacked and trigger a client PTO retransmit reclaiming the sole slot (production defaults unchanged).
- Syncs `docs/spate.md`, `docs/spate-tls.md`, `docs/configuration.md`, `docs/quickstart.md`, `docs/kcp.md`, `docs/tls.md`, bilingual READMEs, and `AGENTS.md`.

2.compatibility

- **Fully wire- and API-compatible with `v2.16.0`** (`spate-udp 0.4.2026122706`); remains wire-incompatible with `0.3.x` (`v2.15.0` and earlier).
- `ConnectionStats` (`#[non_exhaustive]`) adds `spurious_retransmissions: u64`; `EndpointConfig` fields and defaults are unchanged. TCP, TLS, KCP, and KCP+TLS wire protocols and APIs are unchanged.

### v2.16.0

#### v2.16.0

Release notes dated 2026-12-27. This minor release upgrades the optional `spate-udp` transport dependency from `=0.3.2026122516` to **`=0.4.2026122706`** (bringing upstream BBRv2 congestion control, unified `BytePacer`, non-contiguous SACK budget release, DF-flagged standalone `Frame::PmtuProbe`, CID-batched demux routing, and opt-in bounded XOR FEC via `fec_mode`). Default TCP, TLS, KCP, `kcp-tls`, MSRV (`1.101.0`), and all other pinned dependencies remain unchanged. See the [full changelog](update_logs/v2.16.0.md).

1.build — upgrade `spate-udp` to `=0.4.2026122706`

- Pins `spate-udp = "=0.4.2026122706"` in `Cargo.toml` / `Cargo.lock` while keeping `SpateConfig.endpoint` / `lynn_spate::SpateOptions` passing through the full `spate_udp::EndpointConfig` (now including `fec_mode: FecMode`, default `FecMode::Off`).
- Updates `tests/spate_dependency_contract.rs` for the new hybrid Range + optional 128-bit Bitmap `Frame::Ack` layout and `fec_mode` default/validation bounds.
- Syncs `docs/spate.md`, `docs/spate-tls.md`, `docs/configuration.md`, `docs/quickstart.md`, `docs/kcp.md`, `docs/tls.md`, bilingual READMEs, and `AGENTS.md`.

2.compatibility

- **Breaking Spate wire protocol**: `spate-udp 0.4.x` is not wire-compatible with `0.3.x` (`v2.15.0` and earlier); upgrade both Spate servers and clients together.
- Full `SpateOptions` / `EndpointConfig` struct literals and exhaustive patterns must add `fec_mode` (or `..`); callers using `SpateConfig::default()` or `..SpateOptions::default()` require no changes. TCP, TLS, KCP, and KCP+TLS wire protocols and APIs are unchanged.

### v2.15.0

#### v2.15.0

Release notes dated 2026-12-26. This minor release raises the minimum Rust version to **1.101.0 for every build** (including default TCP), adds multi-stream TLS-over-Spate (`Mode::TlsMux /3`), delivers a 3-stage throughput and memory-efficiency optimization pass without weakening backpressure or adding `unsafe`, upgrades optional `spate-udp` to `=0.3.2026122516` and `kcp-ovo` to `=0.15.0`, and fixes a Spate per-IP limit test race. See the [full changelog](update_logs/v2.15.0.md).

1.feat — multi-stream TLS-over-Spate (`Mode::TlsMux /3`, Issue #115, PR #123)

- Adds `Mode::TlsMux` (HELLO `\0lynn-spate/3`) and `SpateTlsMuxStream` under the existing `spate-tls` feature when `2..=16` distinct stream IDs are configured (`1` stays on single-stream `/2`; `> 16` returns `LynnError::Config`).
- Runs independent TLS 1.3 handshakes per stream with encrypted stream-set binding, shared handshake semaphore/deadline, fixed default-stream heartbeat routing, idle buffer shrink, and coordinated `close_notify` + FIN shutdown.

2.perf — 3-stage throughput & memory optimization (PR #124 / #125 / #126)

- **Stage 1**: thread-local `LocalMessageHistograms` + `!Send` `BatchMetricsGuard` and `LocalDurationGuard` to eliminate cross-core CAS contention on hot paths, sampled queue watermarks (`METRICS.md`), and `LynnUser::write_coalesced` first-frame `try_recv()` coalescing.
- **Stage 2**: `Box::pin` cold-path isolation in `read_connection` (`< 2 KiB` Future), `BigBufReader` 2 KiB stack-probe zero-heap suspend with two-tier jitter-free shrink, `encode_buf` large-response bypass (`> 4096 B`), and idle shrink for server `batch` (`> 8 KiB`) and client `scratch` (`> 16 KiB`).
- **Stage 3**: inline single-entry `StagedData`/`RequestData` replacing `HashMap` in `RequestContext` (preserving `Arc::ptr_eq`), `Route::start_middleware` outer `Box::pin` removal, borrowed `task_slots.try_acquire()` on first poll, KCP server `0 B` `input` / client `mtu + 1` (preserving truncation defense without `to_vec()`) / `data` reuse / `pending` shrink, and Spate `mux.pending` shrink + lazy `scratch`.
- Same-config `middleware_bench_server` (128 B, 2s+5s): Model 2 `empty` throughput **+26.0% / +9.8% / +35.0%** (c=64/256/1024), Model 1 `empty` Peak RSS **-19.5% to -40.5%** (c=64..4096), Model 1 `composed` allocations **-30.0%** (`10.01 → 7.01` allocs/req), and 128-conn live heap **-70.7% / -81.2% / -97.0%** (`idle` / `burst64` / `large256k`).

3.build & fix — Rust 1.101.0, `spate-udp =0.3.2026122516`, `kcp-ovo =0.15.0`, and test race fix (PR #122, PR #127)

- Unifies Rust `1.101.0` across `Cargo.toml`, `.clippy.toml`, CI, and release workflows.
- Upgrades `spate-udp` from `=0.3.2026122406` to `=0.3.2026122516` (`SpateConfig.endpoint` passes through `keep_alive_interval: Option<Duration>`, default `None`).
- Upgrades `kcp-ovo` from `=0.14.0` to `=0.15.0` (upstream flush buffer reuse, stack-inline `InlineCommits`, and idle deque shrink; wire format remains 24-byte little-endian KCP).
- Fixes a timing race in `tests/spate_transport.rs::per_ip_connection_limit_rejects_second_client_until_first_closes`.

4.compatibility

- Upgrade toolchains to Rust `1.101.0+`. Add `keep_alive_interval: None` to full `SpateOptions` / `EndpointConfig` struct literals and update exhaustive patterns (`SpateConfig::default()` / `..SpateOptions::default()` need no changes). Direct users of `ConnectionStats` / `EndpointStats` should use `stats()` / `default()` and `..` patterns (`#[non_exhaustive]`). Direct `kcp-ovo` callers should align on `0.15.0` or use `lynn_kcp::KcpOptions`.
- Wire formats for Spate v0.3.x plain/`/2` and KCP 24-byte little-endian remain compatible with `v2.14.0` (verified on macOS arm64 loopback across 4 pairings, 3,200 echoes for Spate plain & `/2`).

### v2.14.0

#### v2.14.0

Release notes dated 2026-12-24. This minor release upgrades the optional `spate-udp` transport dependency to **`=0.3.2026122406`**, adapting to upstream v0.3 byte-based congestion window settings and dynamically auto-tuned buffer budgets while continuing to re-export and pass through the full `EndpointConfig` via `SpateConfig.endpoint` and `lynn_spate::SpateOptions`. Default TCP, TLS, KCP, and `kcp-tls` APIs, feature flags, and other pinned dependencies remain unchanged. See the [full changelog](update_logs/v2.14.0.md).

1.build / feat — upgrade `spate-udp` to `=0.3.2026122406`

- Pin `spate-udp = "=0.3.2026122406"` in `Cargo.toml` / `Cargo.lock` and keep `SpateConfig.endpoint: spate_udp::EndpointConfig` and `lynn_spate::SpateOptions` fully exposed.
- Adapt to upstream v0.3 `EndpointConfig` breaking changes: replace packet-based `initial_cwnd` / `min_cwnd` / `max_cwnd` with byte-based `initial_cwnd_bytes` (default `128 KiB`) and `min_cwnd_bytes` (default `16 KiB`); add `single_conn_budget_ratio` (default `60`, valid `1..=100`); change `max_inflight_bytes`, `max_conn_recv_bytes`, and `max_send_buffer_bytes` to `Option<usize>` (default `None`, auto-tuned from `2 MiB` up to each connection's dynamic pool share; explicit values must be non-zero and `>= 64 KiB` for the latter two); replace `ReliabilityState::cwnd()` with `cwnd_bytes()`.
- Sync `tests/spate_dependency_contract.rs`, `docs/spate.md`, `docs/spate-tls.md`, `docs/configuration.md`, bilingual READMEs, and `AGENTS.md`.

2.compatibility

- Applications constructing `SpateOptions` / `EndpointConfig` struct literals or accessing the renamed/optional fields must update to v0.3 fields; callers using `SpateConfig::default()` require no code changes. Wire frames remain compatible with `spate-udp 0.2.x` (still incompatible with `0.1.x`).

### v2.13.0

#### v2.13.0

Release notes dated 2026-12-23. This minor release upgrades both optional UDP transport dependencies to **`kcp-ovo =0.14.0`** (standard 24-byte little-endian KCP header, monotonic clock, and native multi-segment coalescing) and **`spate-udp =0.2.2026122315`**, reruns the standardized Apple M1 Pro benchmark and the 6-transport (`TCP`/`KCP`/`Spate` plain & TLS 1.3) Debian 13 `tc netem` comparison, and consolidates performance documentation. See the [full changelog](update_logs/v2.13.0.md) and [transport comparison](transport-performance.md).

1.build / feat — upgrade `kcp-ovo` to `=0.14.0`

- Pin `kcp-ovo = "=0.14.0"` (`default-features = false`), adapting `src/infrastructure/kcp/` for 24-byte headers (`KCP_HEADER_OVERHEAD = 24`, valid MTU `25..=65507`, `mss = mtu - 24`) and multi-segment coalesced UDP datagram validation (`validate_datagram` checking declared segment lengths, matching `conv`, and fragment bounds; initial HELLO remains single-segment).
- **Wire-format note**: `kcp-ovo 0.13.0+` 24-byte little-endian frames are not wire-compatible with `v2.12.0` and earlier 28-byte big-endian frames; upgrade both KCP endpoints together.

2.build — upgrade `spate-udp` to `=0.2.2026122315`

- Pin `spate-udp = "=0.2.2026122315"` with no public API or adapter contract changes.

3.docs / bench — refreshed benchmarks and consolidated transport comparison

- Archive `v2.13.0` Apple M1 Pro standardized benchmark (`docs/benchmark/v2.13.0-apple-m1-pro.json`, Model 2 up to 2.36M resp/s at c=64 and 1.45M resp/s at c=4096) in `docs/benchmarks.md` with prior runs folded.
- Archive 228-cell Debian 13 `tc netem` 6-transport comparison (`docs/benchmark/v2.13.0-arm64-transport-compare.json`) in consolidated `docs/transport-performance.md`, remove superseded versioned validation docs/old study logs, and restore `docs/FlowChart-v2.png` in bilingual READMEs.

### v2.12.0

#### v2.12.0

Release notes dated 2026-12-23. This minor release optimizes high-concurrency hot paths and removes cross-layer boilerplate (#121), and upgrades the optional `kcp-ovo` dependency to `=0.12.0`: `ResponseQuota` moves to lock-free cache-line-aligned atomics with batched write release, inline single-target replies avoid semaphore/activity contention and per-frame allocations, and the client `write_pump` coalesces ready frames without adding ping-pong latency. Public APIs, default runtime settings, wire formats, and other pinned dependencies remain unchanged. See the [full changelog](update_logs/v2.12.0.md).

1.perf — lock-free response byte quota, inline fast path, and client write coalescing (#121)

- Replace `ResponseQuota`'s global `Mutex<usize>` with 64-byte-aligned `AtomicUsize` counters (`fetch_add`/`fetch_sub`), only invoke `notify_waiters()` when `waiters > 0`, and reduce hot-path watermark histogram sampling to queue entry, every 16th frame, or high-watermark crossings.
- Add `ResponseByteGuard::disarm()` and `BatchQuotaGuard` so `LynnUser`'s `write_coalesced` releases the entire coalesced batch's byte quota in one atomic update without allocating `Vec<ResponseByteGuard>`.
- Split inline dispatch into `try_finish_inline_sync` / `complete_pending_inline`: middleware-free requests completing synchronously on the first poll enqueue directly onto the single self-target while holding `admission`, bypassing `task_slots` semaphore contention, `Activity` atomic churn, and per-frame `Vec<SocketAddr>` / `ResponseTarget` clones.
- Add non-blocking frame coalescing (up to 64 KiB) in client `write_pump` via `try_recv` after receiving the first frame, cutting pipelined `sendto` syscalls without delaying single-frame ping-pong traffic.
- Measured on Apple M1 Pro (loopback TCP, 128 B payload, 2s warmup + 5s measured, default config): Model 2 pipelined throughput increased to 2.31M resp/s at c=64 (3.08x), 2.24M resp/s at c=256 (2.99x), and stabilized at 1.09M resp/s at c=1024; Model 1 ping-pong latency remained unchanged.

2.refactor — cross-layer deduplication (#121)

- Extract `wait_with_heartbeat` to unify 3 heartbeat-refreshing timed wait loops across `backpressure.rs` and `server_common.rs`.
- Deduplicate common validation/target preparation across sync and timed-wait send paths in `BroadcastHandle` and `SessionHandle`.
- Extract generic `accept_udp_tls` / `connect_udp_tls` helpers shared by `kcp-tls` and `spate-tls`.
- Introduce `tls_setters!` macro in `tls_config.rs` to fold 16 TLS builder setters.

3.build — upgrade `kcp-ovo` to `=0.12.0`

- Bump optional `kcp-ovo` in `Cargo.toml` / `Cargo.lock` from `=0.11.0` to `=0.12.0` (100% API and 28-byte wire-format compatible; `lynn_tcp` continues using `core::kcp::Kcp` directly). Sync `docs/kcp.md`, `docs/kcp-tls.md`, `docs/configuration.md`, bilingual READMEs, and `AGENTS.md`.

4.compatibility

- Fully backward compatible: no public API, feature flag, config default, or wire protocol changes. Applications directly passing `kcp-ovo` config types should upgrade to `0.12.0` or use `lynn_kcp::KcpOptions`. Toolchain and all other pinned dependencies remain identical to v2.11.0.

### v2.11.0

#### v2.11.0

Release notes dated 2026-12-22. This minor release introduces a backpressure safety loop with response byte budgets (#118 / #119) and upgrades the optional `spate-udp` dependency to `=0.2.2026122208`. Public APIs are extended with wait APIs, a backpressure policy, and response byte budget configuration; existing `broadcast`/`try_send` stay non-waiting, and `BackpressurePolicy::Drop` restores the old drop-on-full behavior. The Spate wire protocol changed in 0.2 and is incompatible with 0.1.x peers. Toolchain and other pinned dependencies remain unchanged. See the [full changelog](update_logs/v2.11.0.md).

1.feat — backpressure safety loop and response byte budgets (#118 / #119)

- Default to `BackpressurePolicy::Wait`: wait up to `backpressure_timeout_secs` (default 30s, 0 = unlimited) when a processing permit, response channel slot, or response byte quota is unavailable; refresh connection activity every second while waiting so heartbeat cleanup does not drop waiting connections. Processing-permit (including zero-permit) and per-connection queue/byte-limit timeouts disconnect slow connections; global response-budget timeout only drops the current response and keeps the connection. `BackpressurePolicy::Drop` preserves the previous drop-on-full behavior.
- Add response byte budgets: `server_single_response_base_bytes` (default 1 MiB), `server_single_response_max_bytes` (default 4 MiB), and `server_global_response_bytes` (default 256 MiB); borrow up to the hard cap while global usage is below 75%, fall back to the base cap at or above 75%, never evict queued responses, and release quota after writing and buffered flush. An empty queue allows a single oversized frame within the global budget and 10 MiB frame limit. `server_system_channel_size` (default 64) still limits per-connection response count. Invalid budgets are rejected by `LynnServer::start()` before bind with `LynnError::Config`.
- Add `BroadcastHandle::broadcast_wait` and `SessionHandle::send_wait` for per-target/single-target timed waiting; timeout returns `Full` without disconnecting; `broadcast()` and `try_send()` stay non-waiting and share the same byte quota.
- Add 7 backpressure metrics (`lynn_backpressure_wait_total`, `lynn_backpressure_timeout_disconnect_total`, `lynn_backpressure_timeout_drop_total`, `lynn_backpressure_wait_seconds`, `lynn_response_queue_bytes`, `lynn_response_queue_len`, `lynn_global_response_bytes`) without address/IP labels; dropped responses count toward `messages.dropped_total`.
- Track admission waits via an independent `waiters` activity guard in `ServerTasks::admit_wait()` so draining waits for in-flight waiters without holding the admission lock across awaits.
- Inline handler results under `Wait` are enqueued in read order to preserve per-connection response ordering.

2.build — upgrade `spate-udp` to `=0.2.2026122208`

- Bump the optional `spate-udp` dependency from `=0.1.2026122109` to `=0.2.2026122208`; add `rustc-hash 2.1.5`, `socket2 0.6.6`, and `libc 0.2.192` in `Cargo.lock`; sync `tests/spate_dependency_contract.rs`, `docs/spate.md`, `docs/spate-tls.md`, and `docs/configuration.md`.
- Upstream v0.2: unified IPv4/IPv6 dual-stack listener; new `MaxStreamData`/`MaxData`/`StopSending`/`WindowProbe` control frames and byte-based receive window flow control (wire protocol incompatible with `0.1.x` peers); `EndpointConfig` adds `global_buffer_bytes`, `send_budget_ratio`, `max_conn_recv_bytes`, `max_send_buffer_bytes`, and `max_accept_backlog`, removes `max_stream_ooo_bytes` and `max_stream_recv_bytes`, lowers default `max_connections` from `10_000` to `1_024`; removes `StreamRecvBuffer::with_max_ooo_bytes`; validation adds a 64 KiB per-connection floor and global budget split constraints.
- `0.2.2026122207` fixes `cherish-ltt/spate#23` (fatal receive errors signal demux, release all routes, and terminate existing connections; retransmissions, pure ACKs, and window probes no longer refresh `last_activity`).
- `0.2.2026122208` fixes `ConnectionActor` drop not calling `terminate_actor()` (budgets stay open and blocked writers are not woken); adjusts defaults: `max_cwnd` 128→256, `max_concurrent_streams` 1024→256, `global_buffer_bytes` 1 GiB→256 MiB, `max_conn_recv_bytes`/`max_send_buffer_bytes` 4 MiB→2 MiB, `log_migrations` default true→false.
- Adapter changes: box the `SpateStream` single-stream variant and `LynnStream::Spate` (`clippy::large_enum_variant`) with unchanged public API; single-stream `SpateStream::poll_shutdown` records whether FIN was already enqueued to avoid calling upstream `poll_shutdown` again while waiting for flush (peer `StopSending` after FIN no longer misreported as close failure). The adapter still explicitly overrides `max_concurrent_streams = 1`, `log_migrations = false`, and `idle_timeout = Some(60s)`.

3.test / docs

- Add backpressure unit and integration tests (invalid config rejection, `Wait` burst without loss, heartbeat refresh, global-budget timeout drops response but keeps connection, `Drop` zero-permit immediate drop), plus delayed-relay high-latency burst tests in KCP/Spate transports.
- Sync `AGENTS.md` (§10.42–§10.45), `METRICS.md`, topic docs, bilingual READMEs, and this version history.

4.compatibility

- Public APIs are extended; existing code compiles without changes. Default server behavior changes to `BackpressurePolicy::Wait`; configure `BackpressurePolicy::Drop` to keep the old behavior.
- `spate-udp 0.2` is wire-incompatible with `0.1.x`; upgrade both peers together. Applications using `EndpointConfig` literals or `StreamRecvBuffer` must adapt to v0.2 fields and defaults. Toolchain and other pinned dependencies are unchanged.

### v2.10.1

#### v2.10.1

Release notes dated 2026-12-21. This patch release fixes the connection write path waiting for a transport-layer ACK per frame (#116) by switching client and server writes to buffered flushing, and upgrades the optional `spate-udp` dependency to `=0.1.2026122109` (upstream fixes `spate#8`). No new public configuration options are added, and the toolchain and other pinned dependencies remain unchanged. See the [full changelog](update_logs/v2.10.1.md).

1.fix — buffered connection write path (#116)

- Stop waiting for a transport ACK on every frame in the client `write_pump` and server `LynnUser` writer. Connection-level `poll_flush` now only flushes buffered bytes: TCP has no extra work, KCP writes complete after entering the duplex buffer, Spate single-stream completes directly while multi-stream dispatches complete frames, and TLS-over-KCP/Spate flushes TLS records through `TransportFlush<T>` to the transport buffer.
- Keep raw `KcpStream::poll_flush` / `SpateStream::poll_flush` waiting for transport ACKs; `poll_shutdown` still waits for KCP ACK/EOF, Spate FIN/ACK and TLS `close_notify`; Drop/abort remains forced cancellation.
- Server `write_timeout_secs` covers the response write and buffered flush without waiting for peer confirmation; `messages.sent_total` increments after the full write and buffered flush, not after peer acknowledgment or business delivery. Sync `METRICS.md` and topic docs.
- Add unit tests and delay-relay integration tests (code-only UDP relay, no `tc`/`netem`) for KCP/KCP-TLS/Spate/Spate-TLS pipelined frames.

2.build — upgrade `spate-udp` to `=0.1.2026122109`

- Bump `spate-udp` in `Cargo.toml` / `Cargo.lock` from `=0.1.2026122000` to `=0.1.2026122109`; upstream source is unmodified.
- Upstream fixes `spate#8` (probe coalescing only when queued bytes reach the target), adds `EndpointConfig::max_inflight_bytes` (default 2 MiB), changes default RTO to `70ms`, and adds PMTU probe backoff and tail-loss probing; sync `tests/spate_dependency_contract.rs` and Spate docs.

3.docs / chore

- Sync `AGENTS.md` (§10.40/§10.41), `METRICS.md`, `docs/configuration.md`, `docs/kcp.md`, `docs/kcp-tls.md`, `docs/spate.md`, `docs/spate-tls.md`, `docs/session-handles.md`, `docs/graceful-shutdown.md`, `docs/client-reconnect.md`, `docs/quickstart.md`, bilingual READMEs and this version history.
- Adapt `.pre-commit-config.yaml` to betterleaks v2 using `stdin --git-diff` for staged diffs.

4.compatibility

- No breaking public API or configuration changes. Write/flush no longer waits for peer ACKs; failure detection moves to write backpressure, transport errors, `idle_timeout`, heartbeat timeout or shutdown; `messages.sent_total` no longer implies peer acknowledgment.
- `spate-udp` users constructing `EndpointConfig` literals must add `max_inflight_bytes` or use `..Default::default()`; default `rto` is now `70ms`. Toolchain and other pinned dependencies are unchanged.

### v2.10.0

#### v2.10.0

Release notes dated 2026-12-20. This minor release removes non-protocol hardcoded limits across Spate/KCP/TLS/TCP, exposes underlying configuration and builders, and adds Spate multi-stream routing while keeping default behavior, security baselines, and pinned dependencies unchanged. See the [full changelog](update_logs/v2.10.0.md).

1.feat — configurable transport parameters and Spate multi-stream

- Spate: passthrough all `spate_udp::EndpointConfig` fields, remove `max_concurrent_streams == 1`/fixed `STREAM_ID` restrictions, and add `stream_id`, `stream_routes`, `handshake_timeout_secs` builders; route frames by `method_id`, reassemble per stream and rotate reads to avoid half-frame/slow-stream blocking; TLS-over-Spate still requires one stream and takes the smaller handshake timeout.
- KCP: passthrough all `kcp_ovo::KcpConfig` fields and add `chunk_size`/`buffer_size`/`packet_queue_size` defaults (16 KiB/64 KiB/128); keep only protocol/envelope validation (`stream_mode = false`, MTU `29..=65507`, nonzero windows/queues, fragment count <= 255 and <= `rcv_wnd`).
- TLS: expose `handshake_timeout_secs` (default 10, zero rejected) and rustls options for ALPN, max fragment size, client order, TLS 1.3 tickets, early data, half-RTT data, SNI, and session resumption; secure UDP modes reject unsafe session features and keep the TLS 1.3 verification baseline.
- TCP/general: add `with_max_receive_bytes_size` and `with_server_system_channel_size` builders; zero values return config errors before bind/channel creation; `BigBufReader` and response channel capacities follow configuration.

2.test / docs — regressions and documentation

- Add `tests/configurable_transport_config.rs` and unit tests for defaults/validation, real transport roundtrips, raw Spate per-method routing and read-side isolation, TLS option validation and handshake timeout, and invalid configuration rejection.
- Update `docs/configuration.md`, `docs/spate.md`, `docs/kcp.md`, `docs/tls.md`, `docs/kcp-tls.md`, `docs/spate-tls.md`, `docs/architecture.md`, `AGENTS.md` (§10.38/§10.39), bilingual READMEs and `docs/quickstart.md` for `=2.10.0`.

3.compatibility and verification

- Defaults remain compatible; `KcpConfig` struct literals need the new fields or `..KcpConfig::default()`. Toolchain and pinned dependencies are unchanged.

### v2.9.1

#### v2.9.1

Release notes dated 2026-12-20. This patch release upgrades the optional `spate-udp` dependency from `=0.1.2026121818` to `=0.1.2026122000`, fixing the high-RTT (> 32 ms) WAN handshake/`flush()` livelock affecting both `spate` and `spate-tls` (#111 / upstream [spate#5](https://github.com/cherish-ltt/spate/issues/5)). Public APIs, default TCP/TLS/KCP behavior, and all other pinned dependencies remain unchanged. See the [full changelog](update_logs/v2.9.1.md).

1.fix / build — upgrade `spate-udp` to `=0.1.2026122000`

- Bump `spate-udp` in `Cargo.toml` / `Cargo.lock` to `=0.1.2026122000`; `src/infrastructure/spate/*` is unchanged.
- Upstream fixes initial PTO clamping (respecting `EndpointConfig::rto` instead of `2ms..32ms`) and retains bounded `retx_aliases` so late ACKs for evicted packet numbers retire active siblings and seed `srtt`.

2.docs — update version and dependency references

- Sync `README.md`, `README_EN.md`, `docs/configuration.md`, `docs/quickstart.md`, `docs/spate.md` and `docs/spate-tls.md` to `2.9.1` / `spate-udp 0.1.2026122000`.

### v2.9.0

#### v2.9.0

Release notes dated 2026-12-19. This minor release adds the opt-in `spate-tls` feature, running TLS 1.3 over the existing Spate UDP transport with certificate identity verification and optional mTLS, while keeping Rust **1.100.1** (`tokio =1.54.1`, `bytes =1.12.2`, `kcp-ovo =0.11.0`, `spate-udp =0.1.2026121818`) and existing transports unchanged. See the [full changelog](update_logs/v2.9.0.md) and [Spate+TLS guide](spate-tls.md).

1.feat — Spate UDP + TLS 1.3 (feature `spate-tls`)

- Add `spate-tls = ["spate", "tls"]`; both endpoints configuring `with_spate(SpateConfig)` and `with_tls(...)` select TLS-over-Spate. Without `spate-tls`, combining `spate` with `tls` still returns `LynnError::Config` (`Spate cannot be combined with TLS`); `spate` + `kcp` is always rejected. No auto-probing or downgrade.
- Keep plaintext HELLO `\0lynn-spate/1`; TLS mode uses distinct HELLO `\0lynn-spate/2` and server encrypted readiness confirmation `\0lynn-spate-tls/ready` written and flushed outside business workers before entering the reactor/online table.
- Security baseline: TLS 1.3 only; mandatory CA and name verification (IPv4/IPv6 IP SAN extracted from `SocketAddr` by default, explicit `server_name` wins); `danger_accept_invalid_certs` rejected (`TLS over UDP requires certificate verification`); resumption, tickets, 0-RTT and half-RTT application data disabled; optional mTLS keeps paired client certificate/key validation.
- Client `with_connect_timeout_secs` is a single total deadline covering Spate bind/HELLO, TLS handshake and encrypted confirmation; `ConnectionState` reports `Connected` only after confirmation, retries use a fresh UDP socket/CID and TLS session, and cancellation/failure releases the socket, upstream actor and permits.
- Server handshakes are bounded by `server_max_reactor_taskpool_size` with a 10-second total deadline from admission, retain global/per-IP/rate permits and `try_admit`, cancel pending handshakes while draining and release all permits/routes on failure, timeout or cancellation.
- `SpateStream::poll_flush` remains bounded by `flush_timeout` (default 30 s, zero rejected); clean shutdown sends `close_notify` before the acknowledged Spate FIN and EOF without `close_notify` is a truncation error; add `LynnStream::SpateTls(Box<TlsStream<SpateStream>>)`, decrypted framework-byte metrics via `MeasuredIo`, and `SessionObserver` waiting on both TLS halves plus `SpateStream::completion()`. Native Spate boundaries remain documented (unauthenticated CID/ACK/retransmit/HELLO/`TLS_READY`, no in-order receive flow control, unvalidated migration, non-disableable DPLPMTUD, approximate completion observation).

2.test / docs / ci — regressions, docs, example and CI matrix

- Add `src/infrastructure/spate/tls_tests.rs`, `tls_lifecycle_tests.rs`, `tls_frame_tests.rs`, `tls_session_tests.rs`, `tls_draining_tests.rs`, `tests/spate_tls_transport.rs` and `tests/readme_spate_tls_config.rs`; fix temp-directory races in the shared TLS test certificate helper.
- Add `docs/spate-tls.md` and `examples/spate_tls_echo.rs`; update bilingual READMEs, `docs/spate.md`, `docs/kcp.md`, `docs/session-handles.md`, `docs/graceful-shutdown.md`, `METRICS.md` and `AGENTS.md` (§10.35); extend the CI feature matrix with `spate-tls`, `client,spate-tls`, `server,spate-tls` and `client,server,spate-tls` while retaining `client,server,spate,tls` to verify rejection without `spate-tls`. No independent-process performance comparison is included.

3.compatibility and verification

- Default TCP behavior, plaintext Spate wire format, public APIs and existing features remain compatible; toolchain and pinned dependencies are unchanged.

### v2.8.0

#### v2.8.0

Release notes dated 2026-12-19. This minor release delivers a full-stack performance overhaul and structural code slimming across event dispatch, lock-free TCP I/O, and zero-copy framing while keeping 100% public API compatibility, all doc-tests, and Rust **1.100.1** (`tokio =1.54.1`, `bytes =1.12.2`, `kcp-ovo =0.11.0`, `spate-udp =0.1.2026121818`) unchanged. See the [full changelog](update_logs/v2.8.0.md) and archived benchmark [v2.8.0-apple-m1-pro.json](benchmark/v2.8.0-apple-m1-pro.json).

1.perf — event-driven reactor, sharded admission, and O(1) routing

- Replace the 512-worker sleep-backoff polling pool and secondary `mpsc` relay with an event-driven `EventManager` dispatcher; configure accepted TCP sockets in place via `socket2::SockRef`.
- Replace `Activity(watch::Sender<usize>)` and `accepting: RwLock<bool>` with lock-free `AtomicUsize + Notify` and 16 cache-line-aligned `AdmissionShard` slots; replace `last_communicate_time` `RwLock<SystemTime>` with `LastActive` (`Arc<AtomicU64>` monotonic ms) and `RateLimiter` `RwLock<HashMap>` with lock-free `DashMap<IpAddr, VecDeque<Instant>>`.
- Add O(1) frozen flat route table (`0..256` boxed slice + fallback map), borrowed `ParamContext<'_>` with `Waker::noop()` inline initial poll and direct `self_tx.try_send` fast path for middleware-free routes, stack `DurationGuard(Instant)`, and single-`Arc` `SessionHandle`.

2.perf — lock-free duplex TCP `into_split`, zero-copy `Bytes`, and writer batching

- Split plain TCP streams via `TcpStream::into_split()` (`PlainReadHalf` / `PlainWriteHalf` on server, direct `into_split()` in client pumps) to remove `tokio::io::split`'s shared mutex while preserving socket-before-observer drop ordering.
- Increase `DEFAULT_MAX_RECEIVE_BYTES_SIZE` to `16384` and switch both ends to `BigBufReader::read_from` direct `read_buf` with zero-copy `Bytes` (`split_to().freeze()` and large-buffer unpinning), passing `Bytes` through `InputBufVO` and `LynnUserSignal::SendResponse`; add `HandlerResult::encode_into` with 8 KiB server slab reuse and client scratch reuse.
- Coalesce queued replies up to 64 KiB in `LynnUser` (`write_coalesced`) after writing the first frame synchronously when `write_timeout_secs == 0` (preserving `write_timeout_secs > 0` single-frame timeouts and backpressure channel semantics) and batch Prometheus counters per chunk/batch.

3.refactor / fix — dead code removal, macro consolidation, and TLS test fix

- Remove unused `src/infrastructure/validation/`, stub `src/infrastructure/protocol/message_codec.rs`, private `ToLynnError`, unused `anyhow` dependency, and production `input_dto_build`; macro-consolidate `LynnServerConfigBuilder`, `LynnClientConfigBuilder`, `LynnStream`, `LynnError` ctors, and `METRICS` registration, reducing default-feature non-test production code by 14.6% (`7,518 -> 6,421` lines).
- Add missing `#[cfg(feature = "tls")] use tokio::io::AsyncReadExt;` in `src/application/client/client_write_tests.rs` so `--all-features --all-targets` lints and docs pass cleanly.

4.benchmark — Apple M1 Pro loopback archive (2026-12-19)

- Archived in [v2.8.0-apple-m1-pro.json](benchmark/v2.8.0-apple-m1-pro.json) (`64/256/1024/4096` clients, 128 B payload, 3 s warmup + 10 s window): Model 1 sustains `87,438 / 86,734 / 82,744 / 72,386 resp/s` (p99 `1.057 / 3.968 / 14.766 / 276.204 ms`); Model 2 reaches `719,284 / 719,478 / 961,845 / 370,679 resp/s` (`3.76×–11.60×` vs the archived `v2.0.0-rc.3` baseline on the same machine, with all 4096-client runs completing cleanly).

### v2.7.2

#### v2.7.2

Release notes dated 2026-12-18. This patch release upgrades the optional `kcp-ovo` dependency from `=0.8.0` to `=0.11.0` and the optional `spate-udp` dependency from `=0.1.2026121723` to `=0.1.2026121818`, while keeping Rust **1.100.1**, `tokio =1.54.1`, `bytes =1.12.2`, and default TCP/TLS behavior unchanged. See the [full changelog](update_logs/v2.7.2.md), [KCP guide](kcp.md), [Spate guide](spate.md), [kcp-ovo 0.11.0 validation](kcp-v0.11.0-validation.md), and [spate-udp 0.1.2026121818 validation](spate-v0.1.2026121818-validation.md).

1.build / perf — upgrade `kcp-ovo` to `=0.11.0`

- Bump `kcp-ovo` in `Cargo.toml` / `Cargo.lock` to `=0.11.0` (checksum `71c27547da6448d1cea63d16ede54d63845ca61134e1a4544cb3a56f0baff736`), keeping `default-features = false` and the low-level `core::kcp::Kcp` adapter unchanged. Upstream declares 100% compatibility for public API, trait implementations and the 28-byte KCP wire format; 0.9–0.11 add high-level diagnostics, sender handles and `close_session` (not adopted here), optimize core paths and fix four end-of-batch boundary drops in 0.11.0.
- Downstream callers passing an externally imported older `kcp_ovo` configuration type must upgrade that dependency to `0.11.0` or use `lynn_kcp::KcpOptions`.

2.build / fix — upgrade `spate-udp` to `=0.1.2026121818`

- Bump `spate-udp` in `Cargo.toml` / `Cargo.lock` to `=0.1.2026121818` (checksum `053ff79ff50792cde69855041604556e18eaf287a69819c33506709ffa13c44f`); `src/infrastructure/spate/*` is unchanged. 0.1.2026121809/1818 adjust internal quotas (512 KiB in-flight byte cap, `WRITE_CHANNEL_CAPACITY = 8` with `256 KiB` write blocks, `DEMUX_SLAB_CAP = 1 MiB`, 2-ACK DPLPMTUD warmup), fix the bidirectional-FIN stream-quota leak and silent ACK for over-limit inbound streams, add public `MAX_CLOSE_REASON_LEN = 9195` with `Connection::close` `InvalidInput` behavior, and consolidate invalid `EndpointConfig::validate()` messages to `invalid endpoint configuration limit` (7 contract-test expectations updated).
- Native Spate boundaries are unchanged (plaintext/unauthenticated, no in-order receive flow control, unvalidated migration, non-disableable DPLPMTUD, no-op upstream `Stream::poll_flush` wrapped by `SpateStream`, approximate `SessionObserver`).

3.test / docs — Debian 13 132-run `tc netem` re-validation

- Archive the pre-release 132-run Debian 13 aarch64 TCP/KCP(`fast`)/Spate(`0.1.2026121818`) comparison in [v2.7.1-arm64-tcp-kcp-spate-0.1.2026121818-study.json](benchmark/v2.7.1-arm64-tcp-kcp-spate-0.1.2026121818-study.json), with analysis in [kcp-v0.11.0-validation.md](kcp-v0.11.0-validation.md) and [spate-v0.1.2026121818-validation.md](spate-v0.1.2026121818-validation.md): 115 valid / 17 invalid (all `receive_timeout`), 59 missing replies, qdisc sent 9,943,080 / dropped 799,166 / requeues 12,455. Spate `loss30` 32-client 2,094.7 → 4,731.7 RPS (+125.9%, Spate/KCP 2.71× → 5.96×), `loss20` 32-client +36.9%; the `weaknet_reorder_dup_loss5` 1-client point regressed 29.3 → 18.2 RPS (-37.9%, high round variance). The 21-combination feature matrix was not re-run for 0.1.2026121818.

4.compatibility and verification

- Verified in OrbStack Debian 13 (Rust `1.100.1`): `cargo fmt --all -- --check`, strict `clippy` (default & `--all-features`), `RUSTDOCFLAGS="-D warnings" cargo doc --locked --no-deps --all-features`, `cargo test --locked` (232 passed, 0 failed), `cargo test --locked --all-features` (358 passed, 0 failed), and `cargo publish --dry-run --locked --registry crates-io`.

### v2.7.1

#### v2.7.1

Release notes dated 2026-12-18. This patch release upgrades the optional `spate-udp` dependency from `=0.1.0` to `=0.1.2026121723` while keeping Rust **1.100.1**, `tokio =1.54.1`, `bytes =1.12.2`, `kcp-ovo =0.8.0`, and all default TCP/TLS/KCP/`kcp-tls` behavior unchanged. See the [full changelog](update_logs/v2.7.1.md), [Spate guide](spate.md), and [0.1.2026121723 upgrade validation](spate-v0.1.2026121723-validation.md).

1.build / perf — upgrade `spate-udp` to `=0.1.2026121723`

- Bump `spate-udp` in `Cargo.toml` / `Cargo.lock` to `=0.1.2026121723` (checksum `41f8939524468b6a3eb6ee779978223b438b4d4a3dbbd49027a7a0a3c1aebbda`), retaining full adapter compatibility in `src/infrastructure/spate/*` with no public API breakage.
- Reflect updated upstream `0.1.2026121723` internals in [spate.md](spate.md): `u128` sliding-window ACKs, redundant tail/PTO `dup_group` retirement, batched demux/emit (`DEMUX_CONN_CHANNEL_CAP = 128`, `WRITE_CHANNEL_CAPACITY = 32` with `64 KiB` write blocks), slice-based frame decoding, and DPLPMTUD ladder `1337 -> 4096 -> 9181` after `4` warmup ACKs.

2.test / docs — paired `tc netem` re-validation and documentation sync

- Update `benches/spate_compare.py` `build_meta()` to resolve crate/dependency versions dynamically from `Cargo.toml` / `Cargo.lock`.
- Archive the pre-release 132-run Debian 13 aarch64 `tc netem` TCP/KCP(`fast`)/Spate(`0.1.2026121723`) comparison in [v2.7.0-arm64-tcp-kcp-spate-0.1.2026121723-study.json](benchmark/v2.7.0-arm64-tcp-kcp-spate-0.1.2026121723-study.json) and [spate-v0.1.2026121723-validation.md](spate-v0.1.2026121723-validation.md), keeping its original sample metadata and all 18 `receive_timeout` partial runs without modifying the `0.1.0` baseline ([spate-performance.md](spate-performance.md)).
- Under 10%/20%/30% per-packet random loss without extra delay (128 B), Spate throughput rose +52–59%, +174–218% (all 20% 32-client runs valid), and +298–356% (32-client Spate/KCP flipped `0.57× -> 2.71×`) at the cost of higher qdisc packet/retransmission amplification (`loss20/30` ~4–4.5× KCP drops); KCP `fast` continues to lead under 20 ms RTT weak-network jitter/reordering with 5% loss (`weaknet_*`), and TCP continues to lead clean loopback and 4 KiB throughput.

3.compatibility and verification

- Downstream callers directly passing an externally imported `spate_udp::EndpointConfig` must upgrade that dependency to `0.1.2026121723` or use `lynn_spate::SpateOptions`. Native upstream limits (plaintext/unauthenticated trusted-network-only, unbounded `mpsc::unbounded_channel()` ready queue, unvalidated migration, non-disableable DPLPMTUD, no-op upstream `Stream::poll_flush` wrapped by `SpateStream`, and approximate `SessionObserver`) remain unchanged.
- Verified in OrbStack Debian 13 (Rust `1.100.1`): `cargo fmt --all -- --check`, strict `clippy` (default & `--all-features`), `RUSTDOCFLAGS="-D warnings" cargo doc --locked --no-deps --all-features`, `cargo test --locked --all-features` (358 passed, 0 failed), isolated `client,spate`/`server,spate` checks, and `cargo publish --dry-run --locked --registry crates-io`.

### v2.7.0

#### v2.7.0

Release notes dated 2026-12-16. This version adds opt-in Spate reliable UDP transport (`feature = "spate"`, pinning `spate-udp =0.1.0`) and upgrades the minimum toolchain and locked core runtime crates to Rust **1.100.1**, `tokio =1.54.1`, and `bytes =1.12.2`. See the [full changelog](update_logs/v2.7.0.md), [Spate guide](spate.md), and [3-way weak-network comparison](spate-performance.md).

1.feat — opt-in Spate UDP transport (`spate`)

- Add `spate = ["dep:spate-udp"]` (disabled by default) pinning `spate-udp =0.1.0`, re-exporting `SpateConfig` and `SpateOptions` under `lynn_tcp::lynn_spate`, and adding `.with_spate(SpateConfig)` builders on `LynnServerConfigBuilder` and `LynnClientConfigBuilder`.
- Enforce runtime mutual exclusion (no `compile_error!`, keeping `--all-features` compilable): combining `with_spate` with `with_kcp` or `with_tls` fails explicitly with `LynnError::Config` at `TransportListener::bind` and `ConnectionParams::from_config`.
- Implement adapter-level safeguards in `src/infrastructure/spate/{mod,config,stream,listener}.rs`: bidirectional `\0lynn-spate/1` HELLO echo, single-stream constraint (`stream_id = 1`, `max_concurrent_streams == 1`), real `poll_flush`/`poll_shutdown` wrapping `Connection::flush()` with `flush_timeout` (default `30s`, `TimedOut` on expiry), `log_migrations = false` by default, bounded handshake concurrency (`server_max_reactor_taskpool_size`, 10s deadline), `EndpointConfig.max_connections` alignment, draining endpoint retention, and UDP readiness reporting.
- Preserve shared Lynn framing (10 MiB body limit), Handlers, `AppState`, middleware chains, background broadcast, `SessionHandle` targeted push, bounded draining (`start_with_shutdown`), reconnect/state subscriptions, and server transport metrics (counting decrypted framework bytes only).

2.build / ci — Rust 1.100.1 & dependency bump

- Upgrade MSRV (`Cargo.toml` `rust-version`, `.clippy.toml` `msrv`, CI and publish workflows) from `1.99.1` to `1.100.1`, `tokio` to `=1.54.1`, and `bytes` to `=1.12.2` as required by `spate-udp 0.1.0`.
- Expand CI `feature-matrix` with `spate`, `client,spate`, `server,spate`, `client,server,spate`, `client,server,spate,tls`, and `client,server,spate,kcp` (21 total combinations).

3.compatibility, limitations, and pre-release verification

- Breaking MSRV/dependency requirement: consumers must use Rust `>=1.100.1` and remain compatible with `tokio =1.54.1` and `bytes =1.12.2`.
- Disclosed native `spate-udp 0.1.0` limits: plaintext/unauthenticated trusted-network-only (no TLS/DoS protection), unbounded in-order receive queue (`mpsc::unbounded_channel`; `max_stream_ooo_bytes` bounds out-of-order data only), unvalidated migration peer updates vs initial `SocketAddr` map keys, non-disableable DPLPMTUD probe ladder (`1337 -> 4096 -> 8960`), `idle_timeout` refreshed on outbound retransmissions, and approximate `SessionObserver` wrapper-drop notification without an upstream `wait_closed` handle.
- Pre-release verification in OrbStack Debian 13 (`963f20c` and v2.7.0 snapshot): `cargo fmt`, strict `clippy` (default & `--all-features`), `RUSTDOCFLAGS="-D warnings" cargo doc --locked --no-deps --all-features`, `cargo test --locked --all-features` (358 passed, 0 failed), 11 isolated feature combinations, `metrics_blackbox.py`, `spate_echo` smoke, and `cargo publish --dry-run --locked` passed; `SKIP=test prek run --all-files` passed 12/12 static checks.
- Pre-release 132-round `tc netem` comparison on `963f20c` (Debian 13 arm64, 2 CPU quota, loopback bidirectional netem) is archived in [v2.6.0-arm64-tcp-kcp-spate-study.json](benchmark/v2.6.0-arm64-tcp-kcp-spate-study.json) keeping its pre-release filename and all 15 `receive_timeout` partial runs; see [spate-performance.md](spate-performance.md).

### v2.6.0

#### v2.6.0

Release notes dated 2026-11-06. This version covers six feature issues: server readiness [#104](https://github.com/cherish-ltt/lynn_tcp/issues/104), client connection state [#93](https://github.com/cherish-ltt/lynn_tcp/issues/93), original-session push [#102](https://github.com/cherish-ltt/lynn_tcp/issues/102), final close observation [#103](https://github.com/cherish-ltt/lynn_tcp/issues/103), bounded server draining [#92](https://github.com/cherish-ltt/lynn_tcp/issues/92), and TLS 1.3 over KCP [#94](https://github.com/cherish-ltt/lynn_tcp/issues/94). See the [full changelog](update_logs/v2.6.0.md), [session guide](session-handles.md), [shutdown guide](graceful-shutdown.md), and [KCP+TLS guide](kcp-tls.md).

1.feat — server readiness and client connection state

- Obtain a clonable `ServerReady` with `LynnServer::startup_handle()` before consuming the server. `wait()` returns the actual bound `SocketAddr` after configuration, binding, TLS acceptor and worker initialization, including an assigned port for `127.0.0.1:0`. Failures/cancellation are observable, late waits retain the result, and the observer does not keep the owner alive. Readiness is not ongoing health or a completed client handshake (#104 / PR #105).
- After successful client startup, `subscribe_connection_state()` returns an independent Tokio watch receiver for `Connected`, `Reconnecting` and `Stopped`, each with a generation. Initial success is generation 1; successful reconnection increments it. No subscription is available before startup or after initial connection failure (#93 / PR #106).
- Watch retains the latest state and may coalesce transitions. Closed subscriptions are terminal even if they cache `Connected`; repeated startup requires a new subscription, and generations are comparable only within one supervisor lifecycle. Normal termination closes send admission and the receive producer before publishing `Stopped`; buffered received messages can still drain. State does not tag individual frames or restore business authentication/subscriptions.

2.feat — original-session push and final close observation

- `RequestContext::session()` and `MiddlewareRequest::session()` expose a `SessionHandle` bound before the request enters the processing queue. Delayed work stays bound to the original connection even after address reuse. `SessionId` is a process-local comparison/hash identity, not a user identity or credential (#102).
- `try_send(method_id, Bytes)` validates payload length and attempts a non-waiting enqueue to the original bounded writer, returning `Enqueued`, `Full` or `Closed` for valid payloads. It shares instance frame markers, TCP/TLS/KCP/KCP+TLS writers and send metrics. Ordinary Handler responses retain waiting backpressure; outgoing pushes bypass inbound middleware. Authorize requests before granting or storing private push capability.
- `observer()` grants separate close observation with repeatable, cancellable and late-safe waits. Close means both local transport halves and any KCP driver have actually been released. Normal EOF first drains accepted request chains and responses and completes writer shutdown; EOF alone or issuing cancellation is not final close (#103).
- Handles/observers retain no server owner, transport, task or AppState. Queue acceptance and close notification are not application delivery receipts. Return from a Handler before waiting for close in background work, and compare `SessionId` before removing a record that a reconnect may have replaced. See the [session_push example](../examples/session_push.rs).

3.feat — server draining with one grace budget

- `start_with_shutdown(signal, grace)` returns `lynn_tcp::Result<ShutdownOutcome>`. It observes the application signal only after successful initialization; startup errors retain their original types. The application owns OS signals and shutdown policy (#92).
- Once the signal is observed, close admission for new connections, pending handshakes, inbound business requests, broadcasts and original-session pushes. Accepted requests are those that obtained a processing permit and entered the work queue. Bytes merely read from the transport, partial frames and later input are not promised processing.
- Wait for all accepted Handler/middleware chains and final response enqueueing across the server before closing writers, including responses targeting another connection. Drain queued output and complete transport shutdown under the same deadline. Existing KCP DATA/ACK/EOF traffic remains driven until local output/EOF acknowledgment and actual transport/driver release.
- `Drained` reports completed accepted work, writes and transport shutdown; `Incomplete` records request/queue/transport failure; `TimedOut` initiates cancellation. Zero grace explicitly selects forced cancellation. Wait for cancellable tasks and framework-held resources to be released before returning. Cooperative cancellation cannot preempt synchronous code that never yields, so return may occur after the grace deadline.
- Existing `start()`, owner Drop and cancellation of either startup future retain immediate-cancellation semantics. Draining does not confirm application delivery, roll back side effects or retry partially written frames. See the [graceful_shutdown example](../examples/graceful_shutdown.rs).

4.feat / sec — opt-in TLS 1.3 over KCP

- Enable `kcp-tls` and configure both KCP and TLS on both endpoints. Secure HELLO mode is distinct from plaintext; enabling only `kcp,tls` still rejects their combined runtime configuration. Enabling `kcp-tls` without both runtime settings does not automatically encrypt a plaintext KCP connection (#94).
- Reuse the existing pinned rustls/tokio-rustls/ring stack and kcp-ovo 0.8.0. Require certificate trust and IP/DNS name verification; optional mTLS retains paired client identity checks. Secure mode rejects skipped verification and disables session resumption, tickets, 0-RTT and half-RTT application data. The client reports `Connected` only after encrypted server authentication confirmation.
- One client attempt deadline covers KCP, TLS and confirmation. Server handshakes remain outside business workers with bounded concurrency, connection quotas and cancellation ownership. Authentication precedes business dispatch and visibility to background sends. Secure session observation waits for both TLS halves and the KCP driver.
- Preserve the 10 MiB frame-body limit and existing bounded queues/backpressure. Normal shutdown sends TLS `close_notify` before KCP EOF; truncation is an error. Metrics count Lynn plaintext frame bytes after decryption and exclude handshake/confirmation bytes, TLS/KCP overhead and retransmissions. Neither successful flush nor unauthenticated outer KCP ACKs prove application delivery.
- TLS protects the business byte stream; outer KCP headers, ACKs, HELLO and DATA/EOF control fields remain unauthenticated and can be disrupted. No automatic fallback, whole-datagram authentication, DoS protection or public-network SLA is introduced.

5.compatibility and upgrade

- Update the dependency to `lynn_tcp = "=2.6.0"`. Rust 1.99.1, Tokio `=1.52.3`, bytes `=1.11.1`, optional kcp-ovo `=0.8.0`, ordinary Handler APIs, valid frame formats and default features remain unchanged. TCP remains default; plain KCP remains opt-in and unencrypted/unauthenticated.
- Select `default-features = false` with the desired `server` or `client` role. Secure UDP requires coordinated peers, UDP reachability, valid certificates and both runtime configurations; it is not compatible with plaintext KCP peers, standard KCP or upstream high-level peers.
- Older upstream KCP configuration types still require the 0.8.0 migration or `lynn_kcp::KcpOptions` re-export. Earlier upgrades still require the [v2.3.0 return-type migration](update_logs/v2.3.0.md) and [metrics migration](../METRICS.md). See [KCP configuration and scenarios](kcp.md).

6.pre-release verification and measured limits

- The final feature integration passed all 13 full `prek run --all-files --verbose` hooks, including all-target/all-feature check, strict Clippy and **316 tests across 38 suites**, with zero failures or ignored tests. The 118 scanner warnings were reviewed: relative to the secure baseline, one internal ownership-aggregate field was added and two obsolete single-field findings disappeared; no rule or check was weakened. One existing Node cache-version notice did not skip any effective hook.
- Fresh isolated all-feature coverage passed the same 316 tests and measured **94.0280% (5,369/5,710) production lines**, above the 80% gate. Final source hashes match the validated files. Default strict Clippy/build and **232 tests** passed; all-feature doctests passed **9 tests**. Metrics process blackbox observed exactly 5 connection opens/closes, 400 messages in each direction and 9,200 plaintext-frame bytes in each direction.
- All **15 isolated feature combinations** passed all-target compilation and tests, including plain `kcp,tls` rejection and the four `kcp-tls` role combinations. Fresh coverage emitted no compiler or LLVM profile/coverage diagnostics.
- Initial default checks found an oversized request event and a cancellation test racing its 40ms timeout. Shared task state removes the copied context without adding per-request boxing; the abort branch now has an independent grace period and asserts the task is still active. Both failures remain in validation records and the corrected checks passed.
- Independent-process measurements on Apple M1 Pro/macOS arm64 used Rust 1.99.1, KCP custom fast, 128-byte payloads, one in-flight request per client, 1/32 clients, one-second warmup, five-second measurement and three serial rounds. The initial run retained six successful plaintext cells and 12 TLS initialization failures caused by explicit EC key-parameter encoding. Fresh named-curve certificate material required no source/dependency change; the same binaries completed all 18 rerun cells with **1,622,486 independent requests and matching payload-checked responses**.
- The measured one-minute load average ranged from 6.03 to 14.77. Secure/plain KCP throughput medians differed by -8.0%/-0.8% at 1/32 clients, with overlapping ranges; three rounds do not establish a stable difference. TCP+TLS was faster in this loopback model. Connection setup covers the whole concurrent client batch including retries, after a separate readiness probe. Allocation, CPU and peak RSS cover the server lifecycle; atomic allocation counting perturbs performance, and unequal completed traffic prevents interpreting total CPU seconds as per-request efficiency.
- Preserve the [initial archive](benchmark/v2.5.0-kcp-tls-apple-m1-pro/manifest.json), [complete rerun](benchmark/v2.5.0-kcp-tls-apple-m1-pro-named-curve/manifest.json), original versions and source/tool/binary hashes. These are **v2.5.0 development-snapshot** measurements from before integration/version changes, not a v2.6.0 rerun. Earlier KCP and middleware archives remain historical evidence. Details and reproduction commands are in the [performance report](kcp-tls-performance.md).
- After updating the package version to 2.6.0, all 13 complete prek hooks and 316 tests passed again. The scanner retained the same 118 reviewed warnings and zero errors; three old Node cache-version notices did not skip effective hooks. Strict `RUSTDOCFLAGS='-D warnings' cargo doc --locked --all-features --no-deps` passed and generated the new public API documentation.
- `cargo package --locked --allow-dirty --all-features` packaged 360 files and passed the build from the package. Every source file, example, regression, changelog and historical measurement archive matched the validated content; no build output or private key was included. The final archive is checked again after setting the release date and merged PR links.
- All six issues were closed by sequential Squash merges of [PR #105](https://github.com/cherish-ltt/lynn_tcp/pull/105), [#106](https://github.com/cherish-ltt/lynn_tcp/pull/106), [#107](https://github.com/cherish-ltt/lynn_tcp/pull/107), [#108](https://github.com/cherish-ltt/lynn_tcp/pull/108) and [#109](https://github.com/cherish-ltt/lynn_tcp/pull/109). The first three each passed 11/11 GitHub CI jobs; the final two each passed 16/16. The [final feature CI](https://github.com/cherish-ltt/lynn_tcp/actions/runs/42242003661) passed default checks, all-feature tests and all 15 isolated feature combinations. The merged feature tree exactly matches the locally validated snapshot.
- Version/package checks and GitHub CI must refer to their own commit snapshots. GitHub Release and crates.io publication are verified separately; these source notes do not assert publication completion. Public networks, Windows, long pressure runs and independent cryptographic audit are outside these local results.

Signature: GPT-6-Astra-Ultra

### v2.5.0

#### v2.5.0

Release notes dated 2026-11-05. [Issue #91](https://github.com/cherish-ltt/lynn_tcp/issues/91) / [PR #99](https://github.com/cherish-ltt/lynn_tcp/pull/99) add background broadcast; [Issue #95](https://github.com/cherish-ltt/lynn_tcp/issues/95) / [PR #100](https://github.com/cherish-ltt/lynn_tcp/pull/100) add asynchronous request middleware. Both use the existing `server` feature and TCP/TLS/KCP paths. See the [full changelog](update_logs/v2.5.0.md), [middleware guide](middleware.md) and [performance comparison](middleware-performance.md).

1.feat — background broadcast

- Obtain a clonable `BroadcastHandle` with `LynnServer::broadcast_handle()` before `start()` consumes the server. Application-owned background work calls `broadcast(method_id, payload: Bytes)` without an inbound request.
- Snapshot connection senders and attempt one non-waiting enqueue per bounded queue, returning `BroadcastReport { enqueued, full, closed }`; full/closed targets do not prevent other enqueue attempts. Existing Handler responses retain waiting backpressure.
- Handles use instance-specific frame markers and do not keep the server, tasks or AppState alive. Calls before startup or after cancellation fail; concurrent connection changes may be absent from the snapshot. Empty payloads are valid and payloads above 10 MiB minus 5 bytes are rejected before encoding/enqueue.
- Queue acceptance is not write completion, transport acknowledgment or application delivery. Cancellation may discard accepted frames and whole-broadcast retries may duplicate delivery; scheduling, cancellation and confirmation belong to the application. See the [runnable example](../examples/background_broadcast.rs).

2.feat — asynchronous middleware

- Register global layers with `with_middleware` and route layers with `add_router_with_middleware` / `MiddlewareChain`. Global layers wrap route layers; registration order is entry order and return order is reversed. Plans freeze before startup; duplicate routes replace the Handler and local chain together.
- `Next::run(self, request)` consumes both values and can continue once. Layers may short-circuit, map errors or replace responses through existing validated `HandlerResult` constructors. No retry/rerouting, default authentication policy or generic rejection frame is introduced.
- `MiddlewareRequest` exposes read-only request metadata/payload and shared AppState access, plus isolated typed request data. Data allocates on first insert and freezes into a Handler's read-only `RequestContext`; missing values return `None`. `ResponseView` provides read-only response metadata, payload and destinations.
- Preserve request permits through the entire chain and final enqueue; normal EOF waits for that work. Layers run inside existing owned tasks. Empty chains bypass middleware request/Next/type-map construction; heartbeats, unknown routes, malformed frames and proactive broadcast bypass the inbound chain.
- Timeout covers only the wrapped inner Future, excluding queues, outer return work and network sends. It cannot preempt non-yielding synchronous code or undo side effects. Panic/cancellation does not guarantee async return cleanup. Unhandled errors are logged/dropped once without exposing internal errors or closing a healthy connection.
- Handler duration still covers terminal Handler execution and parameter extraction; short-circuits create no Handler sample. Chain tracing and application success need separate interpretation; transport counters retain their actual I/O boundary.

3.compatibility and upgrade

- Update to `lynn_tcp = "=2.5.0"`. Existing `add_router`, ordinary Handler signatures, valid wire formats and default features remain usable unchanged. Select `default-features = false, features = ["server"]` for a server-only dependency.
- Run `cargo run --example background_broadcast` or `cargo run --example middleware_example` to try the new APIs. Validate identity before insertion, reject missing identity explicitly, place error mapping outside fallible layers and design transaction/idempotency behavior around timeout.
- Retain Rust 1.99.1, Tokio `=1.52.3`, bytes `=1.11.1` and optional kcp-ovo `=0.8.0`. Follow the [KCP guide](kcp.md) for both endpoints and older upstream configuration-type migration. KCP remains unauthenticated/unencrypted; TLS+KCP and native stream mode remain rejected. Earlier upgrades still require the [v2.3.0 return-type migration](update_logs/v2.3.0.md) and [metrics migration](../METRICS.md).

4.validation and measured limits

- PR #99, PR #100 and merged main `190be310f31feadb311d3c0c74343b036ecc6fe2` each passed all 11 CI jobs; the final PR CI passed 201 default / 259 all-feature tests. Separate pre-release production line coverage was 93.52% (4462/4771). These are feature-integration results, not verification of the subsequent version bump or publication.
- After the 2.5.0 version bump, all 13 `prek run --all-files` hooks passed, including all-feature check/Clippy/tests. Old cached Node environments produced version-mismatch notices; every effective hook ran successfully. Fixing the SeaORM `DbConn` documentation link allowed all-feature rustdoc with `-D warnings` to pass. `cargo package --locked --allow-dirty --all-features` packaged 243 files and built the extracted package; new APIs, examples and release notes are included. Production logic and dependency versions are unchanged.
- Pre-release TCP loopback measurements used Apple M1 Pro/macOS arm64, Rust 1.99.1, 128-byte payloads, 1/64 clients, two-second warmup and five-second windows. All 24 cells and 780 client outcomes completed successfully, with 3,892,394 requests and equally many payload-checked responses. The harness now rejects warmup exits/incomplete clients and retains client counts when server shutdown fails.
- At 64 clients, three-run median throughput was 71,281.4 / 63,149.2 / 65,974.2 / 57,766.6 responses/s for baseline/empty/pass/composed. Ranges overlap and paired directions change; no stable speedup or regression is established. Empty-chain allocation calls stay near baseline, but requested allocation bytes rise about 180 B/handled request (6.3%) and peak RSS about 0.55 MiB; nonempty chains allocate more.
- Allocation/CPU/RSS cover the whole server lifetime, and atomic allocation counting perturbs performance. No allocation-stack or Future-layout profiling attributes the added bytes precisely. Empty-chain structural checks do not establish zero resource cost; real authentication/logging, public networks, Windows and long soaks remain outside this performance study.
- Keep the original [v2.4.2 middleware archive](benchmark/v2.4.2-middleware-apple-m1-pro/manifest.json), versions and hashes: baseline `3011b076e92d24e797f72f9125cc0cc431e2237a`, middleware source/Cargo digest `659feda7fe0293180b95158e5f976c03065bc0b11bb2ea16ae475523082e1d23`. This was measured before the version bump; no v2.5.0 performance rerun is implied. Release CI, GitHub Release and crates.io publication require separate verification; these notes do not assert publication completion.

Signature: GPT-6-Astra-Ultra

### v2.4.2

#### v2.4.2

Released on 2026-11-05. [Issue #97](https://github.com/cherish-ltt/lynn_tcp/issues/97) upgrades the optional KCP dependency from 0.6.0 to 0.8.0 and adapts the low-level transport to upstream byte API changes. See the [full changelog](update_logs/v2.4.2.md), [KCP migration guide](kcp.md) and [upgrade validation](kcp-v0.8.0-validation.md).

1.build / fix — dependency and byte API update

- Pin kcp-ovo `=0.8.0`; retain Rust 1.99.1 and this project's exact Tokio 1.52.3 / bytes 1.11.1 dependencies, although upstream now accepts compatible ranges.
- Adapt header parsing to borrowed slices and receive/output paths to `Vec<u8>`. Preserve complete datagrams for `Kcp::input`, exact declared-payload length validation, message boundaries and bounded queues.
- TCP remains default and KCP opt-in. Keep the custom fast preset, normal mode, cancellation and ACK-based flush; the upstream high-level drain API is not exposed.

2.compatibility and upgrade

- Update to `lynn_tcp = "=2.4.2"`. `KcpConfig.protocol` and `lynn_kcp::KcpOptions` expose the 0.8.0 configuration type; applications passing separately imported older upstream types must also upgrade that dependency or use the re-export.
- Ordinary builders, valid wire formats and handlers are unchanged. KCP remains unauthenticated/unencrypted; TLS+KCP and native stream mode remain rejected. Transport ACKs are not application delivery, and Drop does not drain.

3.validation and limits

- Retain allocator/RTO, input-buffer reuse and reordered/duplicate packet contracts, and add short-header/malformed HELLO length/trailing-byte coverage for the slice parser migration. The dependency-only update failed with two `E0308` errors; the adapted build and all 25 targeted KCP tests pass. Further results belong to the [0.8.0 report](kcp-v0.8.0-validation.md).
- Default/all-feature tests pass at 171/225 including doctests, as do checks/tests for ten isolated feature combinations, KCP package verification and all 13 prek hooks without warnings. Metrics return 400/400 replies with exactly 9200 bytes each direction and five closed connections; mixed 0.6.0/0.8.0 fast/normal processes exchange 3264/3264 exact responses, including 64 large payloads, on macOS arm64 loopback.
- Separate coverage passes 218 tests and measures 93.05% of production lines (4166/4477). LLVM 23.1.1 retains 663 placeholder-mapping warnings; all 44 affected symbols' real counts and the complete mapping denominators were independently checked against the original profile and empty-profile/unit baselines, as detailed in the validation report.
- No 0.8.0 performance measurement is included. Earlier performance samples and their versions, hashes, gains and declines remain unchanged; they do not establish this release's performance. GitHub Release and crates.io publication are verified separately.

Signature: GPT-6-Astra-Ultra

### v2.4.1

#### v2.4.1

Released on 2026-11-04. PR [#96](https://github.com/cherish-ltt/lynn_tcp/pull/96) upgrades the optional KCP dependency from 0.5.2 to 0.6.0 and adds downstream compatibility contracts and paired performance evidence. See the [full changelog](update_logs/v2.4.1.md), [KCP migration guide](kcp.md) and [paired validation report](kcp-v0.6.0-validation.md).

1.build / test — dependency upgrade

- Pin kcp-ovo `=0.6.0`; retain Rust 1.99.1, Tokio 1.52.3 and bytes 1.11.1. Upstream reduces parsing/receive/ACK/queue/allocation overhead; local production transport and benchmark source remain unchanged.
- Add fast/normal input-buffer reuse, single/multi-fragment reception and reordered/duplicate/full-window recovery contracts; the same four dependency tests pass on both versions, including the existing allocator/RTO checks.
- TCP remains default, KCP remains opt-in, and the custom fast preset, message framing, bounded queues, cancellation and ACK flush semantics are unchanged.

2.compatibility and upgrade

- Update to `lynn_tcp = "=2.4.1"`. Although this is a patch release, `KcpConfig.protocol` exposes an upstream type: applications passing a separately imported 0.5.2 configuration must also upgrade that dependency or use the `lynn_kcp::KcpOptions` re-export.
- Ordinary builders and valid wire formats are unchanged. KCP is still unauthenticated/unencrypted; TLS+KCP and native stream mode remain rejected. Transport ACKs are not application delivery; fast nocwnd does not guarantee fairness.

3.verification and measured limits

- Squash commit `1ab96be` has the same tree as validated `8375e18`; its PR CI passed all 11 jobs. Prior local validation passed 171 default / 225 all-feature tests including doctests, ten isolated feature combinations, process blackboxes and all prek hooks; separate line coverage was 92.97% (4165/4480), excluding upstream code.
- At 32 clients, three-run median KCP throughput changed by +18.1% for 128-byte clean loopback, -11.8% for 128-byte/20-ms/30%-loss, and -13.4% for 16-KiB clean loopback. Separately reported 10-second follow-ups gave +9.8%/-4.0%/+3.9%; TCP controls also fluctuated. There is no proven general speedup or stable regression attribution.
- All 132 invocations / 228 cells exited successfully, but the original study retained 149 finite-window reply deficits and one 0/0 cell; the follow-up retained 99 deficits. Successful exit does not establish progress or full delivery, and deficits do not prove permanent loss.
- Preserve pre-release sample names, versions, hashes and all results; no performance or coverage rerun under v2.4.1 is implied. Release packaging and publication are verified separately. Public networks, Windows, long soaks, congestion/fairness, correlated loss and CPU/memory profiles remain unverified.

### v2.4.0

#### v2.4.0

Released on 2026-11-03. PRs [#89](https://github.com/cherish-ltt/lynn_tcp/pull/89) and [#90](https://github.com/cherish-ltt/lynn_tcp/pull/90) deliver real transport metrics (#74) and optional TCP/KCP transport (#76). TCP remains the default. See the [full changelog](update_logs/v2.4.0.md) and [KCP configuration, migration and scenarios](kcp.md).

1.feat — optional low-level KCP

- Enable `kcp` and explicitly configure both builders with `with_kcp(KcpConfig::default())`; one instance selects one transport, without automatic fallback. Handlers, routes, state and framing remain shared.
- Use kcp-ovo `=0.5.2`'s low-level control block, not its high-level Stream/Listener API. Custom fast uses true/10ms/2/true and immediate data/ACK output; normal and custom protocol parameters remain available.
- Preserve bounded queues, 10 MiB frame-body limits, admission, cancellation, reconnect and timeout ownership. Native `stream_mode=true` is rejected because the HELLO/DATA/EOF envelope requires message boundaries; the framework still sees a byte stream.
- KCP is unauthenticated and unencrypted, incompatible with standard KCP and upstream high-level peers. TLS+KCP is rejected; use TCP+TLS for sensitive/untrusted paths. ACK-based flush is not application delivery, and Drop does not drain.

2.feat / fix — observability and measurement

- Automatically count server connection lifecycle, parsed/sent messages, handler durations and successful I/O bytes for TCP/TLS/KCP; metrics aggregate across servers in a process, not clients.
- Remove duplicate manual updates to built-in metrics. OS memory/thread/queue and TCP retransmit/error metrics still require separate collectors; framework byte counts exclude wire overhead and retransmissions.
- Fix tick-delayed KCP data/ACK output and independent request/reply accounting in benchmark model 1. Preserve missing replies and payload validation; historical backfilled request counts do not prove delivery.

3.build / compatibility

- Require Rust/MSRV 1.99.1; align exact Tokio/bytes dependencies to `=1.52.3` / `=1.11.1`, including default TCP builds. Downstream incompatible exact pins must be reconciled and tested.
- Upstream allocator conflict #36 and retransmission-backoff/deadline defect #38 are resolved by kcp-ovo 0.5.2 and verified through downstream contracts; no fork or upstream patch is required.
- Update to `lynn_tcp = "=2.4.0"`; KCP requires UDP reachability, coordinated endpoints and application-level delivery checks. Existing v2.3.0 Result-returning APIs remain unchanged; users of older versions must still apply the v2.3.0 migration.
- Prefer TCP for clean/LAN or bulk-throughput workloads and TCP+TLS for authenticated/encrypted transport. Evaluate fast KCP for latency-sensitive small messages on controlled lossy UDP paths; `nocwnd=true` can harm shared-link fairness. Normal is a comparison preset, not proof of production safety.

4.verification and limitations

- Both PRs were Squash merged; main `966479a` has exactly the same file tree as validated `c9abd3f`. The stacked baseline sync changed ancestry only; the two documentation conflicts preserved that tree, and the new PR head passed all 11 Linux CI jobs.
- Prior validation passed 171 default / 223 all-feature tests including doctests, ten independent feature check/test combinations, three process-blackbox modes at 800/800 each, and metrics at 400/400 replies with 9200 bytes each direction. Separate coverage passed 216 tests and measured 92.68% lines without mismatched-data warnings; upstream coverage is excluded.
- Prior isolated Linux netem measurements (128 bytes, 32 clients, median of three short runs) put KCP at 94.5% of TCP at 20 ms RTT without loss and 2.21/4.40/7.42 times TCP at 10%/20%/30% random loss. Clean loopback reached only 29.9%; some single-client low-loss cases remained slower.
- Primary runs recorded 1,706,037 requests / 1,705,957 replies, with deficits of TCP 76 / KCP 4 inside the finite drain window. Independent 30-second diagnostics received KCP 15336/15336 and TCP 3036/3036, but do not replace primary deficits or replay identical packet traces.
- Performance archives retain their original names and pre-release provenance; no v2.4.0 performance rerun is implied. Public networks, Windows, long soaks, bandwidth fairness, correlated loss and CPU/memory profiles remain unverified. Release-only verification is recorded in the changelog and PR comments.

### v2.3.0

#### v2.3.0

Released on 2026-11-03. Twelve PRs (#77-#88) address 11 bug issues (#64-#73, #75) and a TLS handshake security report. This release contains source-breaking return-type changes despite the minor version increment; valid wire formats and default features are unchanged.

1.sec / fix — bounded admission and server ownership

- Isolate TLS setup from business workers, acquire handshake permits before spawning, and reject excess handshakes immediately. The configured worker count bounds handshake concurrency; global/per-IP quotas, the existing 10-second timeout and owner cancellation remain effective (#81).
- Reserve global connection capacity immediately after accept and retain it through queueing, handshakes and sessions; `None` stays unlimited (#79).
- Cancelling server startup or dropping an unstarted server releases background tasks, connections and state. Cancellation does not drain queues, guarantee graceful TLS shutdown or preempt synchronous user code that never yields (#80).
- Return bind/TLS initialization errors from `LynnServer::start()` and reject zero workers before listening, including the legacy setter (#77, #78).
- The older receive-buffer security report was already fixed by #57 in v2.2.0 and was rechecked and closed. Both security reports remain closed and unpublished, without CVEs; the new fix is delivered through a public PR.

2.fix — client transport and protocol boundaries

- Flush every client frame, terminate on write/flush errors without replaying partial frames, and keep blocked flushing cancellable (#82).
- Apply reconnect delay after both failed attempts and established sessions ending; keep the first attempt immediate and zero-delay behavior explicit (#83).
- Keep custom protocol marks local to each server instance (#84); accept empty and short string fields without consuming bytes on invalid lengths (#85).
- Retain mTLS client identity when explicitly disabling server certificate verification, reject incomplete/invalid identities, and correct both README TLS configuration examples (#86, #87).
- Reject payloads larger than 10 MiB minus 5 bytes at the send-constructor boundary, before full-frame allocation or enqueueing, including raw senders and broadcasts; local rejection does not close healthy connections (#88).

3.compatibility and upgrade

- `LynnServer::start()` now returns `lynn_tcp::Result<()>`; propagate or handle the result and adapt supervisor task output types.
- `HandlerResult::new_with_send` and `new_with_send_to_server` now return `lynn_tcp::Result<HandlerResult>`. Use `?` where supported or explicitly handle errors in handlers; do not silently report an oversized send as successful. `new_without_send` and heartbeat behavior are unchanged.
- Update to `lynn_tcp = "2.3.0"`, configure at least one server worker, review stricter connection/handshake admission, and complete required exchanges before cancellation. Queuing does not guarantee delivery.
- Metrics integration (#74) and TCP/KCP dual transport (#76) remain out of scope. See [the full changelog](update_logs/v2.3.0.md) for migration and limitations.

4.verification evidence

- Merged main `a74be6c` has exactly the same Git tree as validated integration commit `67ae600`. Release-only changes update package metadata and documentation, not Rust source, tests, dependency versions or workflows.
- Prior macOS arm64 / Rust 1.99.1 validation passed 164 default and 192 all-feature tests including doctests, six isolated-feature check/test combinations, build/Clippy/format checks and all prek hooks. Nine main-based PRs passed all seven Linux CI jobs at delivery; three stacked PRs did not trigger standalone CI at that point.
- GitHub automatically ran [Rust CI for final merged main `a74be6c`](https://github.com/cherish-ltt/lynn_tcp/actions/runs/41604514252); all seven jobs passed. This is separate from the waived local reruns.
- A fresh all-feature coverage run passed 185 tests excluding doctests and reported 93.16% line coverage, but warned that eight functions have mismatched data; this does not reliably establish the 80% coverage gate. Host Node-cache version warnings from prek were also retained.
- Per maintainer request, merge and release preparation do not repeat local validation. Production load, public-network conditions, Windows and TLS-flush performance remain unverified; historical benchmarks are not v2.3.0 measurements.

### v2.2.0

#### v2.2.0

Released on 2026-11-02. This maintenance and security release addresses 10 issues (#46-#55) and [GHSA-4hxf-mfq8-qqxx](https://github.com/cherish-ltt/lynn_tcp/security/advisories/GHSA-4hxf-mfq8-qqxx) through eight PRs (#56-#63). Default public API usage and valid wire formats remain compatible, with stricter error and lifecycle behavior.

1.sec — bounded receive parsing

- Client and server share a bounded parser; invalid headers/trailers and invalid frame lengths terminate the transport instead of retaining further input, including when the writer is backpressured.
- Normal fragmented/coalesced frames remain supported. Retained parser data is bounded by 10 MiB + a 10-byte header + one 1 KiB read, not by a process-wide memory limit.

2.fix — lifecycle and I/O deadlines

- Return per-IP quotas across EOF, read/write errors, heartbeat eviction and failed TLS handshakes; prevent final-slot release deadlocks and stale online entries.
- Hold per-connection processing permits through queueing, handler execution and response enqueueing, including panic cleanup; drain accepted responses after normal read EOF.
- Dropping the client or cancelling startup cancels connection, read/write, retry and heartbeat work; cloned senders no longer keep a dropped owner alive.
- Apply configured server I/O deadlines to both plain TCP and TLS. Reads renew an idle deadline; each response write and flush share a deadline, with a separate shutdown deadline. Zero disables deadlines; partial writes are never retried.

3.fix / ci — independent features and transport robustness

- Fix independent client/server builds and add CI for six no-default-feature combinations.
- Accept fragmented metrics request lines within 1024 bytes and a fixed five-second whole-line deadline.
- Derive IPv6 TLS verification names from structured addresses without relaxing certificate checks.
- Saturate the reactor idle counter to prevent overflow after prolonged idle periods.

4.compatibility and verification

- Invalid frames now close their connection, configured nonzero timeouts now take effect, and previously accidental per-connection over-admission is rejected. Client Drop is cancellation, not a delivery or graceful TLS-shutdown guarantee.
- Every response is flushed, including small TLS responses; throughput and batching may change and were not benchmarked. Read timeouts are idle deadlines, not total-frame deadlines.
- Evidence predates merging and release: all eight PRs passed their Linux CI; local combined commit `d811e06` passed 149 default, 170 all-feature, 111 server-only and 122 server+TLS tests including doctests, the remaining isolated-feature checks/Clippy, default/all-feature builds and checks, and all 13 prek hooks.
- Per the maintainer's request, merging and the version bump do not rerun local validation. Coverage reports contain mismatched-function warnings and cannot reliably demonstrate the 80% gate. No production-load, public-network slow-reader, TLS-flush performance, Windows or equivalent wall-clock long-duration validation is claimed.
- Upgrade to `lynn_tcp = "2.2.0"`; middleware support remains planned and is not part of this release.
- Merged main commit `8f7a9a8` has the same Git tree as the validated combination; the release-only changes update metadata/documentation and remove the temporary stacked-PR CI branch filter, without changing Rust source or tests.

### v2.1.0

#### v2.1.0

Engineering hardening release focused on static scanning, safer protocol parsing, clearer internal type boundaries, and dependency refreshes. The public TCP server/client APIs remain compatible with `v2.0.0` default usage.

1.build — quality gates

- Added pre-commit checks for whitespace, conflict markers, oversized files, TOML/YAML/JSON syntax, private keys, secret leakage, spelling, AST rules, and local Rust formatting/check/clippy/tests.
- Kept the commit-stage test command to integration targets (`cargo test --tests --all-features`) so long-running benchmarks do not block ordinary commits.
- Added reasoned Clippy suppressions and a `.typos.toml` exemption for the `wrk` tool name.

2.refactor — protocol and internals

- Rebuilt protocol length/header parsing around fixed-size slices, added short-message boundary coverage, and removed per-byte array construction.
- Converted internal state/routing/function-system containers to tuple newtypes or private representations while preserving behavior.
- Propagated benchmark echo-server setup errors explicitly instead of panicking in fallbacks.

3.build — dependencies and release

- Updated the crate to `2.1.0`; pinned `crossbeam-deque = 0.8.8`, `rustls = 0.23.45`, and `sea-orm = 2.0.3`.
- Fixed spelling in configuration APIs, logs, README tables, and version history.

### v2.0.0

#### v2.0.0

Final release consolidating all `v2.0.0-rc.1` ~ `v2.0.0-rc.3` content: the DDD + Onion architecture refactor, the engineering/quality hardening, and the production capabilities (TLS 1.3, client reconnection, global state injection). Fully backward compatible with default usage.

1.refactor — architecture

- Reorganized the crate into domain / application / infrastructure (DDD + Onion) layers while keeping `lib.rs` (the public API) unchanged. `LynnServer`, `ServerConfig`/Builder, `LynnClient`, `ClientConfig`/Builder, `HandlerResult`, `InputBufVO`, `LynnRouter`, the handler system, `TcpReactor`, `BigBufReader`, `ConnectionLimiter`, validation, metrics and macros all moved into their new layers; internal module paths changed, public module paths (`lynn_server::*`, `lynn_client::*`, `lynn_tcp_dependents::*`) did not.
- Toolchain upgraded: edition 2021 → 2024, Rust 1.88 → 1.98.1, Tokio 1.47.1 → 1.53.1, all dependencies updated and pinned with `=`.
- 7 runnable examples added (basic_server, custom_config_server, custom_protocol, echo_server_client, multi_route_service, custom_protocol_full, metrics_example).

2.fix

- **Custom message marks on response frames** (rc.2): `check_handler_result` encoded the response before `set_marks`, so servers configured with `with_message_header_mark` / `with_message_tail_mark` always replied with the default marks (9177/7719) and custom-mark clients could not parse responses. Marks are now applied before encoding.
- **Client read/write pumps spinning forever on transport errors** (rc.3): a torn-down TLS session returns the same error on every poll, which previously caused an infinite logging loop that wedged a tokio worker and blocked runtime shutdown. Read/write loops now terminate on persistent errors.

3.feat — production capabilities (all optional, disabled by default)

- **TLS 1.3 transport encryption** (feature `tls`): rustls + ring, TLS 1.3 only. Server opts in via `LynnServerConfigBuilder::with_tls(TlsServerConfig)` / `with_tls_cert_paths(cert, key)` (startup fails fast on bad certificates; handshakes run in reactor workers with a 10s cap); client opts in via `LynnClientConfigBuilder::with_tls(TlsClientConfig)` with a CA trust anchor (verification enforced by default), optional SNI override, mutual-TLS client certificates, and an explicit `danger_accept_invalid_certs` escape hatch for development. New `LynnError::Tls` variant and `lynn_tcp::lynn_tls` public module (re-exports `rustls`).
- **Client automatic reconnection**: a connection supervisor retries the initial connect and every disconnect — 3 attempts, 1s apart by default, configurable via `with_reconnect_max_attempts` / `with_reconnect_interval_secs` / `with_connect_timeout_secs`. User-facing channels survive reconnections (stale queued frames are discarded), and `LynnClient::is_connected()` exposes the live state via a `watch` channel.
- **Global state injection** (axum-style `AppState<T>`): `LynnServer::with_state(T)` / `with_state_arc(Arc<T>)` register per-`TypeId` shared state; handlers declare `AppState<T>` parameters (deref to `&T`, several state types can coexist, resolution happens per request so registration order does not matter). Optional feature `seaorm` adds `LynnServer::with_db(DatabaseConnection)` and the `lynn_seaorm::DbConn` alias (sea-orm 2.0.2).

4.refactor — robustness

- Connection pipeline de-coupled from `TcpStream`: `LynnStream` (plain/TLS enum) plus boxed read/write halves (`LynnUser` no longer depends on the concrete transport); the reactor's 9-element event tuple became a `NewSocketTask` struct; handler execution moved into a nested task so a panicking handler (e.g. an unregistered `AppState`) cannot take down reactor workers.

5.bench

- New standardized benchmark harness (`cargo bench --bench benchmark`): two traffic models (ping-pong with RTT percentiles, pipelined send/receive), per-cell fresh echo server **as an independent process** (`bench_echo_server` binary), parametric CLI, Markdown + JSON reporting. Reference run on Apple M1 Pro: Model-1 peak **144,873 resp/s** @1024 clients, Model-2 peak **131,482 resp/s** @256 clients. Raw results archived under `docs/benchmark/`.

6.test / build / ci / docs

- 15 end-to-end integration tests over real TCP plus new unit tests (frame layout, `InputBufVO` parsing, `LynnRouter`, `BigBufReader` framing, config builders) and feature suites (`state_injection.rs`, `tls_integration.rs`, `client_reconnect.rs`).
- Added `AGENTS.md` as the project development constitution; `rust-ci.yml` updated (path filters, concurrency group, pinned toolchain 1.98.1, `clippy --all-targets -- -D warnings`, `--all-features` check/test); added `.rustfmt.toml` and `.clippy.toml`; `release.yml` publishes GitHub Releases from `docs/update_logs/`.
- New `docs/` layout (`update_logs/`, `version.md`, `FlowChart.png`, `FlowChart-v2.png`, `benchmark/`, `monitoring/`); README.md / README_ZH.md kept in sync; dual license `MIT OR Apache-2.0` with `LICENSE-APACHE`.

7.quality

- Test count 16 → 109+; line coverage 19.65% → **92.16%** (`cargo llvm-cov`); clippy clean for both default and `--all-features`.

### v2.0.0-rc.3

#### v2.0.0-rc.3

1.feat

- **TLS 1.3 transport encryption** (optional feature `tls`, disabled by default): rustls + ring, TLS 1.3 only. Server opts in via `LynnServerConfigBuilder::with_tls(TlsServerConfig)` / `with_tls_cert_paths(cert, key)` (startup fails fast on bad certificates; handshakes run in reactor workers with a 10s cap); client opts in via `LynnClientConfigBuilder::with_tls(TlsClientConfig)` with a CA trust anchor (verification enforced by default), optional SNI override, mutual-TLS client certificates, and an explicit `danger_accept_invalid_certs` escape hatch for development. New `LynnError::Tls` variant and `lynn_tcp::lynn_tls` public module (re-exports `rustls`).
- **Client automatic reconnection**: a connection supervisor retries the initial connect and every disconnect — 3 attempts, 1s apart by default, configurable via `with_reconnect_max_attempts` / `with_reconnect_interval_secs` / `with_connect_timeout_secs`. User-facing channels survive reconnections (stale queued frames are discarded), and `LynnClient::is_connected()` exposes the live state via a `watch` channel.
- **Global state injection** (axum-style `AppState<T>`): `LynnServer::with_state(T)` / `with_state_arc(Arc<T>)` register per-`TypeId` shared state; handlers declare `AppState<T>` parameters (deref to `&T`, several state types can coexist, resolution happens per request so registration order does not matter). Optional feature `seaorm` adds `LynnServer::with_db(DatabaseConnection)` and the `lynn_seaorm::DbConn` alias (sea-orm 2.0.2).

2.fix

- Client read/write pumps no longer spin forever on transport errors: a torn-down TLS session returns the same error on every poll, which previously caused an infinite logging loop that wedged a tokio worker and blocked runtime shutdown. Read/write loops now terminate on persistent errors.

3.refactor

- Connection pipeline de-coupled from `TcpStream`: `LynnStream` (plain/TLS enum) plus boxed read/write halves (`LynnUser` no longer depends on the concrete transport); the reactor's 9-element event tuple became a `NewSocketTask` struct; handler execution moved into a nested task so a panicking handler (e.g. an unregistered `AppState`) cannot take down reactor workers.

4.build / ci / docs

- CI gained `cargo check --all-features --all-targets` and `cargo test --all-features` steps so feature-gated code is always verified; AGENTS.md documents the new optional-feature conventions (section 10.7).
- New examples: `state_example` (global state) and `tls_example` (TLS 1.3, `required-features = ["tls"]`).
- New integration suites: `state_injection.rs` (5 cases), `tls_integration.rs` (3 cases with rcgen-generated certificates), `client_reconnect.rs` (3 cases). README/README_ZH updated in sync (feature tables, client config table, TLS/state/reconnect sections, roadmap, FAQ).

5.bench

- New standardized benchmark harness (`cargo bench --bench benchmark`): two traffic models (ping-pong with RTT percentiles, pipelined send/receive), per-cell fresh echo server **as an independent process** (`bench_echo_server` binary), parametric CLI, Markdown + JSON reporting. First reference run on Apple M1 Pro: Model-1 peak **144,873 resp/s** @1024 clients, Model-2 peak **131,482 resp/s** @256 clients. README gained a new "Benchmarks" section (pre-2.0 tables retired); raw results archived under `docs/benchmark/`.

6.quality

- Test count 88 → 109+; line coverage 91.91% → **92.16%** (`cargo llvm-cov`); clippy clean for both default and `--all-features`.

### v2.0.0-rc.2

#### v2.0.0-rc.2

1.fix

- Server response frames now apply the configured custom message marks **before** encoding. Previously `check_handler_result` built the frame first and set the marks afterwards, so servers using custom header/tail marks (`with_message_header_mark` / `with_message_tail_mark`) always replied with the default marks (9177/7719), breaking custom-mark clients. Default-mark servers were unaffected.

2.test

- Line coverage raised from 19.65% to **91.91%** (`cargo llvm-cov`).
- 15 end-to-end integration tests over real TCP: echo round trip, all handler signatures (0/1/2 params, both orders), broadcast, no-reply handlers, unknown method_id / constructor_id, invalid target addrs, zero process permit, per-IP connection limit, zero max connections, client heartbeat keep-alive, client error paths.
- New unit tests: HandlerResult frame layout, InputBufVO sequential parsing & defensive reads, LynnRouter register/overwrite/concurrency, error types & `ToLynnError`, server/client config builders, BigBufReader framing (partial/sticky packets, bad header, oversized length), message format validation & SafeBuffer.

3.build / ci

- Added `AGENTS.md` as the project development constitution; `rust-ci.yml` updated (path filters, concurrency group, pinned toolchain 1.98.1, `clippy --all-targets -- -D warnings`); added `.rustfmt.toml` and `.clippy.toml`.
- `Cargo.toml`: dependencies grouped by purpose and pinned with `=`; `[profile.dev]` optimization added.
- New `release.yml`: pushing a `v*` tag publishes a GitHub Release using the matching `docs/update_logs/*.md` as release notes.
- `.gitignore` extended (IDE, macOS, local AI tool artifacts).

4.docs

- New `docs/` layout: `update_logs/`, `version.md`, `FlowChart.png`, `FlowChart-v2.png` (new v2 DDD + Onion architecture diagram) and `monitoring/` (Grafana dashboard + Prometheus config moved here).
- README.md / README_ZH.md kept in sync: project logo, dual-license badge, contribution guide referencing AGENTS.md, updated doc links and Rust badge (1.98.1+).
- Dual license: added `LICENSE-APACHE`, crate license is now `MIT OR Apache-2.0`.

### v2.0.0 - release

#### v2.0.0 - release

1.refactor

- **Architecture refactoring**: Restructured to DDD + Onion Architecture
  - `domain/` — Pure business logic (model, routing, handler abstractions)
  - `application/` — Orchestration layer (server, client)
  - `infrastructure/` — Concrete implementations (TCP reactor, metrics, validation, protocol)
  - `src/lib.rs` — Interface layer (public API unchanged)
- Rust edition upgraded to `2024`, rust-version upgraded to `1.95`

2.feat

- **7 runnable examples** covering all framework usage scenarios:
  - `basic_server` — Default server configuration with 3 handler signatures
  - `custom_config_server` — Server with custom config via Builder
  - `custom_protocol` — Custom message header/tail marks
  - `echo_server_client` — Full request-response cycle (Client ↔ Server)
  - `multi_route_service` — Multi-route distribution and verification
  - `custom_protocol_full` — Custom protocol with client-side support
  - `metrics_example` — Prometheus metrics integration demonstration

3.docs

- Rewrite README.md and README_ZH.md for v2.0
- Add complete Architecture documentation
- Add Examples section with run commands
- Add FAQ section
- Add v2.0.0 changelog

### v1.3.x - plan _(skipped — jumped directly to v2.0.0)_

#### v1.3.0-plan

1.feat

- unstable: Add optional TLS(based on rustls/tokio-rustls), enable this option to support efficient and secure communication encryption

### v1.2.x - release

#### v1.2.5 - release

1.feat

- Add Prometheus + Grafana monitoring integration
  - 17 production-grade metrics (connections, messages, network, system)
  - HTTP /metrics endpoint for Prometheus scraping
  - /health check endpoint
  - Timer helper for automatic duration tracking
  - Grafana Dashboard ready-to-use
  - Complete documentation (METRICS.md)
  - Feature flag: `metrics` (auto-enabled with `server`)

2.perf

- Low overhead monitoring: <1% CPU, ~2-3 MB memory
- Optimized metric recording with atomic operations

#### v1.2.4 - release

1.feat

- Add connection limiter (IP-based and global)
- Add connection rate limiting
- Add configurable TCP parameters
- Add server socket options configuration

2.sec

- IP-level connection limits to prevent resource abuse
- Connection rate limiting to prevent DDoS attacks

#### v1.2.3 - release

1.sec

- Add comprehensive input validation
- Add message length validation (max 10MB)
- Add message format validation
- Add connection limiter (per-IP and total)
- Add rate limiter with sliding window
- Add SafeBuffer to prevent overflow

2.fix

- Prevent memory exhaustion attacks
- Prevent buffer overflow
- Prevent protocol confusion attacks

#### v1.2.2 - release

1.fix

- Add thiserror and anyhow for error handling
- Create unified LynnError type system
- Remove 10+ unwrap() calls
- Add proper error propagation

2.refactor

- Improve error handling across router, client config, server config, and buffer reader

#### v1.2.1 - release

1.fix

- Remove unsafe raw pointer usage in router
- Replace with DashMap for thread-safe hashmap
- Fix memory leak in LynnRouter
- Remove unsafe code blocks

2.perf

- Better concurrent performance with DashMap

### v1.2.x - rc

#### v1.2.0-release

Integrate v1.2.0-rc.1,rc.2

#### v1.2.0-rc.2

Optimize network handling performance(by ai-agent GLM4.6)

Improve server throughput and reliability by:
- Using non-blocking operations for client timeout checks
- Adding adaptive buffering for socket writes
- Implementing better work-stealing algorithm
- Adding adaptive idle waiting to reduce CPU usage
- Fixing various error handling issues

We are testing and using `AI agent-GLM4.6` for the first time to optimize and develop a new version

#### v1.2.0-rc.1

1.perf

- Adding actor model on a small scale to improve the performance of high concurrency distribution

### v1.1.x - release

#### v1.1.17 - release

1.perf

- Optimize the working mode of the router

#### v1.1.16 - release

1.perf

- Replace RwLock<HashMap<K, V>> with DashMap(more convenient and high-performance thread-safe map)

#### v1.1.15 - release

1.perf

- update rust version to 1.88.0

#### v1.1.14 - release

1.perf

- Optimize memory usage

- Remove unused code

#### v1.1.13 - release

1.doc

- Add and Update doc

#### v1.1.12 - release

1.perf

- Change the original task listening of each socket to a reactor model to reduce memory usage. This modification optimizes three channels layer and 50% of the memory overhead compared to the previous version(In actual testing, the throughput per second increased by about 20% compared to version v1.1.11, and by about 50% compared to other versions earlier than v1.1.11)

- Simplify code(Abandoned and deleted the original thread_pool,removed some other redundant code)

2.doc

- Add and Update doc

#### v1.1.11 - release

1.perf

- Update thread pool load balancing method, switch from simple rotation training to job stealing algorithm (In actual testing, the throughput per second increased by about 20%)

#### v1.1.10 - release

1.perf

- update rust version to 1.87.0

#### v1.1.9 - release

1.fix

- lifecycle management(The previous lifecycle management was disrupted during the upgrade from v1.1.3 to v1.1.4, so we discontinued v1.1.4 to v1.1.8 and fixed the issue in v1.1.9. Currently, Rust still manages most of the lifecycle automatically, and we only manually closed some critical nodes)

#### v1.1.8 - release

1.perf

- logserver(Server and Client) Now users need to manually initialize the logs

#### v1.1.7 - release

1.feat

- Supports IPv4 and IPv6 (Server and Client)

#### v1.1.6 - release

1.perf

- Delete useless code

- Update channel_stize=>64

#### v1.1.5 - release

1.perf

- Big-Endian=>Little-Endian(Use popular architectures (x86/x64, ARM) for Little-Endian instead of using network standard Big-Endian to achieve performance improvements)

#### v1.1.4 - release

1.fix

- While=>Loop

#### v1.1.3 - release

1.fix

- Heartbeat update mechanism:Under the previous heartbeat update mechanism, msg that did not match the tag would also be treated as the correct client. Now, only standard heartbeats are received to update the heartbeat, otherwise the client will be removed in the next heartbeat detection

#### v1.1.2 - release

1.fix

- Link management(DELAYED SEND)
- Log output adjustment

2.docs

- Supplement and modify doc

#### v1.1.1 - release

1.perf

- Overall performance optimization

2.fix

- Fix `LynnConfigBuilder` failed to export correctly

3.refactor

- Structural optimization and adjustment mainly focus on code readability and maintainability

4.docs

- Improve the crate documentation

5.redundancy

- Delete abandoned code

#### v1.1.0 - release

1.feat

- Support asynchronous function tasks with different parameter routing

### v1.0.x - release

#### v1.0.3 - release

1.fix

- verified sticky package bug

#### v1.0.2 - release

1.fix

- Several known bugs

#### v1.0.1 - release

1.docs

- Improve documentation

#### v1.0.0 - release

1.feat

- Tcp server

- Tcp client

- Custom message parsing

- Automatically clean sockets

- Routing service for synchronous tasks
