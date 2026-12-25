# TLS 1.3 传输加密（feature `tls`）

## 概述

TLS **默认关闭**。启用 `tls` feature 并配置证书即手动开启 —— 仅支持 TLS 1.3（rustls + ring），复用 `tokio-rustls`、`rustls`、`rustls-pemfile`。需要 KCP 或 Spate UDP 上的 TLS 时，分别见 [KCP + TLS 1.3](kcp-tls.md) 与 [Spate UDP + TLS 1.3](spate-tls.md)。

## 配置与用法

使用 Rust 1.101.0 或更高版本，在 `Cargo.toml` 中启用 `tls`：

```toml
[dependencies]
lynn_tcp = { version = "=2.15.0", features = ["tls"] }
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

### 可配置项

服务端 `TlsServerConfig`（`with_tls_cert_paths` 等价于 `TlsServerConfig::new` 的默认配置）：

| 字段 / 方法 | 默认值 | 取值范围与说明 |
|---|---|---|
| `cert_path` / `key_path` | 必填 | PEM 证书链与匹配私钥；缺失、不可读或不配对在启动时报错 |
| `client_ca_path` / `with_client_ca()` | `None` | 设置后启用双向 mTLS，客户端必须提供由该 CA 签发的证书 |
| `handshake_timeout_secs` / `with_handshake_timeout_secs()` | `10` | 必须大于 0；服务端 TLS 握手总期限（TCP+TLS 与 KCP+TLS 直接使用；Spate+TLS 取与 `SpateConfig.handshake_timeout_secs` 的较小值）；零值启动时报错 |
| `alpn_protocols` / `with_alpn_protocols()` | 空 | 服务端通告的 ALPN 协议列表；两端不匹配时握手失败 |
| `max_fragment_size` / `with_max_fragment_size()` | `None` | `None` 使用 rustls 默认；显式值必须在 `32..=16389`，越界在启动时报错 |
| `ignore_client_order` / `with_ignore_client_order()` | `false` | 忽略客户端密码套件偏好顺序 |
| `send_tls13_tickets` / `with_tls13_tickets()` | `None` | `None` 保留 rustls 默认（2）；`0` 禁用；kcp-tls/spate-tls 安全模式拒绝大于 0 的值 |
| `max_tls13_tickets` / `with_max_tls13_tickets()` | `None` | `None` 保留 rustls 默认；kcp-tls/spate-tls 安全模式拒绝大于 0 的值 |
| `max_early_data_size` / `with_max_early_data_size()` | `0` | `0` 禁用 0-RTT；kcp-tls/spate-tls 安全模式拒绝大于 0 的值 |
| `send_half_rtt_data` / `with_half_rtt_data()` | `false` | 是否在客户端 Finished 前发送应用数据（0.5-RTT）；kcp-tls/spate-tls 安全模式拒绝 `true` |

客户端 `TlsClientConfig`（通过 `TlsClientConfigBuilder` 构造）：

| 字段 / 方法 | 默认值 | 取值范围与说明 |
|---|---|---|
| `ca_cert_path` / `with_ca_cert_path()` | `None` | 默认必须配置 CA 信任锚；仅 `danger_accept_invalid_certs` 可跳过校验 |
| `server_name` / `with_server_name()` | `None` | 未设置时从服务器 SocketAddr 提取 IPv4/IPv6 IP SAN；显式名称优先 |
| `client_cert_path` / `client_key_path` / `with_client_auth()` | `None` | 双向 mTLS 身份，必须成对提供 |
| `danger_accept_invalid_certs` / `with_danger_accept_invalid_certs()` | `false` | 仅限本地开发；跳过服务端证书校验并告警；kcp-tls/spate-tls 安全模式拒绝 `true` |
| `alpn_protocols` / `with_alpn_protocols()` | 空 | 客户端提供的 ALPN 列表 |
| `max_fragment_size` / `with_max_fragment_size()` | `None` | `None` 使用 rustls 默认；显式值必须在 `32..=16389`，越界在连接前报错 |
| `enable_sni` / `with_enable_sni()` | `true` | 是否在握手时发送 SNI |
| `enable_early_data` / `with_early_data()` | `false` | 是否启用 TLS 1.3 0-RTT；kcp-tls/spate-tls 安全模式拒绝 `true` |
| `session_resumption` / `with_session_resumption()` | `None` | `None` 保留 rustls 默认（启用）；`Some(false)` 禁用；kcp-tls/spate-tls 安全模式拒绝 `Some(true)` 并强制禁用 |

安全模式（`kcp-tls` 与 `spate-tls`）除拒绝 `danger_accept_invalid_certs` 外，还拒绝 0-RTT、会话恢复、TLS 1.3 tickets 与 half-RTT 应用数据，并强制关闭这些能力；TCP+TLS 保留上述可配置项，0-RTT 与 half-RTT 默认关闭，`session_resumption = None` 沿用 rustls 默认（启用），可用 `Some(false)` 显式关闭，开启相关能力前需自行评估重放与安全风险。

## 行为与边界

TLS 配置错误（文件缺失、证书私钥不配对、`handshake_timeout_secs = 0`、`max_fragment_size` 越界）会在启动或连接前立即报错；握手失败的连接会被直接关闭。服务端握手总期限从连接准入开始计算，超时或取消会关闭连接并归还配额；TCP+TLS、KCP+TLS 与 Spate+TLS 的并发上限均为配置的 worker 数。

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
