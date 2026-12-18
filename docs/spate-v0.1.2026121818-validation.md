# spate-udp 0.1.2026121818 升级验证与三方性能对照（Debian 13 / tc netem）

日期：2026-12-18。本页记录将可选 Spate 传输依赖从 `spate-udp =0.1.2026121723` 升级至 `=0.1.2026121818` 后的 API/行为回归，以及 OrbStack Debian 13 aarch64 隔离 VM 的 132 轮真实 `tc netem` 三方对照。历史 `0.1.0` 基线见 [spate-performance.md](spate-performance.md)，`0.1.2026121723` 复测见 [spate-v0.1.2026121723-validation.md](spate-v0.1.2026121723-validation.md)；配置与原生安全/资源边界见 [spate.md](spate.md)。本页结果只适用于所述隔离 VM、负载与注入条件，不构成公网、带宽瓶颈、突发相关丢包、长稳或生产 SLA 承诺。

## 结论摘要

1. **API 与工程回归通过**：`Cargo.toml` 锁定 `spate-udp =0.1.2026121818` 后，适配层 `src/infrastructure/spate/*` 零改动；Debian 13 下 `fmt`、默认与全特性严格 `clippy`、严格 `rustdoc`、`cargo test --locked`（**232 passed**）和 `cargo test --locked --all-features`（**358 passed**）全部通过（0 failed）。0.1.2026121809 起 `EndpointConfig::validate()` 把多项非法配置错误合并为 `invalid endpoint configuration limit`（`InvalidInput` 不变），`EndpointConfig` 的 `Debug` 改为 non-exhaustive 风格输出；`tests/spate_dependency_contract.rs` 的 7 处文案断言已同步，未放宽任何行为断言。
2. **上游行为修正**：0.1.2026121818 修复 Issue #1 / PR #3（先收对端 FIN 后发本端 FIN 的 `max_concurrent_streams` 配额泄漏，以及超限入站新流静默 ACK，配额空出后可重传恢复）与 Issue #2 / PR #4（新增 `spate_udp::protocol::MAX_CLOSE_REASON_LEN = 9195`，`Connection::close` 超长 reason 返回 `InvalidInput` 且连接保持可用，发送错误向调用方传播，已关闭连接重复调用仍幂等 `Ok`）。适配层不使用 `Connection::close`，正常关闭仍依赖 FIN + `flush_timeout`。
3. **132 轮 `tc netem` 复测**：**115 valid / 17 invalid**（TCP 13 / KCP 2 / Spate 2），总请求 4,091,554 / 响应 4,091,495，**缺失 59**；上一基线为 114 valid / 18 invalid、缺失 65。全部 invalid 均为 `exit_code=1` 的 `receive_timeout`，无 60 s 超时，`server_stop_succeeded` 132/132 为 true。qdisc 汇总 Sent 9,943,080 / dropped 799,166 / requeues 12,455 / overlimits 0，每轮清理后与最终均为 noqueue。
4. **相对 `0.1.2026121723` 基线的同条件变化（两轮均值）**：Spate `loss30` 32 并发 2,094.7 → 4,731.7 RPS（**+125.9%**，Spate/KCP 2.71× → 5.96×），`loss20` 32 并发 4,813.5 → 6,588.1（**+36.9%**），`loss20` 1 并发 +27.4%，`loss30` 1 并发 +88.6%，`clean` 1 并发 +38.0%。`weaknet_reorder_dup_loss5` 1 并发从 29.3 → 18.2 RPS（**-37.9%**，两轮分别 27.2 / 9.2，p99 从 82.3 → 321.2 ms，轮间波动大），`loss5_4k` 1 并发 -1.5%、16 并发 +0.5%。`kcp-ovo` 与 `spate-udp` 同轮升级，不能把差异单独归因于任一依赖；KCP 0.11.0 的独立汇总见 [kcp-v0.11.0-validation.md](kcp-v0.11.0-validation.md)。
5. **原生边界未变**：Spate 仍为纯明文、无认证、无按序接收流控（`mpsc::unbounded_channel()`）、迁移无路径校验、DPLPMTUD 不可独立关闭、`Stream::poll_flush` 为空操作（由适配补齐）、`SessionObserver` 仅近似观察 wrapper 释放。

