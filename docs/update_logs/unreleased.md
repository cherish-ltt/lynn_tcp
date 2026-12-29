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

- 暂无

## build

- 暂无

## docs & test

- **工程治理宪法补充（`AGENTS.md` §10.58，GITHUB-105）**：新增 `v2.17.0` 跨进程 Spate / Spate-TLS `BadSignature` 严重事故完整复盘（涵盖 `GITHUB-98` / PR #151 根因链与 `v2.17.1` / PR #153 根治闭环），并永久固化“测试零妥协铁律”与“非纯版本号依赖升级 / 破坏性适配强制开启 `Sol-会议` 决策红线”。不影响代码行为、公共 API、线协议与版本号。
- **传输性能对照全量重跑（v2.17.1，GITHUB-101）**：在隔离 OrbStack Debian 13 (trixie) arm64 VM（Rust `1.101.0`、`kcp-ovo =0.16.0`、`spate-udp =0.5.2026122910`）下按 Model 1（19 场景 × 2 并发 × 6 传输 = 228 格，`tc netem` `seed 42`）完整重跑 TCP / KCP(fast) / Spate（明文与 TLS 1.3）基准，新增存档 `docs/benchmark/v2.17.1-arm64-transport-compare.json`（保留历史基线 `docs/benchmark/v2.13.0-arm64-transport-compare.json` 不改写），并同步更新 `docs/transport-performance.md` 与 `docs/kcp.md` 版本口径说明（纯基准实测与文档更新，无生产代码、线协议或 API 行为变化）。

## 向后兼容性与迁移说明

- 暂无
