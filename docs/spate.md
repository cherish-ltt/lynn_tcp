# Spate UDP 传输（feature `spate`）

## 概述

`spate` 是默认关闭的纯 Spate UDP 传输适配。`lynn_tcp` v2.17.1 要求 Rust 1.101.0 或更高版本，精确锁定 `spate-udp =0.5.2026122910`。它复用现有 Lynn 帧、路由、Handler、AppState、中间件、广播、原会话句柄与限时排空，只替换连接接入与字节流传输。`spate-udp 0.5.x` 底层默认且唯一采用标准 **QUIC v1（RFC 9000 / 9001 / 9002 + TLS 1.3 全加密，`rustls` + `aws-lc-rs`）**。在纯 Spate 模式（`\0lynn-spate/1`，未配置 `with_tls`）下：当客户端未显式设置 `endpoint.client_tls` 时，`lynn_tcp` 会自动附加跳过对端证书身份校验的 QUIC TLS 1.3 客户端配置，使独立进程间的服务端与客户端**零配置直接互通**（仍提供 QUIC 1-RTT 链路加密，但**不验证服务端身份、不防中间人攻击**）；若显式设置了 `endpoint.server_tls` / `endpoint.client_tls`（如 `with_server_cert_der` / `with_client_root_certs_der`），则严格保留证书校验语义。需要完整证书身份校验、SNI/IP SAN 验证或 mTLS 时，请在双端启用 `spate-tls` 并同时配置 `with_spate` 与 `with_tls`（见 [Spate + TLS 1.3](spate-tls.md)），或使用 TCP+TLS / `kcp-tls`。

## 配置与用法

### 特性与运行互斥

feature 只决定可编译能力，builder 决定运行时传输；单实例只监听一种传输。

| 编译 feature | 运行时配置 | 结果 |
|---|---|---|
| 默认 | 不配置 KCP/TLS/Spate | TCP |
| `spate` | 仅 `with_spate` | 纯 Spate UDP，HELLO `\0lynn-spate/1` |
| `spate` + `kcp` | 同时 `with_spate` 与 `with_kcp` | 显式拒绝：`Spate cannot be combined with KCP` |
| `spate` + `tls`（不启用 `spate-tls`） | 同时 `with_spate` 与 `with_tls` / `with_tls_cert_paths` | 显式拒绝：`Spate cannot be combined with TLS` |
| `spate-tls` | 仅 `with_spate` | 原明文 Spate，HELLO `\0lynn-spate/1` |
| `spate-tls` | 仅 `with_tls` | TCP+TLS 1.3 |
| `spate-tls` | 同时 `with_spate` 与 `with_tls` / `with_tls_cert_paths` | Spate+TLS：单流 HELLO `\0lynn-spate/2`，多流（`2..=16`）HELLO `\0lynn-spate/3` |

`with_spate(SpateConfig)` 与 `with_kcp` 的混用始终显式拒绝；与 `with_tls` 的混用在未启用 `spate-tls` 时同样返回 `LynnError::Config`（服务端 `TransportListener::bind` 与客户端 `ConnectionParams::from_config`）。启用 `spate-tls` 后，同时配置 `with_spate` 与 `with_tls` 选择 TLS 1.3 over Spate，详见 [Spate + TLS 1.3](spate-tls.md)。该检查只在运行时进行，**不使用 `compile_error!`**，因为 CI 的 `--all-features` 会同时启用 `tls`、`kcp`、`kcp-tls`、`spate` 与 `spate-tls`；feature 组合本身不是传输选择，配置了不兼容传输也不会静默回退到 TCP 或明文降级。

CI feature 矩阵包含 `spate`、`client,spate`、`server,spate`、`client,server,spate`、`client,server,spate,tls`、`client,server,spate,kcp`、`spate-tls`、`client,spate-tls`、`server,spate-tls`、`client,server,spate-tls`，其中 `client,server,spate,tls` 用于验证未启用 `spate-tls` 时的运行时显式拒绝。独立角色使用 `default-features = false`：

```toml
[dependencies]
lynn_tcp = { version = "=2.17.1", features = ["spate"] }
tokio = { version = "=1.54.1", features = ["macros", "rt-multi-thread"] }
```

### 双端配置

配置类型从 `lynn_tcp::lynn_spate` 导入：`SpateConfig` 与底层配置重导出 `SpateOptions`（即 `spate_udp::EndpointConfig`）。两端必须同时配置 Spate，且都使用本适配：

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

可运行的双端 echo 见 [spate_echo](../examples/spate_echo.rs)，加密版本见 [spate_tls_echo](../examples/spate_tls_echo.rs)（需 `spate-tls`）；配置文档片段由 `tests/readme_spate_config.rs` 与 `tests/readme_spate_tls_config.rs` 编译并校验一致。

