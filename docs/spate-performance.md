# TCP、KCP fast 与 Spate 弱网丢包对照（Debian 13 / tc netem）

日期：2026-12-16。本页使用同一组 release 二进制，在 OrbStack Debian 13 aarch64 隔离 VM 的 loopback 上通过真实包级 `tc netem` 比较 TCP、KCP fast 与 Spate。配置、原生限制与安全边界见 [spate.md](spate.md) 与 [kcp.md](kcp.md)；本页只记录指定环境、负载和注入条件下的测量，不构成公网、带宽瓶颈、突发相关丢包、长期稳定性或生产 SLA 承诺。

## 结论摘要

- 纯回环无 netem：TCP 吞吐最高；KCP fast 与 Spate 接近。128 B、32 并发中位吞吐分别为 TCP 的 0.58×/0.60×，Spate 为 KCP 的 1.02×；4 KiB、16 并发分别为 0.38×/0.40×，Spate 为 KCP 的 1.03×。
- 固定约 20 ms RTT 无主动丢包：TCP 与 KCP 接近（0.98–0.99× TCP），Spate 约 0.90–0.91× TCP；Spate p99 略高（32 并发中位 75.888 ms，TCP 46.342 ms、KCP 45.461 ms）。
- 未额外注入延迟的独立随机丢包 1%/5%/10%：Spate 吞吐高于 KCP 与 TCP。32 并发 Spate 分别为 TCP 的 7.02×/12.80×/10.93×、KCP 的 1.85×/2.60×/2.02×，p99 低于 KCP 与 TCP；4 KiB、5% 丢包、16 并发 Spate 为 TCP 的 5.14×、KCP 的 2.03×，Spate 两轮有效而 TCP 第 1 轮缺失 1 个响应。
- 高丢包 20%：KCP 与 Spate 均远高于 TCP。1 并发 Spate 中位吞吐约为 KCP 的 1.31×；32 并发约 1.07×，但 Spate p50/p99 更高且第 2 轮缺失 1 个响应，KCP 两轮均有效；TCP 1 并发第 1 轮仅 3 个响应，32 并发两轮均不完整。
- 极端 30% 丢包：32 并发 KCP 明显优于 Spate（Spate 中位吞吐 0.57× KCP，p99 667–805 ms 对 KCP 261–269 ms；KCP 1 轮缺失 1 个响应，Spate 两轮分别缺失 5/8 个）；1 并发 Spate 为 KCP 的 0.89×，两者两轮均有效；TCP 1/32 并发轮次均不完整。
- 带 10 ms 单程延迟的 5% 丢包弱网（抖动或 reorder/duplicate）：KCP > Spate > TCP。32 并发 KCP 吞吐约为 Spate 的 1.19×（jitter）和 1.26×（reorder）；Spate 仍为 TCP 的 1.42×/1.39×且两轮均有效；TCP 在 jitter 第 2 轮缺失 1 个响应。
- 全部 132 轮均在 60 s 硬超时内结束（`timed_out=false`），无服务端停止失败；15 轮 `exit_code=1` 均因客户端 `receive_timeout` 导致窗口不完整（TCP 11、KCP 1、Spate 3）。所有失败/部分轮次与 qdisc 统计原样保留，未抹平缺失。

## 1. 环境与构建溯源

| 项目 | 值 |
|---|---|
| 源码提交 | `963f20c72500934d14e20e28e7639429e0bb68cd`（`feat/spate-udp`，在 `v2.6.0` 之上集成 Spate；本阶段仅新增脚本、原始数据与文档） |
| 包版本 | `lynn_tcp 2.6.0`（未升级版本、未生成 `docs/update_logs/`） |
| Rust | `rustc 1.100.1 (20ddd0171 2026-11-25)`，LLVM 23.1.5，host `aarch64-unknown-linux-gnu` |
| OS / 内核 / 架构 | Debian GNU/Linux 13 (trixie) 13.6，`7.2.12-orbstack-00394-gbecdd6130068`，`aarch64` |
| CPU 配额 | `/sys/fs/cgroup/cpu.max = 200000 100000`（2 CPU 配额；`nproc` 报告 4 逻辑核） |
| 内存 | `3,125,616,640` 字节（`MemTotal 3052360 kB`，约 2.91 GiB） |
| 网络 / 内核参数 | 仅 loopback `lo` 根 qdisc；无带宽限制；无 host 网络；TCP `cubic`、SACK=1 |
| iproute2 | `tc utility, iproute2-6.15.0, libbpf 1.5.0` |
| 服务端二进制 | `/var/tmp/lynn-spate-bench-target/release/bench_echo_server`，SHA-256 `4fdc58c3d0511b11bcad92dad76e60cec4b48a353d4c6d9f002e471f303acbc3` |
| benchmark 二进制 | `/var/tmp/lynn-spate-bench-target/release/build/lynn_tcp/49366e11ff597c74/out/benchmark-49366e11ff597c74`，SHA-256 `d2f1c653d122e94a22ae714585c7f171c5be4d2a2d3b316e82ad38ccc8f47ef7` |
| Cargo.lock SHA-256 | `173d13f65a51938b9ddb5e49c7ef968c8dcd890a1673417b6c252d0eadbe794d` |
| 源码摘要（`src/**/*.rs` + `Cargo.toml` + `Cargo.lock`） | `378f3751f45fb59cb72d18ea317efc2e47ff28b636f6076f994ca89ee815bec5` |
| 原始数据 SHA-256 | `e91f1e64e11d3b57d2008da1832a22f3ae190504d0a92b3fc3bf7d85208dd21a`（`docs/benchmark/v2.6.0-arm64-tcp-kcp-spate-study.json`，本页未修改该文件） |

工具源哈希（与原始 JSON `meta.tool_sources_sha256` 一致）：`benches/spate_compare.py` `746d388230e5802f7fb5dbdc5f9fb5d4ed8066259292a7050c570aafd46bc131`，`benches/benchmark.rs` `58433efb3a009c155ce76eb6b9d175e138bb4bf7e0e805a574a3b6c4a3d3f025`，`benches/support/model1.rs` `d42e360735ad115d69e42e513b242ced56a4bd93a33cfcdf455697719752519a`，`src/bin/bench_echo_server.rs` `49e6291505f52253f62da1102089e7f7e0200f9fc6f3008721c1429722f28deb`。

所有 release 构建在测量前完成，测量期间没有并行构建或测试：

```sh
cargo build --locked --release --features "client,server,kcp,spate" --bin bench_echo_server
cargo bench --locked --no-run --features "client,server,kcp,spate" --bench benchmark
```

Cargo 1.100 将本次 bench 可执行文件放在 `release/build/lynn_tcp/<hash>/out/benchmark-<hash>`，实际路径已记录在原始 JSON。该 VM 共享宿主且只有 2 CPU 配额，记录到的 1 分钟 load average（`loadavg_after`）范围为 0.415–2.390；与历史 KCP 研究（4 逻辑核容器、非 clean 场景普遍叠加 10 ms delay）相比环境与矩阵不同，**不能直接比较绝对数值**。

## 2. 方法、netem 语义与计量口径

### 2.1 负载与配对顺序

