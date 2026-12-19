# 常见问题

## 概述

本页汇总 `lynn_tcp` 使用中的常见问题与对应文档入口。

## 配置与用法

**问: v2.0.0 向后兼容 v1.x 吗？**

答: 是的。所有公共 API 签名保持不变。只需更新 `Cargo.toml` 中的版本号：`lynn_tcp = "2"`。

**问: 升级后需要修改代码吗？**

答: 不需要。重构完全是结构性的，没有修改任何行为。现有代码可以直接编译运行。

**问: 为什么从 v1.2.x 直接跳到 v2.0.0？**

答: DDD + 洋葱架构重构代表了重大的架构改进。尽管公共 API 完全兼容，但大版本号提升反映了这次变更的深度。

**问: 如何运行示例？**

答: 参见主 README 的示例表格或 [`examples/`](../examples/) 目录。每个示例都可以通过 `cargo run --example <名称>` 运行。

**问: 如何启用指标监控？**

答: `server` 特性会自动启用 `metrics`。运行指标示例：`cargo run --example metrics_example --features metrics`。详细文档见 [METRICS.md](../METRICS.md)。

**问: 如何启用 TLS？**

答: 启用 `tls` feature，服务端 Builder 调用 `.with_tls_cert_paths("cert.pem", "key.pem")`、客户端 Builder 调用 `.with_tls(...)` —— 仅支持 TLS 1.3，默认关闭。参见 [TLS 1.3 传输加密](tls.md)。

**问: 如何让 Handler 访问数据库句柄？**

答: 在 `LynnServer` 上调用 `.with_state(db)`（`seaorm` feature 下也可用 `.with_db(db)`），Handler 声明 `AppState<T>` 参数即可。参见 [全局状态（依赖注入）](state.md)。

**问: 客户端会自动重连吗？**

答: 会。断线后默认自动重试 3 次（间隔 1 秒），可通过 `with_reconnect_max_attempts` / `with_reconnect_interval_secs` 配置；用 `client.is_connected()` 实时查询连接状态。详见 [客户端断线自动重连](client-reconnect.md)。

## 行为与边界

常见问题的行为边界以对应专题文档为准：TLS 证书与 mTLS 边界见 [TLS 1.3 传输加密](tls.md)，状态注册时机见 [全局状态（依赖注入）](state.md)，重连与连接状态语义见 [客户端断线自动重连](client-reconnect.md)。

## 示例与验证

```sh
cargo run --example metrics_example --features metrics
cargo run --example tls_example --features tls
cargo run --example state_example
```

## 相关文档

- [快速开始](quickstart.md)
- [特性与配置](configuration.md)
- [监控指南](../METRICS.md)
- [README.md](../README.md) / [README_EN.md](../README_EN.md)
