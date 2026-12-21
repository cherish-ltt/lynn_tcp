# 特性与配置

## 概述

本页列出 `lynn_tcp` 的 Cargo feature、服务端与客户端 Builder 配置项及运行时配置边界。默认启用 `server` 与 `client`（`server` 会自动启用 `metrics`），其余能力默认关闭。

## 配置与用法

### 特性

| 特性 | 说明 | 默认启用 |
|------|------|---------|
| `server` | TCP 服务器，支持多路由异步 Handler、心跳、连接管理 | ✅ |
| `client` | TCP 客户端，支持消息收发与断线自动重连 | ✅ |
| `metrics` | Prometheus 集成（17 个生产级指标，HTTP /metrics 端点） | ✅（由 `server` 启用） |
| `kcp` | 基于 kcp-ovo 0.11.0 的可选明文 UDP/KCP 传输 | 默认关闭 |
| `kcp-tls` | KCP 上运行 TLS 1.3；启用 `kcp` 与 `tls`，运行时须同时配置 | 默认关闭 |
| `spate` | 基于 spate-udp 0.1.2026122109 的可选明文 Spate UDP 传输；不可与 KCP 混用 | 默认关闭 |
| `spate-tls` | Spate UDP 上运行 TLS 1.3；启用 `spate` 与 `tls`，运行时须同时配置 | 默认关闭 |
| `tls` | 服务端与客户端 TLS 1.3 传输加密（rustls/ring） | ❌ 按需开启 |
| `seaorm` | 内置 SeaORM 支持：`with_db(...)` + `DbConn` 数据库句柄 | ❌ 按需开启 |

> **注意**: 选择 `server` 特性时 `metrics` 会自动启用。单独使用：`default-features = false, features = ["metrics"]`。`tls`、`kcp`、`kcp-tls`、`spate`、`spate-tls` 与 `seaorm` 默认关闭，必须显式启用。

### 传输选择

TCP 保持默认。启用 `kcp` 后，在两端使用 `with_kcp(KcpConfig::default())` 选择 KCP（配置类型从 `lynn_tcp::lynn_kcp::KcpConfig` 导入）；启用 `spate` 后，在两端使用 `with_spate(SpateConfig::default())` 选择 Spate（配置类型从 `lynn_tcp::lynn_spate::SpateConfig` 导入，底层 `spate_udp::EndpointConfig` 以 `SpateOptions` 重导出）。两端复用相同 Handler、帧协议、路由和状态；单个实例只监听一种传输。

- TCP：回环/局域网、大流量吞吐或低丢包优先；需要认证和加密时使用 TCP+TLS（`with_tls`）。
- KCP：延迟敏感的小消息、受控且有丢包的 UDP 链路可以评估 fast；配置、迁移与场景见 [KCP 配置、迁移与场景指南](kcp.md)。
- KCP + TLS 1.3：双端同时配置 KCP 与 TLS 并启用 `kcp-tls`，见 [KCP + TLS 1.3](kcp-tls.md)。
- Spate：显式启用明文 UDP 传输，仅限可信网络，见 [Spate UDP 传输](spate.md)；需要加密时启用 `spate-tls` 并同时配置 Spate 与 TLS，见 [Spate UDP + TLS 1.3](spate-tls.md)。

任何传输模式都不会自动回退到另一种；Spate 与 KCP 不可混用；Spate 与 TLS 同时配置须启用 `spate-tls`。

### 可配置项（LynnServerConfigBuilder）