## 1. 上游变更与依赖来源

- **版本变更**：`spate-udp` 从 `=0.1.2026121723` 升级至 `=0.1.2026121818`。验证期间上游还发布过 `0.1.2026121809`，本项目在其上完成 21 个 feature 组合矩阵后切换到 1818；1818 包含 1809 的变更并追加两项问题修复。
- **包校验和**：`053ff79ff50792cde69855041604556e18eaf287a69819c33506709ffa13c44f`（记录于 `Cargo.lock`）。
- **工具链与核心依赖**：保持 Rust `1.100.1`、`tokio = "=1.54.1"`、`bytes = "=1.12.2"`、`kcp-ovo = "=0.11.0"`；`lynn_tcp` 采样时为 `2.7.1`（发布前版本号再 bump 至 2.7.2）。无新增外部依赖。
- **0.1.2026121809 的内部边界变化**（对照 0.1.2026121723 与 1809 的 `src/` 差异）：`WRITE_CHANNEL_CAPACITY` 32→8、`STREAM_WRITE_BLOCK` 64 KiB→256 KiB、新增 512 KiB 字节感知在途窗口（`MAX_INFLIGHT_BYTES`）、`DEMUX_SLAB_CAP` 256 KiB→1 MiB、`PMTU_WARMUP_ACKS` 4→2，以及快速恢复/PTO 调整；`EndpointConfig::validate()` 把多项非法配置错误合并为 `invalid endpoint configuration limit`（`InvalidInput` 不变），`EndpointConfig` 的 `Debug` 改为 non-exhaustive 输出。
- **0.1.2026121818 的修复**：
  - Issue #1 / PR #3：`ConnectionActor::retire_if_done` 仅在 `recv_buf.is_eof()` 时关闭 `app_tx`，仅在 `fin_sent && recv_buf.is_eof()` 时移除 stream 并记录 `closed_streams`；`send_one_from_stream` 发本地 FIN 后调用 `retire_if_done`；`handle_stream_frame` 对已关闭流重复分片返回 `(false, false)` 以让 ACK 收敛，对超 `max_concurrent_streams` 的入站新流返回 `(false, true)` 抑制静默 ACK，空位释放后重传可恢复。新增 `tests/repro_stream_quota_leak.rs` 回归。
  - Issue #2 / PR #4：新增公开常量 `spate_udp::protocol::MAX_CLOSE_REASON_LEN = 9195`（`MAX_DATAGRAM_SIZE - PACKET_HEADER_LEN - 5`）；`Connection::close` 对超长 reason 返回 `io::ErrorKind::InvalidInput` 且保持连接打开可重试（已关闭连接重复调用仍幂等 `Ok`）；`ConnectionActor::send_close_packet` 发送失败向调用方传播 `io::Error`。新增 `tests/repro_close_reason.rs` 回归。
- **兼容性**：除新增公开常量外，公开 API 与线格式保持 100% 向后兼容；常规 reason（≤ 9195 字节）与已关闭连接幂等语义不变。`EndpointConfig::validate()` 错误文案与 `Debug` 输出属于可观察的文本变化。

## 2. 环境、验证与构建溯源

### 2.1 Debian 13 回归验证

- `cargo fmt --all -- --check` 通过。
- `cargo clippy --locked --all-targets -- -D warnings` 与 `cargo clippy --locked --all-features --all-targets -- -D warnings` 通过。
- `RUSTDOCFLAGS="-D warnings" cargo doc --locked --no-deps --all-features` 通过。
- `cargo test --locked`：37 suites，**232 passed，0 failed**；`cargo test --locked --all-features`：45 suites，**358 passed，0 failed**（含 7 doctest + 2 compile-fail）。
- 0.1.2026121809 阶段执行了 21 个 feature 组合矩阵：20 个组合一次通过，`client,server,spate,kcp` 首次执行遇到 Cargo 测试二进制 `could not execute process ... (never executed): No such file or directory` 的偶发错误，单独重跑该组合通过（42 suites，302 passed）。0.1.2026121818 按用户指示未重跑 21 组合矩阵，也未重跑覆盖率。
- 宿主机 macOS 按约束不执行 `cargo test`；`SKIP=test,betterleaks prek run --all-files` 通过。