`SpateConfig` 包含以下公开字段：`endpoint: spate_udp::EndpointConfig`（全部上游字段透传，含 `0.5.x` 新增的 `server_tls`、`client_tls`、`alpn_protocols`、`server_name`、`handshake_timeout` 及 `wan_default()` / `low_latency()` / `high_throughput()` / `memory_constrained()` 预设与 `with_*` 构建器）、`flush_timeout: Option<Duration>`、`stream_id: u64`、`stream_routes: BTreeMap<u16, u64>` 与 `handshake_timeout_secs: u64`。`SpateConfig::default()` 在 `spate-udp` 默认值上覆盖 `max_concurrent_streams = 1`、`log_migrations = false`、`idle_timeout = Some(60s)`，并设置 `flush_timeout = Some(30s)`、`stream_id = 0`（遵循 RFC 9000 §2.1 客户端发起双向流 ID）、空 `stream_routes`、`handshake_timeout_secs = 10`。

| 字段 | 默认值 | 取值范围与限制 |
|---|---|---|
| `endpoint.max_chunk_size` | `1337` | 上游要求 `1..=9181`；实际有效分块会由 DPLPMTUD 依次探测 1500B 公网档（1437 / 失败回退 1417）及巨帧档（4096/9181），设为 9181 时初始完成且不再探测 |
| `endpoint.rto` | `70ms` | 必须非零 |
| `endpoint.ack_delay` | `5ms` | 上游不单独校验；延迟 ACK 的上限 |
| `endpoint.ack_batch_threshold` | `8` | 必须非零 |
| `endpoint.initial_cwnd_bytes` | `128 KiB` | 必须非零；初始拥塞窗口（字节） |
| `endpoint.min_cwnd_bytes` | `16 KiB` | 必须非零；最小拥塞窗口（字节） |
| `endpoint.max_inflight_bytes` | `None` | 可设 `Some(bytes)`（必须非零）；为 `None` 时自动跟踪连接动态发送池份额 |
| `endpoint.fast_loss_threshold` | `Some(3)` | 可设 `None`；上游未在 `validate()` 中校验 |
| `endpoint.max_connections` | `1_024` | 必须非零；服务端 `Some(max)` 时进一步压到 `<= max.max(1)`；默认受全局预算约束，调高时须同时调大 `global_buffer_bytes` |
| `endpoint.max_concurrent_streams` | `1` | 必须非零，且不小于 `stream_id` 与 `stream_routes` 使用的不同 stream id 数；TLS-over-Spate 最多支持 16 条不同 stream（单流 `/2` 底层自动钳制为 1） |
| `endpoint.global_buffer_bytes` | `256 MiB` | 必须非零；按 `send_budget_ratio` 拆分为发送池与接收池，并需分别覆盖 `max_connections * 64 KiB` |
| `endpoint.send_budget_ratio` | `50` | `1..=99`；发送池占比（百分比），其余为接收池 |
| `endpoint.single_conn_budget_ratio` | `60` | `1..=100`；单连接最多可占用的单向池百分比，多连接可充分利用 100% 池容量 |
| `endpoint.max_conn_recv_bytes` | `None` | 为 `None` 时从 `2 MiB` 起按连接动态接收池份额自动调谐；显式 `Some(v)` 时必须 `>= 64 KiB` |
| `endpoint.max_send_buffer_bytes` | `None` | 为 `None` 时从 `2 MiB` 起按连接动态发送池份额自动调谐；显式 `Some(v)` 时必须 `>= 64 KiB` |
| `endpoint.max_accept_backlog` | `1_024` | 必须非零；`Endpoint::accept()` 队列容量，满时新连接首包直接丢弃 |
| `endpoint.idle_timeout` | `Some(60s)` | 上游默认 30s；可设 `None` 或非零时长 |
| `endpoint.keep_alive_interval` | `None` | 传输层空闲保活间隔（`Option<Duration>`）。启用时必须为正；若同时设置 `idle_timeout`，间隔必须严格小于该期限，才能在空闲回收前探测。`idle_timeout = None` 时仍不允许零间隔 |
| `endpoint.fec_mode` | `FecMode::Off` | 可选系统码 XOR FEC 冗余模式（`Off` / `Adaptive { loss_threshold_pct, group_size }` / `TailOnly { loss_threshold_pct }`）；默认关闭（0% 冗余开销），启用时 `loss_threshold_pct` 须在 `1..=50`、`group_size` 须在 `2..=16` |
| `endpoint.log_migrations` | `false` | 上游默认 `false`，适配层显式保持关闭，避免污染 `READY <port>` stdout 及泄露对端地址 |
| `endpoint.outbound_filter` | `None` | 测试用出站丢包钩子，默认关闭 |
| `endpoint.server_tls` | `None` | QUIC v1 服务端 TLS 1.3 配置（`Option<Arc<spate_udp::TlsServerConfig>>`）；为 `None` 时使用进程内随机自签开发证书，启用 `spate-tls` 并配置 `with_tls` 时自动由 `TlsServerConfig` 生成注入 |
| `endpoint.client_tls` | `None` | QUIC v1 客户端 TLS 1.3 配置（`Option<Arc<spate_udp::TlsClientConfig>>`）；纯 Spate 模式为 `None` 时自动采用无身份校验的跨进程默认客户端配置，显式配置时严格校验证书；启用 `spate-tls` 并配置 `with_tls` 时自动由 `TlsClientConfig` 生成注入 |
| `endpoint.alpn_protocols` | `["spate", "h3"]` | QUIC TLS 1.3 ALPN 协商列表 |
| `endpoint.server_name` | `"localhost"` | QUIC TLS 1.3 默认 SNI 服务端名 |
| `endpoint.handshake_timeout` | `10s` | QUIC TLS 1.3 握手超时，必须非零 |
| `flush_timeout` | `Some(30s)` | `flush`/`shutdown` 等待传输 ACK 的期限；`None` 表示无限等待，`Some(0)` 拒绝 |
| `stream_id` | `0` | 必须为符合 RFC 9000 §2.1 的客户端发起双向流 ID（`4` 的倍数，即 `(id & 0x03) == 0`）；HELLO 与未命中路由帧的默认 stream，双端须一致 |
| `stream_routes` | 空 | `method_id -> stream_id`；纯 Spate 要求双向流 ID（`(id & 0x02) == 0`，客户端发起用 `0, 4, 8...`，服务端发起用 `1, 5, 9...`），Spate+TLS `/3` 要求全部为客户端发起双向流 ID（`4` 的倍数）；双端配置相同客户端流 ID 时由客户端按需打开、服务端按需接纳 |
| `handshake_timeout_secs` | `10` | 必须大于 0；服务端从准入开始的握手总期限；Spate+TLS 模式下与 `TlsServerConfig.handshake_timeout_secs` 取较小值 |