| 方法 | 说明 | 默认值 |
|------|------|--------|
| `with_addr()` | 服务器监听地址 | `0.0.0.0:9177` |
| `with_server_max_connections()` | 已接受连接总上限，包含排队、TLS 握手与在线会话（`None` = 不限制） | `1000` |
| `with_server_max_taskpool_size()` | 异步任务池大小（吞吐量） | `512` |
| `with_server_single_process_permit()` | 每连接排队及执行中的请求上限（0=拒绝请求） | `14` |
| `with_server_check_heart_interval()` | 心跳检测间隔（秒） | `5` |
| `with_server_check_heart_timeout_time()` | 心跳超时时间（秒） | `30` |
| `with_tcp_nodelay()` | TCP_NODELAY（禁用 Nagle 算法） | `true` |
| `with_tcp_keepalive_enabled()` | TCP 保活 | `false` |
| `with_tcp_keepalive_time_secs()` | 保活间隔（秒） | `60` |
| `with_message_header_mark()` | 自定义消息头标记 | `0x23D9` |
| `with_message_tail_mark()` | 自定义消息尾标记 | `0x1E27` |
| `with_max_connections_per_ip()` | 每 IP 活跃连接上限（0=禁用） | `10` |
| `with_connection_rate_limit()` | 连接速率限制（每秒，0=禁用） | `100` |
| `with_read_timeout_secs()` | 读取空闲超时（秒，0=禁用） | `0` |
| `with_write_timeout_secs()` | 单次响应写入及关闭超时（秒，0=禁用） | `0` |
| `with_recv_buffer_size()` | 接收缓冲区（字节） | `8192` |
| `with_send_buffer_size()` | 发送缓冲区（字节） | `8192` |
| `with_max_receive_bytes_size()` | 单次读取缓冲大小（字节，同时作为接收缓冲上限的增量）；零值由 `start()` 以配置错误拒绝 | `16384` |
| `with_server_system_channel_size()` | 每连接响应写通道容量；零值由 `start()` 以配置错误拒绝 | `64` |
| `with_kcp()` *（feature `kcp`）* | 选择明文 KCP 而非 TCP（见 [KCP 指南](kcp.md)） | 关闭 |
| `with_spate()` *（feature `spate`）* | 选择 Spate UDP 而非 TCP（启用 `spate-tls` 时可与 `with_tls` 组合；不可与 KCP 混用） | 关闭 |
| `with_tls()` *（feature `tls`）* | 使用 `TlsServerConfig` 开启 TLS 1.3 | 关闭 |
| `with_tls_cert_paths()` *（feature `tls`）* | 从 PEM 证书/私钥路径开启 TLS 1.3 | 关闭 |

### 可配置项（LynnClientConfigBuilder）

| 方法 | 说明 | 默认值 |
|------|------|--------|
| `with_server_addr()` | 要连接的服务器地址 | — |
| `with_server_single_channel_size()` | 单连接通道容量 | `64` |
| `with_server_check_heart_interval()` | 心跳发送间隔（秒） | `5` |
| `with_message_header_mark()` / `with_message_tail_mark()` | 自定义消息标记 | `9177` / `7719` |
| `with_reconnect_max_attempts()` | 每轮连接尝试次数（初始连接与每次重连） | `3` |
| `with_reconnect_interval_secs()` | 两次尝试的间隔（秒） | `1` |
| `with_connect_timeout_secs()` | 单次连接/TLS 握手超时（秒） | `3` |
| `with_max_receive_bytes_size()` | 单次读取缓冲大小（字节）；零值在连接前返回配置错误 | `16384` |
| `with_kcp()` *（feature `kcp`）* | 选择明文 KCP 而非 TCP（见 [KCP 指南](kcp.md)） | 关闭 |
| `with_spate()` *（feature `spate`）* | 选择 Spate UDP 而非 TCP（启用 `spate-tls` 时可与 `with_tls` 组合；不可与 KCP 混用） | 关闭 |
| `with_tls()` *（feature `tls`）* | 使用 `TlsClientConfig` 开启 TLS 1.3（CA、SNI、mTLS） | 关闭 |

## 行为与边界

### 特性组合边界

`client` 与 `server` 可独立编译，也可分别搭配 `tls`、`kcp`、`kcp-tls`、`spate` 或 `spate-tls`。未启用任何 feature 时，crate 仍可构建，但不提供两种传输 API。示例、集成测试及基准目标须启用其声明的角色；CI 还保留未启用 `kcp-tls` 的 `kcp,tls` 组合、未启用 `spate-tls` 的 `client,server,spate,tls` 组合，以及 `client,server,spate,kcp`，验证未经显式允许的运行时组合会报错。Spate 不可与 KCP 混用；Spate 与 TLS 同时配置须启用 `spate-tls`，任何传输模式都不会回退到另一种。

### metrics HTTP 端点

metrics HTTP 端点支持 `/metrics` 和 `/health` 请求行跨 TCP 分片到达。请求行必须在 1024 字节内以 CRLF 结束，并在 5 秒内收齐；超长或不完整的请求会关闭连接。未知路径仍返回 HTTP 404。