### 2.2 基准环境与哈希

| 项目 | 值 |
|---|---|
| 工具链 | `rustc 1.100.1 (20ddd0171 2026-11-25)`，LLVM 23.1.5，host `aarch64-unknown-linux-gnu` |
| OS / 内核 / 架构 | Debian GNU/Linux 13 (trixie) 13.6，`7.2.12-orbstack-00394-gbecdd6130068`，`aarch64` |
| CPU 配额 | `/sys/fs/cgroup/cpu.max = 200000 100000`（2 CPU 配额；`nproc` 报告 4 逻辑核） |
| 内存 | `3,125,616,640` 字节（`MemTotal 3052360 kB`，约 2.91 GiB） |
| 网络 / 内核参数 | 仅 loopback `lo` 根 qdisc；无带宽限制；无 host 网络；TCP `cubic`、SACK=1 |
| iproute2 | `tc utility, iproute2-6.15.0, libbpf 1.5.0` |
| 服务端二进制 | `target/release/bench_echo_server`，SHA-256 `da2175b1681ccf733e585d84239cd4bf8936ed410ed646e1b229abbe6a6e0b10` |
| benchmark 二进制 | `target/release/build/lynn_tcp/dcfb13313921cb9a/out/benchmark-dcfb13313921cb9a`，SHA-256 `d613afdd7589610e4e105d841c4b5094b96600faf75aefb9206046002a634f11` |
| Cargo.lock SHA-256（采样时） | `80678a8e34701dd42363841f89f40628f435068fb19b2064e146328beb94831d` |
| 源码摘要（`src/**/*.rs` + `Cargo.toml` + `Cargo.lock`，采样时） | `da92c517345208026ae580f767be0daa4bdbc0d80ca05149679be5467bb2576d` |
| 原始数据 SHA-256 | `1f79baad7d13c3ba443b8bfc6ffc182853be390ddbf062515552d10fc8638dda` |
| 采样源码 | `29a4e28980f15b989179b5584dd95ab217b65213`（v2.7.1）+ 升级补丁；`crate_version=2.7.1` |

采样时 Cargo.lock 的 `80678a8e…` 是版本号 bump 之前的值；发布提交 bump 后 Cargo.lock 哈希会变化。基准二进制路径在宿主机实际为 `target` 指向的缓存目录，表中省略前缀。

## 3. 132 轮总览与失败轮次

- 固定条件：`--rounds 2 --warmup 2 --duration 5 --timeout 60`；11 个场景 × 2 并发（前 9 个 clients 1/32、payload 128 B；后 2 个 clients 1/16、payload 4096 B）× 2 轮 × 3 传输 = 132 轮。`kcp` 为 `KcpConfig::default()` 的 fast 模式，`spate` 为 `SpateConfig::default()`。
- 结果：115 valid / 17 invalid；按传输：TCP 31 valid / 13 invalid（缺失 53），KCP 42 / 2（缺失 2），Spate 42 / 2（缺失 4）。全部 invalid 为 `exit_code=1` 的 `receive_timeout`，`timed_out=0`、`missing_output=0`，`server_stop_succeeded=true` 132/132。总耗时 1,029.796 s，最大单轮 16.837 s（`loss30-tcp-r1-c32`）；loadavg 最大 2.146、最小 0.461。
- qdisc：Sent 9,943,080 包，dropped 799,166，overlimits 0，requeues 12,455；每轮 `finally` 清理后 `qdisc_after_cleanup` 均为 noqueue，最终 `tc qdisc show dev lo` 为 `qdisc noqueue 0: root refcnt 2`。
- 上一基线（`0.1.2026121723` + `kcp-ovo 0.8.0`）：114 valid / 18 invalid（TCP 12 / KCP 3 / Spate 3），请求 3,726,875 / 响应 3,726,810，缺失 65；qdisc Sent 8,820,740 / dropped 562,080 / requeues 11,526；最大单轮 22.974 s。

### 3.1 全部 17 轮无效记录