- `benches/benchmark.rs` model 1（每客户端一个在途请求，ping-pong），warmup 2 s，测量 5 s，尾部接收 500 ms。
- 128 B：并发 1、32；4096 B：并发 1、16。共 11 场景 × 每场景 2 并发 × 2 轮 × 3 传输 = **132 轮**。
- 每轮由 benchmark harness 启动全新的独立 `bench_echo_server` 进程（4 个 Tokio worker），不使用日志订阅者，不设置 `LYNN_BENCH_LOGS`；`LYNN_BENCH_TRANSPORT` 分别为 `tcp`、`kcp`（`LYNN_BENCH_KCP_MODE=fast`）、`spate`，KCP/Spate 均使用默认配置（`KcpConfig::default()` 自定义 fast、`SpateConfig::default()`）。
- 顺序：场景 → 并发 → 轮次 1/2 → 传输（TCP → KCP → Spate）；每个场景/并发/轮次的三种传输相邻串行配对。实际执行按场景分 11 次 VM 调用（`--max-runs 12 --resume`），每次运行前后均清理 `lo` qdisc；所有测量串行，无并发构建。
- 每轮硬超时 60 s；超时会终止 benchmark 进程组（含其服务端子进程）、记录 `exit_code=124` 与 `timed_out=true` 并继续后续轮次。本次 132 轮均未触发超时（最大 `elapsed_secs=19.852`）。

### 2.2 场景与实际 netem 命令

所有非 clean 场景在 `lo` 上添加单一根 qdisc：`sudo /usr/sbin/tc qdisc add dev lo root netem limit 10000 <参数>`；每轮开始前执行 `tc qdisc del dev lo root`，运行结束后读取 `tc -s qdisc show dev lo`，并在 `finally` 中再次删除。clean 场景删除 qdisc 后运行，qdisc 显示 `noqueue`。

| 场景 | 实际 netem 参数（前缀 `limit 10000`） | payload | 并发 | 说明 |
|---|---|---:|---:|---|
| `clean` | 无 | 128 B | 1, 32 | 无 netem |
| `delay20` | `delay 10ms` | 128 B | 1, 32 | `lo` 每方向 10 ms，名义 RTT 约 20 ms |
| `loss1` | `loss 1% seed 42` | 128 B | 1, 32 | 每包随机丢包 1% |
| `loss5` | `loss 5% seed 42` | 128 B | 1, 32 | 每包随机丢包 5% |
| `loss10` | `loss 10% seed 42` | 128 B | 1, 32 | 每包随机丢包 10% |
| `loss20` | `loss 20% seed 42` | 128 B | 1, 32 | 每包随机丢包 20% |
| `loss30` | `loss 30% seed 42` | 128 B | 1, 32 | 每包随机丢包 30% |
| `weaknet_jitter_loss5` | `delay 10ms 3ms loss 5% seed 42` | 128 B | 1, 32 | 10 ms 延迟 + 3 ms 抖动 + 5% 丢包 |
| `weaknet_reorder_dup_loss5` | `delay 10ms 2ms reorder 25% 50% duplicate 2% loss 5% seed 42` | 128 B | 1, 32 | 延迟/抖动 + 25%/50% 重排 + 2% 重复 + 5% 丢包 |
| `clean_4k` | 无 | 4096 B | 1, 16 | 无 netem |
| `loss5_4k` | `loss 5% seed 42` | 4096 B | 1, 16 | 每包随机丢包 5% |

**`lo` 双向语义：** `lo` 根 qdisc 对每个从 `lo` 发出的数据包生效，而请求、响应、TCP ACK、KCP/Spate 的 ACK/控制包都经过 `lo`，因此 `delay 10ms` 使请求和响应各增加 10 ms（名义 RTT 约 20 ms），`loss 5%` 对两个方向的每个包分别按 5% 概率丢弃，并非每个往返只丢 5%。相同 seed 不保证不同协议丢失相同的业务请求，因为三者的包数、包大小、ACK 与重传模式不同。历史 KCP 研究（`docs/benchmark/v2.3.0-*.json`、`v2.4.0-*.json`）在 loss 场景也叠加了 `delay 10ms`；本矩阵按任务书把 loss1–loss30 设为无额外延迟的丢包，仅 weaknet 场景叠加延迟/抖动/重排，故两套绝对数值不可直接对比。

### 2.3 计量、判定与清理

- 请求在本地入队成功后独立计数，按发送开始时间归属测量窗口；响应独立计数并逐字节校验长度与内容（echo 期望全为 `a`）。分位数只包含收到的响应；尾部 500 ms 等待不是严格墙钟截止，缺失回复在有限窗口内未观察到，不能据此认定协议永久丢失。
- 单轮判定 `valid=true` 需要：`exit_code=0`、`timed_out=false`、benchmark `success=true`、`requests == responses > 0`、全部客户端 `window_complete` 且各自请求=响应、`server_stop_succeeded=true`。任一不满足仍保留该轮全部输出与退出码，不填充、不删除。
- 每轮 qdisc 统计在 benchmark 进程结束后、删除 qdisc 前采集；包含建连、预热、测量及 ACK/重传流量，不是测量期业务丢包率。所有非 clean 轮次均观察到真实 netem qdisc 与包计数/丢包（`loss` 场景 dropped > 0），`delay20` dropped=0；`overlimits` 全为 0，`requeues` 仅在 reorder/duplicate 场景非零。
- 每轮 `finally` 清理后验证 `qdisc noqueue 0: root refcnt 2`；全部 132 轮 `qdisc_after_cleanup` 均为 noqueue，最终 `tc qdisc show dev lo` 为 `qdisc noqueue 0: root refcnt 2`，无残留 netem，无残留 `bench_echo_server` 进程。
- 汇总：132 轮中 **117 valid / 15 invalid**（全部 `exit_code=1`、`timed_out=false`，原因均为客户端 `receive_timeout`）；独立请求 **4,331,238**、响应 **4,331,185**、差值 **53**（TCP 38、KCP 1、Spate 14）；全部 `server_stop_succeeded=true`。qdisc 累计 `Sent` 8,607,800 包、`dropped` 355,657 包（含建连/预热/重传/ACK，不等于测量期丢包）。

## 3. 复跑入口

```sh
# 仅在隔离 Linux VM 内执行；以下构建在测量前完成
export PATH="$HOME/.cargo/bin:$PATH:/usr/sbin:/sbin"
export RUSTUP_TOOLCHAIN=1.100.1
export CARGO_TARGET_DIR=/var/tmp/lynn-spate-bench-target
cargo build --locked --release --features "client,server,kcp,spate" --bin bench_echo_server
cargo bench --locked --no-run --features "client,server,kcp,spate" --bench benchmark

# 从 cargo bench --no-run 输出取得 benchmark 可执行文件路径；示例使用本次路径
python3 benches/spate_compare.py \
  --benchmark /var/tmp/lynn-spate-bench-target/release/build/lynn_tcp/49366e11ff597c74/out/benchmark-49366e11ff597c74 \
  --server /var/tmp/lynn-spate-bench-target/release/bench_echo_server \
  --output /var/tmp/spate-study.json \
  --revision 963f20c72500934d14e20e28e7639429e0bb68cd \
  --rounds 2 --warmup 2 --duration 5 --timeout 60
```

