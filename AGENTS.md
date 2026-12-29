# AGENTS.md

本文件定义了本项目的 Rust 开发规范与自动化流程。所有贡献者必须严格遵守，并在每次修改代码后及时更新本文件（如有新增规范或调整）。

---

## 1. Git 提交规范

- **范围**：每次提交应独立且完整地对应一个逻辑变更（如单一功能点、缺陷修复或配置调整），禁止混合多个不相关改动；按功能批次顺序组织，单次提交代码变动量建议控制在 300 行以内(仅建议，非强制，可适当突破)，避免大批量改动挤在同一条提交信息中。
- **格式**：`<type>: <中文描述>`
- **常用 type**：
  - `feat` – 新功能
  - `fix` – 修复 bug
  - `docs` – 文档更新
  - `style` – 代码格式（不影响逻辑）
  - `refactor` – 重构
  - `perf` – 性能优化
  - `test` – 测试相关
  - `build` – 构建系统或外部依赖变更
  - `ci` – CI 配置变更
  - `chore` – 杂项（如工具、配置等）
  - `revert` – 回退提交

示例：`feat: 添加用户登录接口`

---

## 2. Rust CI 标准（GitHub Actions）

确保 `.github/workflows/rust-ci.yml` 存在，内容如下：

```yaml
name: Rust CI

on:
  push:
    branches: [ "main", "master" ]
    paths:
      - "**.rs"
      - "**.proto"
      - "**/Cargo.toml"
      - "**/Cargo.lock"
      - ".rustfmt.toml"
      - ".clippy.toml"
      - "rust-toolchain.toml"
      - ".github/workflows/rust-ci.yml"
  pull_request:
    branches: [ "main", "master" ]
    paths:
      - "**.rs"
      - "**.proto"
      - "**/Cargo.toml"
      - "**/Cargo.lock"
      - ".rustfmt.toml"
      - ".clippy.toml"
      - "rust-toolchain.toml"
      - ".github/workflows/rust-ci.yml"

env:
  CARGO_TERM_COLOR: always

concurrency:
  group: ${{ github.workflow }}-${{ github.ref }}
  cancel-in-progress: true

jobs:
  check:
    name: Check & Test
    runs-on: ubuntu-latest
    steps:
      - name: Checkout repository
        uses: actions/checkout@v4

      - name: Install Rust toolchain
        uses: dtolnay/rust-toolchain@master
        with:
          toolchain: "1.101.0"
          components: rustfmt, clippy

      - name: Show rustup info
        run: rustup show

      - name: Cache Cargo dependencies
        uses: Swatinem/rust-cache@v2

      - name: Check formatting
        run: cargo fmt --all -- --check

      - name: Run Clippy (lints)
        run: cargo clippy --all-targets -- -D warnings

      - name: Build the project
        run: cargo build --verbose

      - name: Run tests
        run: cargo test --verbose

      - name: Check all features
        run: cargo check --all-features --all-targets

      - name: Run tests (all features)
        run: cargo test --all-features

```

---

## 3. Cargo.toml 配置