### 配置校验与底层参数

服务端 `max_receive_bytes_size` 与 `server_system_channel_size` 为零时，`LynnServer::start()` 在绑定监听前返回 `LynnError::Config`；客户端 `server_single_channel_size` 或 `max_receive_bytes_size` 为零时，连接任务在创建通道前返回配置错误，不会 panic。`max_receive_bytes_size` 是 `BigBufReader` 的单次读取上限，接收缓冲总上限为 `10 MiB + 10 + max_receive_bytes_size`，不改变 10 MiB 帧体上限。

KCP、Spate 与 TLS 的全部可配置字段、默认值、取值范围和必须保留的限制分别见 [KCP 指南](kcp.md)、[Spate 指南](spate.md)、[TLS 配置](tls.md)、[KCP + TLS](kcp-tls.md) 与 [Spate + TLS](spate-tls.md)。服务端 TLS 握手总期限默认 10 秒，由 `TlsServerConfig.handshake_timeout_secs` 配置；Spate+TLS 取 `SpateConfig.handshake_timeout_secs` 与该值的较小值。非法参数在传输初始化或启动阶段显式报错，不会静默忽略或回退。

### 自动传输指标

启用 `server` 后，框架自动采集服务端接受连接、活跃/关闭/初始化失败连接、
已解析帧、完成写入的响应、帧大小和 handler 耗时。字节计数反映服务端成功的
帧读写（含部分写入和帧头尾）；TLS 与 Spate+TLS 计量解密后的框架字节，所有
传输均不含握手、加密开销、KCP/Spate ACK、重传、DPLPMTUD 探测及 TCP/UDP/IP 头；
客户端与指标 HTTP 监听器不计入这些计数。

升级时删除对上述内置指标的手工增量，业务事件使用独立指标名称。进程内存、
线程、队列长度和 OS 重传仍需外部或手工采集。精确边界、取消限制及迁移见
[监控指南](../METRICS.md)。

### 服务端 I/O 超时与空闲退避

Reactor worker 的空闲退避有上限，计数不会溢出回绕；长时间空闲后收到任务仍会恢复处理。

I/O 超时适用于明文 TCP 和握手后的 TLS。每次收到字节都会重置读取空闲期限，因此它不是完整帧的总时限。写入期限覆盖单次响应写入及把数据交给传输层缓冲（含 TLS 记录刷出与 Spate 多流缓冲派发），不等待对端确认；最终关闭另计期限并等待传输层 ACK/FIN/close_notify。超时后关闭连接并回收配额；已部分写出的响应不会重试。每次响应仍完成缓冲刷出（包括 TLS 小响应），但不逐帧等待传输 ACK；零值禁用期限，不禁用缓冲刷出。

### 客户端刷新与重连等待

客户端按帧顺序写入并把数据刷出到传输层缓冲，不逐帧等待传输层 ACK；连续帧由 KCP/Spate 的发送窗口与重传机制流水线发送。TLS 背压解除后最后一条请求不必等待后续消息或心跳。写入或缓冲刷出失败会结束连接，不重试可能已部分发送的帧；释放客户端仍可取消阻塞中的写入/刷出。对端不可达或丢 ACK 的感知会推迟到写背压、传输层错误、连接空闲回收、心跳超时或关闭阶段的确认等待；关闭连接时 `shutdown` 仍等待传输层 ACK/FIN/close_notify。

首次连接立即尝试；连接失败或已建立连接结束后均等待配置的重连间隔，包括对端接受后立即关闭的情况。零值显式禁用等待，释放客户端会取消等待。

## 示例与验证

```sh
cargo run --example custom_config_server
cargo run --example basic_server
cargo check --locked --all-features --all-targets
```

## 相关文档

- [快速开始](quickstart.md)
- [架构与生命周期](architecture.md)
- [监控指南](../METRICS.md)
- [TLS 1.3 传输加密](tls.md)
- [KCP 配置、迁移与场景指南](kcp.md)
- [KCP + TLS 1.3](kcp-tls.md)
- [Spate UDP 传输](spate.md)
- [Spate UDP + TLS 1.3](spate-tls.md)
- [README.md](../README.md) / [README_EN.md](../README_EN.md)
