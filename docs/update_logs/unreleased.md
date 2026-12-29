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

## 向后兼容性与迁移说明

- 暂无