`SpateConfig` 的校验在服务端绑定与客户端首次连接前执行，错误保留为 `LynnError::Config`：

- 上游 `EndpointConfig::validate()` 失败：`invalid Spate endpoint: {error}`（例如 `max_chunk_size` 越界、`initial_cwnd_bytes == 0`、`min_cwnd_bytes == 0`、`max_inflight_bytes == Some(0)`、RTO 为零、`ack_batch_threshold`/`max_connections`/`max_concurrent_streams`/`global_buffer_bytes`/`max_accept_backlog` 为零、`max_conn_recv_bytes`/`max_send_buffer_bytes` 为 `Some(0)`、`send_budget_ratio` 不在 `1..=99`、`single_conn_budget_ratio` 不在 `1..=100`、`idle_timeout` 为零、`handshake_timeout` 为零或 `fec_mode` 参数越界；另含 `per-connection send/receive cap must be at least 64 KiB` 与 `global_buffer_bytes split must cover max_connections * 64 KiB per side`）。
- `flush_timeout` 为 `Some(0)`：`Spate flush_timeout must be greater than zero when enabled`。
- `handshake_timeout_secs == 0`：`Spate handshake_timeout_secs must be greater than zero`。
- `stream_id` 不是客户端发起双向 QUIC 流 ID（`(stream_id & 0x03) != 0`）：`Spate default stream_id must be a client-initiated bidirectional QUIC stream id (multiple of 4), got {stream_id}`。
- `stream_routes` 包含单向 QUIC 流 ID（`(stream_id & 0x02) != 0`）：`Spate stream_routes must use bidirectional QUIC stream ids (bit 1 unset), got {invalid}`。
- 使用的不同 stream id 数超过 `max_concurrent_streams`：`Spate stream routing uses {required} distinct stream ids but max_concurrent_streams is {max}`。
- 启用 `spate-tls` 且同时配置 TLS 时，若存在非客户端发起双向流 ID：`TLS over Spate requires client-initiated bidirectional QUIC stream ids (multiple of 4), got {invalid}`；不同 stream id 数超过 16：`TLS over Spate supports at most 16 distinct stream ids, got {required}`。

自定义与多流路由配置示例：

```rust
use std::time::Duration;
use lynn_tcp::lynn_spate::{SpateConfig, SpateOptions};

let mut config = SpateConfig::default()
    .with_stream_id(0)
    .with_stream_route(2, 4)
    .with_handshake_timeout_secs(5);
config.endpoint.max_concurrent_streams = 2;
config.endpoint.ack_delay = Duration::from_millis(1);
config.endpoint.idle_timeout = Some(Duration::from_secs(60));
config.flush_timeout = Some(Duration::from_secs(30));
let _ = SpateOptions::default();
```