脚本拒绝在非 Linux 环境运行，要求预构建二进制存在、输出文件不存在（续跑用 `--resume`，需提交与二进制哈希一致）；每次运行在 `try/finally` 中清理 `lo` qdisc，按轮写入结构化 JSON 与 sidecar manifest（`<output 同名>.manifest.json`），并保留超时/非零退出/缺失输出。实际执行使用 `--max-runs 12 --resume` 按场景分 11 次完成；单次完整复跑可省略这两个参数。手工确认清理：

```sh
sudo /usr/sbin/tc qdisc del dev lo root 2>/dev/null || true
sudo /usr/sbin/tc qdisc show dev lo   # 期望仅 qdisc noqueue 0: root refcnt 2
```

原始数据见 [v2.6.0-arm64-tcp-kcp-spate-study.json](benchmark/v2.6.0-arm64-tcp-kcp-spate-study.json)，包含逐轮命令、`netem_args`/`netem_command`、时间戳、`exit_code`、`timed_out`、完整 stdout/stderr、`qdisc`/`qdisc_after_cleanup`、`loadavg_after`、原始 benchmark JSON（含每个客户端 `client_outcomes`）与全部 132 轮。

## 4. 实测数据

### 4.1 场景 × 并发摘要（两轮中位数）

`*` 表示该传输两轮中至少一轮 `valid=false`（存在 `receive_timeout` 缺失回复），其数值来自部分/不完整轮次，仅供参考；`—` 表示没有收到响应（无法计算分位数）。相对倍率基于两轮中位 RPS；`p50/p99` 为两轮中位数，不是合并 RTT 的分位数。

| 场景 | 并发 | TCP RPS | KCP RPS | Spate RPS | KCP/TCP | Spate/TCP | Spate/KCP | TCP p50/p99 ms | KCP p50/p99 ms | Spate p50/p99 ms |
|---|---:|---:|---:|---:|---:|---:|---:|---|---|---|
| clean | 1 | 1,381.2 | 665.3 | 533.2 | 0.48× | 0.39× | 0.80× | 0.067/7.342 | 0.242/9.948 | 0.292/11.110 |
| clean | 32 | 95,331.1 | 55,708.7 | 56,974.2 | 0.58× | 0.60× | 1.02× | 0.143/4.564 | 0.281/6.006 | 0.285/5.251 |
| delay20 | 1 | 39.5 | 38.7 | 35.5 | 0.98× | 0.90× | 0.92× | 24.286/35.215 | 24.652/40.533 | 26.480/60.789 |
| delay20 | 32 | 1,202.7 | 1,189.7 | 1,095.5 | 0.99× | 0.91× | 0.92× | 25.056/46.342 | 25.643/45.461 | 26.736/75.888 |
| loss1 | 1 | 259.5 | 426.0 | 444.5 | 1.64× | 1.71× | 1.04× | 0.080/204.077 | 0.352/35.444 | 0.585/12.909 |
| loss1 | 32 | 6,504.0 | 24,685.9 | 45,636.5 | 3.80× | 7.02× | 1.85× | 0.141/208.506 | 0.213/35.564 | 0.283/7.258 |
| loss5 | 1 | 52.0 | 168.3 | 248.7 | 3.24× | 4.78× | 1.48× | 0.246/217.074 | 1.079/47.672 | 2.492/30.945 |
| loss5 | 32 | 1,275.2 | 6,270.9 | 16,317.4 | 4.92× | 12.80× | 2.60× | 0.226/282.019 | 0.365/47.267 | 0.395/16.179 |
| loss10 | 1 | 18.7 | 93.3 | 145.3 | 4.99× | 7.77× | 1.56× | 2.200/461.459 | 2.463/87.155 | 4.571/47.850 |
| loss10 | 32 | 573.8* | 3,104.0 | 6,272.5 | 5.41× | 10.93× | 2.02× | 0.571/497.346* | 0.883/90.017 | 1.778/39.956 |
| loss20 | 1 | 3.0* | 47.8 | 62.4 | 15.93× | 20.80× | 1.31× | 596.543/881.675* | 4.547/124.892 | 8.264/93.627 |
| loss20 | 32 | 174.4* | 1,417.4 | 1,512.3* | 8.13× | 8.67× | 1.07× | 3.060/1,300.595* | 3.546/166.314 | 9.584/175.781* |
| loss30 | 1 | 1.7* | 21.6 | 19.2 | 12.71× | 11.29× | 0.89× | 210.953/718.464* | 11.381/278.704 | 20.888/497.050 |
| loss30 | 32 | 57.3* | 799.3* | 459.4* | 13.95× | 8.02× | 0.57× | 24.797/2,429.461* | 31.015/265.086* | 23.746/735.905* |
| weaknet_jitter_loss5 | 1 | 21.6 | 33.9 | 27.4 | 1.57× | 1.27× | 0.81× | 26.096/274.834 | 25.816/76.778 | 28.120/102.960 |
| weaknet_jitter_loss5 | 32 | 624.9* | 1,051.4 | 884.9 | 1.68× | 1.42× | 0.84× | 24.548/345.967* | 25.499/86.438 | 27.211/140.531 |
| weaknet_reorder_dup_loss5 | 1 | 21.1 | 35.1 | 29.7 | 1.66× | 1.41× | 0.85× | 25.330/312.654 | 25.068/81.868 | 27.066/96.996 |
| weaknet_reorder_dup_loss5 | 32 | 630.0 | 1,101.1 | 876.6 | 1.75× | 1.39× | 0.80× | 24.103/328.917 | 24.645/88.919 | 26.133/157.591 |
| clean_4k | 1 | 1,092.7 | 413.7 | 453.1 | 0.38× | 0.41× | 1.10× | 0.105/8.259 | 1.296/10.946 | 0.671/12.521 |
| clean_4k | 16 | 49,889.5 | 19,201.2 | 19,802.8 | 0.38× | 0.40× | 1.03× | 0.112/4.693 | 0.377/5.239 | 0.298/5.514 |
| loss5_4k | 1 | 52.6 | 89.9 | 168.9 | 1.71× | 3.21× | 1.88× | 0.446/216.854 | 3.445/83.915 | 3.643/34.855 |
| loss5_4k | 16 | 616.2* | 1,562.7 | 3,169.9 | 2.54× | 5.14× | 2.03× | 0.316/348.267* | 1.916/82.391 | 2.271/35.993 |

### 4.2 全部逐轮数据（r1 / r2）

每行对应一个场景、并发度、传输；`req/resp` 为独立计数，退出码后的 `*` 表示该轮 `valid=false`；相对 TCP 倍率后的 `*` 表示该传输存在不完整轮次。qdisc dropped 为 `tc -s qdisc` 统计（包含建连/预热/测量/ACK，clean 场景无 netem 时为 0）。

