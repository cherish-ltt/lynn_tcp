# kcp-ovo 0.11.0 升级验证

日期：2026-12-18。本页记录将可选 KCP 传输依赖从 `kcp-ovo =0.8.0` 升级至 `=0.11.0` 的 API/行为核对与 Debian 13 回归。配置与边界以 [kcp.md](kcp.md) 为准；历史 [0.8.0 验证](kcp-v0.8.0-validation.md)、[0.5.2/0.6.0 配对复测](kcp-v0.6.0-validation.md) 与 [0.5.2 复测](kcp-v0.5.2-validation.md) 保留原样。132 轮完整三方数据与 Spate 对照见 [spate-v0.1.2026121818-validation.md](spate-v0.1.2026121818-validation.md)。

## 依赖来源与范围

- `Cargo.toml` 精确锁定 `kcp-ovo = "=0.11.0"`，保留 `default-features = false`；`Cargo.lock` checksum `71c27547da6448d1cea63d16ede54d63845ca61134e1a4544cb3a56f0baff736`。上游 MSRV 仍为 1.99.1，无新增外部依赖。
- 上游 0.9.0 / 0.10.0 / 0.11.0 声明公开 API、Trait 实现与 28 字节 KCP 线格式 100% 兼容。0.9.0 增加高层诊断、独立发送句柄与 `KcpListener::close_session`；0.10.0 / 0.11.0 围绕高层零分配直出、无锁状态快路径、统一会话驱动与核心代码精简做优化；0.11.0 修复 4 处批处理循环末位边界丢弃（`PacketSource::Socket`、`PacketSource::Channel`、`apply_send_commands`、`KcpListener` 的 `recv_from` 批量拉取）。
- 本项目仅使用底层 `kcp_ovo::core::kcp::Kcp`，不接入 0.9.0 起的高层诊断、发送句柄、`close_session` 或高层 stream API；`src/infrastructure/kcp/*` 无需改动。对照 0.8.0 与 0.11.0 发布包 `src/` 未发现本适配调用的公开项被移除或签名变化，`KcpConfig` 字段、fast/normal 参数校验与 HELLO/DATA/EOF 封装不变。
- 类型边界：`KcpConfig.protocol` 暴露上游配置类型；应用若另外直接依赖旧版 kcp-ovo（如 0.8.0）并传入配置，须同步升级到 0.11.0 或使用 `lynn_kcp::KcpOptions` 重导出。

## 验证记录（Debian 13 / Rust 1.100.1）

