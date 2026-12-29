# Spate UDP + TLS 1.3 配置与边界

## 概述

`spate-tls` 是 `lynn_tcp` 中唯一的 Spate UDP 传输 feature（原独立明文 `spate` feature 已移除）。它直接将 `TlsServerConfig` / `TlsClientConfig` 透传至 `spate-udp 0.5.x` 的原生 **QUIC v1 + TLS 1.3**（`rustls::quic` + `aws-lc-rs`）安全层，复用现有 Lynn 帧、路由、Handler、AppState、中间件、广播、原会话句柄与限时排空，不在外层重复套用第二层 `tokio-rustls` TLS 1.3 包装。`lynn_tcp` 要求 Rust 1.101.0 或更高版本，精确锁定 `spate-udp =0.5.2026122910`、`tokio-rustls =0.26.5` 和 `rustls =0.23.49`。TLS-over-KCP 的对应设计见 [KCP + TLS 1.3](kcp-tls.md)。

该模式适合已经选择 Spate UDP，同时需要强加密、完整证书链/SNI/IP SAN 校验与 mTLS 身份认证的生产应用。单流（`/2`）与多流（`/3`）均只进行**一次**原生 QUIC TLS 1.3 握手与**单层** AEAD 加密（单流 `/2` 额外复用无锁双半部 `into_split` 全双工直通路径），显著降低握手 RTT、CPU 与内存开销；同时 Spate 上游仍无路径迁移验证与抗 DoS 保障。没有 UDP 需求时仍可使用 TCP+TLS。

## 配置与用法

### 兼容矩阵

feature 只决定可编译能力，builder 决定运行时传输；单实例只监听所选传输。

| 编译 feature | 运行时配置 | 结果 |
|---|---|---|
| 默认 | 不配置 KCP/TLS/Spate | TCP |
| `tls` | `with_tls` | TCP+TLS 1.3 |
| `spate-tls` | 仅 `with_spate`（未配置 `with_tls`） | 显式拒绝：`Spate transport requires TLS configuration (call \`with_tls(...)\`)` |
| `spate-tls` | 仅 `with_tls` | TCP+TLS 1.3 |
| `spate-tls` | 同时配置 Spate/TLS（去重后仅 1 条流） | 单流 Spate+TLS，HELLO `\0lynn-spate/2` |
| `spate-tls` | 同时配置 Spate/TLS（去重后 `2..=16` 条流） | 多流 Spate+TLS（`Mode::TlsMux`），HELLO `\0lynn-spate/3` |
| `spate-tls` + `kcp` | 同时配置 `with_spate` 与 `with_kcp` | 显式拒绝：`Spate cannot be combined with KCP` |

`spate-tls` 默认关闭，启用它会同时启用 `tls` 与 `spate-udp`（`spate-tls = ["tls", "dep:spate-udp"]`）。独立角色应使用 `default-features = false` 和 `features = ["client", "spate-tls"]` 或 `["server", "spate-tls"]`。运行时互斥与缺失 TLS 校验均返回 `LynnError::Config`（在 `try_build()`、服务端 `start()` 与客户端 `try_start()` 前检查），**不使用 `compile_error!`**，因为 CI 的 `--all-features` 会同时启用 `tls`、`kcp`、`kcp-tls` 与 `spate-tls`。双端必须使用本适配和同一种模式；不兼容标准 QUIC、KCP、上游高层 Stream/Listener 或旧明文对端，没有模式自动探测或降级。

### 双端配置与迁移

可编译的双端配置示例如下，由 `tests/readme_spate_tls_config.rs` 回归保证与本页片段一致；证书文件在双端启动时加载：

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

1. 两端启用 `spate-tls`，配置 `with_spate(SpateConfig::default())`，保留原帧标记、路由、Handler、AppState、中间件、广播与排空 API。
2. 服务端同时添加 `with_tls(TlsServerConfig::new("server.pem", "server.key"))`（或 `with_tls_cert_paths(...)`），使用有效 PEM 证书链和对应私钥。
3. 客户端同时添加 `with_tls(TlsClientConfigBuilder::new().with_ca_cert_path("ca.pem").build())`。CA 是必需的，不读取系统信任库作为隐式后备。
4. 默认验证连接地址的 IPv4/IPv6 IP SAN；验证 DNS 身份时显式设置 `server_name`。地址仍用于 UDP 连接，名称只用于 TLS 身份校验。
5. mTLS 在服务端使用 `with_client_ca("client_ca.pem")`；客户端通过现有 TLS builder 同时配置证书和私钥。只有一项、错误链、过期证书、错误 CA/名称均导致失败。
6. 先取得 `server.startup_handle()`，再启动服务并等待真实绑定地址；处理 `start() -> Result<()>`。客户端仍沿用 `try_start()` / `start()` 与连接状态 API，配置或认证失败不会开放可用 sender。builder 构造成功不代表证书已加载或认证成功。

