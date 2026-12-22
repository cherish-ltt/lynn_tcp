# 原会话定向发送与关闭观察

## 概述

`server` feature 在 `lynn_tcp::lynn_server` 导出 `SessionHandle`、`SessionObserver`、
`SessionId` 和 `SessionSendOutcome`。请求或中间件通过 `session()` 取得入队时绑定的原会话；
不在 Handler 执行时按地址重查。延迟执行的旧请求和重连后的新请求身份不同，不同服务端实例
也相互隔离。`SessionId` 支持克隆、相等比较和哈希，只用于进程内比较，不是用户身份或凭据。

## 配置与用法

Handler 注册并返回后，后台调用 `try_send(method_id, Bytes)`。`Enqueued` 仅表示向原会话有界
队列非等待入队，`Full` 和 `Closed` 明确拒绝；没有重试、离线存储或交付保证。并发关闭可能
丢弃已入队消息。服务端排空边界后的推送返回 `Closed`，边界前已入队消息仍参与排空。
`try_send` 与普通响应共用每连接响应字节配额；字节配额不足时返回 `Full`。

新增 `send_wait(method_id, payload, timeout)`：最多等待 `timeout` 获取响应队列槽位与响应字节配额，
成功返回 `Enqueued`；等待超时或全局预算不足返回 `Full`，会话正在排空、已关闭或响应通道关闭返回
`Closed`。等待超时只丢弃本次推送，不会断开原会话；等待期间刷新连接活跃时间。其入队仍不保证
交付，不改变 `try_send` 的非等待语义，并同样受排空准入边界约束。

长度先校验：空 payload 合法，超过 10 MiB 减 5 字节返回 `LynnError::Protocol`，
不关闭健康连接。复用实例帧标记及 TCP/TLS/KCP/KCP+TLS/Spate/Spate+TLS 共用 writer，发送指标在完整写入传输层缓冲并完成缓冲刷出后增加（不等待传输层 ACK），
队列拒绝、字节配额不足与等待超时计入 dropped；普通 Handler 响应在默认 `Wait` 策略下等待背压，
详见 [特性与配置](configuration.md)。主动发送不经过入站中间件，应用必须先
完成授权再授予或保存私人推送能力。

`observer()` 可单独授予观察权限，提供 `id()`、`is_closed()` 与 `closed().await`。终态保留，
关闭前后开始等待、多观察者以及取消等待后重试均有效。句柄和观察器不保活 owner、I/O、任务
或 AppState；框架不调用或等待应用的清理逻辑。

## 行为与边界

关闭表示本地读写两端及 KCP driver 或 Spate completion 已经释放。正常读 EOF 先排空已接收的请求链及响应入队，再完成 writer
shutdown，EOF 本身不是终态。写错误、读错误/超时、心跳驱逐和 owner 取消保留现有策略。
通知不代表交付、物理断网立即可见或所有 Handler 副作用已停止；观察关闭之后的合法长度推送
返回 `Closed`。[KCP+TLS](kcp-tls.md) 私发使用同一条已认证会话，关闭须等待 TLS 读写两端和底层
KCP driver 释放。[Spate+TLS](spate-tls.md) 私发同样复用已认证 Spate 会话，关闭等待 TLS 读写两端
及 SpateStream completion wrapper 释放（仅近似 wrapper 释放，不证明上游 Spate actor 已退出）。
仍持有该连接处理许可的 Handler/中间件不得等待本会话最终关闭，否则会与正常
EOF 排空互相等待。应先返回，由独立后台任务等待；按业务用户键清理时，先比较保存的 SessionId，
防止旧会话清理删除重连记录。

## 示例与验证

运行有界示例：

```sh
cargo run --example session_push
```

上方有界示例让两个连接注册同一演示键，验证旧连接关闭保留新记录、
新连接关闭移除记录；示例直接绑定 loopback 端口 `0`，通过 `startup_handle()` 等待实际地址，
使用公开演示注册，不包含用户认证。

## 相关文档

- [请求中间件](middleware.md)
- [后台广播](background-broadcast.md)
- [服务端限时排空](graceful-shutdown.md)
- [KCP + TLS 1.3](kcp-tls.md)
- [Spate UDP + TLS 1.3](spate-tls.md)
- [README.md](../README.md) / [README_EN.md](../README_EN.md)
