# 客户端断线自动重连

## 概述

客户端内置连接监督者：连接断开后自动重连 —— **默认尝试 3 次**，间隔 1 秒（均可配置）。用户侧收发通道跨重连复用，断线期间积压的过期帧会被丢弃，连接状态可随时查询。

## 配置与用法

推荐使用 `LynnClient::try_start()` 显式获取初始化和建连错误（`LynnError::Config` / `LynnError::Io` / `LynnError::Timeout`）；需要兼容旧无报错风格时仍可调用 `start()` 并通过 `is_connected()` 检查状态：

```rust
let mut client = LynnClient::new_with_addr("127.0.0.1:9177")
    .await
    .try_start()
    .await?;

// 通过非 async `&self` 的 `sender()` 克隆发送句柄，可在多个任务间并发发送
let tx = client.sender().expect("connected client exposes sender()");
tx.send(HandlerResult::new_with_send_to_server(1, "hello".into())?).await?;
```

> 仍保留旧 `start()` 与 `async fn get_sender(&mut self)` 以保持向后兼容；新代码优先使用 `try_start()` 与 `sender()`。

成功启动后，`subscribe_connection_state()` 返回可克隆的 Tokio watch receiver；未启动或初次连接失败时返回 `None`。订阅可移到另一任务，owner 同时调用 `get_receive_data()`。先读取初始快照，再等待变化：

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

`lynn_client::ConnectionState` 区分 `Connected`、`Reconnecting`、`Stopped`，均携带 `generation: u64`。首次传输初始化完成为第 1 代，每次重连成功递增；重连中及结束状态保留最近一次成功连接的代次。它是有界的最新快照：慢订阅者可能错过中间状态，但可通过代次识别连接替换。Drop、启动取消及再次 `start()` 会关闭旧订阅；通道关闭是生命周期结束的权威信号，即使缓存仍为 `Connected` 也不表示在线。重新启动后须重新订阅，代次只在同一监督生命周期内比较；重试耗尽会发布 `Stopped` 并关闭通道。

## 行为与边界

- **所有权与取消**：释放 `LynnClient` 会取消连接、读写、重试及内联心跳。通过 `sender()` 或 `get_sender()` 克隆出的句柄不会延长客户端生命周期，owner 释放后这些句柄立即进入关闭状态。取消异步完成，不保证发送完队列中的消息或发送 TLS `close_notify`；必须完成的交互应在释放 owner 前结束。
- **正常终止顺序**：重试耗尽时先关闭发送准入与接收生产端，再发布 `Stopped` 并关闭状态通道；已缓冲的接收消息仍可继续读取。
- **状态与代次语义**：`Connected` 仅表示 TCP/TLS/KCP/Spate 初始化完成，不表示业务鉴权或订阅恢复。状态与接收帧没有全序或逐帧代次，缓冲数据可能来自旧连接；登录、发送顺序及会话恢复由应用协调。`get_receive_data()` 会跨暂时断线继续等待，仅在未启动、初次失败，或接收通道关闭并排空缓冲后返回 `None`。
- **写泵内联心跳与空闲缩容**：心跳内联在 `write_pump` 内，无需为每连接额外创建心跳任务；首次连接（第 1 代）立即发出首条保活帧（并与已排队业务帧合批），随后只要有业务帧持续写出就懒推迟下一次心跳，避免向活跃流插入冗余心跳。写队列空闲时暂存缓冲自动归零缩容。心跳间隔 `0` 会在 `try_build()` / `try_start()` / `start()` 中返回 `LynnError::Config`。
- **瞬态 `ENOBUFS` 有界偏移续写**：连接写路径把数据交给传输层缓冲，不逐帧等待传输 ACK。若底层内核发送缓冲短暂耗尽返回 `ENOBUFS`（macOS/BSD errno 55、Linux/Android errno 105），`write_pump` 仅从**尚未写出的偏移**按指数退避（1/2/4/8/16ms，上限 16ms）最多连续重试 16 次（单次无进展总预算约 207ms）；只要写入推进至少 1 字节即重置重试计数，绝不重发已写出的字节。超过重试上限或遇到其他写错误/`WriteZero` 时立即终止当前连接并交由监督任务按策略重连；释放或取消 `LynnClient` 会立即取消退避等待。
- **写失败感知延迟**：对端不可达或丢 ACK 的感知可能推迟到写背压、传输层错误、连接空闲回收、心跳超时或关闭阶段。重连间隔配置与客户端刷新语义见 [特性与配置](configuration.md)；服务端连接配额与处理许可见 [架构与生命周期](architecture.md)。

## 示例与验证

可运行自包含的状态、重连及 echo 示例与黑盒测试：

```sh
cargo run --example client_connection_state --no-default-features --features client
cargo test --locked --test client_reconnect --test config_ergonomics \
  --test usability_and_resilience_blackbox
```

## 相关文档

- [特性与配置](configuration.md)
- [架构与生命周期](architecture.md)
- [TLS 1.3 传输加密](tls.md)
- [README.md](../README.md) / [README_EN.md](../README_EN.md)
