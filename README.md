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

简体中文 | [English](https://github.com/cherish-ltt/lynn_tcp/blob/main/README_EN.md)

**Lynn_tcp** 是基于 Tokio 构建的轻量级异步 TCP 框架，支持显式启用 KCP、Spate UDP 与 TLS 传输。

采用 **DDD（领域驱动设计）+ 洋葱架构**，将核心领域逻辑与基础设施实现分离，提升可维护性和可扩展性。

v2.17.0：完成 DDD/洋葱架构 0/0 清债与静态守门、Wave 1–6 全链路吞吐与每连接常驻内存深度优化、值化配置构建器与零拷贝 `InputBufVO::reply`、纯客户端零冗余依赖瘦身，以及可选 `kcp-ovo =0.16.0` 与 `spate-udp =0.5.2026122910`（标准 QUIC v1 + TLS 1.3）升级。详见 [v2.17.0 变更日志](docs/update_logs/v2.17.0.md) 与 [版本历史](docs/version.md)。

---

### 特点

- **轻量级**: 简洁易懂的代码，快速上手
- **并发与性能**: 基于 Tokio 优秀的异步运行时，轻松实现高并发多用户连接
- **低延迟**: 读写分离设计，最小化延迟
- **安全稳定**: Rust 强类型与内存安全保障
- **生产就绪**: 内置 Prometheus 指标、连接限制、速率限制、心跳管理
- **背压保护**: 处理许可与响应字节预算支持等待、动态借用和超时保护，避免突发流量静默丢包或内存失控

> **提示**: Lynn_tcp 主要用于<u>消息转发</u>和<u>长连接 TCP 游戏服务器</u>。
>
> 基于框架快速开发业务场景 — 自定义消息解析、加密、路由等。

---

### 架构

[![FlowChart v2](docs/FlowChart-v2.png)](docs/architecture.md)

详见 [架构与生命周期](docs/architecture.md)。

---

### 快速开始

在 `Cargo.toml` 中添加（可选功能默认关闭）：

```toml
[dependencies]
lynn_tcp = "=2.17.0"
tokio = { version = "1", features = ["macros", "net", "rt-multi-thread"] }
tracing-subscriber = "0.3"
```

仅服务端或仅客户端的依赖配置见 [快速开始](docs/quickstart.md)。

#### 最小服务器示例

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
    println!("📡 收到 Ping");
    HandlerResult::new_without_send()
}

pub async fn echo_handler(input_buf_vo: InputBufVO) -> HandlerResult {
    println!(
        "📨 来自 {}: {} 字节",
        input_buf_vo.get_input_addr().unwrap(),
        input_buf_vo.payload_slice().len()
    );
    input_buf_vo
        .reply(2, input_buf_vo.payload_bytes())
        .expect("payload fits the protocol limit")
}

pub async fn broadcast_handler(clients_context: ClientsContext) -> HandlerResult {
    let addrs = clients_context.get_all_clients_addrs().await;
    HandlerResult::new_with_send(3, "大家好！".into(), addrs).expect("payload fits the protocol limit")
}
```

#### 最小客户端示例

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

    // 发送消息（也可通过 `client.sender()` 获取可克隆的发送句柄）
    client
        .send_data(HandlerResult::new_with_send_to_server(2, "你好".into())?)
        .await?;

    // 接收响应
    if let Some(response) = client.get_receive_data().await {
        println!("收到响应: {:?}", response.payload_slice());
    }

    Ok(())
}
```

---

### 示例

所有示例位于 [`examples/`](examples/) 目录。使用以下命令运行：