| 轮次 | 请求 | 响应 | 缺失 | 用时 (s) |
|---|---:|---:|---:|---:|
| loss10-tcp-r1-c32 | 2809 | 2804 | 5 | 9.602 |
| loss10-tcp-r2-c32 | 2766 | 2761 | 5 | 9.561 |
| loss20-tcp-r1-c32 | 783 | 772 | 11 | 13.665 |
| loss20-tcp-r2-c1 | 3 | 2 | 1 | 12.638 |
| loss20-tcp-r2-c32 | 914 | 909 | 5 | 13.800 |
| loss30-kcp-r1-c1 | 108 | 107 | 1 | 10.385 |
| loss30-kcp-r2-c32 | 3940 | 3939 | 1 | 10.148 |
| loss30-spate-r1-c32 | 23279 | 23277 | 2 | 7.640 |
| loss30-spate-r2-c32 | 24042 | 24040 | 2 | 7.586 |
| loss30-tcp-r1-c1 | 17 | 16 | 1 | 12.636 |
| loss30-tcp-r1-c32 | 260 | 246 | 14 | 16.837 |
| loss30-tcp-r2-c1 | 0 | 0 | 0 | 12.610 |
| loss30-tcp-r2-c32 | 325 | 319 | 6 | 15.840 |
| loss5_4k-tcp-r2-c16 | 3089 | 3088 | 1 | 8.546 |
| weaknet_jitter_loss5-tcp-r2-c32 | 2988 | 2987 | 1 | 8.567 |
| weaknet_reorder_dup_loss5-tcp-r1-c32 | 3153 | 3152 | 1 | 8.576 |
| weaknet_reorder_dup_loss5-tcp-r2-c32 | 3145 | 3143 | 2 | 8.570 |

全部逐轮明细（含 `qdisc`、`latency`、`loadavg_after`、命令与 stdout/stderr）见 [v2.7.1-arm64-tcp-kcp-spate-0.1.2026121818-study.json](benchmark/v2.7.1-arm64-tcp-kcp-spate-0.1.2026121818-study.json)。

## 4. Spate 版本升级对比（0.1.2026121723 → 0.1.2026121818）

下表为同条件两轮均值；`缺失` 是 1818 两轮 `requests - responses` 之和。`Spate/KCP` 用同轮 KCP fast 吞吐归一化。

