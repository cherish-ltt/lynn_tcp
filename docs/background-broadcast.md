# 后台广播

## 概述

在 `server.start()` 消费服务端前，调用 `let broadcast = server.broadcast_handle()`。应用管理的后台任务可直接调用 `broadcast.broadcast(method_id, payload: Bytes)`，无需客户端请求触发。句柄可克隆，使用所属服务端的帧标记，支持 TCP、TLS、KCP、Spate 和 Spate+TLS。应用自主管理周期任务的示例见 [`background_broadcast`](../examples/background_broadcast.rs)。

## 配置与用法

```sh
cargo run --example background_broadcast
```

每次调用先获取在线连接快照，再对各连接的有界写队列进行一次非等待入队，返回 `BroadcastReport { enqueued, full, closed }`。没有在线目标时全部为零；满队列或关闭队列不会拖慢健康目标。快照期间连接或断开的目标可能包含或不包含在本次广播中。计数只表示入队，不代表写入完成、传输确认或业务交付。部分成功明确可见，由应用决定丢弃或重试；重试整次广播可能造成重复交付。

## 行为与边界

启动前或 owner 取消后调用返回 `LynnError::Server`。句柄不保活服务端、任务或 AppState；与关闭并发的调用可能入队成功但随后被丢弃。超过 10 MiB 减 5 字节的 payload 在编码及入队前返回 `LynnError::Protocol`，空 payload 合法。原有 Handler 响应仍保留等待背压；自动发送消息数和字节数仍按实际写入统计，队列拒绝计入丢弃消息数。调度与取消由应用管理，框架不提供定时器、重试策略或交付保证。

广播不经过入站中间件；排空边界后调用广播明确返回错误，详见 [服务端限时排空](graceful-shutdown.md)。指标口径见 [监控指南](../METRICS.md)。

## 示例与验证

```sh
cargo run --example background_broadcast
cargo test --locked --test background_broadcast
```

## 相关文档

- [原会话定向发送与关闭观察](session-handles.md)
- [服务端限时排空](graceful-shutdown.md)
- [请求中间件](middleware.md)
- [README.md](../README.md) / [README_EN.md](../README_EN.md)