| 场景 | 并发 | 传输 | RPS r1 / r2（中位） | p50 ms r1 / r2 | p99 ms r1 / r2 | req/resp r1 / r2 | 退出码 r1 / r2 | qdisc dropped r1 / r2 | 相对 TCP 倍率 |
|---|---:|---|---:|---|---|---|---|---|---:|
| clean（无 netem） | 1 | tcp | 1,478.2 / 1,284.2（1,381.2） | 0.066 / 0.067 | 6.893 / 7.791 | 7391/7391 / 6421/6421 | 0 / 0 | 0 / 0 | 1.00× |
| clean（无 netem） | 1 | kcp | 679.8 / 650.8（665.3） | 0.234 / 0.250 | 9.803 / 10.094 | 3399/3399 / 3254/3254 | 0 / 0 | 0 / 0 | 0.48× |
| clean（无 netem） | 1 | spate | 527.0 / 539.4（533.2） | 0.313 / 0.272 | 10.661 / 11.558 | 2635/2635 / 2697/2697 | 0 / 0 | 0 / 0 | 0.39× |
| clean（无 netem） | 32 | tcp | 97,867.0 / 92,795.2（95,331.1） | 0.144 / 0.143 | 4.559 / 4.569 | 489335/489335 / 463976/463976 | 0 / 0 | 0 / 0 | 1.00× |
| clean（无 netem） | 32 | kcp | 56,016.8 / 55,400.6（55,708.7） | 0.281 / 0.280 | 5.801 / 6.211 | 280084/280084 / 277003/277003 | 0 / 0 | 0 / 0 | 0.58× |
| clean（无 netem） | 32 | spate | 56,511.8 / 57,436.6（56,974.2） | 0.289 / 0.282 | 5.128 / 5.374 | 282559/282559 / 287183/287183 | 0 / 0 | 0 / 0 | 0.60× |
| delay20（10ms 单程/约20ms RTT） | 1 | tcp | 39.2 / 39.8（39.5） | 24.315 / 24.257 | 35.248 / 35.182 | 196/196 / 199/199 | 0 / 0 | 0 / 0 | 1.00× |
| delay20（10ms 单程/约20ms RTT） | 1 | kcp | 38.4 / 39.0（38.7） | 24.828 / 24.477 | 42.275 / 38.791 | 192/192 / 195/195 | 0 / 0 | 0 / 0 | 0.98× |
| delay20（10ms 单程/约20ms RTT） | 1 | spate | 36.4 / 34.6（35.5） | 25.933 / 27.028 | 55.729 / 65.850 | 182/182 / 173/173 | 0 / 0 | 0 / 0 | 0.90× |
| delay20（10ms 单程/约20ms RTT） | 32 | tcp | 1,215.8 / 1,189.6（1,202.7） | 25.166 / 24.946 | 39.130 / 53.554 | 6079/6079 / 5948/5948 | 0 / 0 | 0 / 0 | 1.00× |
| delay20（10ms 单程/约20ms RTT） | 32 | kcp | 1,205.6 / 1,173.8（1,189.7） | 25.213 / 26.073 | 44.958 / 45.964 | 6028/6028 / 5869/5869 | 0 / 0 | 0 / 0 | 0.99× |
| delay20（10ms 单程/约20ms RTT） | 32 | spate | 1,086.4 / 1,104.6（1,095.5） | 26.432 / 27.039 | 85.391 / 66.386 | 5432/5432 / 5523/5523 | 0 / 0 | 0 / 0 | 0.91× |
| loss1（丢包 1%） | 1 | tcp | 268.6 / 250.4（259.5） | 0.070 / 0.090 | 204.722 / 203.432 | 1343/1343 / 1252/1252 | 0 / 0 | 29 / 28 | 1.00× |
| loss1（丢包 1%） | 1 | kcp | 433.6 / 418.4（426.0） | 0.249 / 0.455 | 34.717 / 36.171 | 2168/2168 / 2092/2092 | 0 / 0 | 178 / 176 | 1.64× |
| loss1（丢包 1%） | 1 | spate | 422.6 / 466.4（444.5） | 0.579 / 0.590 | 12.938 / 12.880 | 2113/2113 / 2332/2332 | 0 / 0 | 131 / 143 | 1.71× |
| loss1（丢包 1%） | 32 | tcp | 6,385.0 / 6,623.0（6,504.0） | 0.154 / 0.128 | 208.909 / 208.103 | 31925/31925 / 33115/33115 | 0 / 0 | 889 / 920 | 1.00× |
| loss1（丢包 1%） | 32 | kcp | 21,966.6 / 27,405.2（24,685.9） | 0.244 / 0.182 | 35.869 / 35.260 | 109833/109833 / 137026/137026 | 0 / 0 | 9758 / 10811 | 3.80× |
| loss1（丢包 1%） | 32 | spate | 46,898.8 / 44,374.2（45,636.5） | 0.279 / 0.288 | 6.800 / 7.717 | 234494/234494 / 221871/221871 | 0 / 0 | 13160 / 12975 | 7.02× |
| loss5（丢包 5%） | 1 | tcp | 51.6 / 52.4（52.0） | 0.264 / 0.229 | 216.459 / 217.689 | 258/258 / 262/262 | 0 / 0 | 31 / 31 | 1.00× |
| loss5（丢包 5%） | 1 | kcp | 169.4 / 167.2（168.3） | 0.958 / 1.200 | 47.893 / 47.450 | 847/847 / 836/836 | 0 / 0 | 363 / 359 | 3.24× |
| loss5（丢包 5%） | 1 | spate | 230.8 / 266.6（248.7） | 2.690 / 2.294 | 33.680 / 28.210 | 1154/1154 / 1333/1333 | 0 / 0 | 363 / 404 | 4.78× |
| loss5（丢包 5%） | 32 | tcp | 1,295.2 / 1,255.2（1,275.2） | 0.234 / 0.218 | 286.453 / 277.586 | 6476/6476 / 6276/6276 | 0 / 0 | 1095 / 1078 | 1.00× |
| loss5（丢包 5%） | 32 | kcp | 6,325.8 / 6,216.0（6,270.9） | 0.369 / 0.362 | 44.901 / 49.634 | 31629/31629 / 31080/31080 | 0 / 0 | 13762 / 13250 | 4.92× |
| loss5（丢包 5%） | 32 | spate | 17,400.6 / 15,234.2（16,317.4） | 0.365 / 0.426 | 15.200 / 17.158 | 87003/87003 / 76171/76171 | 0 / 0 | 26689 / 23052 | 12.80× |
| loss10（丢包 10%） | 1 | tcp | 18.4 / 19.0（18.7） | 1.635 / 2.765 | 430.044 / 492.875 | 92/92 / 95/95 | 0 / 0 | 30 / 31 | 1.00× |
| loss10（丢包 10%） | 1 | kcp | 94.6 / 92.0（93.3） | 2.563 / 2.363 | 85.768 / 88.542 | 473/473 / 460/460 | 0 / 0 | 368 / 370 | 4.99× |
| loss10（丢包 10%） | 1 | spate | 136.8 / 153.8（145.3） | 4.681 / 4.460 | 48.941 / 46.760 | 684/684 / 769/769 | 0 / 0 | 516 / 540 | 7.77× |
| loss10（丢包 10%） | 32 | tcp | 582.6 / 565.0（573.8） | 0.609 / 0.533 | 487.388 / 507.305 | 2914/2913 / 2827/2825 | 1* / 1* | 1114 / 1083 | 1.00×* |
| loss10（丢包 10%） | 32 | kcp | 3,024.4 / 3,183.6（3,104.0） | 0.953 / 0.814 | 91.400 / 88.634 | 15122/15122 / 15918/15918 | 0 / 0 | 13367 / 14049 | 5.41× |
| loss10（丢包 10%） | 32 | spate | 6,367.0 / 6,178.0（6,272.5） | 1.623 / 1.933 | 39.980 / 39.933 | 31835/31835 / 30890/30890 | 0 / 0 | 21558 / 21044 | 10.93× |
| loss20（丢包 20%） | 1 | tcp | 0.6 / 5.4（3.0） | 1,188.287 / 4.799 | 1,188.287 / 575.062 | 4/3 / 27/27 | 1* / 0 | 19 / 38 | 1.00×* |
| loss20（丢包 20%） | 1 | kcp | 46.4 / 49.2（47.8） | 4.895 / 4.200 | 128.456 / 121.328 | 232/232 / 246/246 | 0 / 0 | 421 / 421 | 15.93× |
| loss20（丢包 20%） | 1 | spate | 60.0 / 64.8（62.4） | 8.761 / 7.767 | 103.545 / 83.709 | 300/300 / 324/324 | 0 / 0 | 517 / 549 | 20.80× |
| loss20（丢包 20%） | 32 | tcp | 175.4 / 173.4（174.4） | 3.064 / 3.056 | 1,159.868 / 1,441.323 | 883/877 / 875/867 | 1* / 1* | 858 / 844 | 1.00×* |
| loss20（丢包 20%） | 32 | kcp | 1,406.4 / 1,428.4（1,417.4） | 3.693 / 3.398 | 165.868 / 166.760 | 7032/7032 / 7142/7142 | 0 / 0 | 13000 / 12987 | 8.13× |
| loss20（丢包 20%） | 32 | spate | 1,527.8 / 1,496.8（1,512.3） | 9.520 / 9.649 | 174.775 / 176.788 | 7639/7639 / 7485/7484 | 0 / 1* | 14532 / 14207 | 8.67×* |
| loss30（丢包 30%） | 1 | tcp | 0.0 / 3.4（1.7） | — / 210.953 | — / 718.464 | 1/0 / 18/17 | 1* / 1* | 23 / 43 | 1.00×* |
| loss30（丢包 30%） | 1 | kcp | 22.0 / 21.2（21.6） | 13.447 / 9.315 | 290.211 / 267.198 | 110/110 / 106/106 | 0 / 0 | 335 / 315 | 12.71× |
| loss30（丢包 30%） | 1 | spate | 22.0 / 16.4（19.2） | 22.955 / 18.821 | 198.549 / 795.552 | 110/110 / 82/82 | 0 / 0 | 346 / 295 | 11.29× |
| loss30（丢包 30%） | 32 | tcp | 53.8 / 60.8（57.3） | 42.003 / 7.590 | 2,234.687 / 2,624.236 | 281/269 / 308/304 | 1* / 1* | 640 / 666 | 1.00×* |
| loss30（丢包 30%） | 32 | kcp | 780.6 / 818.0（799.3） | 30.984 / 31.045 | 268.860 / 261.312 | 3904/3903 / 4090/4090 | 1* / 0 | 11450 / 11768 | 13.95×* |
| loss30（丢包 30%） | 32 | spate | 504.2 / 414.6（459.4） | 23.280 / 24.212 | 666.931 / 804.879 | 2526/2521 / 2081/2073 | 1* / 1* | 9914 / 8712 | 8.02×* |
| weaknet_jitter_loss5（delay 10ms 3ms + loss 5%） | 1 | tcp | 20.4 / 22.8（21.6） | 26.204 / 25.987 | 282.451 / 267.216 | 102/102 / 114/114 | 0 / 0 | 12 / 12 | 1.00× |
| weaknet_jitter_loss5（delay 10ms 3ms + loss 5%） | 1 | kcp | 34.4 / 33.4（33.9） | 25.629 / 26.003 | 74.843 / 78.712 | 172/172 / 167/167 | 0 / 0 | 54 / 52 | 1.57× |
| weaknet_jitter_loss5（delay 10ms 3ms + loss 5%） | 1 | spate | 27.6 / 27.2（27.4） | 28.233 / 28.006 | 83.025 / 122.895 | 138/138 / 136/136 | 0 / 0 | 45 / 33 | 1.27× |
| weaknet_jitter_loss5（delay 10ms 3ms + loss 5%） | 32 | tcp | 622.6 / 627.2（624.9） | 24.453 / 24.644 | 346.660 / 345.275 | 3113/3113 / 3137/3136 | 0 / 1* | 544 / 543 | 1.00×* |
| weaknet_jitter_loss5（delay 10ms 3ms + loss 5%） | 32 | kcp | 1,022.8 / 1,080.0（1,051.4） | 26.033 / 24.965 | 91.253 / 81.623 | 5114/5114 / 5400/5400 | 0 / 0 | 2215 / 2317 | 1.68× |
| weaknet_jitter_loss5（delay 10ms 3ms + loss 5%） | 32 | spate | 893.0 / 876.8（884.9） | 27.243 / 27.179 | 134.980 / 146.082 | 4465/4465 / 4384/4384 | 0 / 0 | 1360 / 1350 | 1.42× |
| weaknet_reorder_dup_loss5（delay 10ms 2ms + reorder 25% 50% + dup 2% + loss 5%） | 1 | tcp | 21.4 / 20.8（21.1） | 24.607 / 26.053 | 318.213 / 307.095 | 107/107 / 104/104 | 0 / 0 | 14 / 14 | 1.00× |
| weaknet_reorder_dup_loss5（delay 10ms 2ms + reorder 25% 50% + dup 2% + loss 5%） | 1 | kcp | 35.2 / 35.0（35.1） | 25.059 / 25.076 | 82.706 / 81.030 | 176/176 / 175/175 | 0 / 0 | 67 / 68 | 1.66× |
| weaknet_reorder_dup_loss5（delay 10ms 2ms + reorder 25% 50% + dup 2% + loss 5%） | 1 | spate | 29.0 / 30.4（29.7） | 26.896 / 27.235 | 111.816 / 82.176 | 145/145 / 152/152 | 0 / 0 | 35 / 45 | 1.41× |
| weaknet_reorder_dup_loss5（delay 10ms 2ms + reorder 25% 50% + dup 2% + loss 5%） | 32 | tcp | 631.6 / 628.4（630.0） | 24.133 / 24.073 | 324.031 / 333.803 | 3158/3158 / 3142/3142 | 0 / 0 | 608 / 588 | 1.00× |
| weaknet_reorder_dup_loss5（delay 10ms 2ms + reorder 25% 50% + dup 2% + loss 5%） | 32 | kcp | 1,111.4 / 1,090.8（1,101.1） | 24.453 / 24.837 | 88.509 / 89.329 | 5557/5557 / 5454/5454 | 0 / 0 | 2347 / 2358 | 1.75× |
| weaknet_reorder_dup_loss5（delay 10ms 2ms + reorder 25% 50% + dup 2% + loss 5%） | 32 | spate | 895.0 / 858.2（876.6） | 25.941 / 26.326 | 150.615 / 164.566 | 4475/4475 / 4291/4291 | 0 / 0 | 1375 / 1329 | 1.39× |
| clean_4k（无 netem，4096 B） | 1 | tcp | 1,137.8 / 1,047.6（1,092.7） | 0.102 / 0.109 | 8.049 / 8.470 | 5689/5689 / 5238/5238 | 0 / 0 | 0 / 0 | 1.00× |
| clean_4k（无 netem，4096 B） | 1 | kcp | 409.8 / 417.6（413.7） | 1.434 / 1.157 | 11.283 / 10.609 | 2049/2049 / 2088/2088 | 0 / 0 | 0 / 0 | 0.38× |
| clean_4k（无 netem，4096 B） | 1 | spate | 434.4 / 471.8（453.1） | 0.664 / 0.678 | 13.979 / 11.064 | 2172/2172 / 2359/2359 | 0 / 0 | 0 / 0 | 0.41× |
| clean_4k（无 netem，4096 B） | 16 | tcp | 39,324.6 / 60,454.4（49,889.5） | 0.118 / 0.106 | 4.778 / 4.608 | 196623/196623 / 302272/302272 | 0 / 0 | 0 / 0 | 1.00× |
| clean_4k（无 netem，4096 B） | 16 | kcp | 18,503.4 / 19,899.0（19,201.2） | 0.387 / 0.367 | 5.307 / 5.172 | 92517/92517 / 99495/99495 | 0 / 0 | 0 / 0 | 0.38× |
| clean_4k（无 netem，4096 B） | 16 | spate | 18,075.0 / 21,530.6（19,802.8） | 0.308 / 0.288 | 5.715 / 5.314 | 90375/90375 / 107653/107653 | 0 / 0 | 0 / 0 | 0.40× |
| loss5_4k（丢包 5%，4096 B） | 1 | tcp | 52.8 / 52.4（52.6） | 0.334 / 0.557 | 213.866 / 219.842 | 264/264 / 262/262 | 0 / 0 | 31 / 30 | 1.00× |
| loss5_4k（丢包 5%，4096 B） | 1 | kcp | 85.8 / 94.0（89.9） | 3.299 / 3.591 | 90.117 / 77.712 | 429/429 / 470/470 | 0 / 0 | 425 / 447 | 1.71× |
| loss5_4k（丢包 5%，4096 B） | 1 | spate | 165.8 / 172.0（168.9） | 3.510 / 3.775 | 36.524 / 33.187 | 829/829 / 860/860 | 0 / 0 | 321 / 329 | 3.21× |
| loss5_4k（丢包 5%，4096 B） | 16 | tcp | 618.4 / 614.0（616.2） | 0.371 / 0.260 | 283.761 / 412.772 | 3093/3092 / 3070/3070 | 1* / 0 | 540 / 535 | 1.00×* |
| loss5_4k（丢包 5%，4096 B） | 16 | kcp | 1,522.0 / 1,603.4（1,562.7） | 2.016 / 1.816 | 83.590 / 81.191 | 7610/7610 / 8017/8017 | 0 / 0 | 7871 / 8139 | 2.54× |
| loss5_4k（丢包 5%，4096 B） | 16 | spate | 3,208.8 / 3,131.0（3,169.9） | 2.388 / 2.153 | 33.006 / 38.981 | 16044/16044 / 15655/15655 | 0 / 0 | 6453 / 6506 | 5.14× |

