# 目标与交付契约（GOAL）

> 本文件是 `hive_rust` 的最高约束。任何任务、PR、里程碑都必须引用本文件的验收编号（G0–G5）。
> 修改本文件需要新增 ADR；不得直接降低验收标准。

- 项目：Hive 后端 Rust 重写（独立仓库）
- 上游：`aden-hive` 1.0.15，提交 `530c47564a624af8c4731dc978a65b9820cbc6e5`
- 上游语言：Python 3.11+；后端范围：`core/framework/`、`core/hive/`
- 目标语言：Rust 2024 edition，MSRV 1.97
- 起始日期：2026-11-29
- 计划源：`MAP.md`；决策源：`DECISIONS.md`；机器可读映射：`TRACEABILITY.csv`

## 1. 使命

把 Hive 的 Python 后端**全量**重写为等价 Rust：

1. **功能对等**：CLI、HTTP API、SSE、存储、凭据、Tracker、任务计划、技能、记忆、AgentLoop、
    Colony 运行时、触发器、事件总线、工具注册/MCP、维护与 Sentinel 逐项覆盖。
2. **行为对等**：同一输入产生同一输出——HTTP 状态码/JSON 字段与语义、CLI 参数/输出/退出码、
    `HIVE_HOME` 磁盘布局与文件格式、SQLite schema、凭据存储格式。
3. **可验证**：每个 Python 单元都有 Rust 目标、契约、测试与证据；每次检查点可复现。
4. **可独立交付**：最终二进制不依赖 Python、`aden-tools` 或 go_hive；跨 macOS/Linux/Windows 构建。

冲突时优先级：**行为对等 > 质量门禁 > 范围广度 > 内部优雅**。宁可少标一个“完成”，不虚报。

> 2026-12-01 用户决定（ADR-025）：因语言差异，日志/诊断/库异常文本不要求逐字一致；
> 结构化契约与行为结果仍须对等。

## 2. 交付物

| ID | 交付物 | 位置 |
| --- | --- | --- |
| D1 | 可构建的 Rust workspace（`hive`、`hive-cred` 两个二进制） | `rust/` |
| D2 | 全部 Python 后端单元的对等实现与测试 | `rust/crates/` |
| D3 | HTTP 契约：OpenAPI 226/226 操作覆盖，SSE 帧对齐 | `contracts/openapi.json`、`contracts/asyncapi.json` |
| D4 | CLI 契约：`hive` / `hive-cred` 子命令、参数、退出码对齐 | `contracts/cli-surface.json` |
| D5 | 可追溯工件：GOAL/MAP/ADR/TRACEABILITY/STATUS/证据日志 | 仓库根 |
| D6 | 公开 GitHub 仓库与 CI（fmt/clippy/test/contracts/parity） | `.github/workflows/ci.yml` |

## 3. 验收标准

每个里程碑都必须给出**命令 + 实测输出**，写入 `STATUS.md` 的“证据”栏。未运行 = FAIL。

### G0 — 基础设施（Foundation）

- [ ] `cargo fmt --all --check`、`cargo clippy --workspace --all-targets -- -D warnings` 退出码 0。
- [ ] `cargo test --workspace` 全部通过；无 `unsafe`（`#![forbid(unsafe_code)]`）。
- [ ] `hive --version`、`hive --help` 与上游文本/退出码对等（允许程序名差异，逐条记录）。
- [ ] `HIVE_HOME` 路径解析、原子写、版本、日志、平台适配有单元测试。
- [ ] TRACEABILITY.csv 覆盖 100% 的 Python 源文件（`scripts/check-contracts.sh` 校验）。

### G1 — 数据与领域层（Data & Domain）

- [ ] schemas / storage / globaldb / tracker / tasks / skills / memory / credentials / session /
      triggers / ratelimit 全部移植，单元测试通过。
- [ ] SQLite schema 与上游一致：表、列、索引、触发器、版本号；用上游数据库夹具做打开/迁移测试。
- [ ] `HIVE_HOME` 全部 JSON/JSONL 文件读写格式对等（键序不敏感处需在 ADR 说明）。
- [ ] 凭据：Fernet 兼容加解密；4 种存储后端；密钥引导；OAuth2 刷新；与上游互操作测试。
- [ ] 技能：frontmatter、发现/信任/覆盖、安装请求、热重载、工具门控全量对等。

### G2 — 运行时（Runtime）

- [ ] eventbus、llm（catalog/能力/密钥池/端点/流事件/重试/成本/JSON 修复）、agent_loop、
      reminders、compaction、tool registry、MCP 连接池、tracker tools、queen lifecycle、
      colony runtime、host/orchestrator、sentinel、janitor、pipeline 全部移植。
- [ ] 外部 LLM 调用在测试中由本地假服务或录制回放替代；测试不访问公网。
- [ ] 关键确定性行为（提示词装配、消息投影、工具参数规整、任务状态机、事件序列）有黄金用例。
- [ ] `rust-anything gate` 对所有已建单元 crate 通过，`diff` N/N。