安全模式拒绝 `danger_accept_invalid_certs=true`（错误为 `TLS over UDP requires certificate verification`）；既有 TCP+TLS 的开发专用开关不变。TLS 配置字段与默认值见 [TLS 配置](tls.md#可配置项)：`alpn_protocols`、`max_fragment_size`、`ignore_client_order`、`enable_sni` 等在安全模式下照常生效；安全模式拒绝 `enable_early_data=true`、`session_resumption=Some(true)`、`send_tls13_tickets > 0`、`max_tls13_tickets > 0`、`max_early_data_size > 0` 与 `send_half_rtt_data=true`，并强制关闭会话恢复、tickets、0-RTT 与 half-RTT 应用数据。

### `SpateConfig` 字段与校验规则

配置类型从 `lynn_tcp::lynn_spate` 导入：`SpateConfig` 与底层配置重导出 `SpateOptions`（即 `spate_udp::EndpointConfig`）。`SpateConfig::default()` 在 `spate-udp` 默认值上覆盖 `max_concurrent_streams = 1`、`log_migrations = false`、`idle_timeout = Some(60s)`，并设置 `flush_timeout = Some(30s)`、`stream_id = 0`（遵循 RFC 9000 §2.1 客户端发起双向流 ID）、空 `stream_routes`、`handshake_timeout_secs = 10`。

| 字段 | 默认值 | 取值范围与限制 |
|---|---|---|
| `endpoint.max_chunk_size` | `1337` | 上游要求 `1..=9181`；实际有效分块会由 DPLPMTUD 依次探测 1500B 公网档（1437 / 失败回退 1417）及巨帧档（4096/9181），设为 9181 时初始完成且不再探测 |
| `endpoint.rto` | `70ms` | 必须非零 |
| `endpoint.ack_delay` | `5ms` | 延迟 ACK 的上限 |
| `endpoint.ack_batch_threshold` | `8` | 必须非零 |
| `endpoint.initial_cwnd_bytes` | `128 KiB` | 必须非零；初始拥塞窗口（字节） |
| `endpoint.min_cwnd_bytes` | `16 KiB` | 必须非零；最小拥塞窗口（字节） |
| `endpoint.max_inflight_bytes` | `None` | 可设 `Some(bytes)`（必须非零）；为 `None` 时自动跟踪连接动态发送池份额 |
| `endpoint.fast_loss_threshold` | `Some(3)` | 可设 `None` |
| `endpoint.max_connections` | `1_024` | 必须非零；服务端 `Some(max)` 时进一步压到 `<= max.max(1)`；调高时须同步调大 `global_buffer_bytes` |
| `endpoint.max_concurrent_streams` | `1` | 必须非零，且不小于去重后的流数；单流 `/2` 底层自动钳制为 1，多流 `/3` 最多支持 16 条不同流 |
| `endpoint.global_buffer_bytes` | `256 MiB` | 必须非零；按 `send_budget_ratio` 拆分为发送池与接收池，并需分别覆盖 `max_connections * 64 KiB` |
| `endpoint.send_budget_ratio` | `50` | `1..=99`；发送池占比（百分比），其余为接收池 |
| `endpoint.single_conn_budget_ratio` | `60` | `1..=100`；单连接最多可占用的单向池百分比 |
| `endpoint.max_conn_recv_bytes` | `None` | 为 `None` 时从 `2 MiB` 起按连接动态接收池份额自动调谐；显式 `Some(v)` 时必须 `>= 64 KiB` |
| `endpoint.max_send_buffer_bytes` | `None` | 为 `None` 时从 `2 MiB` 起按连接动态发送池份额自动调谐；显式 `Some(v)` 时必须 `>= 64 KiB` |
| `endpoint.max_accept_backlog` | `1_024` | 必须非零；`Endpoint::accept()` 队列容量 |
| `endpoint.idle_timeout` | `Some(60s)` | 上游默认 30s；可设 `None` 或非零时长 |
| `endpoint.keep_alive_interval` | `None` | 启用时必须为正；若同时设置 `idle_timeout`，间隔必须严格小于该期限 |
| `endpoint.fec_mode` | `FecMode::Off` | 可选系统码 XOR FEC（`Off` / `Adaptive` / `TailOnly`）；启用时 `loss_threshold_pct` 须在 `1..=50`、`group_size` 须在 `2..=16` |
| `endpoint.log_migrations` | `false` | 适配层显式保持关闭，避免污染 stdout 及泄露对端地址 |
| `endpoint.server_tls` / `client_tls` | `None` | 由 `with_tls(...)` 自动生成并注入 QUIC TLS 1.3 配置 |
| `endpoint.alpn_protocols` | `["spate", "h3"]` | QUIC TLS 1.3 ALPN 协商列表（若 `TlsServerConfig` / `TlsClientConfig` 显式配置则覆盖） |
| `endpoint.server_name` | `"localhost"` | QUIC TLS 1.3 默认 SNI（由客户端连接目标 IP 或 `TlsClientConfig.server_name` 覆盖） |
| `endpoint.handshake_timeout` | `10s` | QUIC TLS 1.3 握手超时，必须非零 |
| `flush_timeout` | `Some(30s)` | `flush`/`shutdown` 等待传输 ACK 的期限；`None` 表示无限等待，`Some(0)` 拒绝 |
| `stream_id` | `0` | 必须为符合 RFC 9000 §2.1 的客户端发起双向流 ID（`4` 的倍数）；HELLO 与未命中路由帧的默认 stream，双端须一致 |
| `stream_routes` | 空 | `method_id -> stream_id`；全部须为客户端发起双向流 ID（`4` 的倍数），双端配置一致 |
| `handshake_timeout_secs` | `10` | 必须大于 0；服务端从准入开始的握手总期限取该值与 `TlsServerConfig.handshake_timeout_secs` 的较小值 |

`SpateConfig` 与传输组合校验在 `try_build()`、服务端绑定与客户端建连前执行，非法配置返回 `LynnError::Config`：

- 未同时配置 TLS：`Spate transport requires TLS configuration (call \`with_tls(...)\`)`。
- 与 KCP 同时配置：`Spate cannot be combined with KCP`。
- 上游 `EndpointConfig::validate()` 失败：`invalid Spate endpoint: {error}`。
- `flush_timeout == Some(0)`、`handshake_timeout_secs == 0`、非客户端发起双向流 ID（`(id & 0x03) != 0`）、去重流数超过 `max_concurrent_streams` 或超过 16 均显式返回 `LynnError::Config`。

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

### 单流（`/2`）与多流（`/3`）模式判定与上限

定义 `distinct_stream_ids` 为 `{stream_id} ∪ stream_routes.values()` 去重集合：

- **`distinct_stream_ids.len() == 1`（单流 `Mode::Tls`，HELLO `\0lynn-spate/2`）**：无论 `endpoint.max_concurrent_streams` 是否大于 `1`，只要未配置多流路由均保持单流 `/2`，确保与既有单流对端完全兼容；同时底层传给 `spate-udp` 的 `endpoint.max_concurrent_streams` 会被双端钳制为 `1`，防止未认证对端空开多余僵尸流占用接收窗口。
- **`distinct_stream_ids.len() in 2..=16`（多流 `Mode::TlsMux`，HELLO `\0lynn-spate/3`）**：全部流共享底层同一条已认证的原生 QUIC TLS 1.3 连接（无需按流重复执行 N 次 TLS 握手或双重加密），每条流上完成 `\0lynn-spate/3` 回显及排序流集合确认（`\0lynn-spate-tls/ready`）。
- **流数硬上限与 RFC 9000 流 ID 约束**：所有去重流 ID 必须为客户端发起的双向 QUIC 流 ID（`4` 的倍数，默认 `stream_id = 0`，例如 `0, 4, 8, ...`），非法流 ID 返回 `LynnError::Config`；`distinct_stream_ids.len() > 16` 在启动或连接前返回 `LynnError::Config`（`TLS over Spate supports at most 16 distinct stream ids, got N`），防止单连接握手 CPU/内存放大；同时继续要求 `distinct_stream_ids.len() <= endpoint.max_concurrent_streams`。

密钥只从应用指定文件加载，示例不包含固定私钥，测试临时生成并清理证书。不要记录密钥、TLS secrets、凭据或解密 payload。

### 认证、期限与资源所有权

- **单流模式（`/2`）**：客户端一次尝试依次完成原生 QUIC TLS 1.3 握手（含服务端证书/SNI/IP SAN 与可选 mTLS 双向认证）、`\0lynn-spate/2` HELLO 回显、读取加密流上的固定服务端确认（`\0lynn-spate-tls/ready`）。
- **多流模式（`/3`）**：客户端先完成一次原生 QUIC TLS 1.3 握手，随后对 `distinct_stream_ids` 中的全部流**并发**执行 `open_stream(id)` → 写入 `\0lynn-spate/3` 并流级 flush（不等待全连接 ACK）→ 读取回显 → 在 QUIC 1-RTT 加密流上双向交换并严格校验排序后的流集合确认（`\0lynn-spate-tls/ready` + `u8 count` + `[u64_le; count]`）。服务端共享**一个**握手信号量许可与单一总期限 `min(SpateConfig.handshake_timeout_secs, TlsServerConfig.handshake_timeout_secs)`，循环 `accept_stream()` 并发推进全部期望流并校验流集合完全一致；任何超集/子集/错配、重复或非法 stream id、以及运行期额外入站流均确定性拒绝并终止整条连接。

TLS 1.3 客户端自身握手完成时，服务端仍可能拒绝其最终 mTLS 身份，所以只有全部流收到服务端加密确认后才允许报告 `Connected`。确认内容不是业务帧，不进入 Handler 或业务字节指标。

`with_connect_timeout_secs` 对上述阶段使用一个总期限，重试会绑定新的临时 UDP socket 并使用全新 Spate CID 与 TLS 会话。安全模式禁用恢复、tickets、0-RTT 和 half-RTT 应用数据；不自行管理会话密钥或 nonce。

`subscribe_connection_state()` 的首次 `Connected { generation: 1 }` 也必须等待加密确认。已建立连接中断后先进入 `Reconnecting`，再次完成全部认证后发布递增代次的 `Connected`；重试耗尽发布 `Stopped` 并关闭用户通道。订阅只保留最新快照，可能合并中间变化；未启动或首次认证失败没有订阅，owner 释放后订阅关闭，缓存的 `Connected` 不代表仍然在线。

服务端先限制同时握手数（配置的 worker 数），再保留全局/每 IP/速率配额与 `ServerTasks::try_admit()`，使用受 owner 取消信号管理的任务执行握手，业务 worker 持续处理已认证连接。从安全会话准入开始的总期限取 `SpateConfig.handshake_timeout_secs` 与 `TlsServerConfig.handshake_timeout_secs` 的较小值（两者默认均为 10 秒，零值拒绝），收到数据不会为 TLS 握手续期。认证完成前，连接不会进入可广播的在线表，不执行 Handler。错误、超时或取消会归还配额并释放流，进而取消 Spate `ConnectionActor` 并回收 UDP 路由。

`startup_handle` 只说明监听及服务端初始化完成，不表示客户端 TLS 已认证。直接丢弃 `Connection` 不保证 FIN 或关闭通知送达；上游的 `Connection::closed()` 也不是对端确认。对端在 `idle_timeout` 到期前可能继续发送迟到数据报。由于上游 `spate-udp` 对未知/已关闭 CID 的合法数据报会重新创建入站路由并触发新连接与握手（Spate 原生边界，受准入配额与握手期限约束），迟到数据报可能短暂占用一个连接/握手名额；客户端应主动释放连接，服务端应按实际容量配置配额。这不构成身份认证或抗 DoS 保证。

## 行为与边界

### 数据预算、刷新与关闭

应用 body 上限保持 10 MiB（payload 最大 10 MiB - 5）。与 KCP 不同，Spate 的 DPLPMTUD 会把有效分块从默认 1337 提升至 1437（失败回退 1417）/ 4096 / 9181，因此单个 UDP 数据报可能大于 1400 字节。

| 缓冲来源 | 边界与计量口径 |
|---|---|
| Spate 连接写通道 | 有界容量 8；单块写分片上限 256 KiB；在途字节上限由 `max_inflight_bytes` 控制（默认 `None`，跟踪连接动态发送池份额） |
| Spate demux 批通道 | 128 批；slab 1 MiB；`accept` 队列上限 `max_accept_backlog` 默认 1,024 |
| Spate 发送/接收预算 | 每连接 `max_send_buffer_bytes`、`max_conn_recv_bytes` 默认 `None`（从 2 MiB 起按动态池份额自动调谐）；全局 `global_buffer_bytes` 默认 256 MiB 按 `send_budget_ratio`（默认 50%）拆分，单连接上限由 `single_conn_budget_ratio`（默认 60%）控制 |
| QUIC TLS 1.3 握手与密码状态 | 原生 QUIC 握手、证书链与 1-RTT AEAD 状态，实际分配取决于证书与并发数 |
| 业务帧与队列 | 保留原帧解析、发送队列及 handler 持有的数据；10 MiB 是帧边界，不是连接总内存上限 |

以上是缓冲结构的边界，不是连接总 RSS 上限。Spate 上游按字节接收窗口对慢读端施加背压，但窗口不限制已缓存的消息/分块数量；下游队列满时不能丢弃已读数据（字节已确认且窗口已推进），应停止继续读取。压力测试应同时观察进程内存及排队情况，不能只根据单个缓冲限制推算总容量。

逐帧写入会把数据刷出到传输层缓冲/写队列，不逐帧等待底层 `Connection::flush()` 的传输 ACK；单条小消息不依赖下一条业务消息或心跳才发出。`flush_timeout` 仍约束显式 `SpateStream::flush` 与关闭阶段的 ACK 等待（默认 30 秒，超时返回 `Spate flush timed out`）；关闭时执行 FIN 与 ACK 等待。写入/缓冲刷出失败结束连接，不重试可能已经部分发送的业务帧。发送预算耗尽时写入会异步等待；接收侧由字节窗口施加背压，取消可结束阻塞并释放 UDP socket。

多流模式（`SpateTlsMuxStream`）的数据路径与关闭边界：

- **写侧路由与心跳保护**：普通业务帧（`constructor_id == 1`）按 `method_id` 查 `stream_routes`（未命中走默认 `stream_id`）；心跳帧（`constructor_id == 2`）固定路由到默认 `stream_id`，不受 `stream_routes` 中 `method_id == 0` 影响。写侧沿用单 writer 顺序派发，不承诺消除写侧队头阻塞（写侧慢流可能影响写泵与心跳）。
- **读侧跨流隔离与快速失败**：每条子流独立按实例级 `(message_header_mark, message_tail_mark)` 与长度边界（`5..=MAX_MESSAGE_SIZE`）逐流重组、按 `64 KiB` 预算轮转排空；单条流的半帧不阻塞其他流的完整帧输出，大帧排空后空闲读缓冲超过 `64 KiB` 自动缩容释放。任一子流出现非法标记、长度越界、EOF 残留半帧或运行期额外入站流，立即清空缓冲并终止整条连接。
- **并发优雅关闭与有界半关排空**：写侧 `poll_shutdown` 先排空待派发帧，再并发推进全部子流发出 FIN（不因单流 `Pending` 短路），最后执行一次受单一 `flush_timeout`（从 shutdown 开始计时，不按流叠加）约束的 `Connection::flush()`。读侧在任一子流收到干净 EOF 后启动有界半关排空期限（复用 `flush_timeout`；若 `flush_timeout == None` 则无限等待）；全部子流干净 EOF 才返回连接级 `Ok(0)`，超时未收齐则按异常截断报错终止整连接。

Drop/abort 仍为强制取消，不保证执行关闭或排空；适配不使用上游 `Connection::close`（只发送一次且不保证收到或确认）。Spate ACK 只表示外层传输确认，应用须另行确认业务成功或持久化。

[原会话句柄](session-handles.md) 的私发复用同一条已认证 Spate+TLS 连接和 writer，不转发给重连后的新会话；入队仍不代表交付。`SessionObserver::closed()` 等待 Spate completion 释放；它是 wrapper 释放的近似观察，不能证明上游 `ConnectionActor` 已退出或对端已 ACK。句柄和观察器不保活服务端、AppState 或 UDP 监听。

自动网络指标统计解密后的 Lynn 框架明文字节（含帧头尾），不包含认证确认、TLS 握手、Spate HELLO/ACK/重传/DPLPMTUD 或 UDP/IP 头；发送帧计数在服务端完整写入传输层缓冲并完成缓冲刷出后增加，不等待 ACK。收到应用回复与远端完成传输 ACK 是不同事件。

### 安全覆盖与剩余边界

原生 QUIC TLS 1.3 校验业务记录完整性、身份和连接内记录序列；篡改密文或把旧连接的应用记录重放到新连接不能生成已认证业务内容。抓包搜索不含明文只能辅助检查，不能替代 TLS 协议、证书和负面测试。

IP/端口、包长/时序、CID、Spate 报文头/重传与 DPLPMTUD 探测仍可见，主动攻击者仍能干扰它们、制造丢弃或占用握手资源。固定 HELLO 标记、`TLS_READY` 与由本地端口哈希得到的 CID 不承担认证。`spate-udp 0.5.2026122910` 的原生边界在安全模式下依然存在，必须与 TLS 保护范围一并评估：

- **连接迁移无路径校验**：携带已存在 CID 的合法数据报只要源地址变化，上游立即更新 `peer_addr`；Lynn 在线表/广播/`InputBufVO` 地址仍以握手初始 `SocketAddr` 为键。TLS 会话不因地址变化重新认证，业务若按地址授权必须自行评估。
- **接收窗口按字节流控**：每连接窗口受 `max_conn_recv_bytes` 与全局预算约束，慢读端通过窗口背压；但窗口不限制已缓存消息/分块数量，应用仍应使用有界下游队列并在满时停止读取。
- **DPLPMTUD 探测不可关闭**：默认 1337 在预热后按 1437（失败回退 1417）→ 4096 → 9181 阶梯探测并提升。
- **空闲回收与保活**：`SpateConfig` 的 `endpoint.idle_timeout` 默认 60 秒，`endpoint.keep_alive_interval` 默认 `None`。启用保活时，间隔必须为正，并严格小于已设置的空闲期限。保活探测与重传本身不延长本端空闲期限；探测不代替 Lynn 心跳。
- **无 cookie / 抗放大 / 抗 DoS 保证**：服务端不验证源地址，不提供 cookie 握手或公网 DoS 防护；上游不与 `0.4.x` 及更早版本互通。

## 示例与验证

### 验证入口

```sh
cargo run --example spate_tls_echo --features spate-tls
cargo test --locked --features spate-tls --test spate_dependency_contract
cargo test --locked --all-features --test spate_process
cargo test --locked --features spate-tls --test spate_tls_transport --test spate_tls_mux_transport --test readme_spate_tls_config
cargo test --locked --features spate-tls --lib infrastructure::spate
cargo check --locked --no-default-features --features client,spate-tls --all-targets
cargo check --locked --no-default-features --features server,spate-tls --all-targets
```

回归入口覆盖：

- `tests/spate_dependency_contract.rs`：`std::alloc::System` 分配器兼容、`EndpointConfig` 默认值与非法配置边界、`ReliabilityState` / `StreamRecvBuffer` / 报文编解码边界。
- `tests/spate_tls_transport.rs` & `tests/spate_tls_mux_transport.rs`：单流（`/2`）与多流（`/3`）真实 UDP 双端 echo、按 `method_id` 多流路由与心跳默认流保护、自定义帧标记、路由/AppState/广播、空和最大帧、分片/粘包/跨流隔离及错误帧、大帧读缓冲缩容、精确多流聚合明文字节统计、CA/名称/mTLS/中间证书链、缺失 `with_tls` 显式拒绝、`/2` 与 `/3` 模式不匹配及双端流集合超集/子集/运行期额外流拒绝、密文篡改与跨连接重放、丢包/重复/乱序/延迟代理、客户端加密确认/状态代次/重试耗尽/owner 取消、慢握手与总期限、服务端排空（含待决半握手取消、缺失响应 ACK 超时、observer/驱动释放）及原会话私发隔离。
- `tests/spate_process.rs`：独立 `bench_echo_server` 进程支持 TCP / Spate-TLS / KCP，以及跨进程 Spate-TLS 单向（IP SAN / 自定义 SNI / 负向校验）、mTLS（合法 / 缺证 / 非法 CA）与多流 `/3` 并发回归。
- `tests/configurable_transport_config.rs`、`tests/server_readiness.rs`、`tests/background_broadcast.rs`、`tests/session_handles.rs`、`tests/middleware_transport.rs`、`tests/usability_and_resilience_blackbox.rs`、`tests/cross_transport_diagnostics_blackbox.rs` 的 Spate-TLS 回归分支。

TCP / KCP / Spate 在 `tc netem` 下的历史同条件水平对照见 [传输性能对照](transport-performance.md)；上述回归与回环测试不能证明公网、Windows、长期压力或抗 DoS 能力。

## 相关文档

- [TCP / KCP / Spate（明文与 TLS 1.3）性能对照](transport-performance.md)
- [TLS 1.3 传输加密](tls.md)
- [KCP + TLS 1.3](kcp-tls.md)
- [原会话定向发送与关闭观察](session-handles.md)
- [服务端限时排空](graceful-shutdown.md)
- [特性与配置](configuration.md)
- [README.md](../README.md) / [README_EN.md](../README_EN.md)