### 4.3 失败与部分完成轮次

15 轮 `exit_code=1` 的逐项信息如下；全部 `timed_out=false`、`server_stop_succeeded=true`，客户端失败类型均为 `receive_timeout`（无 `send_timeout`、无 payload mismatch）。`warmup 失败客户端` 指在预热窗口内发生失败的客户端数；`setup_ms` 为整批建连耗时（含重试，窗口外）。

| 运行 | 退出码 | timed_out | req/resp | 缺失 | 客户端 exit 分布 | warmup 失败客户端 | setup_ms | elapsed s |
|---|---:|---|---:|---:|---|---:|---:|---:|
| `loss10-tcp-r1-c32` | 1 | false | 2914/2913 | 1 | receive_timeout×1、window_complete×31 | 0 | 2054.6 | 9.572 |
| `loss10-tcp-r2-c32` | 1 | false | 2827/2825 | 2 | receive_timeout×2、window_complete×30 | 0 | 2045.0 | 9.558 |
| `loss20-tcp-r1-c1` | 1 | false | 4/3 | 1 | receive_timeout×1 | 0 | 1023.3 | 12.631 |
| `loss20-tcp-r1-c32` | 1 | false | 883/877 | 6 | receive_timeout×10、window_complete×22 | 4 | 3208.1 | 14.834 |
| `loss20-tcp-r2-c32` | 1 | false | 875/867 | 8 | receive_timeout×11、window_complete×21 | 3 | 2048.4 | 13.662 |
| `loss20-spate-r2-c32` | 1 | false | 7485/7484 | 1 | receive_timeout×1、window_complete×31 | 0 | 81.5 | 7.714 |
| `loss30-tcp-r1-c1` | 1 | false | 1/0 | 1 | receive_timeout×1 | 0 | 1023.5 | 12.612 |
| `loss30-tcp-r2-c1` | 1 | false | 18/17 | 1 | receive_timeout×1 | 0 | 1024.9 | 12.654 |
| `loss30-tcp-r1-c32` | 1 | false | 281/269 | 12 | receive_timeout×20、window_complete×12 | 8 | 3207.3 | 13.843 |
| `loss30-kcp-r1-c32` | 1 | false | 3904/3903 | 1 | receive_timeout×1、window_complete×31 | 0 | 966.1 | 8.683 |
| `loss30-spate-r1-c32` | 1 | false | 2526/2521 | 5 | receive_timeout×5、window_complete×27 | 0 | 379.4 | 7.968 |
| `loss30-tcp-r2-c32` | 1 | false | 308/304 | 4 | receive_timeout×13、window_complete×19 | 9 | 5247.1 | 19.852 |
| `loss30-spate-r2-c32` | 1 | false | 2081/2073 | 8 | receive_timeout×8、window_complete×24 | 0 | 124.8 | 7.792 |
| `weaknet_jitter_loss5-tcp-r2-c32` | 1 | false | 3137/3136 | 1 | receive_timeout×1、window_complete×31 | 0 | 1053.2 | 8.586 |
| `loss5_4k-tcp-r1-c16` | 1 | false | 3093/3092 | 1 | receive_timeout×1、window_complete×15 | 0 | 1052.9 | 8.564 |