### G3 — HTTP 服务（Server）

- [ ] OpenAPI `226/226` 操作有 Rust 路由；`scripts/check-contracts.sh` 证明覆盖。
- [ ] 每条路由的请求/响应 JSON 形状、状态码、错误信封与上游对等；有契约测试。
- [ ] SSE 事件帧与 `contracts/sse-frames/` 对齐；断线、心跳、背压有测试。
- [ ] 静态 dashboard 服务保持兼容（使用外部 `frontend/dist`，不重写前端）。
- [ ] `rust-anything app replay` 对确定性用例 100% 通过；`app shadow` 无未解释差异。

### G4 — CLI 与整机（CLI & Whole App）

- [ ] `contracts/cli-surface.json` 的 `hive` 全部命令/参数/默认值/退出码对齐。
- [ ] `hive-cred` 的 `token`/`browse`/`inspect` 对齐。
- [ ] `rust-anything app lift` 通过：fallback rate 0，kill switch 移除，纯 Rust 二进制重放 100%。
- [ ] `rust-anything app drift` 在 CI 中通过（录制未过期，端口未漂移）。
- [ ] 三个平台（darwin/linux/windows × arm64/amd64）release 构建通过。

### G5 — 工具生态（Phase 2，`tools/` 包）

> `tools/` 是独立发布包 `aden-tools`（104 个集成工具、浏览器、PDF/OCR、SaaS 客户端）。
> 它属于 Hive 后端的工具面，但不在 G0–G4 的 v1 交付内；目标仍是全量对等。

- [ ] `aden-tools` 公共 API 与工具 schema 对等（`contracts/tool-definitions.json`）。
- [ ] 104 个工具逐项有 Rust 实现与契约测试，或经 ADR 明确“由外部 MCP 提供”的替代方案。
- [ ] 浏览器/终端/图表/记忆工具在沙箱与权限边界上与上游对等。

## 4. 范围

### 包含（v1，G0–G4）

- `core/framework/**`（CLI、HTTP server、存储、运行时、凭据、技能、记忆、Tracker、任务、Sentinel、维护）
- `core/hive/**`（公共导出面）
- `core/tests/**` 作为行为参考与录制输入（不要求逐行翻译测试）
- `antigravity_auth.py`、`codex_oauth.py` 的 OAuth 辅助服务（CLI 认证链路）

### 不包含（v1）

- `core/frontend/**`：TypeScript/React dashboard，继续作为构建产物由 Rust 服务端托管。
- `tools/**`（`aden-tools`）：列入 G5 / Phase 2。
- `go_hive/**`：仅作为结构参考与对等契约来源，不被 Rust 运行时依赖。
- `startlux-decision/**`、`scripts/**`、示例与文档网站。

### 明确保留的外部依赖

- LLM 供应商 API（Anthropic/OpenAI/Gemini/OpenRouter/LiteLLM 兼容端点）通过网络访问，属于外部副作用；
  测试中用本地假服务。
- 浏览器工具（Playwright/CDP）在 G5；v1 的浏览器相关路由返回与上游一致的能力缺失/错误行为。

## 5. 质量门禁（恒常）

> **证据优先（ADR-013）**：「完成」是声明，检查才是证据。实现者不自评；独立 verifier 默认
> `FAIL`，必须运行命令、打开产物、重算结果后才能给 `PASS`。每个任务开工前先在 `MAP.md`
> 写可通过/不通过的判据；验收报告写 `docs/verification/<task>.md`。

每次提交/检查点必须全绿：

1. `cargo fmt --all --check`
2. `cargo clippy --workspace --all-targets -- -D warnings`
3. `cargo test --workspace`（含 doc tests）
4. `scripts/check-contracts.sh`：OpenAPI 路由覆盖、CLI surface、TRACEABILITY 100%、无 `unsafe`
5. `scripts/check-no-stubs.sh`：禁止 `todo!()` / `unimplemented!()` 进入 `main`；未实现必须显式返回错误并登记
6. `scripts/parity-report.sh`：生成实测计数，写入 `STATUS.md`
7. 已建单元 crate：`rust-anything gate <crate>` 通过

禁止：`unsafe`（除非 ADR + `// SAFETY:` + 隔离）；静默吞错；伪造成功响应；把录制结果写死进实现；
降低既有测试数量或断言强度。

## 6. 可追溯性规范

每个工作项必须有稳定 ID（见 `MAP.md`）：

- `FND-xx` 基础设施、`DATA-xx` 数据/领域、`RT-xx` 运行时、`SRV-xx` HTTP、
  `CLI-xx` 命令行、`QA-xx` 质量、`REL-xx` 发布、`TOOL-xx` 工具体系。
- 状态：`todo` → `in_progress` → `done` / `blocked`；认领必须写日期与会话标识。
- `done` 必须附：改动文件、验证命令、实测输出摘要、对应 ADR/规则（如有）。
- 每个 Python 文件在 `TRACEABILITY.csv` 中恰好一行：`python_path,loc,unit_id,rust_target,contract,tests,status,evidence`。
- 行为修正先写 `RULES.md`（`rust-anything rules`），再改代码。
- 决策写 `DECISIONS.md`：`ADR-NNN`，含 Context/Decision/Consequences/Status，永不重编号。

