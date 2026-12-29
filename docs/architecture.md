# 架构与生命周期

## 概述

Lynn_tcp v2.x 遵循 **DDD + 四层洋葱架构**，坚持**由外向内单向依赖**原则（外层 Interface / Infrastructure → Application → 最内层 Domain）：

```
┌─────────────────────────────────────┐
│          接口层 (Interface)          │  ← 公开 API 门面重导出 (src/lib.rs)
│   (lynn_server / lynn_client / ...) │
├─────────────────────────────────────┤
│        基础设施层 (Infrastructure)    │  ← 传输/协议/TLS/KCP/Spate/监控适配器
│   (TCP / KCP / Spate / TLS / Metrics)│
├─────────────────────────────────────┤
│          应用层 (Application)        │  ← 编排层：服务端/客户端生命周期与背压
│   (LynnServer / LynnClient)         │
├─────────────────────────────────────┤
│          领域层 (Domain)             │  ← 纯业务逻辑与领域端口（零反向依赖）
│   (Router / Handler / Model / State)│
└─────────────────────────────────────┘
```

- **全仓库 0/0 静态架构边界守门**：集成测试 `tests/architecture_boundaries.rs` 在 CI 中对 `src/domain/` 与 `src/infrastructure/` 生产代码执行词法/语法级依赖扫描（跳过注释、字符串与 `#[cfg(test)]`），验证：
  - `src/domain/` 生产代码对 `crate::application`、`crate::infrastructure` 及 `crate::lynn_*` 门面的反向依赖为 **0 条**（`DOMAIN_LEGACY_ALLOWLIST = &[]`）；
  - `src/infrastructure/` 生产代码对 `crate::application` 与 `crate::lynn_server` / `crate::lynn_client` 的反向依赖为 **0 条**（`INFRASTRUCTURE_LEGACY_ALLOWLIST = &[]`）；
  - 任何新增跨层反向依赖都会在 `cargo test` 中立即失败。

**v2.x — DDD + 洋葱架构**

