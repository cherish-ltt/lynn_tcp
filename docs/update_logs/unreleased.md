# 未发布变更日志（Unreleased）

> 维护规范详见根目录 `AGENTS.md` §10.1：
> - 每次向仓库 push 或合入 `main` 的实质性改动（`feat` / `fix` / `perf` / `refactor` / `build` / 重要 `docs` 与 `test`），在尚未发布正式版本前须同步追加到本文件对应分组中，写明核心改动、影响边界与关联 PR/Issue。
> - 正式发版时，将本文件条目与 `git log <上一正式 tag>..origin/main` 交叉核对后整理归档至 `docs/update_logs/vX.Y.Z.md`，并清空本文件条目以开启下一周期。

## feat

- 暂无

## fix

- 暂无

## perf

- 暂无

## refactor

- 取消独立明文 `spate` feature，将 Spate UDP 传输统一收敛至 `spate-tls = ["tls", "dep:spate-udp"]`（GITHUB-104）：
  - 移除 `Mode::Plain`（`\0lynn-spate/1`）、跳过服务端证书校验的 `PlainSpateNoCertVerifier` / `build_plain_client_tls` 路径、以及 `SpateStream` 中已失效的明文 `Inner::Mux` 路径，`SpateStream::into_split_single` 简化为不可失败的单流直通拆分。
  - 在配置了 `with_spate(...)` 但未配置 `with_tls(...)` 时，服务端与客户端均在 `try_build()` / `start()` / `try_start()` 前显式返回 `LynnError::Config`，彻底杜绝静默降级或绕过证书校验；保留 `with_spate` 与 `with_kcp` 的运行时互斥校验，以及单流（`/2`）与 `2..=16` 多流（`/3`）原生 QUIC TLS 1.3 传输能力。

## build

- 更新 `.github/workflows/rust-ci.yml` feature 矩阵与 `Cargo.toml` target `required-features`，移除纯 `spate` 组合并补充 `client,server,spate-tls,kcp` 互斥验证。

## docs & test

- 删除纯明文 `spate` 示例与测试（`examples/spate_echo.rs`、`tests/readme_spate_config.rs`、`tests/spate_transport.rs`、`tests/spate_draining.rs`、`src/application/server/server_shutdown_spate_tests.rs`），将跨进程、配置、黑盒、基准服务端及辅助测试全面迁移至 `spate-tls` 并验证 `tests/architecture_boundaries.rs` 0/0 守门通过。
- 同步更新 `README.md`、`README_EN.md`、`docs/configuration.md`、`docs/spate.md`、`docs/spate-tls.md`、`docs/quickstart.md`、`docs/kcp.md`、`docs/architecture.md` 与 `AGENTS.md`。

## 向后兼容性与迁移说明

- **破坏性变更（Breaking Change）**：移除 Cargo feature `spate` 及旧应用层明文模式 `\0lynn-spate/1`。
- **迁移步骤**：
  1. 在 `Cargo.toml` 中将 `features = ["spate"]` 替换为 `features = ["spate-tls"]`。
  2. 双端调用 `with_spate(...)` 时必须同时调用 `with_tls(...)`（服务端也可使用 `with_tls_cert_paths(...)`）提供证书/CA；仅配置 `with_spate` 而缺少 TLS 将显式返回 `LynnError::Config`。
  3. 确保 `stream_id`（默认 `0`）与 `stream_routes` 均使用 RFC 9000 客户端发起双向流 ID（`4` 的倍数，去重后最多 16 条流）。