## 5. 异常现象、边界与未验证项

- **未触发 60 s 超时**：132 轮最大 `elapsed_secs` 为 19.852 s（`loss30-tcp-r2-c32`），所有轮次正常退出（117 轮 exit=0，15 轮 exit=1 因窗口不完整）。没有超时轮次可披露，但脚本的 60 s 硬超时与 `finally` 清理已实现并通过代码审查；本次未实际触发该分支。
- **缺失回复与截尾偏差**：共 53 个请求未在有限窗口内收到响应，按传输 TCP 38、KCP 1、Spate 14；按场景集中在 loss10（3）、loss20（16）、loss30（32）、weaknet_jitter_loss5（1）、loss5_4k（1）。分位数只统计已收到响应；`loss20-tcp-r1-c1` 仅 3 个响应、`loss30-tcp-r1-c1` 为 0 个响应（延迟字段为 null，表中 `—`），不能据此推断稳定尾延迟或协议永久丢包。TCP 在 20%/30% 丢包下部分客户端在预热窗口即 `receive_timeout`（`warmup 失败客户端` 最高 9），但该轮仍保留已观测请求/响应计数。
- **qdisc 证据**：`loss1`–`loss30`、`weaknet_*`、`loss5_4k` 全部轮次均有非零 `dropped`（如 loss5/Spate/c32 为 26689/23052，loss30/TCP/c32 为 640/666）；`delay20` 无丢包（dropped=0）；`weaknet_reorder_dup_loss5` 观察到非零 `requeues`（如 c32：TCP 705/680、KCP 2994/3006、Spate 1693/1616），其余场景 requeues=0；所有轮次 `overlimits=0`。这些统计包含建连、预热、重传与 ACK，且 3 种协议的包数不同，不能直接换算为业务请求丢失率。
- **环境波动**：VM 为共享宿主上的 OrbStack Debian 13，`cpu.max` 仅 2 CPU 配额，`loadavg_after` 1 分钟值 0.415–2.390；每格仅 2 轮，非随机顺序、非统计显著性研究。clean 4K/TCP/16 并发两轮 RPS 为 39,324.6 / 60,454.4，波动明显；绝对数值不可作为容量上限。
- **Phase 3 未重跑功能测试**：本阶段只新增 `benches/spate_compare.py`、原始 JSON 与本文档，并在相同源码提交 `963f20c` 上重新 release 构建；功能回归计数引用 Phase 2 同提交验证（默认 232 passed、全特性 358 passed、11 组 feature 组合通过）。未重新执行 `cargo test`/覆盖率，也未运行 KCP normal、KCP+TLS、TCP+TLS、Spate+TLS（不存在）或 mTLS 对照。
- **其他未验证**：公网/真实 NAT、带宽上限与瓶颈拥塞、突发/相关丢包、长时稳定性、内存/CPU 热点归因、不同 payload/并发/流水线模型、Windows/macOS、统计显著性；`spate-udp 0.1.0` 上游自身测试/基准未在本次运行；历史 `docs/benchmark/` 文件未修改或重命名。Spate 的原生限制（明文无认证、无按序接收流控、迁移无路径校验、DPLPMTUD 不可关闭、单流、SessionObserver 近似）仍适用，详见 [spate.md](spate.md)。