## 7. 风险与缓解

| 风险 | 影响 | 缓解 |
| --- | --- | --- |
| 93,692 行 Python、47 个单元，规模大 | 交付周期长 | 按波次推进；先纵切可运行；MAP 逐项认领；复用 go_hive 契约与结构 |
| 动态代码（eval/动态导入）4 个 blocked 单元 | 无法逐行翻译 | 以显式注册表替代（ADR-006）；行为由契约测试锁定 |
| 哈希序/字符串索引/浮点差异 | 输出不一致 | 排序后输出；UTF-8 边界检查；黄金用例；必要时 `--float-tolerance`（需 ADR） |
| LLM 非确定性 | app replay 不稳定 | 测试用本地假 LLM；录制出站 HTTP；真实调用仅人工验收 |
| 凭据格式/Fernet 兼容 | 无法读取旧数据 | 与上游互操作夹具；加解密黄金向量 |
| SQLite 行为差异 | 数据损坏/查询不同 | 固定 schema + 上游 DB 夹具；事务/触发器测试 |
| 工作区并行开发冲突 | 构建失败 | 按 crate 隔离；每 crate 独立 `cargo test -p`；先冻结接口 crate |

## 8. 变更控制

- 新增/修改验收标准：新增 ADR，引用 G 编号；只允许收紧或明确，不允许静默放宽。
- 范围裁剪：新增 ADR，并在 `MAP.md` 把对应任务标 `blocked` 且写明原因与替代方案。
- 每个检查点：刷新 `STATUS.md`、`MAP.md`、`TRACEABILITY.csv`，提交并推送公开仓库。

**完成定义（总目标）**：G0–G4 全部验收项有实测证据，且 G5 已交付或经用户书面同意转为外部依赖。

## 6. 用户迁移验收（2026-12-01 用户补充目标）

> 目标：使用 rust-anything 重写 Hive 到 Rust（`hive_rust`），**原 Hive 用户可无痛、无损迁移**，
> **前端保持不变**。以下判据与 G0–G5 并列，未通过不得宣称“可迁移”。

| ID | 判据 | 通过条件 | 状态 |
| --- | --- | --- | --- |
| MIG-01 | 同一 `HIVE_HOME` 直接可用 | 用真实/夹具 `~/.hive` 启动 Rust `hive`：配置、凭据、技能、会话、colony、tracker 全部可读；无迁移脚本也能工作 | ✅ R32：migration-check 7/7（真实 HOME 字节对照） |
| MIG-02 | 配置兼容 | `config.json/json5`、环境变量、默认值键集与上游一致；未知键保留；保存不丢字段 | ✅ 端点语义一致；未知键保留测试通过 |
| MIG-03 | 凭据兼容 | Fernet 密文逐字节互操作（双向）；4 种存储后端可读；密钥引导路径一致 | 🟡 Fernet 双向、目录 114 specs、本地注册表写读双向通过；aden/remote 云端待人工 |
| MIG-04 | 数据库兼容 | SQLite schema/版本/迁移与上游一致：打开上游 DB 不改 schema；新写入可被上游读取 | ✅ tracker.db 与 colony.db 双向脚本 PASS |
| MIG-05 | 磁盘格式兼容 | 会话/worker/colony/tracker/任务/技能/记忆文件路径与 JSON/JSONL 格式对等（ADR 允许的键序/空白差异除外） | 🟡 技能/colony/会话（含 meta.json、浮点精度）已对照；worker/memory JSONL 待测 |
| MIG-06 | CLI 兼容 | `hive`/`hive-cred` 子命令、参数、默认值、退出码对齐；脚本可直接替换二进制 | ✅ 7 项 CLI 字节一致 + 其余命令契约测试 |
| MIG-07 | HTTP/SSE 兼容 | OpenAPI 226/226 操作、状态码/错误信封/SSE 帧与上游一致；现有前端与客户端无需改动 | 🟡 九端点 + dashboard 对照通过；真实 LLM SSE 端到端待人工 |
| MIG-08 | 前端不变 | Rust 服务端托管既有 `frontend/dist`（外部构建产物），路由/静态行为与上游一致，不重写前端 | ✅ `/` 200 且 index 字节一致，assets/SPA 200 |
| MIG-09 | 双跑对照 | 同一 `HIVE_HOME` 副本：Python 与 Rust 交替读写后数据仍可被对方读取；差异清单为 0 或已登记 | ✅ 技能、colony、会话、凭据、memory 双向通过；差异均已登记 |

验收方式：独立 verifier 用上游真实夹具与本地进程执行 MIG-01..09，逐条给命令/输出证据；
任何一条未通过，`DELIVERY.md` 只能写“部分可迁移”，不得写“无痛无损”。