### 多 stream 与按方法路由

- 默认 `max_concurrent_streams = 1` 且没有指向其他 stream 的路由时，适配保持单流模式，仅使用 `stream_id`（默认 0）。
- 当 `max_concurrent_streams > 1`，或 `stream_routes` 中有值不等于 `stream_id` 时，适配启用多流模式：HELLO 在 `stream_id` 上完成；业务帧按帧头中的 `method_id` 选择 `stream_routes` 指定的 stream，未命中时使用 `stream_id`。遵循 RFC 9000 §2.1 流发起方奇偶规则：当目标流归属本端发起（客户端偶数 `0, 4, 8...`、服务端奇数 `1, 5, 9...`）时按需 `open_stream(id)`；当目标流归属对端发起时转为 `accept_stream()` 接纳，避免发起方奇偶冲突。
- 读侧按 stream 分别缓存未完整帧，以轮转方式排空所有 stream，并把完整帧重新组装为统一字节流交给现有帧解析器。因此一个 stream 上的半帧或慢流不会阻塞其他 stream 上已完整的帧；单个 stream 在 EOF 时仍有残留半帧会显式返回 `UnexpectedEof` 错误，而不是静默丢弃。
- 写侧仍由框架单一 writer 队列顺序提交，适配内部最多缓存 `10 MiB + 10 + 64 KiB` 的待分派字节，按完整帧依次写入对应 stream；连接写路径的 `flush` 只把完整帧派发到对应上游 stream/传输层缓冲，不逐帧等待整条连接 ACK，连续帧由 Spate 发送窗口流水线处理；底层 `SpateStream::poll_flush` 仍保留等待 ACK 语义。写侧仍可能因前一帧背压而排队。跨 stream 的主要收益在接收侧隔离半帧与慢流，不承诺写侧完全消除队头阻塞。
- `stream_routes` 是各端点对本端出站帧的路由表：例如双端都配置 `with_stream_route(2, 4)` 时，方法 2 的请求由客户端在 stream 4 打开并发送、服务端接纳后在同一 stream 4 上回复；只配置一端时，仅该端的出站帧按路由选择 stream（服务端主动新开流须使用服务端发起双向流 ID，如 `1, 5, 9...`）。
- TLS-over-Spate 根据 `{stream_id} ∪ stream_routes.values()` 去重流数自动选择单流 `/2`（1 条流）或多流 `/3`（`2..=16` 条流，全部须为客户端发起双向流 ID `0, 4, 8...`，每条流独立完整 TLS 1.3 会话）；超过 16 条流在启动或客户端连接前以 `LynnError::Config` 显式拒绝，详见 [Spate + TLS 1.3](spate-tls.md)。

两端必须使用相同协议标记与帧格式；Spate 不改变 Lynn 的帧边界、10 MiB body 上限（业务 payload 最大 10 MiB - 5）或路由语义。

### 迁移与适用场景

- 从 `spate-udp 0.4.x` 升级：`spate-udp 0.5.x`（当前锁定 `0.5.2026122910`）为线协议破坏性升级——底层全面切换为标准 **QUIC v1 + TLS 1.3**（RFC 9000 / 9001 / 9002，`rustls::quic` + `aws-lc-rs`），**不与 `0.4.x` 及更早版本节点互通，客户端与服务端须同步升级**。
  - **Stream ID 迁移**：遵循 RFC 9000 §2.1，`SpateConfig::default().stream_id` 由 `1` 改为 `0`，自定义 `stream_id` 须为 `4` 的倍数，`stream_routes` 须为双向流 ID（客户端流 `0, 4, 8...`，服务端流 `1, 5, 9...`；Spate+TLS `/3` 仅允许客户端流 `4` 的倍数）。
  - **跨进程连通与证书**：纯 Spate 模式默认开箱跨进程互通（不校验服务端身份，仅适用于可信内网/回环/受控链路）；需要严格身份校验时，可通过 `with_server_cert_der` / `with_client_root_certs_der` 显式固定证书，或直接启用 `spate-tls` 并通过 `with_tls` 配置 CA / mTLS。
  - **结构体字面量**：全字段构造 `SpateOptions` / `EndpointConfig` 时需补齐 `server_tls`、`client_tls`、`alpn_protocols`、`server_name`、`handshake_timeout` 或使用 `..SpateOptions::default()`。