- 必须包含完整的包元数据（满足可发布到 [crates.io](https://crates.io) 的要求），例如：
  - `name`、`version`、`edition`、`authors`、`description`、`license`、`repository` 等。
- 依赖项必须**归类**，使用 `#` 注释说明每组依赖的用途。
- 每个依赖必须使用 `version = "x.y.z"` **锁定具体版本**（使用 `=` 号），不得使用范围限定符。
- 使用 `edition = "2024"` 以及环境中的 Rust 版本，例如:`rust-version = "1.101.0"`

示例结构：

```toml
[package]
name = "my_crate"
version = "0.1.0"
edition = "2024"
rust-version = "1.101.0"
authors = ["Your Name <email@example.com>"]
description = "A short description"
license = "MIT OR Apache-2.0"
repository = "https://github.com/your/repo"

# 核心依赖
[dependencies]
# 序列化
serde = { version = "=1.0.210", features = ["derive"] }

# 异步并发
tokio = { version = "=1.42.0", features = ["full"] }

# 开发依赖
[dev-dependencies]
# 基准测试
criterion = { version = "=0.5.1" }

# 编译优化配置
[profile.dev]
opt-level = 1
[profile.dev.package."*"]
opt-level = 3
```

---

## 4. 代码格式化（.rustfmt.toml）

项目根目录必须包含 `.rustfmt.toml`，内容如下：

```toml
edition = "2024"
max_width = 100
tab_spaces = 4
reorder_imports = true
reorder_modules = true
newline_style = "Auto"
match_block_trailing_comma = true
```

所有代码必须通过 `cargo fmt --all -- --check` 检查。

---

## 5. Clippy 配置（.clippy.toml）

项目根目录必须包含 `.clippy.toml`，内容如下：

```toml
# ── Clippy Configuration ──
cognitive-complexity-threshold = 15
too-many-arguments-threshold = 5
too-many-lines-threshold = 30
allow-unwrap-in-tests = true
msrv = "1.101.0"
```

所有代码必须通过 `cargo clippy --all-targets -- -D warnings` 检查，无警告。

---

## 6. README.md

- 每次完成任务后需及时更新 `README.md`，至少包含：
  - 项目简介
  - 构建与运行说明
  - 主要功能或使用示例
  - 贡献指南（引用本 AGENTS.md）

---

## 7. .gitignore

必须排除以下内容（示例）：

```
# Rust
/target/
**/*.rs.bk
*.pdb

# macOS
.DS_Store

# IDE
.vscode/
.idea/
*.swp
```

---

## 8. 项目结构

- **DDD 与洋葱架构（不可动摇的永久红线）**：
  - 严格遵守四层洋葱结构及**由外向内单向依赖**方向：
    - 外层 Interface（`src/lib.rs` 门面重导出）与 Infrastructure（`src/infrastructure/` 传输/协议/TLS/KCP/Spate/监控适配器）→ Application（`src/application/` 服务端/客户端用例编排、背压与生命周期）→ 最内层 Domain（`src/domain/` 领域模型、路由、Handler/中间件与状态注册）。
  - **Domain 纯净红线**：`src/domain/` 生产代码严禁新增任何 `crate::application::*`、`crate::infrastructure::*` 或外层门面重导出（`crate::lynn_*`）反向依赖；`src/domain/routing/`、`src/domain/handler/`、`src/domain/state/` 必须永久保持 **0 条** 越层引用。
  - **Infrastructure 边界红线**：`src/infrastructure/` 生产代码严禁新增对 `crate::application::*`（或 `crate::lynn_server` / `crate::lynn_client`）的反向直接调用。
  - **禁止为性能拍扁分层**：严禁以追求性能为由破坏 DDD 领域边界、合并/拍扁洋葱分层或跨层直连；所有性能优化必须在既定分层内通过零拷贝值对象（`Bytes`）、静态泛型/封闭枚举分发、零分配函数指针回调、内存池、无锁/线程本地统计与批处理实现。
  - **性能与背压基线红线**：任何改动相对 `main` 同配置基线的核心吞吐、尾延迟（p99）或常驻/峰值内存（RSS）不得回退超过 **5%**，严禁削弱背压策略或引入无界内存增长。
  - **存量越层清债原则**：由 `tests/architecture_boundaries.rs` 在 `cargo test` 中静态扫描生产代码并锁定文件级存量白名单上限，后续 PR 违例数**只减不增**，任何新增越层依赖必须由 CI 阻断。
- **禁止单`mod.rs`文件写入大量代码，代码较多时候将代码拆分到更小的带具体名称的代码文件中(如 utils.rs)**
- **保持单代码文件简洁和更细致的 crate 划分以加速增量编译**

---

## 9. 通用原则

- **保持本文件（AGENTS.md）更新**：每次修正代码或引入新规范后，请同步更新此文档。
- **所有变更**必须通过 CI 检查（格式、lint、构建、测试）。
- **版本锁定**：所有 feature 组合（含默认 TCP）的最低 Rust 版本统一为 `1.101.0`。`Cargo.toml` 的 `rust-version`、`.clippy.toml` 的 `msrv`、CI 和发布工作流须保持一致。
- **遵循设计**：改动必须遵循原有结构设计，不得私自添加和修改，除非用户发出明确重构指令。
- **后续开发追加 AGENTS.md 内容**：写入第 10 章节。
- **测试**：编写单元测试，如果已经安装`cargo-llvm-cov`则检测测试覆盖率>=80%。
- **隐私**：任何文件/代码/图片/视频，应注意避免隐私泄露。(只关注项目文件本身，不关注 git 等外部工具)

---

**本文件是项目的“开发宪法”，所有 pull request 和代码审查均应参照其内容。**

## 10. 其他追加内容

### 10.1 版本更新与 `docs/update_logs/` 变更日志闭环（日常提交与版本发布必做）

本项目统一在 **`docs/update_logs/`** 目录下维护未发布变更沉淀与正式版本变更日志（不另建 `docs/update/` 等并行目录，确保路径唯一清晰），并同步维护 `docs/version.md`（英文版历史）：

#### 10.1.1 日常开发与未发布变更记录（`docs/update_logs/unreleased.md`）

- **强制沉淀**：在尚未发布新正式版本前，**每次向仓库 push 或合入 `main` 的实质性改动**（功能新增 `feat`、缺陷修复 `fix`、性能优化 `perf`、架构重构 `refactor`、依赖升级 `build`、安全/契约调整、重要测试或文档变更等），**必须**同步在 `docs/update_logs/unreleased.md` 中追加或合并对应条目；不得把变更遗留到发版时才仅靠 commit 标题补写。
- **例外边界**：仅纯排版/注释微调或发布归档提交本身可不新增未发布条目。
- **条目格式**：按变更类别分组（如 `feat`、`fix`、`perf`、`refactor`、`build`、`docs` / `test`），每条写明**核心改动点、关键影响/兼容性边界与关联 PR/Issue**，确保后续发版时可直接提炼，严禁空洞摘抄或编造事实。
- **历史不可篡改**：严禁修改已归档的历史版本文件（`docs/update_logs/vX.Y.Z.md`）与历史性能基准存档（`docs/benchmark/*.json`）。

#### 10.1.2 正式发布归档与重置流程（`docs/update_logs/vX.Y.Z.md`）

每次发布新版本（含 `-rc.N` 预发布版本）时，**必须**按以下闭环执行：

1. **提取并核对**：以 `docs/update_logs/unreleased.md` 为基础，结合 `git log <上一正式 tag>..origin/main` 与已合并 PR 清单交叉核对，确保**零遗漏、零虚构**。
2. **归档版本日志**：将提炼后的版本发布说明写入 **`docs/update_logs/v<主>.<次>.<修订>[-rc.N].md`**（例如 `v2.17.0.md`、`v2.0.0-rc.2.md`，文件名与 `Cargo.toml` 版本号一致，不带 `-release` 后缀；tag 命名规则见 10.4）。
   - **单文件结构**（参考 `docs/update_logs/v2.17.0.md`）：

     ```markdown
     # vX.Y.Z 变更日志

     发布日期：YYYY-MM-DD

     ## 概述
     （本版本的核心主题与发布简介，1~3 段，可直接作为 Git Tag / GitHub Release 概要）

     ## 主要变更
     ### 1. feat / fix / perf / refactor / build / docs …（按变更类型分节）
     （说明动机、核心改动点、关键文件与关联 PR）

     ## 向后兼容性
     （公共 API、线协议、feature flags、依赖与行为兼容性变化）

     ## 升级指南
     （用户从上一版本升级需要执行的具体步骤）
     ```

3. **清空/重置未发布日志**：将本次已归档的条目从 `docs/update_logs/unreleased.md` 中移出，重置为干净的下一周期占位模板（保留标准章节结构与维护说明，清空历史已发布条目），以便下一周期继续记录。
4. **同步英文版本历史与版本引用**：
   - 在 `docs/version.md` 置顶追加对应版本的英文摘要小节；
   - 同步更新 `Cargo.toml`、`Cargo.lock`、`README.md`、`README_EN.md` 以及 `docs/` 专题文档中的当前版本号与依赖版本引用。
5. **先合入 `main` 再推 Tag**：包含 `docs/update_logs/vX.Y.Z.md`、`docs/update_logs/unreleased.md` 重置、`docs/version.md` 与版本升级的 PR 必须先通过全量验证与 CI 绿灯并合入 `main`，再在 `main` 的合入提交上创建**附注 Tag**（附注内容包含本次整理出的发布更新简介）并推送 `vX.Y.Z`，触发 `release.yml` 与 `cargo-publish.yml`（见 10.4）。

### 10.2 README.md 与 README_EN.md 同步更新

本项目维护中文主文档 `README.md` 与英文版 `README_EN.md`，**结构必须保持同步**；详细内容统一以中文维护在 `docs/` 专题文档中：

- 主 README 仅保留 logo/徽章/简介/特点、精简快速开始（依赖与最小服务端/客户端示例）、示例表、文档导航、开源协议与贡献指南；其余详细章节迁移到 `docs/` 并从主 README 链接，不删除内容。
- 任一文件发生结构性变更（新增/删除章节、示例表、徽章、文档导航、许可证等）时，另一个文件必须同步同等变更，仅语言不同。
- 两份文档顶部的语言互跳链接必须保留且指向正确（`README.md` 简体中文、`README_EN.md` 英文）；英文版专题链接指向同一批中文 `docs/*.md`，不维护英文文档副本。
- 版本号、Rust 版本、feature 表等事实性内容不允许两份 README 或 `docs/` 专题文档出现不一致。
- `docs/` 下被主 README 链接的专题文档统一采用固定模板：`# 标题` → `## 概述` → `## 配置与用法` → `## 行为与边界` → `## 示例与验证` → `## 相关文档`；历史 `docs/update_logs/`、性能与验证存档不改写。
- TLS、KCP+TLS、Spate、Spate+TLS 配置片段须通过启用对应 feature 的编译与文档片段一致性回归（`tests/readme_*_config.rs` 读取对应 `docs/*.md`），不得为错误示例改变 builder 返回语义。
- 纯文档提交使用 `docs:` 类型，例如：`docs: 同步更新 README 与 README_EN 的贡献指南`。

### 10.3 文档与资源目录结构（docs/）

所有非源码文档与静态资源统一收敛到 `docs/` 目录：

```
docs/
├── update_logs/        # 变更日志：未发布记录（unreleased.md）与各正式版本中文日志（vX.Y.Z.md）
├── version.md          # 全版本英文历史记录
├── quickstart.md       # 快速开始：依赖配置与最小可运行示例
├── configuration.md    # 特性表、Server/Client Builder 配置、超时与重连边界
├── architecture.md     # 洋葱架构、服务端生命周期、流程图与规划
├── tls.md              # TLS 1.3 传输加密配置与安全边界
├── state.md            # 全局状态（依赖注入）与 SeaORM 支持
├── background-broadcast.md # 后台广播 API 与交付边界
├── client-reconnect.md # 客户端断线自动重连与连接状态订阅
├── protocol-errors.md  # 协议解析、帧标记与长度边界
├── benchmarks.md       # 基准测试模型、复现方式与结果存档
├── faq.md              # 常见问题
├── kcp.md              # KCP 配置、迁移、建议场景与验证契约
├── kcp-tls.md          # TLS-over-KCP 配置、迁移、认证和资源边界
├── transport-performance.md # TCP/KCP/Spate（明文与 TLS 1.3）tc netem 水平性能对照
├── spate.md            # Spate 迁移说明（指向 spate-tls.md）
├── spate-tls.md        # Spate UDP + TLS 1.3 配置、字段、认证、期限与原生限制边界
├── middleware.md       # 请求中间件 API、顺序、错误与生命周期契约
├── graceful-shutdown.md # 限时排空、准入边界、结果与取消契约
├── session-handles.md  # 原会话定向发送、关闭观察及授权/清理边界
├── benchmark/          # 基准测试结果存档（JSON，按版本与机型命名）
├── FlowChart.png       # v1.x 架构流程图
├── FlowChart-v2.png    # v2.x（DDD + 洋葱架构）流程图
└── monitoring/         # 监控配置（metrics feature 配套）
    ├── grafana/        #   Grafana Dashboard JSON
    └── prometheus/     #   Prometheus 抓取配置 prometheus.yml
```

- README / METRICS / 工作流中引用这些资源时，必须使用上述 `docs/` 路径。
- 新增文档或图片资源时放入 `docs/` 并在本节登记，不得散落在仓库根目录。

**基准测试（benches/）**：

- 标准化基准由 `benches/benchmark.rs`（压测客户端，harness=false）与 `src/bin/bench_echo_server.rs`（独立进程 echo server）组成，`cargo bench --bench benchmark` 运行。
- server 必须以**独立进程**运行（与真实部署一致），每格（cell）使用全新 server 进程；流量模型、并发梯度、预热/测量窗口见 `docs/benchmarks.md`。
- 基准运行时默认禁止初始化日志订阅者（日志会经 stdout 全局锁串行化并污染测量），调试用 `LYNN_BENCH_LOGS=1`。
- 结果 JSON 存档至 `docs/benchmark/`，命名 `v<版本>-<机型>.json`；`docs/benchmarks.md` 结果表更新时必须与 JSON 同步提交。

### 10.4 GitHub Release 自动发布流程

- **tag 命名**：`v<主>.<次>.<修订>[-rc.N]`（如 `v2.0.0-rc.2`），正式发布可追加 `-release` 后缀（如 `v2.0.0-release`）。
- 推送 tag 到远端后，两个工作流自动触发：
  1. `cargo-publish.yml`：将 crate 发布到 crates.io。
  2. `release.yml`：从 `docs/update_logs/` 查找与 tag 对应的 md 文件（自动尝试 `v<tag>`、去掉 `-release` 后缀、去掉 `v` 前缀等候选名），以其内容作为 Release Notes 创建 GitHub Release；找不到对应日志时使用默认说明并告警。
- 因此**发布前必须确保**：`Cargo.toml` 版本号、tag 名、`docs/update_logs/` 日志文件三者一致。
- 两个发布工作流独立运行，必须分别确认 GitHub Release 和 crates.io 发布成功；不能以其中一个成功替代另一个结果。

### 10.5 静态扫描规范

- 提交前执行 `prek run --all-files`，处理 warning 与 error，不得仅处理错误级诊断。
- 分隔注释使用普通章节标题，不使用装饰线；Clippy 抑制必须通过 `reason` 说明保留原因。
- 扫描修复按逻辑分类提交，公共 API 变化必须同步两份 README 与测试。

### 10.6 追加内容xxx

### 10.7 可选功能（feature flags）规范（v2.0.0-rc.3 起）

新增重量级能力必须以**默认关闭**的可选 feature 提供，保持核心库轻量：

| feature | 依赖 | 内容 | 默认 |
|---------|------|------|------|
| `spate-tls` | `tls` + `spate-udp`（`=0.5.2026122910`） | 基于标准 QUIC v1 + 原生 TLS 1.3 的 Spate UDP 传输（单流 `/2` 与 `2..=16` 多流 `/3`），需双端同时 `with_spate(SpateConfig)` 与 `with_tls(...)` 手动开启；与 KCP 运行时互斥，未配 TLS 时显式返回 `LynnError::Config`，详见 §10.35 / §10.51 / §10.57 / §10.59 | ❌ |
| `tls` | `tokio-rustls` / `rustls` / `rustls-pemfile`（ring provider，仅 TLS 1.3） | 服务端与客户端 TLS 传输加密，需配置证书并手动开启（`with_tls` / `with_tls_cert_paths`） | ❌ |
| `seaorm` | `sea-orm`（`runtime-tokio-rustls`） | 数据库句柄内置支持：`LynnServer::with_db(...)` + `lynn_seaorm::DbConn`（即 `AppState<DatabaseConnection>`） | ❌ |

- **编译验证**：feature 门控代码不参与默认构建，CI 与本地提交前必须通过 `cargo check --all-features --all-targets` 与 `cargo test --all-features`（已加入 rust-ci.yml，见第 2 节）。
- **禁止静默降级**：某能力依赖 feature 时，其配置 API（builder 方法、配置结构体）必须同门控，不允许"配置了但被忽略"。
- **TLS 安全基线**：仅启用 TLS 1.3 协议版本；客户端默认必须校验服务端证书（CA 信任锚），跳过校验仅能通过显式的 `danger_accept_invalid_certs` 且必须打日志告警。
- **mTLS 身份**：服务端证书校验策略不得丢弃显式配置的客户端身份；证书与私钥必须成对配置，两种校验模式均须验证真实 mTLS 握手与残缺身份报错。
- **TLS 地址名称**：默认校验名称须从结构化 SocketAddr 提取 IP，支持 IPv4/IPv6；显式 server_name 保持优先，回归测试须验证真实 IP SAN 握手且不能关闭证书校验。
- **AppState 注入**：`LynnServer::with_state(T)` 按 `TypeId` 注册，一个服务可共存多个状态类型；`AppState<T>` 在请求时解析（注册顺序与 `add_router` 无关），未注册时 panic（会被 reactor 的 handler panic 隔离捕获，不影响服务存活），因此状态必须在 `start()` 前注册。
- **传输抽象**：连接管道统一走 `LynnStream`（明文/TLS/KCP/KCP-TLS/Spate-TLS/Spate-TLS-Mux 枚举），新增传输类型时在枚举上扩展变体并实现 `AsyncRead + AsyncWrite` 委派。

### 10.8 独立 feature 构建

- 角色专用模块须与 `server` / `client` 一致门控，共享类型不得隐式引入另一角色。
- CI 除默认与全 feature 外，还检查并测试关闭默认功能后的无 feature、`client`、`server`、`metrics`、`client,tls`、`server,tls` 六种组合。
- 示例、集成测试和基准目标使用 `required-features` 声明真实依赖；文档中的独立角色配置必须设置 `default-features = false`。

### 10.12 metrics 请求边界

- `/metrics` 与 `/health` 的请求行解析不得依赖 TCP 分片边界；读取须有固定长度上限和整行总期限，并覆盖分片、EOF、超长和超时回归测试。

### 10.15 客户端生命周期

- `LynnClient` 是连接和心跳任务的所有者；释放 owner 或取消 `start()` 必须结束其任务，克隆 sender 不得延长连接生命周期。
- 读写操作属于监督任务的子 future，不得 detach；任一传输方向结束时释放另一方向，阻塞 I/O 与重连等待必须可取消。
- Drop 是异步取消，不保证排空发送队列或 TLS 优雅关闭；需要确认交付的业务必须在释放前完成协议交互。
- TLS Drop 回归保留关闭总期限及 sender 释放断言；未发送 close_notify 的传输可表现为 EOF 或 ConnectionReset，不限定单一系统错误。
- 客户端按帧顺序写入并刷出到传输层缓冲，不逐帧等待传输层 ACK；写入或缓冲刷出失败终止当前连接，阻塞写入/刷出必须可取消，不重试可能已部分发送的帧；关闭连接时 `shutdown` 仍等待传输层 ACK/FIN/close_notify。

- 重连间隔须覆盖连接失败及已建立连接结束两条路径，首次连接立即尝试；零值禁用等待，等待仍随 owner 取消。

### 10.14 Reactor 长空闲回归

- worker 空闲退避计数必须有界，不得依赖整数溢出；使用测试专用 Tokio 虚拟时钟覆盖长空闲后的真实服务响应。

...

### 10.9 接收解析边界

- 帧头/帧尾标记必须按服务端实例传递，响应编码不得读取跨实例全局配置；回归覆盖同进程同时及先后启动不同协议标记的服务端。

- 字符串字段长度校验不得复用完整帧最小长度；空字段合法，越界及超长读取不得推进游标。

- 发送消息必须在公共构造边界校验 payload 加 5 字节元数据/帧尾的总长度，并返回 `Result`；不得让原始 sender 或广播绕过上限，不得因本地超限输入关闭健康连接。

- 客户端与服务端使用同一有界解析器；错误帧必须显式终止连接，不得当作未收齐继续缓存。
- 实际保留数据限制为最大帧长度、帧头与一次读取的总和；回归须覆盖错误帧持续输入、长度边界、分片/粘包及明文/TLS 双端关闭。

### 10.10 连接生命周期与处理许可

- 连接配额必须随接受事件、TLS 握手及读写会话转移所有权，所有终止路径恰好归还一次；清理旧连接不得移除相同地址的新连接。
- 每连接处理许可覆盖排队、handler 执行及响应入队；panic 也必须释放许可，超限和零许可保留拒绝并告警语义。
- 正常读取 EOF 排空已接收请求及其响应；错误和心跳驱逐终止读写两端，不得持有 DashMap guard 跨异步等待。

### 10.11 服务端 I/O 超时

- 读写超时配置必须传入明文与 TLS 共用的实际异步 I/O；零值禁用，读取有进展即续期，不作为完整帧总期限。
- 写入期限覆盖单次响应写入及缓冲刷出（含 TLS 小响应刷出与 Spate 多流缓冲派发），不等待对端确认；最终关闭另计期限并等待传输层 ACK/FIN/close_notify，超时必须显式报错并回收会话，不得重试可能已部分写出的响应。
- 回归覆盖空闲读取、半帧停滞、读取续期、部分写入、缓冲刷出/刷新和关闭阻塞，以及零值兼容性。

### 10.16 全局连接准入

- 全局连接上限必须在 accept 后立即预留，并随排队、握手和会话转移；不能以在线表长度代替准入计数。
- 全局和每 IP 许可在失败、EOF、超时及取消后均由连接所有权恰好释放一次。

### 10.17 服务端任务所有权

- 服务端 owner 是取消信号的唯一持有者；worker、handler、分派、读写、心跳和限流清理任务不得延长 owner 生命周期。
- 取消入口、释放未启动实例或初始化失败必须释放后台任务和 AppState；强制取消不承诺队列排空或 TLS 优雅关闭。

### 10.18 TLS 握手隔离

- TLS 初始化须在业务 worker 外执行，以 worker 数为独立并发上限，先取得许可再创建任务；超限立即拒绝，不无限 detach。
- 初始化须保留全局/每 IP 配额和既有握手超时，成功、失败、超时和 owner 取消均回收资源；回归覆盖已有 TLS 请求持续响应。

### 10.19 服务端启动错误

- `LynnServer::start()` 返回 `lynn_tcp::Result<()>`；监听绑定和 TLS 初始化错误必须保留类型并返回调用方，不得只记录日志后正常完成。
- 示例和下游监督任务必须处理启动结果；回归覆盖端口占用的 `AddrInUse` 与 TLS 初始化失败。
- 事件任务池大小为零必须在监听前返回配置错误；新旧 setter 共用此约束，回归覆盖零值拒绝与正值正常请求。

### 10.20 服务端传输指标

- 自动指标仅采集服务端，连接观测所有权随准入许可转移，所有终止路径恰好关闭一次；TCP/TLS 初始化失败不得泄漏 active。
- 网络字节按成功读写的实际长度统计，消息发送计数须在完整写入传输层缓冲并完成缓冲刷出后增加，不等待传输层 ACK；TLS 统计框架字节，不冒充线路流量或确认交付。
- 内置自动采集和手工业务指标必须区分；禁止在示例中伪造内存/连接数据，取消时未排空队列的丢弃统计限制须明确。
- 指标回归须隔离全局指标污染，覆盖真实 TCP/TLS、异常关闭、并发连接和精确字节差值。

### 10.21 可选 KCP 传输

- `kcp` 默认关闭，双端使用 `with_kcp` 显式选择；单实例不自动回退或同时监听。未启用 `kcp-tls` 时 TLS+KCP 必须显式拒绝。
- 使用 kcp-ovo 0.11.0 底层控制块及有界适配，保持现有帧/业务层不变；明文 KCP 会话没有加密认证，不兼容标准 KCP 或上游高层 API。
- 会话先取得总数/每 IP 配额再分派，地址与 conv 同时区分报文；活跃旧会话不被不同 conv 抢占，失效后清理；owner 持有 driver，Drop 必须取消。
- KCP flush 等待已写字节的传输 ACK，shutdown 等待有序 EOF 确认；均不代表业务交付，强制释放不承诺排空。
- KCP 保持 10 MiB 帧 body 上限；适配发送分片、接收队列及逐会话报文队列均有界。
- CI 包含 `kcp`、`client,kcp`、`server,kcp`、`client,server,kcp`；回归覆盖 UDP 仿真、背压、重连、取消及独立进程双传输。
- 依赖升级须保留应用自选全局分配器、fast/normal 连续超时退避及新 RTO 重传期限回归；0.5.2 起已解除上游 #36/#38，不能仅凭发布状态认定本项目组合通过。0.6.0 回归另覆盖输入缓冲复用、单段/多段接收与乱序重复报文后的窗口恢复。
- KCP 默认采用自定义 fast（nodelay/10ms/fastresend=2/nocwnd），新数据及 ACK 立即驱动；normal 保留周期输出。底层参数必须验证，不得启用破坏 HELLO/DATA/EOF 边界的原生 stream_mode。
- 性能测试须独立统计请求和响应、校验内容；不得用响应数反填请求数证明无丢失。TCP/KCP 丢包比较须使用同条件包级网络仿真，不能以 TCP 应用代理替代。
- 高丢包研究保留每轮退出码、请求/响应差值及 qdisc 统计，不删除失败轮次；有限接收期限内的缺失回复不能直接认定为协议永久丢失。
- 依赖复测说明存放于 `docs/kcp-v0.5.2-validation.md`、`docs/kcp-v0.6.0-validation.md`、`docs/kcp-v0.8.0-validation.md` 和 `docs/kcp-v0.11.0-validation.md`，原始数据存放于 `docs/benchmark/`；新旧依赖版本结果分开存档，不覆盖历史数据。性能升级须同源码配对复跑，使用独立 target 并记录二进制哈希；所有构建完成后串行测量，不能把上游微基准收益直接当作本项目端到端收益。
- KCP 发布说明须链接 `docs/kcp.md` 的双端配置、迁移和建议场景，区分发布前实测与发布验证；版本更新不得重命名旧性能样本或承诺普遍快于 TCP。
- v2.4.2 起锁定 kcp-ovo 0.8.0，v2.7.2 起升级至 0.11.0；即使是补丁发布，也须说明公开的 `KcpConfig.protocol` 存在上游版本类型边界，直接传入旧版上游配置的应用需同步升级或使用 `lynn_kcp::KcpOptions` 重导出。
- 上游切片头部解析仅推进头部游标，不保证剩余切片等于声明 payload；必须保留声明长度相等检查及完整报文输入，回归覆盖 HELLO 声明长度偏短/偏长、尾随字节和合法握手。

### 10.22 后台广播

- 广播句柄不持有 server owner 或强引用在线表；启动前及停止后显式报错，不得保活 I/O、后台任务或 AppState。
- 每次记录目标连接的 sender 快照，对有界写队列非等待入队并报告 enqueued/full/closed；不持 DashMap guard 跨等待，不重定向至同地址的新连接，不改变 Handler 的等待背压。
- 广播复用长度校验、实例帧标记和共用 writer；入队不代表交付。回归覆盖满队列隔离、关闭/取消、双实例、空/超限 payload、实际 TCP/TLS/KCP 和发送指标。

### 10.23 请求中间件

- `server` 提供全局及路由级异步链，注册顺序即进入顺序，全局始终包住路由；启动前冻结，重复路由覆盖 Handler 与本地链。
- `Next` 与请求单次消费，不允许重试/重新分派；请求身份与 payload 只读，请求类型表首次插入才分配，`RequestContext` 冻结只读且缺失返回 None，与全局 AppState 分开。
- 空链保留原 Handler 快路径；非空链复用冻结计划，不每层 spawn，不提前释放处理许可；正常 EOF 等待整链与最终响应入队。
- 未处理错误在根部记录一次并计一次 dropped，不回发内部错误、不关闭健康连接；响应替换须走现有长度校验，主动广播不经过入站链。
- Handler 耗时只包含终端调用/参数解析，短路无样本；timeout 不回滚副作用，panic/取消不保证 async 返回阶段运行。
- 示例不得记录凭据/payload 或默认放行身份；性能比较保留基线/空链/透传/组合链的独立进程原始数据与失败轮次，不将全进程分配当作纯 Handler 分配。
- 广播和请求中间件自 v2.5.0 发布；发布前的 `v2.4.2-middleware-apple-m1-pro` 性能存档须保留原名、版本与哈希，不得将版本更新描述为重新测量。

### 10.24 启动就绪

- `startup_handle()` 只观察一次初始化结果；真实绑定地址必须取自 TCP listener、KCP UDP socket 或 Spate UDP endpoint，配置校验、TLS acceptor 与 worker 准备完成后才报告成功。
- 失败观察保留类型化状态，`start()` 原错误不降级；成功前取消或 owner Drop 必须唤醒等待，晚等待保留结果，观察者不保活资源。
- 就绪不代表实时健康或客户端已连接；动态端口示例直接绑定 `:0`，不得预选端口后释放再绑定或依赖探活。

### 10.25 客户端连接状态订阅

- `client` 的连接状态由监督任务单点发布，`is_connected()` 从同一快照与通道存活状态派生；首次传输初始化成功为第 1 代，每次重连成功递增。
- 订阅仅保留最新快照，允许合并中间变化，不承诺逐帧代次或跨通道排序；慢订阅者不能阻塞监督任务，订阅不能保活 owner。
- 未启动及初次失败返回 None；重试耗尽发布 Stopped 后关闭，Drop/启动取消/再次启动以旧通道关闭为结束信号，缓存 Connected 不代表在线。再次启动须重新订阅，代次仅在同一监督生命周期内比较。
- 正常终止须先关闭发送准入与接收生产端，再发布 Stopped，不能让观察者收到终态后仍成功入队。
- 文档先复制并读取初始快照，再等待 changed 并处理关闭；回归覆盖多订阅、慢读取、接收并发、重试结束及 TCP/TLS/KCP/Spate 初始化与取消边界。

### 10.26 原会话能力

- 请求入队时绑定原 `SessionHandle`，延迟执行不得按地址重查；`SessionId` 在实例及连接代次间隔离，应用清理须比较身份。
- 定向推送使用弱队列引用、公共长度校验、实例帧标记和共用 writer；非等待反馈 Enqueued/Full/Closed，不保活 owner、I/O 或 AppState，不改变 Handler 响应背压。
- 观察器独立于发送权限，保留可重复等待的终态；终态须在读写 transport 两端及 KCP driver 实际释放后通知，正常 EOF 先排空请求链及响应并完成 writer shutdown，不能以读 EOF 或发出 abort 代替。
- Handler/中间件持有处理许可时不得等待原会话最终关闭；有界示例须先注册返回再后台推送/等待，说明授权、重连、入队非交付和副作用边界。

### 10.27 服务端限时排空

- 同一服务端的取消/排空状态由轻量共享句柄引用，不在每个请求内逐字段克隆或为事件额外装箱；取消发送端仍只由 server owner 持有。

- `start_with_shutdown` 只接收应用信号，初始化失败保持原错误；总期限从观察到信号计算，零期限强制取消，结果区分正常、失败及超时。
- 停止准入与连接注册、请求入队、后台广播及 SessionHandle 定向推送共享同步边界；发送须持有准入许可直到队列预留及入队完成。新会话及待决 TLS 握手不得越过边界，已入队请求包括中间件返回阶段及最终响应入队。
- 所有 draining writer 等待全实例请求屏障，保留跨连接响应；队列关闭后仍写完已成功入队的消息。Drop/abort 与错误帧/驱逐保持既有立即取消语义。
- KCP 禁止新会话但保留既有 DATA/ACK/EOF 分派；写入、flush、关闭、ACK 和任务释放共用一个期限，必须等待真实 writer、driver 及其持有的状态/配额释放后返回。
- 任务完成计数必须在 future 资源析构后通知；取消前未轮询、等待中取消、正常返回与 panic 均须以析构探针覆盖，不能依赖独立 async 捕获的隐式释放顺序。
- 连接排空计数须由共享 transport 持有并在两半实际析构后释放；KCP driver 另持计数直到任务退出及错误记录完成，不能在 Session 清理或发出 abort 时提前停掉 listener。回归使用跨线程析构门闩并保留真实 listener 失败报告。
- KCP+TLS 排空须取消未认证握手，认证完成后的注册仍持准入许可；真实 mTLS 回归覆盖已入队推送及响应、close_notify/EOF、ACK 丢失超时与边界后发送拒绝，返回前观察器和 driver 均已关闭。
- 超时不重试部分写出的帧、不回滚副作用、不代表业务交付；文档说明协作式取消和非让出同步代码不能抢占，示例须临时端口、自带客户端、校验完整响应并有界退出。

### 10.28 TLS-over-KCP

- `kcp-tls` 默认关闭，复用现有 `kcp`、`tls` 依赖；双端必须同时配置 KCP/TLS，使用独立 `\0lynn-kcp/2` HELLO，不回退明文或 TCP，不更改旧明文线路。
- 只启用 TLS 1.3，强制 CA 与名称校验，保留可选 mTLS 的成对身份校验；拒绝 `danger_accept_invalid_certs`，禁用 0-RTT、恢复、tickets 和 half-RTT 应用数据。
- 客户端总期限覆盖 KCP、TLS 及加密的服务端认证确认，确认前不得报告 Connected。服务端按 worker 数限制握手并发，先取得许可再创建任务，10 秒总期限从准入开始；认证前不得进入 Handler 或广播在线表。
- 逐帧把 TLS 记录刷出到传输层缓冲（KCP 队列），不逐帧等待底层 KCP ACK；正常关闭先 close_notify 再有序 EOF 及 ACK 等待，异常截断报错，Drop/abort 仍为强制取消。握手、背压与 owner 取消须回收 driver、AppState、任务和连接许可。
- 原会话观察必须同时等待 TLS 读写两端及底层 KCP driver 释放；定向发送复用已认证会话，不跳过认证确认或向重连后的新会话转发。
- TLS 只保护完整 Lynn 业务字节流，KCP 控制字段及 ACK 仍不认证，不承诺抗伪造/放大/DoS 或业务交付；指标只计框架明文字节，不计 TLS 确认、握手、记录开销或重传。
- 保留 1400 字节 UDP 上限、10 MiB body、KCP 既有有界队列并记录 TLS 额外缓冲。回归覆盖证书负例、IPv4/IPv6、模式不匹配、密文修改/重放、弱网、慢握手隔离、关闭与取消。
- CI 包含 `kcp-tls`、`client,kcp-tls`、`server,kcp-tls`、`client,server,kcp-tls`，并保留 `client,server,kcp,tls` 验证未启用组合的拒绝行为。双语配置须编译并做内容一致性回归；独立进程比较保留失败轮次，不将回环结果推广为公网保证。
- KCP+TLS 性能存档保留采样时的 v2.5.0 开发版本与哈希，首次密钥编码失败和 named-curve 完整复测分别留存；建连时间按整批含重试计量，分配/CPU/RSS 按服务端全生命周期计量，不冒充纯握手或 Handler 内部成本。

### 10.29 v2.6.0 发布记录

- 启动就绪、客户端状态、原会话推送/关闭观察、限时排空和 TLS-over-KCP 归入 v2.6.0；版本更新同步 Cargo、双语 README、当前配置示例、中文日志及英文版本历史。
- 最终集成的功能验证与版本/package 预检分别记录；v2.5.0 KCP+TLS 开发性能样本保持原名与哈希，不得将版本更新描述为重新测量。GitHub Release 和 crates.io 必须分别核实。

### 10.30 Spate UDP 传输

- `spate` 默认关闭，精确锁定 `spate-udp =0.1.0`（MSRV Rust 1.100.1，依赖 `tokio ^1.54.1`、`bytes ^1.12.2`）；本项目同步锁定 Rust 1.100.1、Tokio `=1.54.1`、bytes `=1.12.2`。当前分支保持 crate 版本 `2.6.0`，不创建 `docs/update_logs/` 日志、不升级版本、不打 tag。
- 纯 Spate 传输：双端使用 `with_spate(SpateConfig)` 显式选择；服务端 `TransportListener::bind` 与客户端 `ConnectionParams::from_config` 在 `with_spate` 与 `with_kcp` 混用时始终返回 `LynnError::Config`（`Spate cannot be combined with KCP`），未启用 `spate-tls` 时 `with_spate` 与 `with_tls` 混用同样返回 `LynnError::Config`（`Spate cannot be combined with TLS`），不得静默回退 TCP 或降级；启用 `spate-tls` 后的 TLS-over-Spate 契约见 §10.35。禁止使用 `compile_error!`，因为 CI `--all-features` 会同时启用 `tls`、`kcp`、`kcp-tls`、`spate`、`spate-tls`。
- 适配层：HELLO 固定 `\0lynn-spate/1` 双向回显确认就绪；单流 `STREAM_ID = 1`，`SpateConfig::validate()` 强制 `endpoint.max_concurrent_streams == 1`、`flush_timeout` 非零（`None` 表示无限等待）并保留上游 `EndpointConfig::validate()` 错误；默认 `log_migrations = false`、`idle_timeout = Some(60s)`、`flush_timeout = Some(30s)`。
- `SpateStream` 必须提供真实 `poll_flush` 与 `poll_shutdown`：包装 `Connection::flush()` 并受 `flush_timeout` 约束，超时返回 `ErrorKind::TimedOut`（`Spate flush timed out`）；`poll_shutdown` 先驱动上游 `Stream::poll_shutdown` 入队 FIN，再等待同一期限的 ACK 刷新。`flush` 只代表传输层 ACK，不代表业务交付；失败不重试可能已部分写出的帧。
- 服务端准入：`SpateListener::bind` 在 `Some(max)` 时把 `endpoint.max_connections` 压到 `<= max.max(1)`，`None` 时仍受上游 `max_connections` 默认 10,000 约束；握手并发以 `server_max_reactor_taskpool_size` 为信号量上限，从准入开始 10 秒总期限，先取得 `ConnectionObservation`、全局/每 IP/速率许可与 `try_admit`，读取/校验 HELLO、回显并 `Connection::flush()`，再次 `try_admit` 后才进入 reactor/在线表；失败、超时、取消须释放全部许可。draining 期间保持 UDP endpoint 存活但丢弃新连接。
- 客户端按目标地址族绑定临时 UDP socket，生成非零 CID（`RandomState` 哈希本地端口，非安全令牌），`open_stream(1)`、写并 flush HELLO、校验回显；整体受 `connect_timeout_secs` 约束，沿用重试与 `ConnectionState` 语义；释放 owner 取消任务与上游 actor。`startup_handle()` 的真实地址来自 UDP endpoint；`SessionObserver` 的 Spate completion 由 `SpateStream` wrapper 析构关闭。
- 必须如实披露 `spate-udp 0.1.0` 原生边界，不得夸大保证：
  - 明文、无认证/加密；HELLO 不是认证，任意合法数据报可触发连接/握手（受配额约束），仅限可信网络；不提供抗源地址伪造、放大或 DoS 防护。
  - 无按序接收流控：按序就绪数据进入 `mpsc::unbounded_channel()`，`max_stream_ooo_bytes` 只限制乱序缓冲；慢读端可能无界增长，应用须限制请求速率/payload。
  - 连接迁移无路径校验：已有 CID 的任意源地址合法数据报立即更新 `peer_addr`；Lynn 在线表/广播/`InputBufVO` 地址仍以握手初始 `SocketAddr` 为键；CID 非秘密；默认 `log_migrations=false` 避免 stdout 泄露。
  - DPLPMTUD 候选 4096/8960 不可独立关闭：默认 `max_chunk_size=1337` 在 32 个已确认包预热后仍探测并提升到 4096/8960（受 9181 上限约束），只有 `max_chunk_size >= 8960` 时初始即完成、不再探测。
  - `idle_timeout` 在成功发送与入站数据报时均刷新，不可达对端有在途重传时可能长期不回收；`flush_timeout` 仅约束 flush/shutdown；Drop/abort 异步取消；`Connection::close` 不可靠，适配不依赖它。
  - `poll_read` 的 EOF 与连接终止/错误可能同为 `Ok(0)`；框架非法帧仍显式终止并释放会话。上游 `Stream::poll_flush` 为空操作，必须由适配层补齐；`SessionObserver` 无上游 `wait_closed`，仅近似 wrapper 释放，不能证明 actor 退出或对端 ACK。
- 指标仅统计服务端框架字节与帧，不含 UDP/IP 头、Spate ACK、重传、DPLPMTUD 探测或握手开销；发送消息计数在完整写入并刷新后增加；不得把传输 ACK 当作业务交付证明。
- 回归：`tests/spate_dependency_contract.rs`（`std::alloc::System`、配置校验、`ReliabilityState`、`StreamRecvBuffer`）、`tests/spate_transport.rs`（多路由/AppState/空与近 10 MiB 帧、多客户端、限流与不可达、互斥拒绝、畸形帧恢复、确定性 UDP 丢包/重复/延迟/乱序中继、重连/`ConnectionState`/`Stopped`、并发精确 payload 与指标、IPv6/自定义 marks）、`tests/spate_draining.rs`、`tests/spate_process.rs`、`tests/readme_spate_config.rs`、`src/infrastructure/spate/tests.rs`、`src/application/server/server_shutdown_spate_tests.rs` 及既有 `server_readiness`、`background_broadcast`、`session_handles`、`middleware_transport` 的 Spate 分支。
- 示例、文档与 CI：新增 `examples/spate_echo.rs`、`docs/spate.md`、双语 README 的 Spate 章节与配对配置回归；CI feature 矩阵包含 `spate`、`client,spate`、`server,spate`、`client,server,spate`、`client,server,spate,tls`、`client,server,spate,kcp`；基准入口 `bench_echo_server`、`examples/middleware_bench_server.rs` 与 `benches/benchmark.rs` 支持 `LYNN_BENCH_TRANSPORT=spate` 并在 JSON meta 记录 `transport: "spate"`。Debian 13 `tc netem` 132 轮对照见 `docs/spate-performance.md`，脚本 `benches/spate_compare.py`，原始数据 `docs/benchmark/v2.6.0-arm64-tcp-kcp-spate-study.json`；结果仅适用于所述环境与负载，不声明普遍性能优势，目标网络实测前不得推广回环或单一仿真结果。

### 10.31 v2.7.0 发布记录

- 可选 `spate` 传输（`spate-udp =0.1.0`）以及 Rust `1.100.1`、`tokio =1.54.1`、`bytes =1.12.2` 工具链/依赖升级归入 v2.7.0；版本更新同步 `Cargo.toml`、`Cargo.lock`、双语 README、当前配置示例、`METRICS.md`、`docs/kcp.md`、`docs/spate.md`、中文更新日志 `docs/update_logs/v2.7.0.md` 及英文版本历史 `docs/version.md`。
- 发布前 `tc netem` 三方对照样本保留采样时的 `v2.6.0-arm64-tcp-kcp-spate-study.json` 原名、集成提交哈希 `963f20c` 与全部失败/不完整轮次，不得将版本更新描述为重新测量；GitHub Release 和 crates.io 发布必须分别核实。

### 10.32 spate-udp 0.1.2026121723 升级与 v2.7.1 发布记录

- 将 `Cargo.toml` / `Cargo.lock` 的可选 `spate-udp` 精确锁定升级至 `=0.1.2026121723` 并随 `v2.7.1` 发布；同步 `Cargo.toml`、`Cargo.lock`、双语 README、当前配置示例、`METRICS.md`、`docs/kcp.md`、`docs/spate.md`、中文更新日志 `docs/update_logs/v2.7.1.md` 及英文版本历史 `docs/version.md`（不修改 `v2.7.0` 历史更新日志与 `v2.6.0-arm64-tcp-kcp-spate-study.json` 基线样本）。
- 上游边界更新（适配层契约与互斥不变）：DPLPMTUD 探测阶梯上探至 `4096/9181`（`PMTU_WARMUP_ACKS=4` 预热，`max_chunk_size=9181` 时初始完成不再探测），连接有界写通道容量 `32`（`STREAM_WRITE_BLOCK = 64 KiB`）、demux 批通道容量 `128` 批；明文无认证、无按序接收流控（`mpsc::unbounded_channel()`）、迁移无路径校验、`Stream::poll_flush` 为空操作及 `SessionObserver` 近似析构的原生限制保持不变。
- `benches/spate_compare.py` 动态读取 `Cargo.toml` / `Cargo.lock` 版本写入 `meta`；Debian 13 下发布前同矩阵 132 轮对照结果（采样于 `f19d237` + 升级补丁，含 18 轮 `receive_timeout` 不完整记录与 qdisc 统计）存档于 `docs/benchmark/v2.7.0-arm64-tcp-kcp-spate-0.1.2026121723-study.json`（保留原名与哈希，不把发布动作描述为重新测量），分析报告见 `docs/spate-v0.1.2026121723-validation.md`；GitHub Release 和 crates.io 发布必须分别核实。

### 10.33 kcp-ovo 0.11.0 / spate-udp 0.1.2026121818 升级与 v2.7.2 发布记录

- 将 `Cargo.toml` / `Cargo.lock` 的可选 `kcp-ovo` 精确锁定从 `=0.8.0` 升级至 `=0.11.0`、可选 `spate-udp` 从 `=0.1.2026121723` 升级至 `=0.1.2026121818`，随 v2.7.2 发布；同步 `Cargo.toml`、`Cargo.lock`、双语 README、`METRICS.md`、`docs/kcp.md`、`docs/spate.md`、`docs/kcp-tls.md`、`docs/spate-performance.md`、`docs/version.md` 与 `docs/update_logs/v2.7.2.md`，不改历史更新日志或历史 benchmark。
- 上游边界：kcp-ovo 0.9–0.11 保持公开 API、Trait 实现与 28 字节线格式兼容，0.11.0 修复 4 处批处理末位边界丢弃；本项目仍只用底层 `core::kcp::Kcp`，不接入高层诊断/发送句柄/`close_session` API。spate-udp 0.1.2026121809/1818 的 `WRITE_CHANNEL_CAPACITY = 8`、`STREAM_WRITE_BLOCK = 256 KiB`、`MAX_INFLIGHT_BYTES = 512 KiB`、`DEMUX_SLAB_CAP = 1 MiB`、`PMTU_WARMUP_ACKS = 2`；1818 修复双向 FIN 的 `max_concurrent_streams` 配额泄漏和超限入站流静默 ACK，新增 `MAX_CLOSE_REASON_LEN = 9195` 与 `Connection::close` 的 `InvalidInput` 边界。`EndpointConfig::validate()` 非法文案合并为 `invalid endpoint configuration limit`，`tests/spate_dependency_contract.rs` 同步 7 处断言。原生 Spate 边界（明文无认证、无按序接收流控、迁移无路径校验、DPLPMTUD 不可关闭、`Stream::poll_flush` 空操作、`SessionObserver` 近似）保持不变。
- 发布前验证：Debian 13 aarch64 下 `fmt`、默认/全特性严格 `clippy`、严格 `rustdoc`、`cargo test --locked`（37 suites / 232 passed）、`cargo test --locked --all-features`（45 suites / 358 passed）与 `cargo publish --dry-run --locked --registry crates-io` 通过。最终 `0.1.2026121818` 未重跑 21 个 feature 组合矩阵（`0.1.2026121809` 阶段曾 21/21 通过，其中 `client,server,spate,kcp` 一次偶发 Cargo 测试二进制未执行，单独重跑 42 suites / 302 passed）。
- 132 轮 `tc netem` 复测（采样于 `29a4e28` + 升级补丁，`crate_version=2.7.1`）存档于 `docs/benchmark/v2.7.1-arm64-tcp-kcp-spate-0.1.2026121818-study.json`（SHA-256 `1f79baad7d13c3ba443b8bfc6ffc182853be390ddbf062515552d10fc8638dda`）：115 valid / 17 invalid（TCP 13 / KCP 2 / Spate 2），缺失 59；qdisc Sent 9,943,080 / dropped 799,166 / requeues 12,455；报告见 `docs/kcp-v0.11.0-validation.md` 与 `docs/spate-v0.1.2026121818-validation.md`。基线 `v2.7.0-arm64-tcp-kcp-spate-0.1.2026121723-study.json` 保留原名；本轮 Spate `loss30` c32 2,094.7→4,731.7 RPS (+125.9%)，`weaknet_reorder_dup_loss5` c1 29.3→18.2 (-37.9%，波动大)。GitHub Release 和 crates.io 发布必须分别核实。


### 10.34 v2.8.0 深度性能优化、代码精简与发布记录

- 将事件驱动调度（`EventManager` + 16 分片 64B 对齐 `AdmissionShard` + 无锁 `Activity` + `AtomicU64` `LastActive` + 无锁 `DashMap<IpAddr, VecDeque<Instant>>` 限流 + `FrozenRoutes` O(1) 路由表 + `ParamContext<'_>` 首轮同步快路径）、全链路零拷贝 I/O（`TcpStream::into_split()` + 16 KiB `BigBufReader::read_from` + `Bytes` 切片/传递 + 8 KiB slab `encode_buf` + `write_timeout_secs == 0` 64 KiB 写入合并）与跨分层代码瘦身（移除 `validation/`、`message_codec.rs`、`ToLynnError` 与未用 `anyhow` 依赖；宏精简配置构建器/流委派/Prometheus 注册）归入 `v2.8.0` 并合入 `main`。
- 补充 `src/application/client/client_write_tests.rs` 缺失的 `#[cfg(feature = "tls")] use tokio::io::AsyncReadExt;`，保持所有 feature 组合编译、文档与 Clippy 严格无告警。
- 在 Apple M1 Pro（macOS loopback，128 B payload，3 s 预热 + 10 s 测量，64/256/1024/4096 并发）存档标准化基准至 `docs/benchmark/v2.8.0-apple-m1-pro.json`，并同步更新双语 README（新版性能直接展示，历史 `2026.09.05` 与 `v1.1.x/v1.2.x` 性能全部折叠保留）、`METRICS.md`、`docs/kcp.md`、`docs/spate.md`、`docs/version.md` 与 `docs/update_logs/v2.8.0.md`。发布 `v2.8.0` 后须分别核实 GitHub Release 与 crates.io 发布结果。


### 10.35 Spate UDP + TLS 1.3（feature `spate-tls`）

- `spate-tls` 默认关闭，启用 `spate` 与 `tls`；双端同时配置 `with_spate(SpateConfig)` 与 `with_tls(...)` 才选择 TLS-over-Spate。未启用 `spate-tls` 时，`with_spate` 与 `with_tls` 混用仍在服务端 `TransportListener::bind` 与客户端 `ConnectionParams::from_config` 返回 `LynnError::Config`（`Spate cannot be combined with TLS`）；`with_spate` 与 `with_kcp` 始终拒绝。禁止 `compile_error!`，CI `--all-features` 同时启用所有传输 feature。
- 模式与线路：`Mode::{Plain, Tls}`；明文 HELLO `\0lynn-spate/1`，TLS HELLO `\0lynn-spate/2`，TLS 服务端确认 `\0lynn-spate-tls/ready`（`TLS_READY`）。双端模式必须一致，无自动探测或降级；服务端 `StreamAcceptor::SpateTls` 在业务 worker 外完成 TLS 1.3 握手并写入并 flush 加密确认后才进入 reactor/在线表。
- 安全基线：复用 `build_client_tls_mode` / `build_server_acceptor_mode`，仅 TLS 1.3；强制 CA 与名称校验（默认从 SocketAddr 提取 IP SAN，显式 `server_name` 优先）；安全模式拒绝 `danger_accept_invalid_certs`（`TLS over UDP requires certificate verification`）；禁用恢复、tickets、0-RTT 与 half-RTT 应用数据；可选 mTLS 保留成对证书/私钥校验。
- 客户端：一次 `try_connect` 的 `with_connect_timeout_secs` 总期限覆盖 Spate 绑定/HELLO、TLS 握手与加密确认；`ConnectionState` 仅在确认后发布 `Connected`，重试使用新 UDP socket/CID 与全新 TLS 会话。取消/失败释放临时 UDP socket、上游 `ConnectionActor` 与许可。
- 服务端准入：`SpateListener` 保持握手信号量上限为 `server_max_reactor_taskpool_size`、全局/每 IP/速率许可与 `try_admit`，10 秒总期限从准入开始，draining 期间取消待决握手并丢弃新连接；TLS 模式下 `SpateStream::accept` 校验 `\0lynn-spate/2` 后交给 `StreamAcceptor::SpateTls`，整个流程受同一期限约束。失败/超时/取消释放所有许可与 Spate 路由。
- 刷新/关闭：底层 `SpateStream::poll_flush` 包装 `Connection::flush()` 受 `flush_timeout`（默认 30s，零值拒绝，`None` 无限）约束，超时 `Spate flush timed out`；连接写路径只使用缓冲刷出（派发多流待发帧并交给上游写队列），不逐帧等待整条连接 ACK；`poll_shutdown` 先入队 FIN 再等待同期限 ACK。TLS 正常关闭先 `close_notify` 再 FIN/ACK；缺 `close_notify` 的 EOF 是 TLS 截断错误；Drop/abort 为强制取消，不依赖不可靠的 `Connection::close`。
- 观测与指标：`LynnStream::SpateTls(Box<TlsStream<TransportFlush<SpateStream>>>)`（`TransportFlush` 将 TLS 记录刷出到传输层缓冲而不等待 ACK）；`split_transport` 通过 `MeasuredIo` 统计解密后的框架明文字节，`SessionObserver` 关联 `SpateStream::completion()`（wrapper 析构时同步关闭；仅近似 wrapper 释放，不证明 actor 退出或对端 ACK）。`SessionHandle` 私发复用同一已认证连接。
- 原生边界如实披露：Spate CID/ACK/重传/HELLO/`TLS_READY` 不认证；无按序接收流控；迁移无路径校验；DPLPMTUD 不可关闭（数据报可大于 1400 字节）；`idle_timeout` 刷新语义；服务端丢弃 Connection 不发关闭帧，迟到数据报可让上游 demux 重新创建入站路由并占用配额直至握手完成或 10 秒期限（受准入约束）。文档见 `docs/spate-tls.md`，原生边界见 `docs/spate.md`。
- 回归：`src/infrastructure/spate/tls_tests.rs`（真实 TLS 1.3/full handshake、小刷新/干净关闭/截断 EOF、密文篡改/跨连接重放、安全配置禁用 tickets/拒绝无验证/残缺身份、取消释放两端 UDP socket）；`tls_lifecycle_tests.rs`（10 秒半握手总期限与许可回收、客户端 Spate/TLS 握手取消释放 socket、加密确认前不 Connected、单次总期限共享、owner Drop 关闭订阅）；`tls_frame_tests.rs`（分片/粘包/非法帧关闭与单槽替换；需在发送非法帧前等待上一响应 ACK 到达，避免迟到 ACK 触发上游路由重建）；`tls_session_tests.rs`（observer 等待 TLS 两半与 Spate completion、mTLS 私发与关闭隔离）；`tls_draining_tests.rs`（mTLS 排空推送/响应/close、待决半握手取消、缺失响应 ACK 超时、未认证 driver/许可回收）；`tests/spate_tls_transport.rs`（路由/AppState/广播/大帧/明文指标、IP/DNS/mTLS 负例、中间证书链、客户端状态代次与重试、模式不匹配与 owner 取消、丢包/重复/乱序/延迟中继）；`tests/readme_spate_tls_config.rs` 校验双语 README 片段一致。
- 示例/文档/CI：`examples/spate_tls_echo.rs`、`docs/spate-tls.md`、双语 README、`docs/spate.md`、`METRICS.md`、CI feature 矩阵新增 `spate-tls`、`client,spate-tls`、`server,spate-tls`、`client,server,spate-tls`，保留 `client,server,spate,tls` 验证未启用组合拒绝。功能分支阶段按用户确认保持 crate 版本 `2.8.0`、不新增 `docs/update_logs/`、不更新 `docs/version.md`、不打 tag；后续发布归入 v2.9.0，见 §10.36。不包含独立进程性能对照，不声明相对 TCP+TLS/KCP+TLS 的性能结论。

### 10.36 v2.9.0 发布记录

- 将 Spate UDP + TLS 1.3（feature `spate-tls`，§10.35）随 `v2.9.0` 发布并合入 `main`；`Cargo.toml` / `Cargo.lock` 版本升级至 `2.9.0`，工具链与锁定依赖（Rust `1.100.1`、`tokio =1.54.1`、`bytes =1.12.2`、`tokio-rustls =0.26.5`、`rustls =0.23.45`、`kcp-ovo =0.11.0`、`spate-udp =0.1.2026121818`）保持不变。
- 同步新增 `docs/update_logs/v2.9.0.md`，更新 `docs/version.md`、双语 README（v2.9.0 亮点与 `=2.9.0` 依赖片段，v2.8.0 基准存档与历史日志链接保留）、`METRICS.md`、`docs/spate.md`、`docs/kcp.md` 与 `AGENTS.md`。
- 本版本不包含独立进程性能对照，不新增或改写 benchmark 存档，不声明相对 TCP+TLS / KCP+TLS 的性能结论。
- 发布前执行 `cargo fmt --all -- --check`、严格 Clippy（默认与 `--all-features`）、`cargo test --locked`、`cargo test --locked --all-features` 与 `cargo publish --dry-run --locked --registry crates-io`；推送 `v2.9.0` tag 触发 `cargo-publish.yml` 与 `release.yml`，GitHub Release 和 crates.io 发布结果必须分别核实。

### 10.37 README 精简拆分与 docs 统一格式

- `README.md` 改为中文精简主入口，新增英文版 `README_EN.md`，删除 `README_ZH.md`；两份 README 保留相同 UI 样式（HTML logo/徽章块）、简介、特点、精简快速开始、示例表、文档导航、开源协议与贡献指南，v2.9.0 版本亮点压缩为单行链接。
- 详细章节按主题迁移至 `docs/`：`quickstart.md`、`configuration.md`、`architecture.md`、`tls.md`、`state.md`、`background-broadcast.md`、`client-reconnect.md`、`protocol-errors.md`、`benchmarks.md`、`faq.md`；复用既有 `kcp.md`、`kcp-tls.md`、`spate.md`、`spate-tls.md`、`middleware.md`、`graceful-shutdown.md`、`session-handles.md`。
- 被主 README 链接的专题文档统一为固定中文模板（标题/概述/配置与用法/行为与边界/示例与验证/相关文档）；`METRICS.md` 保持根目录路径并按模板整理，避免历史链接与文档相对引用断裂；`docs/update_logs/`、`docs/version.md` 与性能/验证存档不改写。
- `tests/readme_tls_config.rs`、`readme_kcp_tls_config.rs`、`readme_spate_config.rs`、`readme_spate_tls_config.rs` 改为读取对应 `docs/*.md` 的配置片段并保持编译一致性断言；英文 README 专题链接指向同一批中文 docs。
- 文档导航与 `AGENTS.md` §10.2/§10.3 同步更新；后续新增专题文档须遵循统一模板并登记到 §10.3。

### 10.38 可配置传输与协议底层参数（Issue #113）

- 本节取代 §10.21、§10.28、§10.30、§10.35 中固定 MTU 1400、固定 16 KiB/64 KiB/128 队列、固定单流与固定 10 秒握手期限的表述；其余安全基线、原生边界与所有权约束保持不变。新增配置项必须在对应 `docs/*.md` 中列出默认值、取值范围/校验与保留限制的原因。
- Spate：`SpateConfig` 透传 `spate_udp::EndpointConfig` 全部字段，新增 `stream_id`（默认 1）、`stream_routes: BTreeMap<u16, u64>`（默认空）与 `handshake_timeout_secs`（默认 10，零值拒绝）；默认覆盖 `max_concurrent_streams = 1`、`log_migrations = false`、`idle_timeout = Some(60s)`、`flush_timeout = Some(30s)`。校验保留上游 `EndpointConfig::validate()`、`flush_timeout` 非零、握手期限非零以及不同 stream id 数不超过 `max_concurrent_streams`；TLS-over-Spate 必须 `max_concurrent_streams = 1` 且只使用一个 stream id，否则显式 `LynnError::Config`（`TLS over Spate requires max_concurrent_streams = 1 and a single stream id`）。多流模式按帧 `method_id` 经 `stream_routes` 选择 stream，缺失时使用 `stream_id`；写侧按需打开/接纳 stream，读侧逐 stream 重组完整帧并轮转排空以避免半帧阻塞其他 stream；EOF 残留半帧显式报错；写侧仍保持单 writer 顺序，不承诺消除写侧队头阻塞。Spate 服务端握手总期限使用 `handshake_timeout_secs`，Spate+TLS 取与 `TlsServerConfig.handshake_timeout_secs` 的较小值。
- KCP：`KcpConfig` 透传 `kcp_ovo::KcpConfig` 全部字段，新增 `chunk_size`（默认 16384）、`buffer_size`（默认 65536）、`packet_queue_size`（默认 128）。仅保留协议/实现必需校验：`stream_mode = false`（Lynn HELLO/DATA/EOF 消息边界）、`mtu` 在 `29..=65507`（28 字节 KCP 头 + UDP 载荷上限）、`interval > 0`、`fastresend >= 0`、`snd_wnd/rcv_wnd/chunk_size/buffer_size/packet_queue_size/idle_timeout_secs` 非零、`chunk_size` 对应分片数 `ceil((chunk_size + 1) / (mtu - 28)) <= 255`（`frg: u8`）且 `rcv_wnd >= 分片数`。KCP 分块、duplex 缓冲、每会话 UDP 队列与 MTU 均按配置生效；KCP-TLS 服务端握手期限来自 `TlsServerConfig.handshake_timeout_secs`。
- TLS：`TlsServerConfig` 新增公开字段与 builder：`handshake_timeout_secs`（默认 10，零值拒绝）、`alpn_protocols`、`max_fragment_size`（`None` 或 `32..=16389`，越界启动报错）、`ignore_client_order`、`send_tls13_tickets`、`max_tls13_tickets`、`max_early_data_size`、`send_half_rtt_data`；`TlsClientConfig` 新增 `alpn_protocols`、`max_fragment_size`（`32..=16389`）、`enable_sni`（默认 true）、`enable_early_data`（默认 false）、`session_resumption: Option<bool>`（`None` 保留 rustls 默认，`Some(false)` 禁用）。`kcp-tls`/`spate-tls` 安全模式除拒绝 `danger_accept_invalid_certs` 外，拒绝并强制关闭 0-RTT、会话恢复、TLS 1.3 tickets 与 half-RTT 应用数据；TCP+TLS 保留这些可配置项并默认关闭 0-RTT/half-RTT。删除 `const_config::TLS_HANDSHAKE_TIMEOUT_SECS`，`StreamAcceptor::Tls`/`KcpTls` 携带 `handshake_timeout_secs`，TLS 握手超时须传入实际 TCP/KCP/Spate 握手路径。
- 通用：`LynnServerConfigBuilder` 新增 `with_max_receive_bytes_size`（默认 16384，单次读取缓冲大小与 `BigBufReader` 上限增量）与 `with_server_system_channel_size`（默认 64，每连接响应通道容量）；`LynnClientConfigBuilder` 新增 `with_max_receive_bytes_size`（默认 16384）。服务端零值在 `start()` 绑定前返回 `LynnError::Config`；客户端零通道/接收大小在创建 channel 前返回配置错误，不得 panic。`BigBufReader::with_max_receive_bytes_size` 的缓冲上限为 `MAX_MESSAGE_SIZE + 10 + read_chunk_size`。
- 回归：`tests/configurable_transport_config.rs` 覆盖 TCP 接收/通道配置与零值拒绝、Spate 多流与自定义 `stream_id` 真实往返、原始 Spate 对端验证按方法路由与读侧无队头阻塞、Spate+TLS 多流拒绝、KCP 自定义协议/分块/队列真实往返与非法配置启动拒绝、TLS 自定义 rustls 选项与握手超时关闭静默连接及非法配置启动拒绝；对应单元测试覆盖 `SpateConfig`/`KcpConfig`/`TlsServerConfig`/`TlsClientConfig` 默认值与校验、`BigBufReader` 自定义读取块、`LynnUser` 通道容量、客户端零值及 Spate+TLS 多流拒绝。文档同步更新 `docs/configuration.md`、`docs/spate.md`、`docs/kcp.md`、`docs/tls.md`、`docs/kcp-tls.md`、`docs/spate-tls.md` 与 `docs/architecture.md`，不修改历史 `docs/update_logs/`、`docs/version.md` 或性能存档。

### 10.39 v2.10.0 发布记录

- 将可配置传输与协议底层参数（Issue #113，§10.38）随 `v2.10.0` 发布并合入 `main`；`Cargo.toml` / `Cargo.lock` 版本升级至 `2.10.0`，工具链与锁定依赖保持不变（Rust `1.100.1`、`tokio =1.54.1`、`bytes =1.12.2`、`tokio-rustls =0.26.5`、`rustls =0.23.45`、`kcp-ovo =0.11.0`、`spate-udp =0.1.2026122000`）。
- 同步新增 `docs/update_logs/v2.10.0.md`，更新 `docs/version.md`、双语 README（v2.10.0 亮点与 `=2.10.0` 依赖片段）、`docs/configuration.md`、`docs/quickstart.md`、`docs/spate.md`、`docs/kcp.md`、`docs/tls.md` 与 `AGENTS.md`。
- 发布前执行 `cargo fmt --all -- --check`、严格 Clippy（默认与 `--all-features`）、`cargo test --locked`、`cargo test --locked --all-features` 与 `cargo publish --dry-run --locked --registry crates-io`；推送 `v2.10.0` tag 后触发 `cargo-publish.yml` 与 `release.yml`，GitHub Release 和 crates.io 发布结果必须分别核实。

### 10.40 连接写路径缓冲刷出（Issue #116）

- 客户端 `write_pump` 与服务端 `LynnUser` writer 不再逐帧等待传输层 ACK；KCP/KCP-TLS/Spate/Spate-TLS 连续帧交给传输层发送窗口流水线处理，发送窗口、重传与 ACK 由 KCP/Spate 控制，`lynn_tcp` 层不新增 flush 策略配置项。
- 连接级 `LynnStream::poll_flush` 与 `FlushToTransport::poll_flush_buffered` 只做缓冲刷出：TCP 无额外动作，KCP 写入已进入 duplex 缓冲后直接完成，Spate 单流直接完成、多流驱动 `dispatch` 把完整帧派发到上游 stream；TLS-over-KCP/Spate 通过 `TransportFlush<T>` 包装内层流，TLS record 仍每帧刷出到传输层缓冲但不调用等待 ACK 的底层 flush。底层 `KcpStream::poll_flush` / `SpateStream::poll_flush` 保留等待传输 ACK 语义，`poll_shutdown` 仍等待 KCP ACK/EOF、Spate FIN/ACK 与 TLS close_notify；Drop/abort 仍为强制取消。
- 服务端 `write_timeout_secs` 覆盖单次响应写入及缓冲刷出，不包含等待对端 ACK；最终关闭另计期限并等待传输层确认。`messages.sent_total` 在完整写入传输层缓冲并完成缓冲刷出后增加，不等待 ACK，不代表对端确认或业务交付。
- 对端不可达/丢 ACK 的失败感知推迟到写背压、传输层错误、`idle_timeout`、心跳超时或关闭阶段；不重试可能已部分写出的帧。Spate 上游 `0.1.2026122109` 已修复 `spate#8`（仅当待发字节达到探测目标时才合并为 PMTU 探测包），本 PR 同步将 `spate-udp` 精确锁定升级至 `=0.1.2026122109`（RTO 默认 `70ms`、新增 `max_inflight_bytes` 默认 2 MiB、PMTU 探测退避与 TLP），未修改上游代码。
- 回归：单元测试覆盖连接级缓冲刷出不等待 ACK（KCP/Spate）、Spate 不可达时 shutdown 仍等待 ACK、Spate 多流派发与 TLS 背压；集成测试 `tests/kcp_transport.rs`、`tests/kcp_tls_transport.rs`、`tests/spate_transport.rs`、`tests/spate_tls_transport.rs` 使用测试代码内置延迟 UDP 中继（`tests/support/delay_relay.rs`，不依赖系统 `tc`/`netem`）验证 5 条 1024B 连续 echo 不再按 N×RTT 增长。同步更新 `docs/configuration.md`、`docs/kcp.md`、`docs/spate.md`、`docs/kcp-tls.md`、`docs/spate-tls.md`、`docs/session-handles.md`、`docs/graceful-shutdown.md`、`docs/client-reconnect.md` 与 `METRICS.md`。

### 10.41 v2.10.1 发布记录

- 将连接写路径缓冲刷出（Issue #116，§10.40）与 `spate-udp` 升级随 `v2.10.1` 发布并合入 `main`（PR #117 squash 合并为 `c03f2e2`）；`Cargo.toml` / `Cargo.lock` 版本升级至 `2.10.1`，`spate-udp` 锁定 `=0.1.2026122109`，其余工具链与依赖（Rust `1.100.1`、`tokio =1.54.1`、`bytes =1.12.2`、`tokio-rustls =0.26.5`、`rustls =0.23.45`、`kcp-ovo =0.11.0`）保持不变。
- 同步新增 `docs/update_logs/v2.10.1.md`，更新 `docs/version.md`、双语 README（v2.10.1 亮点与 `=2.10.1` 依赖片段）、`docs/quickstart.md`、`docs/kcp.md`、`docs/spate.md`、`docs/tls.md` 与 `AGENTS.md`；不修改历史 `docs/update_logs/`、历史 `docs/version.md` 或性能存档。
- 发布前执行 `cargo fmt --all -- --check`、严格 Clippy（默认与 `--all-features`）、`cargo test --locked`、`cargo test --locked --all-features` 与 `cargo publish --dry-run --locked --registry crates-io`；推送 `v2.10.1` tag 后触发 `cargo-publish.yml` 与 `release.yml`，GitHub Release 和 crates.io 发布结果必须分别核实。

### 10.42 spate-udp 0.2.2026122207 升级（v2.11.0）

- 将可选依赖 `spate-udp` 从 `=0.1.2026122109` 升级至 `=0.2.2026122207`；同步 `Cargo.toml`、`Cargo.lock`（新增 `rustc-hash 2.1.5`、`socket2 0.6.6`，`libc 0.2.192`）、`tests/spate_dependency_contract.rs`、`docs/spate.md`、`docs/spate-tls.md` 与 `docs/configuration.md`。
- 上游 v0.2 变更：IPv4/IPv6 双栈统一监听；新增 `MaxStreamData`/`MaxData`/`StopSending`/`WindowProbe` 控制帧与按字节接收窗口流控（线协议不兼容 `0.1.x` 对端）；`EndpointConfig` 新增 `global_buffer_bytes`、`send_budget_ratio`、`max_conn_recv_bytes`、`max_send_buffer_bytes`、`max_accept_backlog`，移除 `max_stream_ooo_bytes` 与 `max_stream_recv_bytes`，`max_connections` 默认由 `10_000` 降为 `1_024`；移除 `StreamRecvBuffer::with_max_ooo_bytes`；`EndpointConfig::validate()` 新增每连接 64 KiB 下限与全局预算分摊约束。适配层代码未改动公开 API，`SpateConfig` 仍透传 `EndpointConfig`。
- `0.2.2026122207` 修复 `cherish-ltt/spate#23`：接收任务因致命错误退出时向 demux 发送 Fatal 信号并释放全部路由、终止既有连接；重传、纯 ACK 与流控探测不再刷新 `last_activity`。
- 适配层调整：v0.2 的 `Stream` 体积增大触发 `clippy::large_enum_variant`，将 `SpateStream` 单流变体与 `LynnStream::Spate` 装箱，语义与公开 API 不变。单流 `SpateStream::poll_shutdown` 记录 FIN 是否已入队，等待 `flush` 期间不再重复调用上游 `poll_shutdown`，避免对端收到 FIN 后释放流回发 `StopSending` 被误判为关闭失败。

### 10.43 背压安全闭环（Issue #118 / #119，v2.11.0）

- 默认 `BackpressurePolicy::Wait`：处理许可、响应写通道槽位或响应字节配额不足时等待至 `backpressure_timeout_secs`（默认 30 秒，0 表示无限）；等待期间每秒刷新连接活跃时间，心跳清理不会误断等待中的连接。处理许可（含零许可）与单连接响应队列/字节上限等待超时断开慢连接；全局响应字节预算满超时只丢弃当前响应并保留连接。`BackpressurePolicy::Drop` 保留旧“满即丢”行为，旧 API 与调用代码无需修改即可编译。
- 响应字节预算：`server_single_response_base_bytes`（默认 1 MiB）、`server_single_response_max_bytes`（默认 4 MiB）、`server_global_response_bytes`（默认 256 MiB）；全局占用低于 75% 时单连接可借用至硬顶，达到或超过 75% 后新响应每连接最多排到基准，已排队响应不驱逐，写出并缓冲刷出后释放额度。队列为空且单帧超过当前允许上限时允许放行这一帧，仍受全局预算与 10 MiB 帧上限约束。`server_system_channel_size`（默认 64）继续限制每连接响应队列条数。配置须满足 `0 < base <= hard <= global` 且 `global >= 10 MiB + 10`，非法配置由 `LynnServer::start()` 在绑定前返回 `LynnError::Config`。
- 响应字节计数覆盖已入队与等待队列槽位的编码后完整帧（含帧头尾）；`Wait` 策略下内联 Handler 结果按读取顺序入队，避免并发等待造成同连接响应乱序；处理许可覆盖至响应入队完成。`Drop` 策略保留原有非等待处理许可获取与后台等待入队语义。
- 广播与定向推送：`broadcast()`、`SessionHandle::try_send()` 保持非等待并受同一响应字节配额约束；新增 `BroadcastHandle::broadcast_wait(method_id, payload, timeout)` 逐目标限时等待，超时计入 `full` 且不断开目标，`SessionHandle::send_wait(method_id, payload, timeout)` 单目标等待，超时或全局预算不足返回 `Full` 且不断开连接。两者复用长度校验、实例帧标记、共用 writer 与排空准入边界，超时只丢弃当前响应。
- 指标：新增 `lynn_backpressure_wait_total`、`lynn_backpressure_timeout_disconnect_total`、`lynn_backpressure_timeout_drop_total`、`lynn_backpressure_wait_seconds`、`lynn_response_queue_bytes`、`lynn_response_queue_len`、`lynn_global_response_bytes`；不按连接地址或 IP 打标签，超时丢弃计入 `messages.dropped_total`。
- 边界与不做项：接收侧每连接 `BigBufReader` 仍可按需增长至 `10 MiB + 10 + max_receive_bytes_size`，不计入响应字节预算，本次仅文档披露；不实现关键帧优先级/分类交付、线协议扩展、读缓冲全局预算或完全自动动态调整，不升级版本、不发布、不自动 commit/push。
- 回归：`src/application/server/backpressure.rs` 单元测试、`tests/backpressure.rs` 集成回归（非法配置拒绝、Wait 突发无丢、心跳刷新、全局满超时丢响应保留连接、Drop 策略零许可立即丢弃），以及 `tests/kcp_transport.rs`/`tests/spate_transport.rs` 延迟中继高延迟突发等待测试；既有 `tests/connection_lifecycle.rs`、`tests/middleware_lifecycle.rs` 覆盖零许可等待与 Drop 兼容。文档同步更新 `docs/configuration.md`、`docs/background-broadcast.md`、`docs/session-handles.md`、`docs/graceful-shutdown.md`、`docs/architecture.md`、`docs/protocol-errors.md`、`METRICS.md`、双语 README 与本节。

### 10.44 spate-udp 0.2.2026122208 升级（v2.11.0）

- 将可选依赖 `spate-udp` 从 `=0.2.2026122207` 升级至 `=0.2.2026122208`；同步 `Cargo.toml`、`Cargo.lock`、`tests/spate_dependency_contract.rs`、`docs/spate.md`、`docs/spate-tls.md` 与 `docs/configuration.md`。
- `0.2.2026122208` 修复 `ConnectionActor` 释放时未调用 `terminate_actor()` 导致发送/接收预算未关闭、阻塞 writer 未唤醒的问题；上游默认值调整：`max_cwnd` 128→256、`max_concurrent_streams` 1024→256、`global_buffer_bytes` 1 GiB→256 MiB、`max_conn_recv_bytes`/`max_send_buffer_bytes` 4 MiB→2 MiB、`log_migrations` 默认 true→false。适配层仍显式覆盖 `max_concurrent_streams = 1`、`log_migrations = false`、`idle_timeout = Some(60s)`，公开 API 与线协议不变。

### 10.45 v2.11.0 发布记录

- 将背压安全闭环与响应字节预算（Issue #118 / #119，§10.43）以及 `spate-udp` 0.2.2026122208 升级（§10.42 / §10.44）随 `v2.11.0` 发布；`Cargo.toml` / `Cargo.lock` 版本升级至 `2.11.0`，`spate-udp` 锁定 `=0.2.2026122208`，其余工具链与依赖（Rust `1.100.1`、`tokio =1.54.1`、`bytes =1.12.2`、`tokio-rustls =0.26.5`、`rustls =0.23.45`、`kcp-ovo =0.11.0`）保持不变。
- 同步新增 `docs/update_logs/v2.11.0.md`，更新 `docs/version.md`、双语 README（v2.11.0 亮点与 `=2.11.0` 依赖片段）、`docs/quickstart.md`、`docs/kcp.md`、`docs/spate.md`、`docs/tls.md` 与 `AGENTS.md`；不修改历史 `docs/update_logs/`、历史 `docs/version.md` 或性能存档。
- 发布前执行 `cargo fmt --all -- --check`、严格 Clippy（默认与 `--all-features`）、`cargo test --locked`、`cargo test --locked --all-features` 与 `cargo publish --dry-run --locked --registry crates-io`；推送 `v2.11.0` tag 触发 `cargo-publish.yml` 与 `release.yml`，GitHub Release 和 crates.io 发布结果必须分别核实。

### 10.46 v2.12.0 热路径无锁优化、跨层去重与发布记录

- 将无锁响应字节配额（64B 对齐 `AtomicUsize` + 按需 `Notify` + 批量配额释放 `BatchQuotaGuard`）、服务端内联单目标零分配快路径（跳过 `task_slots` 信号量与 `Activity` 原子争用）、客户端 `write_pump` 非阻塞写合并（上限 64 KiB）以及跨层重复逻辑精简（`wait_with_heartbeat`、`BroadcastHandle`/`SessionHandle` 准备合并、`accept_udp_tls`/`connect_udp_tls`、`tls_setters!` 宏，PR #121）随 `v2.12.0` 发布。
- `Cargo.toml` / `Cargo.lock` 版本升级至 `2.12.0`，可选 `kcp-ovo` 升级锁定至 `=0.12.0`，其余工具链与锁定依赖与 `v2.11.0` 一致（Rust `1.100.1`、`tokio =1.54.1`、`bytes =1.12.2`、`tokio-rustls =0.26.5`、`rustls =0.23.45`、`spate-udp =0.2.2026122208`）。
- 同步新增 `docs/update_logs/v2.12.0.md`，更新 `docs/version.md`、双语 README（v2.12.0 亮点与 `=2.12.0` 依赖片段）、`docs/quickstart.md`、`docs/configuration.md`、`docs/kcp.md`、`docs/kcp-tls.md`、`docs/spate.md`、`docs/tls.md` 与 `AGENTS.md`；不修改历史 `docs/update_logs/`、历史 `docs/version.md` 或性能存档。
- 发布前执行 `cargo fmt --all -- --check`、严格 Clippy（默认与 `--all-features`）、`cargo test --locked`、`cargo test --locked --all-features` 与 `cargo publish --dry-run --locked --registry crates-io`；推送 `v2.12.0` tag 触发 `cargo-publish.yml` 与 `release.yml`，GitHub Release 和 crates.io 发布结果必须分别核实。

### 10.47 kcp-ovo 0.14.0 升级、标准化基准复跑与传输性能对照整合

- 将可选依赖 `kcp-ovo` 从 `=0.12.0` 升级至 `=0.14.0`（上游 0.13.0 对齐原版 C KCP 24 字节小端报文头与单调相对时钟，0.14.0 新增原生多段合包收发）；适配层新增 `validate_datagram` 支持单段与多段合包逐段校验（声明长度、同 conv 与分片上限），`KCP_HEADER_OVERHEAD = 24`，`mtu` 合法下限调整为 `25..=65507`（`mss = mtu - 24`）；注意 24 字节小端线格式与 0.12.x 及更早版本的 28 字节大端报文不互通。
- 在 Apple M1 Pro（macOS 回环，128 B 载荷，3s 预热 + 10s 测量，64/256/1024/4096 并发）重跑标准化基准并存档至 `docs/benchmark/v2.12.0-apple-m1-pro.json`，同步更新 `docs/benchmarks.md` 并将 `2026.12.19`（v2.8.0）存档折叠保留。
### 10.48 v2.13.0 发布记录（kcp-ovo 0.14.0 + spate-udp 0.2.2026122315）

- 将 `kcp-ovo =0.14.0`（§10.47，24 字节小端标准 KCP 线格式 + 原生多段合包，不兼容 0.12.x 28 字节大端头）与 `spate-udp =0.2.2026122315` 升级、文档体系精简及全量性能重跑归入 `v2.13.0` 发布；`Cargo.toml` / `Cargo.lock` 版本升级至 `2.13.0`，其余工具链与依赖（Rust `1.100.1`、`tokio =1.54.1`、`bytes =1.12.2`、`tokio-rustls =0.26.5`、`rustls =0.23.45`）不变。
- 重跑 Apple M1 Pro 标准化基准并存档 `docs/benchmark/v2.13.0-apple-m1-pro.json`（更新 `docs/benchmarks.md` 折叠 `v2.12.0` / `v2.8.0`），重跑 Debian 13 228 格六传输 `tc netem` 对照并存档 `docs/benchmark/v2.13.0-arm64-transport-compare.json`（更新 `docs/transport-performance.md`）。
- 同步新增 `docs/update_logs/v2.13.0.md`，更新 `docs/version.md`、双语 README（含 `docs/FlowChart-v2.png`）、`docs/quickstart.md`、`docs/configuration.md`、`docs/kcp.md`、`docs/spate.md`、`docs/spate-tls.md`、`docs/tls.md` 与本节；推送 `v2.13.0` tag 后分别核实 GitHub Release、crates.io 发布与 GitHub CI 结果。

### 10.49 v2.14.0 发布记录（spate-udp 0.3.2026122406 升级）

- 将可选依赖 `spate-udp` 从 `=0.2.2026122315` 升级并精确锁定至 `=0.3.2026122406`，归入 `v2.14.0` 发布；`Cargo.toml` / `Cargo.lock` 版本升级至 `2.14.0`，其余工具链与依赖（Rust `1.100.1`、`tokio =1.54.1`、`bytes =1.12.2`、`tokio-rustls =0.26.5`、`rustls =0.23.45`、`kcp-ovo =0.14.0`）保持不变。
- 上游 v0.3 不兼容变更：`EndpointConfig` 将按包拥塞窗口（`initial_cwnd`/`min_cwnd`/`max_cwnd`）替换为按字节配置（`initial_cwnd_bytes = 128 KiB`、`min_cwnd_bytes = 16 KiB`），新增 `single_conn_budget_ratio`（默认 60，`1..=100`），将 `max_inflight_bytes`、`max_conn_recv_bytes`、`max_send_buffer_bytes` 改为 `Option<usize>`（默认 `None`，从 2 MiB 起按动态池份额自动调谐；显式 `Some(v)` 时后两者仍须 `>= 64 KiB`）；`ReliabilityState::cwnd()` 替换为 `cwnd_bytes()`。线协议与 0.2.x 控制帧保持兼容，适配层仍全量透传 `SpateConfig.endpoint: spate_udp::EndpointConfig` 与 `lynn_spate::SpateOptions`。
- 同步新增 `docs/update_logs/v2.14.0.md`，更新 `docs/version.md`、双语 README、`docs/quickstart.md`、`docs/configuration.md`、`docs/kcp.md`、`docs/spate.md`、`docs/spate-tls.md`、`docs/tls.md`、`tests/spate_dependency_contract.rs` 与本节；推送 `v2.14.0` tag 后分别核实 GitHub CI、GitHub Release 与 crates.io 发布结果。

### 10.50 v2.15.0 升级记录（spate-udp 0.3.2026122516、Rust 1.101.0）

- `Cargo.toml` / `Cargo.lock` 升至 `2.15.0`，可选 `spate-udp` 从 `=0.3.2026122406` 升至 `=0.3.2026122516`。统一将最低 Rust 版本从 `1.100.1` 提至 `1.101.0`，包括默认 TCP、所有 feature 组合、Clippy、CI 与发布工作流。
- `SpateConfig.endpoint` 和 `lynn_spate::SpateOptions` 仍直接透传 `EndpointConfig`。新增 `keep_alive_interval: Option<Duration>`，默认 `None`；启用时必须为正，设置 `idle_timeout` 时必须严格小于该期限。`tests/spate_dependency_contract.rs` 覆盖默认值和有无空闲期限时的校验边界。适配层不接入上游读写拆分、关闭通知或遥测接口。
- Spate 单槽握手测试通过每 IP 许可和 `ServerTasks::finished()` 确认准入与释放，不用固定延时推测任务进度。仅该测试的监听端设置 `ack_batch_threshold = 1`，避免迟到的控制帧重传以旧 CID 再次占槽，生产配置不变。
- v0.3.x 线协议不变。v2.14.0 与 v2.15.0 在 macOS arm64 回环上通过明文 Spate 和 Spate + TLS 1.3 双向独立进程互通验证（4 组，3,200 次精确回显）。全字段构造、穷举解构及上游统计快照的迁移见 [v2.15.0 变更日志](docs/update_logs/v2.15.0.md) 与 [英文版本历史](docs/version.md)。保留历史性能样本，不引用上游基准作为本项目实测。

### 10.51 多流 TLS-over-Spate（Mode::TlsMux /3，Issue #115）

- 在 `spate-tls` 下新增 `Mode::TlsMux`（HELLO `\0lynn-spate/3`）与独立模块 `src/infrastructure/spate/tls_mux.rs`（`SpateTlsMuxStream`），`LynnStream` 扩展 `SpateTlsMux(Box<SpateTlsMuxStream>)` 变体，不新增 Cargo feature、密码库或公开配置字段。
- **模式判定与流数上限**：以 `{stream_id} ∪ stream_routes.values()` 去重集合判定模式：`len == 1` 保持单流 `Mode::Tls`（`/2`）且双端底层 `EndpointConfig.max_concurrent_streams` 钳制为 `1`、`SpateStream` 仅在 `Mode::Plain` 启用 `Inner::Mux`；`len in 2..=16` 进入 `Mode::TlsMux`（`/3`）；`len > 16`（`MAX_TLS_MUX_STREAMS = 16`）在 `SpateConfig::validate_tls()` 返回 `LynnError::Config`。
- **并发握手与加密层流集合绑定**：每条 Spate stream 独立执行完整 TLS 1.3 握手（流级 `flush`，不调用等待全连接 ACK 的 `Connection::flush()`），随后在加密层双向交换并校验排序后的流集合确认（`TLS_READY` + `u8 count` + `[u64_le; count]`），服务端共享单个握手信号量许可与单一总期限 `min(SpateConfig.handshake_timeout_secs, TlsServerConfig.handshake_timeout_secs)`；运行期 `poll_read` 非阻塞轮询 `accept_stream()` 拒绝任何额外入站流。
- **数据路径、缩容与优雅关闭**：心跳帧（`constructor_id == 2`）固定路由到默认 `stream_id`；`SpateListener` 链路透传实例级 `(message_header_mark, message_tail_mark)` 执行快速失败帧校验；写路径跟踪脏子流并驱动 `TlsStream::poll_flush`（依赖 `impl FlushToTransport for spate_udp::Stream`），不逐帧等待 ACK；空闲读缓冲超过 `64 KiB` 自动缩容（同步明文 `SpateStream::Mux`）；`poll_shutdown` 并发推进全流 `close_notify` + FIN 后共享单次 `flush_timeout` 执行 `Connection::flush()`；读侧任一子流干净 EOF 后启动有界半关排空期限（复用 `flush_timeout`）。
- 同步更新 `docs/spate-tls.md`、`docs/spate.md`、`docs/configuration.md`、`examples/spate_tls_echo.rs`，新增单元测试 `src/infrastructure/spate/tls_mux_tests.rs` 与端到端集成测试 `tests/spate_tls_mux_transport.rs`。

### 10.52 v2.15.0 综合发布记录（kcp-ovo 0.15.0 + 三阶段内存性能均衡优化 + 多流 TLS-over-Spate + spate-udp 0.3.2026122516）

- 将 `kcp-ovo` 从 `=0.14.0` 升级锁定至 `=0.15.0`（上游优化底层 `core::kcp::Kcp` 发送合包缓冲复用、`InlineCommits` 栈内联提交记录与发送/接收队列空闲缩容 `shrink_if_idle`，24 字节小端线格式与公开 API 兼容），并连同 `spate-udp =0.3.2026122516` + Rust `1.101.0`（PR #122，§10.50）、多流 TLS-over-Spate `Mode::TlsMux /3`（PR #123，§10.51）、三阶段内存与性能均衡深度优化（PR #124 / #125 / #126，GITHUB-20）以及 Spate per-IP 限流测试竞态修复（PR #127）统一归入 `v2.15.0` 发布。
- 同步更新 `Cargo.toml`、`Cargo.lock`、`docs/update_logs/v2.15.0.md`、`docs/version.md`、双语 README、`docs/configuration.md`、`docs/kcp.md`、`docs/kcp-tls.md` 与本节；不改写历史更新日志或历史性能存档。
- 发布前执行 `cargo fmt --all -- --check`、默认与 `--all-features` 严格 `clippy`、全量测试与 `cargo publish --dry-run --locked --registry crates-io`；推送 `v2.15.0` tag 后分别核实 GitHub CI、GitHub Release 与 crates.io 发布结果。

### 10.53 v2.16.0 发布记录（spate-udp 0.4.2026122706 升级）

- 将可选依赖 `spate-udp` 从 `=0.3.2026122516` 升级并精确锁定至 `=0.4.2026122706`，随 `v2.16.0` 发布；`Cargo.toml` / `Cargo.lock` 版本升级至 `2.16.0`，其余工具链与依赖（Rust `1.101.0`、`tokio =1.54.1`、`bytes =1.12.2`、`tokio-rustls =0.26.5`、`rustls =0.23.45`、`kcp-ovo =0.15.0`）保持不变。
- 上游 v0.4 变更：线协议破坏性升级（`Frame::Ack` 改为规范 LEB128 混合 Range + 可选 128-bit Bitmap 并带 `ack_delay_us`/`truncated`，新增 `Frame::PmtuProbe` 与 `Frame::FecParity`，不与 `0.3.x` 对端互通）；`EndpointConfig` 新增 `fec_mode: FecMode`（默认 `FecMode::Off`，`Adaptive`/`TailOnly` 校验 `loss_threshold_pct in 1..=50`、`group_size in 2..=16`）；引入 BBRv2 拥塞控制、统一 `BytePacer`、非连续 SACK 预算释放、带 DF 位独立 PMTU 探测与按 CID 聚批路由。`SpateConfig.endpoint` 与 `lynn_spate::SpateOptions` 仍直接透传 `EndpointConfig`，适配层生产代码无需改动；`tests/spate_dependency_contract.rs` 同步 `Frame::Ack` 新字段与 `fec_mode` 默认值及越界校验断言。
- 同步新增 `docs/update_logs/v2.16.0.md`，更新 `docs/version.md`、双语 README、`docs/quickstart.md`、`docs/configuration.md`、`docs/kcp.md`、`docs/spate.md`、`docs/spate-tls.md`、`docs/tls.md` 与本节；推送 `v2.16.0` tag 后分别核实 GitHub CI、GitHub Release 与 crates.io 发布结果。

### 10.54 v2.16.1 发布记录（spate-udp 0.4.2026122716 升级）

- 将可选依赖 `spate-udp` 从 `=0.4.2026122706` 升级并精确锁定至 `=0.4.2026122716`（PR #130）随 `v2.16.1` 发布；`Cargo.toml` / `Cargo.lock` 版本升级至 `2.16.1`，其余工具链与锁定依赖（Rust `1.101.0`、`tokio =1.54.1`、`bytes =1.12.2`、`tokio-rustls =0.26.5`、`rustls =0.23.45`、`kcp-ovo =0.15.0`）保持不变。
- 上游变更与兼容性：与 `v0.4.2026122706` 线协议完全兼容（仍不与 `0.3.x` 互通）；`EndpointConfig` 字段与默认值无变化，`ConnectionStats`（`#[non_exhaustive]`）新增 `spurious_retransmissions: u64`；核心改进包括 RACK-TLP 乱序/抖动容忍与假重传闭环回滚、丢包态 ACK 节流与流控帧合并、客户端已连接 socket 拒绝迟到控制帧误建入站路由、DPLPMTUD 1500B 公网 MTU 阶梯探测（`1437B` / 失败回退 `1417B` → `4096B` → `9181B` 及 `failed_ceiling` 收敛）与 BBRv2 浅队列尾丢治理。适配层生产代码无需修改；单槽 TLS 非法帧单元测试 `src/infrastructure/spate/tls_frame_tests.rs` 的监听端设置 `ack_batch_threshold = 1`（同 §10.50 单槽握手测试做法），避免拒绝非法帧时未 ACK 报文触发客户端 PTO 重传用旧 CID 重占唯一连接槽（生产配置不变）。
- 同步新增 `docs/update_logs/v2.16.1.md`，更新 `docs/version.md`、双语 README、`docs/quickstart.md`、`docs/configuration.md`、`docs/kcp.md`、`docs/spate.md`、`docs/spate-tls.md`、`docs/tls.md` 与本节（保留历史性能基准存档不改写）；推送 `v2.16.1` tag 后分别核实 GitHub CI、GitHub Release 与 crates.io 发布结果。

### 10.55 DDD 与洋葱架构静态守门与 `domain::routing` 清债

- **架构红线固化**：升级第 8 节明确四层洋葱架构单向依赖铁律（Interface / Infrastructure → Application → Domain）、禁止为性能拍扁分层、相对 `main` 同配置核心性能/尾延迟/RSS 不回退超过 5%、以及存量越层白名单只减不增原则。
- **静态依赖边界守门测试（`tests/architecture_boundaries.rs`）**：词法/语法级扫描 `src/domain/**/*.rs` 与 `src/infrastructure/**/*.rs` 非测试生产代码（自动跳过注释、字符串/原始字符串、`*_tests.rs`/`tests.rs` 与 `#[cfg(test)]` 项，精确识别单行引用与多行分组导入 `use crate::{...}` 及 `crate::lynn_*` 门面绕过）：
  - `src/domain/routing/`、`src/domain/handler/`、`src/domain/state/` 强制断言 **0 条** 越层依赖；
  - 对剩余存量越层文件锁定文件级最大允许违例上限：`src/domain/model/lynn_user.rs`（6）、`src/domain/model/session.rs`（2）、`src/infrastructure/kcp/listener.rs`（2）、`src/infrastructure/kcp/stream.rs`（1）、`src/infrastructure/spate/listener.rs`（1）、`src/infrastructure/tcp/listener.rs`（1）、`src/infrastructure/tcp/reactor.rs`（3）、`src/infrastructure/tcp/session_io.rs`（1）、`src/infrastructure/tcp/stream.rs`（2），共 19 处（较清债前 20 处减少 1 处）；任何新增越层依赖直接导致 `cargo test` 失败，后续清债 PR 应同步收紧白名单上限。
- **`domain::routing::router` 无损清债**：将 `DurationGuard` / `LocalDurationGuard` 及其对 `infrastructure::metrics` 的调用迁回 `src/application/server/server_common.rs`；`Route::start_handler` 供同步无中间件快路径直接内联配合 `LocalDurationGuard` 使用（0 额外分配、0 虚表、严格内联）；`LynnRouter::with_duration_observer` 通过 8 字节零分配函数指针回调 `DurationObserver = fn(f64)` 由 `LynnServer` 注入 `Route::run_handler`，完整保留中间件排除 before/after、短路跳过及 handler panic/timeout/cancel 精确采样语义（`tests/middleware_metrics.rs` 全绿），实现 `src/domain/routing/` 0 反向依赖。

### 10.56 v2.17.0 发布记录与 `docs/update_logs/` 变更日志闭环固化

- **变更日志流程固化（§10.1）**：在 `AGENTS.md` §10.1 明确“每次 push / 合入 `main` 同步记录 `docs/update_logs/unreleased.md` → 正式发版时结合 `git log` 与已合并 PR 提炼归档至 `docs/update_logs/vX.Y.Z.md` 并重置 `unreleased.md` → 同步 `docs/version.md` 与文档版本引用 → 合入 `main` 后推送附注 tag 触发自动化发版 CI”的完整闭环。
- **架构清债与全链路深度优化归入 `v2.17.0`**：汇集 `v2.16.1` 之后合入 `main` 的全部 20 个 PR（PR #132–#151）：
  - **DDD 与洋葱架构 0/0 清债**（PR #132 / #138 / #141）：`DOMAIN_LEGACY_ALLOWLIST` 与 `INFRASTRUCTURE_LEGACY_ALLOWLIST` 均清零为 `&[]`，由 `tests/architecture_boundaries.rs` 永久静态守门；
  - **全链路性能与内存深度优化（Wave 1–6）**（PR #133 / #134 / #135 / #136 / #140 / #142 / #143 / #146 / #147 / #148 / #149）：静态传输枚举去虚表、`writev` 零拷贝合批、解锁内核 `SO_RCVBUF`/`SO_SNDBUF` 自动调优、空闲连接缓冲归零缩容与单帧栈探测精准分配、`read_connection`/`run_writer_loop` 与客户端 `connection_supervisor` 常驻 Future 瘦身、服务端热路径借用路由/许可复用/零克隆响应与中间件批刷观测、背压分桶精准唤醒与延迟编码、客户端瞬态 `ENOBUFS` 有界续写与心跳内联、KCP/Spate 热路径零拷贝与唤醒优化；
  - **易用性、工程瘦身、修复与黑盒测试**（PR #137 / #139 / #144 / #145）：配置构建器值化（向下兼容 `&T`）+ `try_build()` + 心跳 `0` 校验 + 详细错误诊断、`LynnClient::try_start()` / `sender()`、`InputBufVO::{payload_bytes, payload_slice, reply}` 零拷贝单目标回复、按 feature 精准门控可选依赖并移除 `lazy_static`、修复 `benches/benchmark.rs` Model 2 窗口会计、新增 `tests/config_ergonomics.rs` / `tests/usability_and_resilience_blackbox.rs` / `tests/cross_transport_diagnostics_blackbox.rs`；
  - **双传输依赖升级**（PR #150 / #151）：`kcp-ovo` 升级锁定至 `=0.16.0`（24 字节小端线协议兼容）、`spate-udp` 升级锁定至 `=0.5.2026122910`（同步 `rustls = "=0.23.49"`，底层升级为标准 QUIC v1 + TLS 1.3，适配 RFC 9000 §2.1 Stream ID 奇偶规则与跨进程证书配置，不与 `0.4.x` 互通）。
- **版本同步与发版核验**：`Cargo.toml` / `Cargo.lock` 升级至 `2.17.0`；新增 `docs/update_logs/v2.17.0.md` 与 `docs/update_logs/unreleased.md`（重置为下一周期模板）；同步 `docs/version.md`、双语 README、`docs/quickstart.md`、`docs/configuration.md`、`docs/kcp.md`、`docs/kcp-tls.md`、`docs/spate.md`、`docs/spate-tls.md`、`docs/tls.md` 与本节（不改写历史更新日志与历史性能基准存档）；推送附注 tag `v2.17.0` 后分别核实 GitHub CI、`release.yml`（GitHub Release）与 `cargo-publish.yml`（crates.io）运行结果。

### 10.57 v2.17.1 发布记录（修复 `spate-udp 0.5` 跨进程 Spate / Spate-TLS 握手与原生 QUIC TLS 1.3 单层化）

- **根因与架构修复**：`v2.17.0` 升级 `spate-udp =0.5.2026122910` 后未将 `TlsServerConfig` / `TlsClientConfig` 透传至 `spate_udp::EndpointConfig` 且纯 `spate` 缺少跨进程客户端处理，导致跨进程 Spate / Spate-TLS 握手因进程内随机自签 `DEFAULT_TLS` 不匹配而报 `BadSignature`。本次新增 `src/infrastructure/spate/tls.rs`，在不引入新外部 crate 的前提下：
  - **`spate-tls` 原生 QUIC TLS 1.3 单层化**：直接基于 `aws-lc-rs` 将 `TlsServerConfig` / `TlsClientConfig`（证书链、私钥、CA、mTLS `client_ca_path`、IPv4/IPv6 IP SAN 与自定义 DNS `server_name`、ALPN、分片上限、`enable_sni`、握手超时与严格禁用 0-RTT/tickets/resumption/跳过校验规则）注入 `spate_udp::EndpointConfig`；移除外层冗余的 `tokio-rustls` 包装（删除 `LynnStream::SpateTls`、`StreamAcceptor::SpateTls` 与 `SpateTlsMuxStream` 的逐流 `TlsStream`），单流 `/2` 复用无锁 `into_split` 全双工直通路径，多流 `/3` 共享单次原生 QUIC TLS 1.3 握手与单层 AEAD 加密。
  - **纯 `spate` 跨进程零配置互通**：`SpateConfig::effective_client_endpoint_config(Mode::Plain)` 在 `endpoint.client_tls.is_none()` 时附加缓存的 `PlainSpateNoCertVerifier` QUIC TLS 1.3 客户端配置（对齐 `alpn_protocols`），保证独立进程间开箱互通；显式配置 `endpoint.client_tls` 或处于 `spate-tls` 模式时严格保留证书校验语义。
- **跨进程与黑盒回归测试**：移除 `tests/spate_process.rs` 的共享 DER 环境变量绕过，补齐跨进程纯 `spate`（默认零配置 + 显式固定证书正反向）、`spate-tls` 单向（IP SAN / 自定义 SNI / 错误 SNI / 非法 CA）、`spate-tls` mTLS（合法 / 缺证 / 非法 CA 客户端证书）与 `spate-tls` 多流 `stream_routes`（`/3`）并发测试；在 `tests/cross_transport_diagnostics_blackbox.rs` 增加独立证书上下文与双独立 CA 隔离测试；保持 DDD/洋葱架构 `0/0` 静态守门全绿。
- **版本与发版闭环**：`Cargo.toml` / `Cargo.lock` 升至 `2.17.1`；归档 `docs/update_logs/v2.17.1.md`，更新 `docs/version.md`、双语 README、`docs/spate.md`、`docs/spate-tls.md`、`docs/configuration.md`、`docs/quickstart.md`、`docs/kcp.md`、`docs/tls.md` 与本节；推送附注 tag `v2.17.1` 后分别核实 GitHub CI、`release.yml` 与 `cargo-publish.yml`。

### 10.58 `v2.17.0` 跨进程 Spate / Spate-TLS `BadSignature` 事故复盘与工程治理红线（永久生效）

本节基于 `v2.17.0` 跨进程握手严重事故的完整复盘，固化为本项目不可逾越的测试与依赖升级治理红线，后续所有 PR、依赖升级与评审均须严格对照审计。

#### 10.58.1 事故复盘：`v2.17.0` 跨进程 Spate / Spate-TLS `BadSignature` 故障

- **事故经过与影响**：
  - 在 `GITHUB-98`（PR #151，提交 `257d0e5`）将可选依赖 `spate-udp` 升级至 `=0.5.2026122910`（底层由自定义明文 UDP 切换为标准 QUIC v1 + TLS 1.3）并随 `v2.17.0`（PR #152，提交 `21e664d`）发布期间，生产代码未将 `TlsServerConfig` / `TlsClientConfig` 透传至 `spate_udp::EndpointConfig`（同时在 `spate-tls` 外层保留了冗余的 `tokio-rustls` 双重 TLS 包装），也未解决纯 `spate`（`\0lynn-spate/1`）跨进程默认客户端证书校验行为。
  - 上游 `spate-udp 0.5` 默认使用每进程运行时随机生成的自签 `DEFAULT_TLS` 证书与信任锚：在同进程单元/集成测试中，服务端与客户端因共享同一个 `DEFAULT_TLS` 实例而呈现“假绿”；但在真实跨进程部署下，服务端与客户端各自持有不同的随机自签证书，导致 `v2.17.0` 的纯 `spate` 与 `spate-tls` 跨进程握手必败（`IO error: invalid peer certificate: BadSignature`）。
  - 仓库内唯一真实跨进程测试 `tests/spate_process.rs` 在 PR #151 适配过程中被改写为通过临时环境变量 `LYNN_BENCH_SPATE_CERT_DER` 共享 DER 证书绕过该失败，直接掩盖了生产代码在真实跨进程场景下不可用的严重缺陷。
- **三层根因链**：
  1. **升级分级失察**：将底层协议与加密模型发生根本变化（明文 UDP → 标准 QUIC v1 + TLS 1.3）的破坏性依赖升级当作普通版本适配推进，未触发跨角色架构评审；
  2. **生产适配缺口**：未将 `TlsServerConfig` / `TlsClientConfig` 透传至原生 QUIC TLS 1.3 层，也未明确并实现纯 `spate` 的跨进程默认连通性语义；
  3. **测试防线失守**：单进程测试因共享进程级 `DEFAULT_TLS` 掩盖了真实证书隔离问题，唯一跨进程测试又通过环境变量注入临时绕过路径制造了“假绿”。
- **根治闭环**：于 `v2.17.1`（PR #153 / `GITHUB-102`，提交 `015f1cf`，详见 §10.57）通过新增 `src/infrastructure/spate/tls.rs` 实现 `spate-tls` 原生 QUIC TLS 1.3 透传与单层化、为纯 `spate` 补齐默认跨进程零配置互通语义，并移除 `tests/spate_process.rs` 中的 `LYNN_BENCH_SPATE_CERT_DER` 绕过、补全真实跨进程与独立证书上下文回归测试后彻底解决。

#### 10.58.2 测试零妥协铁律（永久生效）

- **严禁测试侧妥协与假绿**：严禁为了使测试通过而使用 `#[ignore]` 忽略测试、跳过或删除既有回归用例、弱化断言，或在测试代码中通过临时环境变量、专用绕过路径、测试后门或同进程共享默认全局上下文（如共享 `DEFAULT_TLS`）来掩盖生产代码缺陷。
- **根因正面解决**：任何既有或新增测试失败，必须定位并从生产代码与架构根因正面修复；若确需调整测试预期，必须以经正式评审确认的生产规格变更为前提，并在 PR 中明确给出变更前后的行为与安全边界对照。
- **真实隔离回归门禁**：凡涉及跨进程通信、TLS / mTLS、证书与信任锚校验、线协议或安全边界的变更，**必须**提供真实独立进程回归测试（不共享进程内静态默认上下文）或独立证书/CA 上下文回归测试，且必须同时覆盖合法路径与负例拒绝路径（如错误 SNI、非法 CA、缺失客户端证书、证书不匹配等）。

#### 10.58.3 依赖升级分级与强制 `Sol-会议` 决策红线（永久生效）

- **升级分级界定**：
  - **纯版本号 / 锁文件升级**：仅更新 `Cargo.toml` / `Cargo.lock`（及必要文档版本引用）即可直接编译并通过全部既有测试，不涉及任何线协议、加密语义、公共 API、配置结构或安全边界变化，可按常规流程实施与验证；
  - **非纯版本号升级 / 破坏性适配**：凡出现以下任一情形，均视为重大变更：
    1. 上游线协议、传输模型或加密/证书校验语义发生变化；
    2. 公共 API、配置结构体、错误语义或 Cargo feature 依赖边界发生破坏性变更；
    3. 升级后出现既有测试（尤其是跨进程 / TLS / 协议回归测试）失败，或需要修改既有测试逻辑才能通过；
    4. 涉及跨进程通信语义、默认安全边界或新增/移除加密层等架构级取舍。
- **强制 `Sol-会议` 决策门禁**：遇到上述任一非纯版本号升级或适配阻碍时，**严禁执行者私自绕过、硬改测试迁就或自行拍板架构取舍**；必须立即暂停扩大改动，如实汇报复现事实与影响范围，**强制开启 `Sol-会议`**，邀请全员智囊团与指挥官共同研讨并拍板明确方案与验收标准后，方可实施编码、测试与交付。

### 10.59 取消明文 `spate` feature，统一收敛至 `spate-tls`（GITHUB-104）

- **特性收敛**：随 `spate-udp 0.5` 全面采用标准 QUIC v1 + 强制 TLS 1.3，移除独立明文 `spate` feature，统一由 `spate-tls = ["tls", "dep:spate-udp"]` 提供 Spate UDP 传输能力（保留 `lynn_spate::{SpateConfig, SpateOptions}` 重导出与 `with_spate(...)` API）。
- **零死代码清理**：移除源码全部 `#[cfg(feature = "spate")]`、`Mode::Plain`（`\0lynn-spate/1`）、无校验客户端配置 `PlainSpateNoCertVerifier` / `build_plain_client_tls` / `plain_client_tls_with_alpn`、以及 `SpateStream` 的死 `Inner::Mux` 明文多流路径；`SpateStream::into_split_single` 变为无条件拆分的不可失败直通路径。
- **配置强制校验**：`LynnServerConfig::validate`、`LynnClientConfig::validate` 与 `TransportListener::bind` 在 `with_spate` 未同时配置 `with_tls` 时显式返回 `LynnError::Config("Spate transport requires TLS configuration (call `with_tls(...)`)")`，保留 `with_spate` 与 `with_kcp` 的运行时互斥拒绝。
- **测试、示例、基准与 CI 同步**：删除纯明文示例与测试（`examples/spate_echo.rs`、`tests/readme_spate_config.rs`、`tests/spate_transport.rs`、`tests/spate_draining.rs`、`src/application/server/server_shutdown_spate_tests.rs`），将 `tests/spate_process.rs`、`tests/server_readiness.rs`、`tests/background_broadcast.rs`、`tests/session_handles.rs`、`tests/middleware_transport.rs`、`tests/configurable_transport_config.rs`、`tests/usability_and_resilience_blackbox.rs`、`tests/cross_transport_diagnostics_blackbox.rs`、`src/bin/bench_echo_server.rs`、`examples/middleware_bench_server.rs`、`benches/benchmark.rs` 与 `benches/transport_compare.py` 全部收敛至 `spate-tls`；更新 `.github/workflows/rust-ci.yml` feature 矩阵并同步双语 README、`docs/configuration.md`、`docs/spate.md`、`docs/spate-tls.md`、`docs/quickstart.md`、`docs/kcp.md`、`docs/architecture.md` 与 `docs/update_logs/unreleased.md`。
