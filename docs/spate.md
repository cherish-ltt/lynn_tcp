# Spate UDP 传输（已统一收敛至 `spate-tls`）

## 概述

由于上游 `spate-udp 0.5.x` 底层全面采用标准 **QUIC v1 + 强制 TLS 1.3**，独立明文 `spate` feature（以及旧应用层明文模式 `\0lynn-spate/1`）已从 `lynn_tcp` 中移除。

当前所有 Spate UDP 传输能力统一由 **`spate-tls`** feature 提供，完整配置、字段参考、认证边界、多流路由与验证入口请参见：

- **[Spate UDP + TLS 1.3 配置与边界](spate-tls.md)**

## 从旧 `spate` feature 迁移

1. **更新 `Cargo.toml`**：将 `features = ["spate"]` 替换为 `features = ["spate-tls"]`（自动启用 `tls` 与 `spate-udp`）。
2. **补齐双端 TLS 配置**：调用 `with_spate(SpateConfig::default())` 时必须同时调用 `with_tls(...)`（服务端也可使用 `with_tls_cert_paths(...)`）；仅配置 `with_spate` 而未配置 `with_tls` 会在 `try_build()` / `start()` / `try_start()` 阶段显式返回 `LynnError::Config`。
3. **流 ID 约束**：所有使用的 stream ID（默认 `stream_id = 0` 与 `stream_routes`）均须为符合 RFC 9000 §2.1 的客户端发起双向 QUIC 流 ID（`4` 的倍数，如 `0, 4, 8, ...`），去重后最多 16 条流（1 条流走单流 `/2`，2..=16 条流走多流 `/3`）。
4. **示例与测试入口**：请改用 `cargo run --example spate_tls_echo --features spate-tls` 与 `docs/spate-tls.md` 中列出的验证命令。

## 相关文档

- [Spate UDP + TLS 1.3 配置与边界](spate-tls.md)
- [特性与配置](configuration.md)
- [KCP 配置、迁移与场景指南](kcp.md)
- [README.md](../README.md) / [README_EN.md](../README_EN.md)