- 从 TCP 迁移：启用 `spate`，双端加 `.with_spate(SpateConfig::default())`，确保地址允许 UDP 且双端都支持；业务 Handler、帧标记、路由、状态、中间件、广播与排空 API 不变。
- 从 KCP 迁移：移除 `.with_kcp(...)`，不要同时保留；Spate 与 KCP 不能混用，线路协议、HELLO 和可靠性语义也不同，需双端同时切换。
- 需要加密/认证：保持 Spate 传输可双端启用 `spate-tls` 并同时配置 `with_spate` 与 `with_tls`（见 [Spate + TLS 1.3](spate-tls.md)）；不启用 `spate-tls` 时 `with_spate` 与 `with_tls` 混用仍会被拒绝。也可继续使用既有 TCP+TLS 或 `kcp-tls`。
- 适用场景：可信内网、回环、实验/受控 UDP 链路的吞吐或行为验证；不建议作为公网敏感业务传输。Spate 的性能、丢包行为和长期稳定性需在目标环境实测后评估，不应仅凭回环或单一仿真结果推广。

## 行为与边界

### 服务端准入、握手与资源边界

- `SpateListener::bind` 校验 `SpateConfig` 后绑定 UDP 地址；`startup_handle()` 返回的实际地址来自该 UDP socket（IPv4/IPv6 均可）。绑定失败通过 `start()` 返回原始 `LynnError::Io`，不会只记录日志后假装成功。
- 服务端配置了 `server_max_connections = Some(max)` 时，`EndpointConfig::max_connections` 取 `min(配置值, max.max(1))`。`None`（不限制）时保留上游 `max_connections`（默认 1,024），因此 Spate 的实际连接上限仍受该字段约束，不会真正无限；需要更高上限时通过 `SpateOptions` 调整，并按 `global_buffer_bytes split must cover max_connections * 64 KiB per side` 同步调大全局缓冲预算，同时受框架连接配额与每 IP/速率限制约束。
- 监听循环收到新连接后，先检查 draining；draining 期间保持 UDP endpoint 存活但直接丢弃新连接。随后依次取得握手信号量（上限为 `server_max_reactor_taskpool_size`）、`ConnectionObservation`、全局连接计数、`ConnectionLimiter` 的每 IP/速率许可与 `ServerTasks::try_admit()`，任一失败都会释放已取得资源。
- 握手任务持有上述资源，总期限由 `SpateConfig.handshake_timeout_secs`（默认 10 秒）从准入开始计算；`spate-tls` 模式下取该值与 `TlsServerConfig.handshake_timeout_secs` 的较小值。任务读取并校验固定 HELLO（明文 `\0lynn-spate/1`，TLS 模式 `\0lynn-spate/2`），写回 HELLO 并执行 `Connection::flush()`（受总期限约束；`spate-tls` 模式下随后在业务 worker 外完成 TLS 1.3 握手并写入加密确认 `\0lynn-spate-tls/ready`，同样受该总期限约束）；成功后再次 `try_admit()`，再把 `LynnStream::Spate` / `LynnStream::SpateTls` 推入 reactor。认证前不进入业务在线表，不执行 Handler；失败/超时/取消记录告警并归还许可。
- 客户端每次连接绑定与目标地址族匹配的临时 UDP socket（`0.0.0.0:0` 或 `[::]:0`），用 `RandomState` 对本地端口做哈希得到非零 CID，调用 `Endpoint::connect`、`open_stream(stream_id)`（默认 `stream_id = 0`），写入 HELLO 并 flush，再读取并校验服务端回显 HELLO。`spate-tls` 模式还须完成 TLS 1.3 握手并读取加密确认，才进入 `Connected`。整个绑定、建连、HELLO、TLS 与确认受客户端 `with_connect_timeout_secs`（默认 3 秒）同一总期限约束；失败沿用现有重试/`ConnectionState` 语义。
- 每个客户端连接持有自己的 `Endpoint`，随 `SpateStream` 释放；克隆业务 sender 不延长连接生命周期。释放客户端会中止连接任务与上游 `ConnectionActor`（异步取消）。

### 流适配、刷新与关闭

`SpateStream` 实现 `AsyncRead + AsyncWrite`，并补齐上游 `Stream` 缺失的刷新/关闭确认：