环境与 [spate 验证 §2.2](spate-v0.1.2026121818-validation.md#22-基准环境与哈希) 相同：OrbStack Debian 13 trixie aarch64，内核 `7.2.12-orbstack-00394-gbecdd6130068`，cgroup CPU 配额 2 CPU，Rust 1.100.1。工作区为 `29a4e28`（v2.7.1）+ 依赖升级补丁，`cargo_lock_sha256` `80678a8e…`，`source_sha256` `da92c517…`，采样时 `crate_version=2.7.1`。

- `cargo fmt --all -- --check` 通过。
- `cargo clippy --locked --all-targets -- -D warnings` 与 `cargo clippy --locked --all-features --all-targets -- -D warnings` 通过。
- `RUSTDOCFLAGS="-D warnings" cargo doc --locked --no-deps --all-features` 通过。
- `cargo test --locked`：37 suites，**232 passed，0 failed**；`cargo test --locked --all-features`：45 suites，**358 passed，0 failed**。
- 21 个 feature 组合矩阵在 0.1.2026121809 阶段曾执行并最终全部通过（其中 `client,server,spate,kcp` 首次执行遇到 Cargo 测试二进制未执行的偶发错误，单独重跑通过）；最终 `0.1.2026121818` 按用户指示未重跑该矩阵，也未重跑覆盖率。
- 宿主机 macOS 按约束不执行 `cargo test`；`SKIP=test,betterleaks prek run --all-files` 通过。

## 132 轮 `tc netem` 中的 KCP 结果

- 数据：[v2.7.1-arm64-tcp-kcp-spate-0.1.2026121818-study.json](benchmark/v2.7.1-arm64-tcp-kcp-spate-0.1.2026121818-study.json)（SHA-256 `1f79baad7d13c3ba443b8bfc6ffc182853be390ddbf062515552d10fc8638dda`）；采样于 `29a4e28` + 升级补丁，`crate_version=2.7.1`，同轮同时升级了 `spate-udp`，无隔离 A/B，不能把差值单独归因于任一依赖。
- KCP fast 44 轮：**42 valid / 2 invalid**，缺失 2（0.8.0 基线 41 valid / 3 invalid，缺失 3）。无效轮为 `loss30-kcp-r1-c1`（缺失 1）与 `loss30-kcp-r2-c32`（缺失 1），均为 `exit_code=1` 的 `receive_timeout`，无 60 s 超时，`server_stop_succeeded=true`。
- 两轮均值相对 0.8.0 基线：`clean` 1 并发 654.0 → 734.6（+12.3%）、32 并发 42,294.5 → 56,379.5（+33.3%）；`delay20` 32 并发 1,123.0 → 1,285.5（+14.5%）；`loss1` 1 并发 359.0 → 458.1（+27.6%）、32 并发 20,108.2 → 22,149.7（+10.2%）；`loss5` 32 并发 5,923.9 → 6,132.0（+3.5%）。`loss20` 32 并发 -0.7%、`loss30` 32 并发 +2.7%、`weaknet_jitter_loss5` 32 并发 -1.1%、`weaknet_reorder_dup_loss5` 32 并发 +2.3% 处于波动范围。
- 未做 `kcp-ovo 0.11.0` 单独隔离测量；同轮 `spate-udp` 升级与系统负载变化均未被控制。以上结果只适用于所述 Debian 13 2 CPU 配额与 `tc netem` 条件，不构成普遍性能承诺。

| 场景 | 并发 | 0.8.0 RPS | 0.11.0 RPS | 变化 | 0.8.0 → 0.11.0 p99 ms |
|---|---:|---:|---:|---:|---:|
| clean | 1 | 654.0 | 734.6 | +12.3% | 8.887 / 5.880 |
| clean | 32 | 42,294.5 | 56,379.5 | +33.3% | 7.213 / 5.254 |
| delay20 | 1 | 37.2 | 40.7 | +9.4% | 52.544 / 41.401 |
| delay20 | 32 | 1,123.0 | 1,285.5 | +14.5% | 100.860 / 39.925 |
| loss1 | 1 | 359.0 | 458.1 | +27.6% | 38.644 / 37.704 |
| loss1 | 32 | 20,108.2 | 22,149.7 | +10.2% | 36.648 / 37.145 |
| loss5 | 1 | 171.2 | 179.6 | +4.9% | 50.386 / 45.852 |
| loss5 | 32 | 5,923.9 | 6,132.0 | +3.5% | 49.438 / 47.900 |
| loss10 | 1 | 95.2 | 96.2 | +1.1% | 91.120 / 89.835 |
| loss10 | 32 | 3,159.2 | 3,190.3 | +1.0% | 88.385 / 89.299 |
| loss20 | 1 | 45.8 | 49.3 | +7.6% | 127.082 / 124.785 |
| loss20 | 32 | 1,426.6 | 1,417.3 | -0.7% | 161.766 / 165.198 |
| loss30 | 1 | 20.9 | 21.3 | +1.9% | 264.798 / 284.291 |
| loss30 | 32 | 772.8 | 793.3 | +2.7% | 275.219 / 272.770 |
| weaknet_jitter_loss5 | 1 | 33.5 | 34.3 | +2.4% | 82.495 / 78.118 |
| weaknet_jitter_loss5 | 32 | 1,060.1 | 1,048.9 | -1.1% | 87.543 / 88.116 |
| weaknet_reorder_dup_loss5 | 1 | 35.7 | 35.4 | -0.8% | 84.531 / 80.162 |
| weaknet_reorder_dup_loss5 | 32 | 1,104.3 | 1,130.1 | +2.3% | 89.578 / 86.209 |
| clean_4k | 1 | 434.2 | 461.3 | +6.2% | 11.919 / 10.736 |
| clean_4k | 16 | 19,151.1 | 21,292.2 | +11.2% | 5.235 / 5.319 |
| loss5_4k | 1 | 91.2 | 87.8 | -3.7% | 73.538 / 76.203 |
| loss5_4k | 16 | 1,614.2 | 1,604.8 | -0.6% | 83.310 / 81.881 |

## 未验证项

- 未对 kcp-ovo 0.11.0 做单独的隔离性能测量，也未接入上游新增高层 API；未覆盖 Windows/macOS、公网、带宽瓶颈或长期稳定性。
- 最终 `0.1.2026121818` 未重跑 21 个 feature 组合矩阵，未重跑覆盖率；未运行 `kcp-tls` 专项独立对照（沿用既有 `kcp-tls` 回归测试）。
- 上游发布说明的 API/线格式兼容声明已用 0.8.0 与 0.11.0 发布包源码与公开项对照核对；未运行上游自身测试或基准。