| 示例 | 命令 | 说明 |
|------|------|------|
| `basic_server` | `cargo run --example basic_server` | 默认配置服务器，展示 3 种 Handler 签名 |
| `custom_config_server` | `cargo run --example custom_config_server` | 通过 Builder 自定义服务器配置 |
| `custom_protocol` | `cargo run --example custom_protocol` | 自定义消息头尾标记 |
| `echo_server_client` | `cargo run --example echo_server_client` | **完整请求-响应循环**（客户端 ↔ 服务器双向通信） |
| `multi_route_service` | `cargo run --example multi_route_service` | **多路由分发与验证** |
| `custom_protocol_full` | `cargo run --example custom_protocol_full` | 自定义协议客户端配套 |
| `state_example` | `cargo run --example state_example` | **全局状态注入**（`AppState<T>`） |
| `middleware_example` | `cargo run --example middleware_example` | 请求鉴权、上下文注入、超时与错误映射 |
| `session_push` | `cargo run --example session_push` | 注册后返回、向原会话推送并等待最终关闭 |
| `kcp_echo` | `cargo run --example kcp_echo --features kcp` | 明文 KCP 回显（UDP，可信网络） |
| `spate_echo` | `cargo run --example spate_echo --features spate` | 明文 Spate UDP 回显（仅限可信网络） |
| `spate_tls_echo` | `cargo run --example spate_tls_echo --features spate-tls` | **TLS 1.3 over Spate UDP** 回显 |
| `tls_example` | `cargo run --example tls_example --features tls` | **TLS 1.3 加密**服务器 ↔ 客户端 |
| `metrics_example` | `cargo run --example metrics_example --features metrics` | Prometheus 指标集成演示 |

建议从 **`echo_server_client`** 和 **`multi_route_service`** 入手，它们最能展示客户端 ↔ 服务器的通信模式。

---

### 文档导航

| 主题 | 文档 |
|------|------|
| 快速开始（依赖、最小示例、自定义配置） | [docs/quickstart.md](docs/quickstart.md) |
| 特性与配置（feature 表、Builder 配置、背压、超时与重连） | [docs/configuration.md](docs/configuration.md) |
| 架构与生命周期（洋葱架构、服务端生命周期、流程图、规划） | [docs/architecture.md](docs/architecture.md) |
| TLS 1.3 传输加密 | [docs/tls.md](docs/tls.md) |
| KCP 传输 | [docs/kcp.md](docs/kcp.md) |
| KCP + TLS 1.3 | [docs/kcp-tls.md](docs/kcp-tls.md) |
| Spate UDP 传输 | [docs/spate.md](docs/spate.md) |
| Spate UDP + TLS 1.3 | [docs/spate-tls.md](docs/spate-tls.md) |
| 全局状态（依赖注入） | [docs/state.md](docs/state.md) |
| 请求中间件 | [docs/middleware.md](docs/middleware.md) |
| 后台广播 | [docs/background-broadcast.md](docs/background-broadcast.md) |
| 原会话定向推送与关闭观察 | [docs/session-handles.md](docs/session-handles.md) |
| 客户端断线自动重连 | [docs/client-reconnect.md](docs/client-reconnect.md) |
| 协议解析与长度边界 | [docs/protocol-errors.md](docs/protocol-errors.md) |
| 服务端限时排空 | [docs/graceful-shutdown.md](docs/graceful-shutdown.md) |
| 监控与指标 | [METRICS.md](METRICS.md) |
| 基准测试 | [docs/benchmarks.md](docs/benchmarks.md) |
| 常见问题 | [docs/faq.md](docs/faq.md) |
| 版本历史与更新日志 | [docs/version.md](docs/version.md) / [docs/update_logs/](docs/update_logs/) |
| 性能对照与验证存档 | [TCP / KCP / Spate（明文与 TLS）性能对照](docs/transport-performance.md) |

---

### 开源协议

本项目采用双许可，您可任选其一：

- MIT 协议（[LICENSE-MIT](LICENSE-MIT)）
- Apache License, Version 2.0（[LICENSE-APACHE](LICENSE-APACHE)）

### 关于贡献

- 运行 `prek run --all-files` 并处理全部 warning 与 error。章节注释使用普通标题，保留的 Clippy 抑制必须提供 `reason`。

- 提交前请先阅读 [AGENTS.md](AGENTS.md) —— 它是本项目的"开发宪法"，定义了提交规范、CI 标准、格式化与 lint 规则、测试要求（`cargo-llvm-cov` 覆盖率 ≥ 80%）以及发布流程。所有 pull request 与代码审查均参照其执行。
- 提交前请在本地运行：`cargo fmt --all`、`cargo clippy --all-targets -- -D warnings`、`cargo test`。
- 修改文档时请保持 `README.md` 与 `README_EN.md` 同步，专题文档按 `docs/` 统一模板维护。

除非您另有明确说明，否则您有意提交以包含在 Lynn_tcp 中的任何贡献都应被许可为 MIT OR Apache-2.0，无需任何额外的条款或条件。