- 上游 `Stream::poll_flush` 只检查流和写通道状态，不等待 ACK；本适配的 `SpateStream::poll_flush` 调用 `Connection::flush()`，等待所有已写入字节及 FIN 获得传输 ACK，默认 30 秒 `flush_timeout` 超时返回 `io::ErrorKind::TimedOut`（`Spate flush timed out`）。`flush_timeout = None` 会无限等待，除明确接受该风险外不建议使用。连接写路径（客户端 `write_pump` 与服务端 writer）使用缓冲刷出语义：只驱动多流待派发帧并交给上游写队列，不逐帧等待整条连接 ACK；关闭连接时 `shutdown` 仍执行 FIN 与 ACK 等待。
- 上游 `Stream::poll_shutdown` 只把 FIN 放入写队列；本适配先驱动 `Stream::poll_shutdown` 发送 FIN，再用同一 `flush_timeout` 调用 `Connection::flush()` 等待 FIN 及此前数据的传输 ACK。超时同样返回 `TimedOut`。
- 写入沿用上游 `Stream::poll_write` 的分片/拷贝语义；`flush` 失败会终止当前连接，框架不会重试可能已部分写出的帧。`flush` 只表示对端 Spate 传输层 ACK，**不代表**对端 Handler 完成、业务持久化或应用层交付；需要确认交付时须完成应用层请求/响应交互。
- 上游 `poll_read` 在正常 FIN 与连接终止/错误时都可能返回 `Ok(0)`；适配层无法把两者可靠区分，因此读取端看到 EOF 时按框架正常 EOF 排空处理，而框架自身的非法帧/长度/标记错误仍会显式终止连接并回收会话。
- 适配不使用上游 `Connection::close`（该调用只发送一次 `ConnectionClose`，不保证对端收到或确认）；正常关闭依赖 FIN + `flush_timeout`，`Drop`/`abort` 则是异步强制取消，不保证排空或优雅关闭。
- 上游 0.1.2026121818 为 `Connection::close` 增加 `MAX_CLOSE_REASON_LEN = 9195`（`spate_udp::protocol` 公开常量）：超长 reason 返回 `InvalidInput` 且连接保持可用，发送错误向调用方传播，已关闭连接重复调用仍幂等 `Ok`；适配仍不使用该调用。同版修复先收对端 FIN 后发本端 FIN 的 `max_concurrent_streams` 配额泄漏和超限入站流静默 ACK；适配默认使用 `stream_id = 0`，多流模式下按 `stream_routes` 打开或接纳对应 stream，不依赖配额复用。
- `SessionObserver` 的 Spate completion 来自 `SpateStream` 内部的 watch sender，在两个拆分半部实际析构后关闭。上游新增的 `Connection::closed()` 与 `Connection::close_reason()` 可报告连接关闭原因，但本适配未接入；`SessionObserver` 仍只观察 wrapper 释放，**不能**证明上游 `ConnectionActor` 任务已经退出、对端已收到 FIN/ACK 或业务已完成。

### 原生限制与安全边界

以下限制来自 `spate-udp 0.5.2026122910` 本身，适配层无法在不修改上游的情况下消除，部署前必须按实际风险接受或规避：

