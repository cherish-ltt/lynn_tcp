# TLS 1.3 传输加密（feature `tls`）

## 概述

TLS **默认关闭**。启用 `tls` feature 并配置证书即手动开启 —— 仅支持 TLS 1.3（rustls + ring），复用 `tokio-rustls`、`rustls`、`rustls-pemfile`。需要 KCP 或 Spate UDP 上的 TLS 时，分别见 [KCP + TLS 1.3](kcp-tls.md) 与 [Spate UDP + TLS 1.3](spate-tls.md)。

## 配置与用法

```toml
[dependencies]
lynn_tcp = { version = "=2.9.0", features = ["tls"] }
```

```rust
use lynn_tcp::{lynn_server::*, lynn_tcp_dependents::*, lynn_tls::*};

// 服务端：配置证书链 + 私钥（PEM 文件）即开启。
let config = LynnServerConfigBuilder::new()
    .with_addr("0.0.0.0:9177")?
    .with_tls_cert_paths("cert.pem", "key.pem") // 或：.with_tls(TlsServerConfig::new(...))
    .build();
// 双向 mTLS：TlsServerConfig::new("cert.pem", "key.pem").with_client_ca("client_ca.pem")
```

```rust
use lynn_tcp::{lynn_client::*, lynn_tls::*};

// 客户端：通过 CA 信任锚校验服务器证书。
let config = LynnClientConfigBuilder::new()
    .with_server_addr("127.0.0.1:9177")?
    .with_tls(
        TlsClientConfigBuilder::new()
            .with_ca_cert_path("ca.pem")
            .with_server_name("localhost") // 可选的 SNI 覆盖
            .build(),
    )
    .build();
```

## 行为与边界

TLS 配置错误（文件缺失、证书私钥不配对）会在启动时立即报错；握手失败的连接会被直接关闭。

显式配置的 mTLS 客户端身份在仅供开发的 `danger_accept_invalid_certs` 模式下仍会保留。客户端证书与私钥必须同时提供；残缺或无效身份会使配置失败，不会静默关闭 mTLS。

未设置 `with_server_name` 时，证书名称校验使用服务器的 IPv4 或 IPv6 地址（例如 `[::1]:9177` 需要证书包含 `::1` IP SAN）。显式服务器名称优先，默认仍校验 CA 信任及证书名称。

服务端与客户端 TLS 握手、连接初始化与全局/每 IP 配额关系见 [架构与生命周期](architecture.md) 与 [服务端限时排空](graceful-shutdown.md)。

## 示例与验证

```sh
cargo run --example tls_example --features tls
cargo test --locked --features tls --test readme_tls_config
```

## 相关文档

- [特性与配置](configuration.md)
- [KCP + TLS 1.3](kcp-tls.md)
- [Spate UDP + TLS 1.3](spate-tls.md)
- [原会话定向发送与关闭观察](session-handles.md)
- [README.md](../README.md) / [README_EN.md](../README_EN.md)
