# 快速开始

## 概述

本页提供 `lynn_tcp` 的依赖配置与最小可运行示例，默认使用 TCP 传输。可选传输与特性的完整说明见 [特性与配置](configuration.md)。

## 配置与用法

### 依赖配置

v2.15.0 起，所有构建（含默认 TCP）均需 Rust 1.101.0 或更高版本。在 `Cargo.toml` 中添加：

**默认服务端 + 客户端**（可选功能仍关闭）：

```toml
[dependencies]
lynn_tcp = "=2.17.1"
tokio = { version = "1", features = ["macros", "net", "rt-multi-thread"] }
tracing-subscriber = "0.3"
```

**仅服务器端**：

```toml
[dependencies]
lynn_tcp = { version = "=2.17.1", default-features = false, features = ["server"] }
tokio = { version = "1", features = ["macros", "net", "rt-multi-thread"] }
tracing-subscriber = "0.3"
```

**仅客户端**：

```toml
[dependencies]
lynn_tcp = { version = "=2.17.1", default-features = false, features = ["client"] }
tokio = { version = "1", features = ["macros", "net", "rt-multi-thread"] }
tracing-subscriber = "0.3"
```

### 最小服务器示例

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
    let addr = input_buf_vo.get_input_addr().unwrap();
    println!("📨 来自 {}: {} 字节", addr, input_buf_vo.payload_slice().len());
    // 零拷贝单目标回复：不分配 `Vec<SocketAddr>`，且直接共享入站 payload 的 `Bytes` 切片
    input_buf_vo
        .reply(2, input_buf_vo.payload_bytes())
        .expect("payload fits the protocol limit")
}

pub async fn broadcast_handler(clients_context: ClientsContext) -> HandlerResult {
    let addrs = clients_context.get_all_clients_addrs().await;
    HandlerResult::new_with_send(3, "大家好！".into(), addrs).expect("payload fits the protocol limit")
}
```

### 自定义配置服务器

`LynnServerConfigBuilder` 与 `LynnClientConfigBuilder` 均支持**按值传参**（同时向下兼容旧 `&T` 引用写法），构建出的配置可无生命周期传染地直接移入 `tokio::spawn`；调用 `try_build()` 可在启动前显式校验配置（`build()` 仍保留并在 `start()` 时校验）：

```rust
use lynn_tcp::{lynn_server::*, lynn_tcp_dependents::*};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt::init();

    let config = LynnServerConfigBuilder::new()
        .with_addr("0.0.0.0:9876")?
        .with_server_max_connections(500) // 或 `Some(500)`；不限制可用 `without_server_max_connections()`
        .with_server_max_taskpool_size(256)
        .with_tcp_nodelay(true)
        .with_tcp_keepalive_enabled(true)
        .with_tcp_keepalive_time_secs(120)
        .with_server_check_heart_interval(5)
        .try_build()?;

    LynnServer::new_with_config(config)
        .await
        .add_router(1, my_handler)
        .start()
        .await?;

    Ok(())
}

pub async fn my_handler(input_buf_vo: InputBufVO) -> HandlerResult {
    input_buf_vo
        .reply(1, input_buf_vo.payload_bytes())
        .expect("payload fits the protocol limit")
}
```

### 最小客户端示例

推荐使用 `try_start()` 显式传播连接或配置错误；连接建立后可通过同步无锁的 `sender()` 克隆发送句柄到其他并发任务（`start()` 与 `get_sender()` 保持向后兼容）：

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

    // 通过同步 `sender()` 获取可克隆发送句柄并发送消息
    let sender = client.sender().expect("connected client has sender");
    sender
        .send(HandlerResult::new_with_send_to_server(2, "你好".into())?)
        .await?;

    // 零拷贝查看响应载荷
    if let Some(response) = client.get_receive_data().await {
        println!("收到响应: {:?}", response.payload_slice());
    }

    Ok(())
}
```

## 行为与边界

- `LynnServer::start().await` 返回 `lynn_tcp::Result<()>`；必须传播或处理启动错误（包括配置校验、监听绑定和 TLS 初始化失败）。依赖 unit 输出的代码（如 `JoinHandle<()>`）需要适配返回类型。
- `LynnServerConfigBuilder::try_build()` 与 `LynnClientConfigBuilder::try_build()` 会在构建阶段校验静态不变量（如零值任务池、零值通道容量、零值读取块大小、零值心跳间隔、非法响应字节预算或互斥传输组合）；使用 `build()` 时同一校验仍会在 `start()` / `try_start()` 前执行。
- `LynnClient::try_start()` 返回 `lynn_tcp::Result<LynnClient>`，保留配置与底层传输错误；`LynnClient::start()` 在失败时记录错误日志并返回未连接客户端（`is_connected() == false`、`sender() == None`）。
- 服务端任务池至少需要一个 worker；零值在监听前返回配置错误。旧版 threadpool setter 同样受此约束，不改变其他配置中零值禁用限制（如 `read_timeout_secs == 0`、`backpressure_timeout_secs == 0`、`recv_buffer_size == 0`）的语义。
- 单目标响应优先使用 `InputBufVO::reply(method_id, payload)` 或 `HandlerResult::new_with_send_to_one(method_id, payload, addr)`，配合 `payload_slice()` / `payload_bytes()` 可避免额外的载荷拷贝与 `Vec<SocketAddr>` 堆分配。

## 示例与验证

完整可运行示例见 [`examples/`](../examples/) 目录，建议从 `echo_server_client` 与 `multi_route_service` 开始：

```sh
cargo run --example basic_server
cargo run --example echo_server_client
cargo run --example multi_route_service
cargo test --locked --test usability_and_resilience_blackbox
```

## 相关文档

- [特性与配置](configuration.md)
- [架构与生命周期](architecture.md)
- [TLS 1.3 传输加密](tls.md)
- [KCP 配置、迁移与场景指南](kcp.md)
- [Spate UDP + TLS 1.3](spate-tls.md)
- [README.md](../README.md) / [README_EN.md](../README_EN.md)