1. **纯 Spate 明文、无认证、无加密。** HELLO 只是适配兼容与双向就绪校验，不是身份认证或安全令牌。任意能向服务端 UDP 端口发送合法 `spate-udp` 数据报的客户端都可以触发服务端创建连接与握手任务（受连接/握手配额约束）；服务端不验证源地址、不提供 cookie 握手、抗放大或公网 DoS 防护。服务端因协议错误、排空或 Drop 丢弃 `Connection` 后不发送关闭帧，对端迟到数据报可让上游 demux 重新创建入站路由并触发新连接/握手（受配额与 `handshake_timeout_secs` 握手期限约束）。只在可信内网/回环/实验环境使用；需要业务加密与身份校验时启用 `spate-tls` 并在双端配置 TLS（见 [Spate + TLS 1.3](spate-tls.md)），或使用 TCP+TLS / `kcp-tls`。
2. **接收窗口按字节流控，不按消息数限流。** `0.2.2026122207` 起上游提供 `MaxStreamData`/`MaxData`/`StopSending`/`WindowProbe` 控制帧与按字节接收窗口：每连接窗口受 `max_conn_recv_bytes`（v0.3 默认 `None`，从 2 MiB 起按动态池份额自动调谐）与全局 `global_buffer_bytes` 动态份额约束，应用读取后按阈值归还额度，慢读端通过窗口背压对端；丢弃 `Stream` 会释放未读额度并发送 `StopSending`。窗口只约束字节数，不约束已缓存的消息/分块数量，且下游队列若已满仍不能丢弃已读数据（字节已确认且窗口已推进），应在下游队列满时停止读取；不可信对端仍需限制请求速率/payload。
3. **连接迁移无路径校验。** 任意携带已存在 CID 的合法数据报只要源地址变化，上游立即更新 `peer_addr`（不要求挑战/验证），并重置 PMTUD 状态。CID 由客户端本地端口哈希生成，不是秘密，不能作为认证凭据。Lynn 服务端的在线表、广播和 `InputBufVO::get_input_addr()` 仍以握手时的初始 `SocketAddr` 为键，迁移后不会重新映射；业务若按地址识别会话或授权，必须自行考虑该差异，不能假设地址稳定或已验证。默认 `log_migrations = false` 可避免迁移日志打印到 stdout 泄露对端地址。
4. **DPLPMTUD 探测阶梯不可独立关闭。** 上游默认 `max_chunk_size = 1337`，候选阶梯为 `1437`（1500B IPv4 公网档，失败时回退探测 `1417` 适配 IPv6/隧道）、`4096` 与 `9181` 字节（`PMTU_MAX_CANDIDATE = 9181`，即 `MAX_DATAGRAM_SIZE - PACKET_HEADER_LEN - 19`，`max_chunk_size` 合法范围 `1..=9181`）。即使保持默认 1337，预热后上游仍会自动逐级探测并把实际有效分块提升到链路支持的最大档位；探测失败/超限通过 `failed_ceiling` 收敛并停止继续上探。没有独立开关可禁用该探测：只有把 `max_chunk_size` 设为 `9181` 时上游初始即视为完成、不再探测，但此时有效分块一开始就是 9181，并非关闭探测而保留 1337。评估 MTU/UDP 分片与流量开销时必须计入该行为。上游 `0.4.x` 采用带 DF 位的独立非业务 `Frame::PmtuProbe` 探测路径 MTU（遇 `EMSGSIZE` 收敛上界并立即停止/降级，探测丢失不污染丢包率与拥塞窗口）。
5. **空闲回收与不可达对端。** `idle_timeout` 默认 60 秒，`keep_alive_interval` 默认关闭。启用保活后，空闲且无可靠报文在途时，上游重发当前 `MaxData` 通告，不扩大窗口。发送保活探测、重传、纯 ACK 或流控探测本身不会延长本端空闲期限。传输保活不代替 Lynn 心跳，也不证明对端应用仍在处理请求。`0.2.2026122207` 起 connected socket 接收错误会使 demux 退出并终止既有连接，读端得到 EOF/错误。适配的 `flush_timeout`（默认 30 秒）只约束 `flush`/`shutdown` 的 ACK 等待。Drop/abort 异步取消，不等待对端。
6. **多流边界与上游队列。** 明文模式可按 `max_concurrent_streams` 与 `stream_routes` 使用多 stream，TLS-over-Spate 支持 `2..=16` 条流（每流独立 TLS 1.3 会话，见 [Spate + TLS 1.3](spate-tls.md)）；适配的读侧按 stream 重组完整帧并轮转排空（空闲大缓冲超 64 KiB 自动缩容），单个 stream 的半帧或 EOF 残留半帧会显式报错，写侧仍按单一 writer 队列顺序写入对应 stream，因此只保证读侧跨 stream 隔离，不保证写侧完全消除队头阻塞。上游 `Endpoint` 默认 `max_connections = 1_024`、`max_accept_backlog = 1_024`，每连接有界写通道（容量 8，单块写分片上限 256 KiB，在途字节上限由 `max_inflight_bytes` 控制，默认 `None` 跟踪动态发送池份额）与有界 demux 批通道（128 批，slab 1 MiB）；发送/接收缓冲分别受每连接 `max_send_buffer_bytes`/`max_conn_recv_bytes` 与全局动态预算约束（单连接受 `single_conn_budget_ratio` 默认 60% 限制），单流时发送流可使用完整连接预算，多流时按活跃流均分（下限 16 KiB）；超窗 `Stream` 帧严格丢弃且不回 ACK，依赖重传与窗口更新恢复；这些边界不等于接收端应用内存有界。
7. **观测与指标口径。** Spate 复用服务端自动指标：连接 `total/active/closed/failed`、消息与网络字节只统计框架帧在服务端的成功读写；发送消息计数在完整写入传输层缓冲并完成缓冲刷出后增加，不等待传输 ACK。字节数**不包含** UDP/IP 头、Spate ACK、重传、DPLPMTUD 探测或握手开销，也不代表业务交付；客户端与指标 HTTP 监听器不计入。握手失败会计入 `failed_total` 并在终止时释放 active/配额。
8. **互通与上游版本。** 双端必须都使用本适配、相同模式与兼容的 Spate 线协议；不兼容直接使用上游高层 API、KCP 或无 Lynn HELLO 封装的纯 QUIC 应用，也没有自动探测/降级。`spate-udp 0.5.2026122910` 采用标准 **QUIC v1 + TLS 1.3**（RFC 9000 / 9001 / 9002，`rustls::quic` + `aws-lc-rs`）及 RFC 9000 §2.1 流发起方奇偶规则，**不与 `0.4.x` 及更早版本对端互通**，须双端同步升级；拥塞控制采用 BBRv2 与统一 `BytePacer`（含浅队列尾丢治理、RACK-TLP 乱序容忍与假重传闭环回滚、丢包态 ACK 节流与 1500B 公网 MTU 阶梯探测），支持非连续 SACK 预算释放与可选有界 XOR FEC（`fec_mode`，默认 `FecMode::Off`）。后续上游升级仍需重新核对 API 与上述限制。