## 6. 功能与工程边界对照

下表汇总三种传输在本仓库的公开能力与验证覆盖；性能列为本次实测范围，不代表其他场景。回归计数来自 Phase 2 同提交 `963f20c` 的 Debian VM 验证（Phase 3 未重跑 `cargo test`）。

| 维度 | TCP | KCP (fast) | Spate |
|---|---|---|---|
| 编译 feature / 运行时选择 | 默认 `server,client`，不配置其他传输即 TCP | `kcp` 可选默认关闭，双端 `with_kcp(KcpConfig)`；`kcp-tls` 可选 TLS-over-KCP；仅 `kcp,tls` 拒绝混用 | `spate` 可选默认关闭，双端 `with_spate(SpateConfig)`；与 `kcp`/`tls` 同时配置时运行时返回 `LynnError::Config`；无 `compile_error!`；单实例单传输 |
| 安全 / TLS | 明文 TCP；`tls` 提供 TLS 1.3、CA/名称校验与可选 mTLS（`with_tls`/`with_tls_cert_paths`） | 明文 KCP 无加密/认证；`kcp-tls` 提供 TLS 1.3 over KCP、CA/名称校验与可选 mTLS，拒绝跳过校验并禁用 0-RTT/恢复；外层 KCP 控制/ACK 不认证 | 明文、无认证/加密；HELLO `\0lynn-spate/1` 仅确认适配就绪，不是身份认证；不可叠加 TLS；仅限可信网络，无抗放大/DoS 承诺 |
| 10 MiB 分帧 | 共用 Lynn 帧与长度校验，body 上限 10 MiB（payload 最大 10 MiB − 5） | 共用帧/长度上限；按最多 16 KiB DATA 分块，MTU 1400；测试含近 10 MiB 帧与超限拒绝 | 共用帧/长度上限，适配不改变帧边界；`spate_transport` 覆盖空帧、近 10 MiB 帧与本地超限拒绝 |
| 准入 / 限流 / 配额 | 全局连接上限、每 IP 连接限制、速率限制、每连接处理许可与连接配额回收 | 首包校验后取得全局/每 IP/速率许可；地址+conv 区分；活跃旧会话不被不同 conv 抢占；失败/关闭回收 | 握手信号量（`server_max_reactor_taskpool_size`）、`ConnectionObservation`、全局/每 IP/速率许可、`try_admit()`；10 s 握手期限；`max_connections` 受服务端上限压制；失败/超时回收 |
| 接收流控 / 背压 | 内核 TCP 流控 + 有界框架通道/处理许可 | 默认 `snd_wnd/rcv_wnd=32/128`，backlog 达 `snd_wnd` 暂停读取；duplex 64 KiB、每会话 UDP 队列 128 包、重组受窗口/分片限制 | **无按序接收流控**：上游按序就绪队列为 `mpsc::unbounded_channel()`；`max_stream_ooo_bytes=4 MiB` 仅限乱序；写通道 512/demux 2048 有界；应用须限制速率/payload |
| flush / shutdown | `flush` 刷新本地 socket（不等远端 ACK）；shutdown 半关闭；Drop 异步取消 | `flush` 等待 KCP ACK；shutdown 发可靠有序 EOF 并等确认；`kcp-tls` 先 `close_notify`；缺失 ACK 超时/错误；Drop 强制取消 | 适配用 `Connection::flush()` 替换上游空 `poll_flush`，默认 `flush_timeout=30s`，超时 `TimedOut`；shutdown 发 FIN 并等 ACK；`flush` 不代表业务交付；Drop 强制取消；`SessionObserver` 仅近似 wrapper 释放 |
| 广播 | 复用统一广播：弱引用在线表、准入边界、长度校验、实例帧标记、共享 writer；入队非交付 | 同左；既有广播回归 | 同左；`background_broadcast` 5 项（含 Spate 分支）回归 |
| 原会话定向推送 | 复用 `SessionHandle`/`SessionObserver`：原会话绑定、弱引用、长度校验、实例帧标记、非等待 Enqueued/Full/Closed | 同左；既有回归 | 同左；`session_handles` 6 项（含 Spate 分支）回归与 `spate_transport` 会话/重连测试 |
| 优雅停机 | `start_with_shutdown` 停止准入、排空已接收请求/响应并在宽限期关闭；`server_draining` 等 | 同左并等待 KCP EOF/ACK；含 `server_shutdown_kcp_tests`/`server_draining` 与 TLS close_notify | 同左；draining 期间丢弃新连接，等待 DATA/FIN ACK 受总期限约束；`spate_draining` 1、`server_shutdown_spate_tests` 2 |
| 中间件 | 复用全局/路由异步链；既有回归 | 同左；既有回归 | 同左；`middleware_transport` 6 项（含 Spate 分支）回归 |
| 指标 | 服务端自动采集连接/消息/网络字节等 | 同左；字节只计框架字节，不含 UDP/KCP 头、ACK、重传；发送计数在 ACK flush 后增加 | 同左；字节只计框架字节，不含 UDP/IP 头、Spate ACK、重传、DPLPMTUD、握手；发送计数在完整写入并 flush 后增加；握手失败计 failed 并释放 active |
| 重连 / 状态 | `LynnClient` 监督重连与 `subscribe_connection_state`（代次/Reconnecting/Stopped） | 同左；既有重连/状态回归 | 同左；`spate_transport` 覆盖服务端重启后重连、`Connected{1}→Reconnecting{1}→Connected{2}`、重试耗尽发布 `Stopped` |
| 弱网测试覆盖 | 本阶段真实 `tc netem` 44 轮：33 valid、11 invalid（均为 receive_timeout，缺失 38 响应） | 本阶段 44 轮：43 valid、1 invalid（缺失 1）；另有历史 `tc netem` 研究与确定性 UDP 代理丢包/重复/延迟/乱序回归（`kcp_transport`） | 本阶段 44 轮：41 valid、3 invalid（缺失 14）；另有确定性 UDP 中继丢包/重复/延迟/乱序、ACK/flush/shutdown 超时与握手超时/拒收回归（`spate_transport`、`infrastructure::spate`） |
| 隔离 Debian VM 通过数（Phase 2 同提交 963f20c；Phase 3 未重跑 cargo test） | 默认特性 232 passed；全特性 358 passed；11 组 feature 组合通过；本阶段基准 44 轮中 33 valid | 全特性 358 passed；`kcp_transport` 9、`kcp_process` 1、`kcp_dependency_contract` 4、`kcp_tls_transport` 6 passed；feature 组合通过；本阶段 44 轮中 43 valid | 全特性 358 passed（349 测试函数 + 7 doctest + 2 compile-fail）；`spate_transport` 11、`spate_draining` 1、`spate_process` 1、`spate_dependency_contract` 4、`readme_spate_config` 1、lib `spate` 6、`server_shutdown_spate` 2、client spate config 2 passed；相关既有套件总通过数：`background_broadcast` 5、`session_handles` 6、`middleware_transport` 6、`server_readiness` 11（含 Spate 分支）；11 组 feature 组合通过（含 6 组 Spate）；本阶段 44 轮中 41 valid |

