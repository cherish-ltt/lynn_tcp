# 协议解析与长度边界

## 概述

本页说明消息帧标记、字符串字段解析、payload 长度上限以及客户端与服务端的错误帧处理边界。

## 配置与用法

自定义帧头和帧尾标记属于各服务端实例，同时用于请求解析与响应编码；不同标记的服务端可在同一进程同时或先后运行，不共享协议配置。

`InputBufVOTrait::next_str_with_len` 支持空字符串和短字符串字段，成功时只消费指定字节数，长度超限或越界时不移动游标；字段长度不受完整帧的元数据最小长度限制。

## 行为与边界

`HandlerResult::new_with_send` 和 `new_with_send_to_server` 返回 `lynn_tcp::Result<HandlerResult>`；payload 超过 **10 MiB 减 5 字节**时，在分配完整帧或入队前返回 `LynnError::Protocol`，同样覆盖直接使用 `get_sender()` 和服务端广播的路径。请用 `?` 或 `match` 处理构造错误；拒绝本地超限消息不会关闭已有连接。这是构造器返回类型变更，调用方需要适配；`new_without_send` 与心跳行为不变，入队成功仍不代表交付成功。

客户端与服务端会拒绝错误的帧头、长度和帧尾，并关闭对应传输连接（包括 TLS）；正常分片与粘包仍受支持。接收解析器最多保留 10 MiB 帧上限、10 字节帧头及一次 1 KiB socket 读取的数据；终止性解析错误会释放缓存并拒绝后续输入。这是单解析器的数据保留上限，不是进程级内存配额。客户端在协议错误后仍遵循已配置的重连策略。

## 示例与验证

```sh
cargo test --locked --test invalid_frames --test outbound_frame_limits \
  --test custom_protocol_marks --test server_protocol_isolation
```

## 相关文档

- [请求中间件](middleware.md)
- [后台广播](background-broadcast.md)
- [特性与配置](configuration.md)
- [README.md](../README.md) / [README_EN.md](../README_EN.md)