### 启动、排空与关闭

- `startup_handle()` 的成功只表示监听绑定、配置校验与 worker 初始化完成，不代表已有客户端完成 HELLO 或持续健康；真实地址来自 UDP socket。绑定失败、配置错误和端口占用通过 `start()` 返回原错误。
- `start_with_shutdown(signal, grace)` 观察到信号后停止准入：Spate listener 保持 endpoint 存活但丢弃新连接，不进入 Handler 或在线表；已接受请求继续完成响应与入队，随后 writer 执行 `shutdown`（FIN + `flush_timeout` ACK 等待）。总宽限期限由 `start_with_shutdown` 统一约束，超时返回 `TimedOut` 并协作取消；缺失 FIN ACK 的回归覆盖总期限。Drop/abort 仍是立即强制取消，不承诺排空。
- 后台广播与 `SessionHandle` 定向推送继续使用现有准入边界、弱引用、长度校验与实例帧标记；Spate 下入队仍不代表交付，释放 owner 后句柄/广播不保活连接或 AppState。

## 示例与验证

### 示例、基准与验证入口

```sh
cargo run --example spate_echo --features spate
cargo test --locked --features spate --test spate_dependency_contract
cargo test --locked --features client,server,spate \
  --test spate_transport --test spate_draining --test spate_process --test readme_spate_config
cargo test --locked --all-features --lib infrastructure::spate
LYNN_BENCH_TRANSPORT=spate cargo bench --features spate --bench benchmark -- --model 1 --clients 32,128
```

`bench_echo_server`、`examples/middleware_bench_server.rs` 与 `benches/benchmark.rs` 已支持 `LYNN_BENCH_TRANSPORT=spate`，JSON meta 记录 `transport: "spate"`。`benches/transport_compare.py` 可在隔离 Linux VM 中以真实 `tc netem` 串行配对 TCP/KCP fast/Spate（明文与 TLS 1.3），最新同条件水平对照见 [传输性能对照](transport-performance.md)。结果均只适用于所述环境与负载，不声明普遍性能优势或与 TCP/KCP 持平；需要在目标网络（含丢包/延迟条件）使用独立进程、相同负载与计时窗口验证，并保留失败轮次。

回归覆盖：

- `tests/spate_dependency_contract.rs`：全局分配器 `std::alloc::System` 兼容、`EndpointConfig` 默认值与非法配置（含保活间隔和空闲期限的边界）、`ReliabilityState` 的 ACK/重传/拥塞窗口行为、`StreamRecvBuffer` 乱序重组/去重/配额边界、报文编解码错误。
- `tests/spate_transport.rs`：路由/AppState/空与近 10 MiB 帧、多客户端隔离、全局与每 IP 连接限制及回收、不可达对端不报告 Connected、无效配置/UDP 绑定错误/与 KCP/TLS 的运行时互斥、畸形框架帧断开与恢复、确定性 UDP 中继（丢包/重复/延迟/乱序）、服务端重启重连与 `ConnectionState` 代次/`Stopped`、并发请求精确 payload 与指标增量、IPv6/自定义 marks/本地超限拒绝。
- `tests/spate_draining.rs` 与 `src/application/server/server_shutdown_spate_tests.rs`：在途响应排空并拒绝新会话、缺失 DATA/FIN ACK 时使用总期限。
- `tests/spate_process.rs`：独立 `bench_echo_server` 进程支持 TCP、Spate（及启用 feature 时的 KCP），业务 Handler 不变。
- `src/infrastructure/spate/tests.rs`：默认与校验、多流路由、真实 flush ACK、不可达 `flush_timeout`、shutdown FIN ACK、HELLO 拒收/超时、握手信号量与许可释放。
- `tests/configurable_transport_config.rs`：多流自定义 `stream_id` 与按方法路由真实往返、原始 Spate 对端验证请求/响应 stream 分离及半帧不阻塞其他 stream 读侧、Spate+TLS 超 16 流与超 `max_concurrent_streams` 拒绝。
- 既有 `server_readiness`、`background_broadcast`、`session_handles`、`middleware_transport` 的 Spate 分支回归。

## 相关文档

- [Spate UDP + TLS 1.3](spate-tls.md)
- [KCP 配置、迁移与场景指南](kcp.md)
- [KCP + TLS 1.3](kcp-tls.md)
- [特性与配置](configuration.md)
- [服务端限时排空](graceful-shutdown.md)
- [原会话定向发送与关闭观察](session-handles.md)
- [TCP / KCP / Spate（明文与 TLS 1.3）性能对照](transport-performance.md)
- [README.md](../README.md) / [README_EN.md](../README_EN.md)