| 场景 | 并发 | 1723 RPS | 1818 RPS | 变化 | 1723 p50/p99 ms | 1818 p50/p99 ms | Spate/KCP 1723→1818 | 1818 缺失（两轮） |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| clean | 1 | 472.9 | 652.5 | +38.0% | 0.421 / 12.850 | 0.377 / 6.912 | 0.72× → 0.89× | 0 |
| clean | 32 | 44,612.1 | 52,212.6 | +17.0% | 0.342 / 5.691 | 0.263 / 5.107 | 1.05× → 0.93× | 0 |
| delay20 | 1 | 35.5 | 37.7 | +6.2% | 26.233 / 68.566 | 25.601 / 52.102 | 0.95× → 0.93× | 0 |
| delay20 | 32 | 1,061.4 | 1,191.8 | +12.3% | 27.522 / 75.334 | 25.355 / 58.121 | 0.95× → 0.93× | 0 |
| loss1 | 1 | 354.5 | 397.5 | +12.1% | 1.306 / 17.418 | 1.161 / 19.413 | 0.99× → 0.87× | 0 |
| loss1 | 32 | 38,907.0 | 41,276.7 | +6.1% | 0.359 / 6.257 | 0.308 / 5.525 | 1.93× → 1.86× | 0 |
| loss5 | 1 | 269.9 | 278.1 | +3.0% | 2.518 / 18.972 | 2.599 / 19.215 | 1.58× → 1.55× | 0 |
| loss5 | 32 | 16,391.2 | 17,631.5 | +7.6% | 0.419 / 14.978 | 0.364 / 14.627 | 2.77× → 2.88× | 0 |
| loss10 | 1 | 221.0 | 252.4 | +14.2% | 3.225 / 25.967 | 3.004 / 21.157 | 2.32× → 2.62× | 0 |
| loss10 | 32 | 9,969.7 | 10,125.9 | +1.6% | 0.897 / 23.299 | 0.793 / 23.836 | 3.16× → 3.17× | 0 |
| loss20 | 1 | 171.2 | 218.1 | +27.4% | 3.803 / 37.939 | 3.516 / 24.325 | 3.74× → 4.42× | 0 |
| loss20 | 32 | 4,813.5 | 6,588.1 | +36.9% | 2.844 / 49.569 | 2.032 / 35.305 | 3.37× → 4.65× | 0 |
| loss30 | 1 | 76.5 | 144.3 | +88.6% | 5.830 / 71.461 | 4.215 / 33.431 | 3.66× → 6.77× | 0 |
| loss30 | 32 | 2,094.7 | 4,731.7 | +125.9% | 5.389 / 142.025 | 3.754 / 38.572 | 2.71× → 5.96× | 4 |
| weaknet_jitter_loss5 | 1 | 27.5 | 29.2 | +6.2% | 28.630 / 128.339 | 27.493 / 114.615 | 0.82× → 0.85× | 0 |
| weaknet_jitter_loss5 | 32 | 860.2 | 900.7 | +4.7% | 27.319 / 148.005 | 27.068 / 135.351 | 0.81× → 0.86× | 0 |
| weaknet_reorder_dup_loss5 | 1 | 29.3 | 18.2 | -37.9% | 27.064 / 82.315 | 33.456 / 321.231 | 0.82× → 0.51× | 0 |
| weaknet_reorder_dup_loss5 | 32 | 894.3 | 951.2 | +6.4% | 26.672 / 139.958 | 25.629 / 133.029 | 0.81× → 0.84× | 0 |
| clean_4k | 1 | 434.2 | 452.0 | +4.1% | 0.674 / 12.930 | 0.595 / 13.448 | 1.00× → 0.98× | 0 |
| clean_4k | 16 | 19,052.5 | 19,713.7 | +3.5% | 0.276 / 5.694 | 0.263 / 6.127 | 0.99× → 0.93× | 0 |
| loss5_4k | 1 | 190.0 | 187.2 | -1.5% | 3.259 / 29.328 | 3.345 / 30.819 | 2.08× → 2.13× | 0 |
| loss5_4k | 16 | 3,347.7 | 3,364.3 | +0.5% | 2.203 / 31.043 | 2.107 / 31.474 | 2.07× → 2.10× | 0 |

补充说明：

- `loss30` 32 并发 Spate 两轮均 invalid（各缺失 2），上表吞吐为两轮原始吞吐均值（含 invalid 轮，未剔除失败轮次）。该场景 4 轮 Spate 中 2 轮无效，不能据此宣称可靠覆盖 30% 丢包；上一基线同样为 2 轮 invalid。
- `weaknet_reorder_dup_loss5` 1 并发两轮均为 valid、0 缺失，但吞吐差异大（27.2 / 9.2 RPS），单点退化不代表稳定趋势；32 并发两轮为 951.2 RPS（+6.4%）。
- 高丢包吞吐提升伴随更高的重传与 qdisc dropped；本页不把吞吐提升解读为带宽成本或公网公平性优势。
- 本页只比较 Spate；KCP 0.11.0 与 0.8.0 的同条件 22 格汇总见 [kcp-v0.11.0-validation.md](kcp-v0.11.0-validation.md)。

## 5. 适用边界与未验证项

- 仅覆盖 OrbStack Debian 13 aarch64、2 CPU 配额、`lo` 上单根 `tc netem`（随机丢包、固定延迟、抖动/乱序/重复）与固定 128 B / 4096 B echo 负载；不覆盖公网、真实 NAT、带宽受限瓶颈、突发/相关丢包、长时稳定性、内存/CPU 热点、不同 payload/并发/流水线模型、Windows/macOS 或统计显著性。
- 本轮 `kcp-ovo 0.11.0` 与 `spate-udp 0.1.2026121818` 同轮升级，所有版本对比都包含两个变量的组合效应，未做单独归因实验。
- 最终 `0.1.2026121818` 按用户指示未重跑 21 个 feature 组合矩阵，也未重跑覆盖率；`0.1.2026121809` 阶段曾完成 21 个组合（其中一次偶发 Cargo 测试二进制未执行，单独重跑通过）。
- `EndpointConfig::validate()` 错误文案合并与 `Debug` 输出变化只影响文本；`Connection::close` 的超长 reason 校验是上游新增行为，适配层不使用该 API。