## 7. 综合结论与适用场景

| 传输 | 本次实测优势 | 短板与资源/安全边界 | 高丢包表现 | 推荐场景 |
|---|---|---|---|---|
| TCP | clean 与 4 KiB 吞吐最高（128 B/32 并发 95,331 RPS；4 KiB/16 并发 49,889 RPS）；约 20 ms RTT 无丢包与 KCP 持平（1,202.7 RPS）；内核流控与成熟生态；可用 `tls` 提供 TLS 1.3/mTLS | 独立丢包下吞吐与尾延迟明显退化；loss10/20/30、jitter、4K loss5 共 15 轮不完整（11 轮 TCP 缺失 38 响应）；明文需叠加 TLS；用户态无法调优重传 | loss1/5/10 32 并发仅 6,504/1,275/574 RPS，p99 208/282/497 ms；loss20/30 多轮 `receive_timeout`，p99 1.3–2.4 s，loss30 32 并发仅 57 RPS | 回环/局域网/低丢包、大流量吞吐优先；公网或敏感业务使用 TCP+TLS；作为其他传输的基线 |
| KCP fast | 约 20 ms RTT 无丢包接近 TCP（0.98–0.99×）；1–30% 丢包显著高于 TCP；30% 丢包 32 并发优于 Spate（799 vs 459 RPS，p99 261–269 vs 667–805 ms，缺失 1 vs 5/8）；带延迟 jitter/reorder loss5 32 并发优于 Spate（1,051/1,101 vs 885/877 RPS）；有界窗口/队列与确定性弱网回归；可用 `kcp-tls` | 纯回环仅 TCP 的 0.38–0.58×；高丢包/弱网下包数与 qdisc dropped 远高于 TCP（如 loss5/32c 发送约 26 万包/丢 1.3 万包）；明文无认证/加密，`nocwnd=true` 有公平性/拥塞风险；依赖 kcp-ovo 0.8.0 | loss10/20/30 32 并发 3,104/1,417/799 RPS（有效轮次 2/2、2/2、1/2），p99 90/166/265 ms；30% 32 并发比 Spate 更稳；1 并发 20%/30% 均有效 | 受控、有独立随机丢包的 UDP 链路与延迟敏感小消息；需要窗口/队列边界或 `kcp-tls` 加密；公网部署前验证带宽瓶颈、突发丢包与公平性 |
| Spate | 无额外延迟的 1%/5%/10% 丢包下吞吐最高（32 并发 45,637/16,317/6,273 RPS，为 KCP 的 1.85/2.60/2.02×，p99 7/16/40 ms 最低）；4 KiB/5% 丢包/16 并发 3,170 RPS（KCP 1,563、TCP 616）且两轮有效；clean 与 KCP 接近（32 并发 1.02× KCP）；带延迟弱网（jitter/reorder loss5）仍高于 TCP（32 并发 1.39–1.42×），且该两组 Spate 轮次全部有效；复用现有帧/Handler/中间件/广播/排空 | 纯回环仅 TCP 的 0.39–0.60×（4 KiB 0.40×）；约 20 ms RTT 无丢包 0.90–0.91× TCP 且 p99 更高（32 并发 75.9 ms）；带延迟 jitter/reorder loss5 32 并发低于 KCP（0.80–0.84×）且 p99 更高；**明文无认证/加密、不可与 TLS/KCP 混用**；**无按序接收流控**（无界 ready 队列）；迁移无路径校验；DPLPMTUD 默认 1337→4096/8960 探测；单流；`SessionObserver` 仅近似 | loss1/5/10 32 并发 45,637/16,317/6,273 RPS（全部有效）；loss20 1 并发 62.4 RPS（1.31× KCP）但 32 并发 p50/p99 更高且 1 轮缺失 1；loss30 1 并发 19.2 RPS（0.89× KCP，有效），32 并发 459 RPS（0.57× KCP，两轮缺失 5/8，p99 667–805 ms） | 可信内网/实验/受控低 RTT 丢包链路的小消息（尤其 1–10% 独立随机丢包）且应用可自行限制接收速率/payload；不可信公网或敏感业务改用 TCP+TLS 或 `kcp-tls`；上线前按目标 RTT、丢包/突发、负载实测并保留失败轮次 |

**总体取舍：** 纯回环/稳定局域网与 4 KiB 吞吐优先仍选 TCP；约 20 ms RTT 无丢包时 TCP 与 KCP 接近；需要在不增加 RTT 的独立随机丢包（1%–10%）下追求吞吐与尾延迟，且能接受 Spate 的明文与接收流控边界时，Spate 在本次矩阵中表现最好；高丢包 30% 或带延迟抖动/reorder 的弱网下 KCP fast 更稳。该结论仅适用于本次 2 CPU 配额 Debian 13 回环 `tc netem`、model 1、2 轮、128 B/4 KiB 负载，不构成通用性能承诺。

**相关文档：** [Spate 配置与原生限制](spate.md)、[spate-udp 0.1.2026121723 升级复测](spate-v0.1.2026121723-validation.md)、[spate-udp 0.1.2026121818 升级复测](spate-v0.1.2026121818-validation.md)、[kcp-ovo 0.11.0 升级验证](kcp-v0.11.0-validation.md)、[KCP 配置与迁移](kcp.md)、[KCP+TLS](kcp-tls.md)、[KCP 性能研究](kcp-performance.md)、[KCP+TLS 性能对照](kcp-tls-performance.md)、[原始数据](benchmark/v2.6.0-arm64-tcp-kcp-spate-study.json)、[复跑脚本](../benches/spate_compare.py)。