[![FlowChart v2](https://github.com/cherish-ltt/lynn_tcp/blob/main/docs/FlowChart-v2.png?raw=true)](https://github.com/cherish-ltt/lynn_tcp/blob/main/docs/FlowChart-v2.png?raw=true)

<details>
<summary>v1.x 架构（历史版本）</summary>

[![FlowChart](https://github.com/cherish-ltt/lynn_tcp/blob/main/docs/FlowChart.png?raw=true)](https://github.com/cherish-ltt/lynn_tcp/blob/main/docs/FlowChart.png?raw=true)

</details>

### 规划

#### ✅ 已完成核心功能（v1.0.0+）

- ✅ TCP 服务器，支持多路由异步 Handler 分发
- ✅ TCP 客户端，支持消息收发
- ✅ 自定义消息头尾标记
- ✅ 客户端心跳检测与自动清理
- ✅ 异步任务路由服务
- ✅ Prometheus + Grafana 监控集成（v1.2.5）
- ✅ DDD + 洋葱架构重构（v2.0.0）
- ✅ 传输、状态、指标及中间件的可运行示例
- ✅ 服务端与客户端 TLS 1.3 传输加密（v2.0.0）
- ✅ 客户端自动断线重连，尝试次数可配置（v2.0.0）
- ✅ 全局状态注入（`AppState<T>`）+ 内置 SeaORM 支持（v2.0.0）
- 全局及路由级异步请求中间件

#### 🔜 计划中

| 功能 | 目标版本 | 状态 |
|------|---------|------|
| 定时任务 | 待定 | 💡 构思中 |

## 配置与用法

### 服务端生命周期

在 `start()` 消费服务端之前调用 `startup_handle()`，可等待配置、绑定、TLS acceptor
及 worker 初始化完成。`wait()` 返回实际 `SocketAddr`，绑定 `127.0.0.1:0` 时端口也会
正确返回非零值；TCP、TLS、KCP 使用相同 API。初始化失败返回
`ServerStartupError::Failed`，原始错误仍由 `start()` 返回；就绪前 owner 结束则返回
`Cancelled`。可克隆的观察者保留结果供晚等待使用，不保活服务端。成功仅表示初始化已完成，
不表示持续健康或已有客户端完成握手。可运行用法见 `middleware_example`。

```rust,no_run
# use lynn_tcp::lynn_server::LynnServer;
# async fn example() -> Result<(), Box<dyn std::error::Error>> {
let server = LynnServer::new_with_addr("127.0.0.1:0").await;
let ready = server.startup_handle();
let task = tokio::spawn(server.start());
let addr = ready.wait().await?; // 使用此地址启动依赖的客户端。
task.await??;
# Ok(())
# }
```

计划停机可使用 `start_with_shutdown(signal, grace).await`。初始化完成后，应用信号启动一次
总期限，并停止新会话、请求、后台广播及会话推送。已接收的 Handler、中间件及跨连接响应先完成，再排空
各 writer 并关闭 TCP/TLS/KCP/KCP+TLS/Spate/Spate+TLS。返回值区分 `Drained`、`Incomplete`（Handler、入队或传输失败）
和 `TimedOut`；零期限强制取消。返回前等待协作式任务、KCP driver 及 Spate completion wrapper 释放资源，但无法抢占
永不让出执行权的同步代码。KCP 在传输两半及 driver 实际释放前保留监听器。
KCP+TLS 先发送 `close_notify` 再等待 KCP EOF 确认；Spate+TLS 先发送 `close_notify` 再等待 Spate FIN 确认；待决认证在边界处取消。
`Drained` 表示传输完成，不代表业务确认交付。详见
[停机契约](graceful-shutdown.md)，运行示例：
`cargo run --example graceful_shutdown --no-default-features --features server`。

### 服务端连接生命周期与处理许可

服务端在断线、传输错误、心跳驱逐或 TLS 握手失败后归还连接配额。读取 EOF 后先完成已接收的处理任务并发送其响应，再关闭写半部；无响应会话仍受心跳驱逐约束。处理许可覆盖请求排队、执行直至响应入队；默认 `BackpressurePolicy::Wait` 下许可不足时等待至 `backpressure_timeout_secs`（等待期间刷新连接活跃时间），超时断开慢连接，`BackpressurePolicy::Drop` 保留满即丢旧行为。响应队列同时受每连接条数上限、每连接响应字节基准/动态借用硬顶及全局响应字节预算约束：全局占用低于 75% 时单连接可借用至硬顶，达到或超过 75% 后新响应最多排到基准；全局预算满时等待，超时只丢弃当前响应并保留连接。详见 [特性与配置](configuration.md)。

## 行为与边界

### 释放与取消

释放服务端或取消 `LynnServer::start()` / `start_with_shutdown()` 会取消其 worker、handler、心跳、待决握手及活跃连接。取消为异步过程，不保证请求/响应队列排空或 TLS 优雅关闭；需要确认交付的交互应在取消前完成。

### 特性门控与依赖边界

- `server` 特性按需启用 `metrics`（`prometheus`）、`crossbeam-deque`、`dashmap` 与 `socket2`；
- 纯客户端（`--no-default-features --features client`）仅保留最小异步运行时与帧编解码依赖，不引入 `dashmap`、`crossbeam-deque`、`socket2`、`prometheus` 等服务端依赖；
- `kcp` / `kcp-tls` / `spate` / `spate-tls` / `tls` / `seaorm` 全部为可选特性，默认关闭且互不隐式回退；全局初始化统一使用标准库 `std::sync::LazyLock` / `OnceLock`（无 `lazy_static` 依赖）。

### 空闲缓冲回收与业务帧保活

连接在无待解析残帧挂起读取或写队列排空空闲时，会自动将每连接堆上接收缓冲（`BigBufReader`）、响应编码暂存缓冲与客户端写暂存缓冲缩容归零，避免短时大包或突发流量后长期常驻冗余堆内存；服务端处理入站业务帧时同步节流刷新连接活跃时间，持续业务流量跨越多个心跳超时周期也不会被心跳扫描误断。

### TLS 握手隔离

TLS 连接初始化不占用业务 worker，同时进行的初始化最多为配置的 worker 数。超出握手并发限制时立即拒绝；每个握手仍持有全局/每 IP 连接许可，握手总期限默认 10 秒，由 `TlsServerConfig.handshake_timeout_secs` 配置（Spate+TLS 取与 `SpateConfig.handshake_timeout_secs` 的较小值）。明文 TCP 初始化路径不变。

## 示例与验证

```sh
cargo run --example middleware_example
cargo run --example graceful_shutdown --no-default-features --features server
cargo test --locked --test architecture_boundaries --test server_readiness \
  --test usability_and_resilience_blackbox
```

## 相关文档

- [快速开始](quickstart.md)
- [特性与配置](configuration.md)
- [服务端限时排空](graceful-shutdown.md)
- [客户端断线自动重连](client-reconnect.md)
- [README.md](../README.md) / [README_EN.md](../README_EN.md)
