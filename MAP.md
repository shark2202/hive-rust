# 任务分解与状态（MAP）

> 本文件是**唯一计划源**。`rust/MAP.md`（`rust-anything map --write` 生成）是实测端口图；
> 两者不一致时，以本文件为计划、以生成文件为事实，并在 `STATUS.md` 记录差异。
>
> 认领规则：一个任务同一时间只属于一个执行者。认领时把状态改为 `in_progress (owner, YYYY-MM-DD)`；
> 完成时改为 `done`，并在 `Evidence` 列写明命令与结果。未验证不得标 `done`。

- 最近更新：2026-11-29
- 源快照：`530c47564a624af8c4731dc978a65b9820cbc6e5`
- 基线分析：`docs/analysis/whole-app-plan.md`（47 单元；17 ready / 26 caution / 4 blocked）
- 契约：`contracts/openapi.json`（181 paths / 226 operations）、`contracts/cli-surface.json`

## 验收判据（开工前写死）

每个任务的“好”由以下判据组成，缺一即 `FAIL`（详见 `docs/verification/README.md`）：

- **V1** 该 crate `cargo fmt -p <crate> -- --check` 与 `cargo clippy -p <crate> --all-targets -- -D warnings` 退出 0。
- **V2** `cargo test -p <crate>` 退出 0，测试数 > 0，完整套件 ≤180s。
- **V3–V4** 无 `todo!`/`unimplemented!`、无 `unsafe`。
- **V5–V6** `lib.rs` 有 `//! Trace: <task-id>`；Cargo.toml 继承 workspace。
- **V7** 每个任务行 `Evidence` 中写的命令可复跑，且输出与记录一致。
- **V8** 语义抽检：对照 Python/Go 至少 3 个边界行为，Rust 测试断言了结果而非仅 `is_ok()`。
- **V9** 上游错误分支有 `Err` 与测试；无伪造成功/吞错。
- **V10** 涉及的契约点（OpenAPI/CLI/schema/磁盘/SSE/凭据）有对应实现或明确的差异记录。

**验收流程**：worker 交证据候选 → 独立 verifier 运行 V1–V10 → 写 `docs/verification/<crate>.md`
→ 只有 `Verdict: PASS` 才允许把任务改为 `done`。

## 波次总览

| 波次 | 主题 | 验收 | 任务数 | 前置 |
| --- | --- | --- | ---: | --- |
| W0 | 基础设施与工作区 | G0 | 16 | — |
| W1 | 数据与领域层 | G1 | 18 | W0 |
| W2 | 运行时 | G2 | 24 | W1 |
| W3 | HTTP 服务 | G3 | 15 | W1、W2 |
| W4 | CLI 与整机 | G4 | 11 | W1–W3 |
| W5 | 对等、质量与提纯 | G4 | 10 | W3、W4 |
| W6 | 发布 | D6 | 5 | G0–G4 |
| P2 | 工具生态（`aden-tools`） | G5 | 6 | G4 |

---

## W0 — 基础设施（G0）

| ID | 任务 | Python 参考 | 契约/证据 | 依赖 | 状态 | Evidence |
| --- | --- | --- | --- | --- | --- | --- |
| FND-01 | Cargo workspace、工具链、`forbid(unsafe_code)`、CI 骨架 | — | `cargo build/test/clippy` | — | done (2026-11-30) | verifier PASS（foundation batch） |
| FND-02 | 版本与构建元数据（`version`、`hive --version`） | `core/hive/__init__.py`、`core/pyproject.toml` | `version` 输出对等 | FND-01 | done (2026-11-30) | verifier PASS |
| FND-03 | 原子文件写、权限、临时文件、符号链接语义 | `framework/utils/io.py` | 单元测试 | FND-01 | done (2026-11-30) | verifier PASS |
| FND-04 | `HIVE_HOME` 路径解析与目录树 | `framework/config.py`、`framework/utils/` | 路径矩阵测试 | FND-01 | done (2026-11-30) | verifier PASS |
| FND-05 | 配置加载/保存（JSON/JSON5/环境变量/默认值） | `framework/config.py` | `contracts/config-keys.json` | FND-04 | in_progress (2026-11-29) | `hive-conf` 5 tests（BOM、type rules、max_tool_result_chars）；worker catalog 待 RT-02 |
| FND-06 | 环境变量契约（读取、覆盖、清理） | `framework/utils/python_env.py` 等 | `contracts/env-vars.json` | FND-05 | todo | — |
| FND-07 | 平台适配（打开文件/路径/进程/信号） | `framework/utils/`、`platform` | 三平台测试 | FND-01 | done (2026-11-30) | verifier PASS |
| FND-08 | 时钟与随机（可注入） | `framework/utils/` | 可重复测试 | FND-01 | done (2026-11-30) | verifier PASS |
| FND-09 | 日志与运行日志 | `framework/observability/`、`framework/runtimelogs/` | 格式测试 | FND-01 | in_progress (2026-11-29) | `hive-foundation::logging` 3 tests（20MiB×3、HIVE_NO_FILE_LOG）；`observability` 4 tests（ANSI/human/JSON/recent-log ring）；tracing 接线待 SRV-07 |
| FND-10 | 参数/帮助文本工具（argparse 语义） | `framework/loader/cli.py` 等 | CLI help 黄金用例 | FND-01 | todo | — |
| FND-11 | Python 环境探测（`pyenv`/解释器选择） | `framework/utils/python_env.py` | 上游行为测试 | FND-06 | in_progress (2026-11-29) | `hive-foundation::pyenv` 5 tests（int/float 语义、uv PYTHONHOME 子进程清理）；解释器选择待做 |
| FND-12 | 网络守卫（SSRF/地址校验） | `go_hive/internal/netguard`（Go-only） | 单元/边界测试 | FND-01 | done (2026-11-30) | verifier PASS（foundation batch） |
| FND-13 | 运行时健康状态机 | `framework/host/runtime_health.py` | 单元测试 | FND-01 | done (2026-11-30) | verifier PASS |
| FND-14 | 附件工具（文件名净化/MIME/文本探测） | `tools/src/aden_tools/utils/attachments.py`（参考） | go 对等用例 | FND-01 | done (2026-11-30) | verifier PASS（foundation batch） |
| FND-15 | 质量/校验工具（`quality`、幂等检查） | `framework/quality/`（若存） | 单元测试 | FND-01 | todo | — |
| FND-16 | 参考快照脚本与 MANIFEST 校验 | `reference/SOURCE.md` | `shasum -c` | — | done (2026-11-29) | `reference/MANIFEST.sha256`（583 项） |

## W1 — 数据与领域层（G1）

| ID | 任务 | Python 参考 | 契约/证据 | 依赖 | 状态 |
| --- | --- | --- | --- | --- | --- |
| DATA-01 | 公共类型/错误/ID（session、colony、worker、queen） | `framework/schemas/`、`framework/agents/` | 序列化黄金用例 | FND | done (2026-11-30) | verifier PASS；`hive-types` 5 tests（ID 校验 + 精确版本） |
| DATA-02 | Pydantic 模型 → serde 结构（schema 全量） | `framework/schemas/`（931 行，31 继承） | 字段/默认值/别名测试 | DATA-01 | done (2026-11-30) | verifier PASS；`hive-schemas` 57 tests |
| DATA-03 | 会话/检查点存储与迁移 | `framework/storage/`（1685 行） | 上游 DB 夹具 | DATA-01 | done (2026-11-30) | verifier PASS；`hive-storage` 140 tests |
| DATA-04 | 全局数据库（global_db） | `framework/global_db/`（546 行） | schema/查询测试 | DATA-03 | done (2026-11-30) | verifier PASS（含在 hive-storage） |
| DATA-05 | Tracker（SQLite schema v3、触发器、白名单、worker 绑定） | `framework/trackerdb/`、`framework/tracker/`（1182 行） | go tracker 测试对等 | DATA-03 | done (2026-11-30) | verifier PASS；`hive-tracker` 138 tests |
| DATA-06 | 任务计划/状态机/提醒/hook 门禁 | `framework/tasks/`（1509 行）、`framework/tasks/tools/`（936 行） | go tasks 128 测试对等 | DATA-05 | in_progress (2026-11-29) | `hive-tasks` 79 tests；reminders/async 接线待 RT |
| DATA-07 | 技能：frontmatter、发现、信任、覆盖、安装、热重载 | `framework/skills/`（3914 行） | go skills 测试对等 | DATA-01 | done (2026-11-30) | verifier PASS；`hive-skills` 233 tests |
| DATA-08 | 记忆：作用域、检索、持久化 | `framework/memory*`、`framework/global_db/` | go memory 测试对等 | DATA-03 | done (2026-11-30) | verifier PASS；`hive-memory` 71 tests |
| DATA-09 | 凭据模型/目录/密钥存储/模板/校验 | `framework/credentials/*.py` | go credentials 测试对等 | DATA-01 | done (2026-11-30) | verifier PASS；`hive-credentials` 87 tests（含 Fernet） |
| DATA-10 | 凭据存储后端（本地/aden/4 种）与 Fernet 兼容 | `framework/credentials/{store,storage,local,aden}.py` | 加解密黄金向量 | DATA-09 | in_progress (2026-11-29) | Fernet 与 store 已覆盖；local/aden 后端待补 |
| DATA-11 | OAuth2 提供者与刷新 | `framework/credentials/oauth2/` | 本地假服务测试 | DATA-10 | todo |
| DATA-12 | 会话目录/冷热列表/标题/报告包 | `framework/server/_session_report.py`、`session*.py` | go sessionreport 对等 | DATA-03 | in_progress (2026-11-30) | `hive-session` 19 tests：权威 state schema、0600、seq partials、checkpoints、cold/summary；fork/标题/报告包待做 |
| DATA-13 | 触发器（cron/interval、错过补算、持久化） | `framework/host/triggers.py` | go triggers 测试对等 | DATA-05 | done (2026-11-30) | verifier PASS；`hive-triggers` 59 tests |
| DATA-14 | 限流器（SQLite 计数、四层限额） | `framework/rate_limiter.py` | go ratelimit 对等 | DATA-03 | done (2026-11-30) | verifier PASS；`hive-ratelimit` 65 tests |
| DATA-15 | Queen 定义/人格/worker 定义/worker profile | `framework/agents/queen/`、`host/worker_definition.py` | `contracts/*.schema.json` | DATA-01 | todo |
| DATA-16 | Soul / playbook 数据结构 | `framework/soul/`、`host/playbook/` | 序列化测试 | DATA-01 | todo |
| DATA-17 | 资源/图表/长期记忆评测数据结构 | `framework/resources/`、`charts`、`longmemeval` | 单元测试 | DATA-01 | todo |
| DATA-18 | 数据层互操作套件（读上游真实夹具） | `core/tests/` 相关夹具 | 一次性读取全部格式 | DATA-03–14 | todo |

## W2 — 运行时（G2）

| ID | 任务 | Python 参考 | 契约/证据 | 依赖 | 状态 |
| --- | --- | --- | --- | --- | --- |
| RT-01 | 事件总线（事件类型、日志、策略、历史分页、快照） | `framework/host/event_bus.py`（2269 行） | go eventbus 对等 | DATA | done (2026-11-30) | verifier PASS；`hive-eventbus` 64 tests |
| RT-02 | LLM 目录/能力/密钥池/端点/流事件 | `framework/llm/`（4864 行） | go llm 215 测试对等 | DATA-10 | done (2026-11-30) | verifier PASS；`hive-llm` 115 tests |
| RT-03 | LLM 传输与供应商适配（Anthropic/OpenAI/Gemini/OpenRouter） | `framework/llm/litellm.py`（3678 行） | 假服务契约测试 | RT-02 | done (2026-11-30) | verifier PASS；`hive-llm-transport` 83 tests |
| RT-04 | 重试/退避/成本/JSON 修复/工具调用转换 | `framework/llm/litellm.py` | go llm 对等 | RT-03 | done (2026-11-30) | verifier PASS（含在 hive-llm-transport） |
| RT-05 | AgentLoop 核心（消息、轮次、工具循环、流式） | `framework/agent_loop/agent_loop.py`（7501 行） | go agentloop 248 测试对等 | RT-01、RT-03 | in_progress (2026-11-30) | `hive-agentloop` 132 tests（含 hive-session 适配） |
| RT-06 | AgentLoop internals（压缩、提醒、turn 上下文） | `framework/agent_loop/internals/`（3944 行） | 黄金用例 | RT-05 | in_progress (2026-11-30) | 含在 `hive-agentloop` 132 tests |
| RT-07 | 工具注册/分层/builtin（read/write/terminal） | `framework/tools/`、`loader/tool_registry.py` | go tools 对等 | DATA | done (2026-11-30) | verifier PASS；`hive-tools` 144 tests |
| RT-08 | MCP 连接池/注册表/健康检查 | `framework/loader/mcp_registry*` | go mcpregistry 对等 | RT-07 | in_progress (2026-11-30) | `hive-mcp` 80 tests（registry/stdio/http/pool；进程清理） |
| RT-09 | Tracker 工具与 queen lifecycle 工具 | `framework/tools/tracker_tools.py`、`queen_lifecycle_tools.py` | 单元/集成测试 | DATA-05、RT-07 | todo |
| RT-10 | Queen 运行时（人格、阶段、记忆、会话） | `framework/agents/queen/`（4505 行） | go queen 对等 | RT-05 | in_progress (2026-11-30) | `hive-queen` 107 tests（profile/persona/phases/lifecycle/memory/reflection/timeline） |
| RT-11 | Colony 运行时（spawn/schedule/collect、worker、db 记账） | `framework/host/`（9759 行） | go colony 84 测试对等 | RT-05、DATA-05 | in_progress (2026-11-30) | `hive-colony` 96 tests（调度/取消/resume/binding/colony.db） |
| RT-12 | Host/AgentHost/ColonyBinding | `framework/host/` | 生命周期测试 | RT-11 | in_progress (2026-11-30) | 含在 `hive-colony` 96 tests |
| RT-13 | Orchestrator（DataBuffer、输出校验、安全求值） | `framework/orchestrator/`（4360 行） | 40 测试对等 | RT-05 | in_progress (2026-11-30) | `hive-orchestrator` 66 tests |
| RT-14 | Sentinel（监控、告警、修复动作） | `framework/sentinel/`（1618 行） | 单元测试 | RT-01 | in_progress (2026-11-30) | `hive-sentinel` 141 tests（1 个 flaky 待修） |
| RT-15 | 维护/Janitor（tier-1/2/3、存档、保留策略） | `framework/maintenance/`（1525 行） | go janitor 42 测试对等 | DATA-03 | in_progress (2026-11-30) | `hive-maintenance` 63 tests |
| RT-16 | Pipeline / stages（收敛运行器） | `framework/pipeline/`（610 行） | go playbook 对等 | RT-05 | in_progress (2026-11-30) | `hive-pipeline` 7 tests（runner/registry/input_validation/cost_guard/rate_limit）；infra stages（llm/mcp/credential/skill）待接线 |
| RT-17 | 通道/QueenMail/发送器 | `framework/server/channels.py`、`queen_mail*` | 协议测试 | in_progress (2026-11-30) | `hive-channels` 81 tests（channels/queen-mail/claude-code 协议） |
| RT-18 | LLMJudge / Playbook 收敛 | `framework/server/judge.py`、`host/playbook/` | 单元测试 | RT-03 | todo |
| RT-19 | Claude Code Queens（外部 runner 协议） | `framework/server/claude_code_queens.py` | 协议测试 | RT-11 | todo |
| RT-20 | 代码分析工具（AST analyze/grep/LSP） | `framework/tools/*ast*`、`loader` | 工具契约测试 | RT-07 | todo |
| RT-21 | 资源/图表/长期记忆评测运行时 | `framework/resources/`、`charts`、`longmemeval` | 单元测试 | DATA-17 | todo |
| RT-22 | SSE/流 token/视觉回退/native HTTP | `framework/server/sse.py`、`streamtoken*` | 帧对齐测试 | in_progress (2026-11-30) | `hive-streamtoken` 66 tests（刷新/去重/退避/vision fallback/native HTTP）；SSE 在 server core |
| RT-23 | Loader（agent loader、技能加载、动态注册表替代） | `framework/loader/`（6854 行） | ADR-006；显式注册表测试 | in_progress (2026-11-30) | `hive-loader` 101 tests（agent/queen/worker 加载、provider/token、工具选择、显式注册表） |
| RT-24 | 运行时装配与启动（boot、provider、工具、session manager） | `framework/server/app.py`、`host/` | `hive serve` 冒烟 | RT-05–23 | in_progress (2026-11-30) | `hive-server-runtime`：create/chat/SSE 已接真实 AgentLoop+transport；worker/trigger/channel 待接 |

## W3 — HTTP 服务（G3）

| ID | 任务 | Python 参考 | 契约/证据 | 依赖 | 状态 |
| --- | --- | --- | --- | --- | --- |
| SRV-01 | Axum 基础：路由、JSON 信封、错误、CORS、日志、请求 ID | `framework/server/app.py` | 中间件测试 | FND、RT-01 | in_progress (2026-11-30) | `hive-server` 63 tests（router/middleware/SSE/static/health） |
| SRV-02 | 启动/健康/特性/版本/静态 dashboard | `framework/server/app.py`、`boot_status.py` | `/api/health` 等契约 | SRV-01 | in_progress (2026-11-30) | 含在 63 tests；OpenAPI 5 ops 已接 |
| SRV-03 | 会话读/写/创建/fork/标题/附件 | `routes_sessions.py`（3265 行） | OpenAPI 对等 | in_progress (2026-11-30) | `hive-server-sessions` 66 tests（history/detail/create/fork/title/delete/snapshot/SSE/messages/attachments/report） |
| SRV-04 | Queens/Colonies/Workers/Agents | `routes_queens.py`、`routes_colonies.py`、`routes_colony_workers.py`、`routes_workers.py` | OpenAPI 对等 | in_progress (2026-11-30) | `hive-server-queens` 28 tests（queens/colonies/agents/tasks/mcp/skills/memories/prompts/channels） |
| SRV-05 | 配置/凭据/模型/供应商/限流 | `routes_config.py`、`routes_credentials.py`、`routes_models.py` | OpenAPI 对等 | in_progress (2026-11-30) | `hive-server-config` 30 tests（config/credentials/models/providers/features/rate-limits） |
| SRV-06 | 技能/记忆/提示词/MCP | `routes_skills.py`、`routes_memories.py`、`routes_prompts.py`、`routes_mcp.py` | OpenAPI 对等 | in_progress (2026-11-30) | 含在 `hive-server-queens` 28 tests |
| SRV-07 | 任务/事件/日志/维护/Sentinel | `routes_tasks.py`、`routes_events.py`、`routes_logs.py`、`routes_maintenance.py`、`routes_sentinel.py` | OpenAPI 对等 | in_progress (2026-11-30) | `hive-server-config` 30 tests（logs/maintenance/sentinel 路由） |
| SRV-08 | 聊天/执行/流（SSE）/消息 | `routes_execution.py`、`routes_messages.py`、`sse.py` | SSE 帧对齐 | in_progress (2026-11-30) | 含在 `hive-server-sessions` 66 tests（chat/events/SSE） |
| SRV-09 | 通道/QueenMail/Claude Code Queens | `channels.py`、`routes_claude_code_queens.py` | OpenAPI/AsyncAPI 对等 | in_progress (2026-11-30) | 含在 `hive-server-queens` 28 tests（channels/queen-mail/claude-code 路由） |
| SRV-10 | 报告包/附件/上传下载 | `_session_report.py`、`routes_sessions.py` | 字节级/哈希测试 | in_progress (2026-11-30) | 含在 `hive-server-sessions` 66 tests（附件/report-bundle） |
| SRV-11 | 226/226 OpenAPI 覆盖率门禁 | `contracts/openapi.json` | `scripts/check-contracts.sh` | SRV-01–10 | todo |
| SRV-12 | 静态 dashboard 托管（外部 dist） | `framework/server/app.py` | 文件服务测试 | SRV-01 | todo |
| SRV-13 | 契约测试套件（每路由 golden） | `contracts/api-responses/`（go 端口） | `cargo test` + 报告 | SRV-01–10 | todo |
| SRV-14 | `app record/replay`（确定性 HTTP 用例） | `rust/app-cases/` | 100% pass | SRV-13 | todo |
| SRV-15 | `app shadow` 差异审计 | `rust/app-cases/shadow/` | 0 未解释差异 | SRV-14 | todo |

## W4 — CLI 与整机（G4）

| ID | 任务 | Python 参考 | 契约/证据 | 依赖 | 状态 |
| --- | --- | --- | --- | --- | --- |
| CLI-01 | `hive` 根命令、`serve`、`open` | `framework/cli.py`、`loader/cli.py` | cli-surface 对等 | SRV-02 | in_progress (2026-11-30) | 命令树 47 路径；`hive serve` 已启动 Axum，`/api/health` 200（docs/evidence/2026-11-30-serve-smoke.md） |
| CLI-02 | `queen` / `colony` / `session` / `chat` | `loader/cli.py` | cli-surface 对等 | CLI-01、SRV-03–04 | todo |
| CLI-03 | `skill` 全部子命令 | `framework/skills/cli.py` | cli-surface 对等 | CLI-01、DATA-07 | todo |
| CLI-04 | `mcp` 全部子命令 | `framework/loader/mcp_registry_cli.py` | cli-surface 对等 | CLI-01、RT-08 | todo |
| CLI-05 | `debugger` | `framework/debugger/` | 输出测试 | CLI-01 | todo |
| CLI-06 | `janitor run/status` | `framework/maintenance/cli.py` | cli-surface 对等 | CLI-01、RT-15 | todo |
| CLI-07 | `hive-cred token/browse/inspect` | `framework/credentials/cli.py` | cli-surface 对等 | DATA-09–11 | todo |
| CLI-08 | `global_db` 子命令 | `framework/global_db/cli.py` | 对等测试 | DATA-04 | todo |
| CLI-09 | `queen_mail_mcp` 入口 | `framework/server/queen_mail_mcp.py` | 协议测试 | RT-17 | todo |
| CLI-10 | 帮助文本/默认值/退出码黄金对等 | `contracts/cli-surface.json` | `scripts/check-cli.sh` | CLI-01–09 | in_progress (2026-11-30) | 覆盖测试：每个契约命令/flag/positional 必须存在；help/version 冒烟 |
| CLI-11 | `app front-door` / `wire` / `lift` | `rust/app/` | fallback 0 | SRV-14 | todo |

## W5 — 对等、质量与提纯（G4）

| ID | 任务 | 证据 | 依赖 | 状态 |
| --- | --- | --- | --- | --- |
| QA-01 | TRACEABILITY 100%（每个 Python 文件） | `scripts/check-contracts.sh` | W0–W4 | todo |
| QA-02 | 对等矩阵（Python 单元 ↔ Rust 模块 ↔ 测试 ↔ 契约） | `docs/parity-matrix.md` | QA-01 | todo |
| QA-03 | 端到端确定性套件（CLI + HTTP + 存储） | CI job | W3–W4 | todo |
| QA-04 | 边界/模糊测试（Unicode、路径穿越、NaN、-0、大整数） | fuzz targets | W3 | todo |
| QA-05 | 性能预算（启动、路由 p95、AgentLoop 开销） | bench 报告 | W3 | todo |
| QA-06 | 安全评审（secret 泄漏、SSRF、沙箱、文件权限） | `SECURITY_REVIEW.md` | W3 | todo |
| QA-07 | 三平台构建矩阵 | CI | W4 | todo |
| QA-08 | `app lift`：删除 fallback、kill switch、纯 Rust 重放 | `rust-anything app lift` | W3–W4 | todo |
| QA-09 | `app drift` CI 门禁 | CI | QA-08 | todo |
| QA-10 | 交付报告（已交付/未交付/已知差异） | `DELIVERY.md` | QA-01–09 | todo |

## W6 — 发布（D6）

| ID | 任务 | 证据 | 依赖 | 状态 |
| --- | --- | --- | --- | --- |
| REL-01 | 版本策略与 CHANGELOG | `CHANGELOG.md` | QA-08 | todo |
| REL-02 | 公开仓库 CI 全绿 | GitHub Actions | W0 | blocked (2026-11-29)：token 缺 `workflow` scope；workflow 存于 `docs/ci/ci.yml.pending`，`scripts/install-ci.sh` 一键启用 |
| REL-03 | LICENSE/NOTICE/THIRD_PARTY_NOTICES | 文件审查 | W0 | in_progress (2026-11-29)（LICENSE/NOTICE 已落盘） |
| REL-04 | Release 二进制（darwin/linux/windows） | GitHub Release | QA-07 | todo |
| REL-05 | 用户文档（安装/迁移/配置兼容） | `docs/` | REL-01 | todo |

## P2 — 工具体系（G5，`tools/`）

> 分析基线：`docs/analysis/g5-tools-plan.md`（rust-anything 5.0.2 `analyze --whole-app`，
> 2026-11-30）：390 源文件 / 76,144 行 / 170 测试文件 / **133 单元**，120 ready、13 caution、0 blocked。
> 上游：`/Users/mac/hive/tools`（`aden-tools` 1.0.14，tools_commit `68b6c23`）。
> 结构参考：`go_hive/go-hive/internal/tools/integrations`（392 文件 / 110,373 行，仅作结构与测试
> 参考，不作运行时依赖）。行为等价以 Python 为准（ADR-003）。

### 验收判据（G5，开工前写死；任一缺证据 → 该单元 FAIL）

| # | 判据 | 通过条件 |
| --- | --- | --- |
| C1 | 工具定义对等 | 每个 action 的 name/description/参数名/JSON 类型/必填/默认值与 `contracts/integration-tools.json`（由 Python AST 生成）逐字段一致；`scripts/check-tool-coverage.py` 无缺失 |
| C2 | 行为对等 | 每个 action ≥3 个行为用例（成功、校验失败、上游错误），返回 JSON 的形状/状态/错误文本与 Python 一致；断言结果值，不只有 `is_ok()` |
| C3 | 无桩 | 无 `todo!()`/`unimplemented!()`；不可移植的能力返回与上游一致的显式错误（R-021） |
| C4 | 外部副作用隔离 | HTTP/DNS/浏览器等外部依赖走注入 transport；测试用本地假服务/录制，不访问公网（R-020） |
| C5 | 凭据安全 | 凭据按 `CredentialStoreAdapter` 语义解析；secret 不出现在日志/错误/测试夹具（R-018） |
| C6 | 门禁与独立验收 | `cargo fmt/clippy/test` 绿；独立 verifier 写 `docs/verification/<unit>.md` 且 `Verdict: PASS` |

### 波次与任务

| ID | 任务 | 单元 | 依赖 | 状态 |
| --- | --- | --- | --- | --- |
| TOOL-01 | 契约生成与覆盖率门禁（AST → `contracts/integration-tools.json`；Rust 注册表比对） | `scripts/gen-integration-tools.py`、`scripts/check-tool-coverage.py` | — | done (2026-11-30)：契约 110 模块 / 910 唯一 action / 915 条定义 / 5 排除；verifier PASS |
| TOOL-02 | 基座 crate `hive-integrations`：工具模型/JSON schema/错误信封/凭据适配/HTTP 注入 | `src/aden_tools/`（顶层）、`utils/`、`file_system_toolkits/`、`credentials/` | — | done (2026-11-30)：verifier 第二轮 PASS |
| TOOL-03 | 无凭据/公开 API 组 | `time_tool`、`wikipedia_tool`、`openmeteo_tool`、`duckduckgo_tool`、`arxiv_tool`、`web_search_tool`、`web_scrape_tool`、`http_headers_scanner`、`dns_security_scanner`、`ssl_tls_scanner`、`subdomain_enumerator`、`port_scanner`、`tech_stack_detector`、`similarweb_tool`、`huggingface_tool`、`yahoo_finance_tool`、`news_tool`、`risk_scorer` | TOOL-02 | in_progress (2026-11-30)：time/wikipedia/openmeteo/subdomain/risk_scorer/http_headers_scanner 已 R7 PASS；其余待做 |
| TOOL-04 | 凭据型 SaaS 组（协作/CRM/电商/财务/数据） | `slack`、`linear`、`github`、`gitlab`、`notion`、`trello`、`asana`、`jira`、`confluence`、`google_*`、`microsoft_graph`、`salesforce`、`hubspot`、`attio`、`intercom`、`zendesk`、`freshdesk`、`pipedrive`、`zoho_crm`、`stripe`、`razorpay`、`shopify`、`quickbooks`、`airtable`、`calendly`、`calcom`、`zoom`、`telegram`、`discord`、`mattermost`、`twilio`、`email`、`pushover`、`reddit`、`serpapi`、`apify`、`apollo`、`lusha`、`attom`?、`postgres`、`redis`、`mongodb`、`bigquery`、`snowflake`、`redshift`、`databricks`、`supabase`、`azure_sql`、`aws_s3`、`kafka`、`pinecone`、`prometheus`、`powerbi`、`wandb`、`langfuse`、`n8n`、`vercel`、`cloudflare`、`cloudinary`、`terraform`、`tines`、`sap`、`plaid`、`obsidian`、`exa_search`、`vision`、`youtube`、`youtube_transcript`、`calendar`、`account_info`、`attach_file` | TOOL-02 | in_progress (2026-11-30)：`docker_hub_tool`（7 action）已实现，待 R4 |
| TOOL-05 | 终端/浏览器/图表/记忆 | `terminal_tools/**`、`gcu/**`、`chart_tools/`、`memory_tools/` | TOOL-02 | todo |
| TOOL-06 | 文件/表格/PDF/图像 | `file_system_toolkits`、`csv_tool`、`excel_tool`、`pdf_read_tool`、`image_gen_tool` | TOOL-02 | in_progress (2026-11-30)：`security.rs` + `csv.rs`（4 action）已 R7 PASS；其余待做 |
| TOOL-07 | 服务器入口与 senders | `mcp_server.py`、`files_server.py`、`chart_tools_server.py`、`memory_tools_server.py`、`terminal_tools_server.py`、`senders/**` | TOOL-02–06 | todo |
| TOOL-08 | G5 收口：全量覆盖率、独立 verifier、DELIVERY/STATUS 更新 | — | TOOL-01–07 | todo |

> 说明：TOOL-04 的个别工具名以上游目录为准（`tools/src/aden_tools/tools/*`，106 个目录）；
> `attom` 等若上游不存在则从清单删除，不虚增任务。

### 模块进度（按移植批次；PASS 只认 verifier 报告）

| 批次 | 模块 | 状态 | 证据 |
| --- | --- | --- | --- |
| B1 | `time_tool`、`wikipedia_tool`、`openmeteo_tool` | **verifier PASS**（第二轮） | `docs/verification/hive-integrations.md`；33 passed；6/910 |
| B2 | `subdomain_enumerator`、`risk_scorer`、`csv_tool`（+`security` 路径策略） | **R7 PASS** | 58 passed；18/910 |
| B2b | `docker_hub_tool`（7）、`http_headers_scanner`（1） | **R7 PASS** | `HttpClient` 扩展（DELETE/响应头/重定向）；58 passed |
| B3 | `tech_stack_detector`（1）、`huggingface_tool`（9） | **R10 PASS** | 93 passed；28/910；`HttpMethod::Post` |
| B3b | `web_search_tool`（1）、`arxiv_tool`（2，含 PDF 二进制下载） | 已实现，待 R11 独立验收 | 117 passed；31/910；`HttpClient::get_bytes` |
| B3c | `port_scanner`（1）、`dns_security_scanner`（1）、`ssl_tls_scanner`（1） | 已实现（dns/ssl 待 R19；port_scanner R13 PASS） | 182 passed；71/910 |
| B3d | `similarweb_tool`（29）、`news_tool`（7）、`yahoo_finance_tool`（5）、`web_scrape_tool`（1） | similarweb/news/web_scrape R18 PASS；yahoo 待做 | 162 passed；69/910 |
| B3e | `bigquery_tool`（2）、`snowflake_tool`（3）、`azure_sql_tool`（5）、`redshift_tool`（5） | **R22 PASS** | 233 passed；86/910 |
| B4i | `shopify_tool`（9）、`vision_tool`（9）、`zoom_tool`（9）、`aws_s3_tool`（8）、`calendar_tool`（8）、`calendly_tool`（8） | 已实现，待 R42 | 879 passed；589/910 |
| B4h | `asana_tool`（9）、`brevo_tool`（9）、`calcom_tool`（9）、`gitlab_tool`（9）、`greenhouse_tool`（9）、`pinecone_tool`（9） | 已实现，待 R41 | 795 passed；538/910 |
| B4g | `pipedrive_tool`（13）、`redis_tool`（11）、`gmail_tool`（10）、`google_sheets_tool`（10）、`airtable_tool`（9） | 已实现，待 R40 | 713 passed；484/910 |
| B4f | `telegram_tool`（13）、`google_docs_tool`（11）、`intercom_tool`（11）、`microsoft_graph_tool`（11） | 已实现，待 R39 | 629 passed；431/910 |
| B4e | `freshdesk_tool`（17）、`attio_tool`（15）、`hubspot_tool`（15） | 已实现，待 R38 | 553 passed；385/910 |
| B3f | `prometheus_tool`（2）、`duckduckgo_tool`（3）、`youtube_transcript_tool`（2） | 已实现，待 R23 | 266 passed；93/910 |
| B3 | `dns_security_scanner`、`ssl_tls_scanner`、`tech_stack_detector`、`similarweb_tool`、`yahoo_finance_tool`、`news_tool` | todo | — |
| B4 | 凭据型 SaaS（slack/linear/github/stripe/…） | todo | — |
| B5 | 终端/浏览器/图表/记忆 | todo | — |
| B6 | 服务器入口与 senders | todo | — |

---

## 当前前沿（Frontier）

按用户“自主推进、不等不停”的指令，当前执行顺序：

1. **W0 全部**：workspace、foundation crates、CLI 骨架、CI。
2. **W1 全部**：数据层优先（schemas/storage/tracker/tasks/credentials/skills/memory）。
3. **W2 运行时核心**：eventbus → llm → agentloop → tools → colony。
4. **W3 服务端**：先健康/会话/配置，再全路由；每批跑契约门禁。
5. **W4 CLI**、**W5 提纯**、**W6 发布**。
6. **P2 工具体系** 在 G0–G4 稳定后启动。

## 单元 → 任务映射（rust-anything 47 单元）

| rust-anything 单元 | 任务 |
| --- | --- |
| `framework/trackerdb/` | DATA-05 |
| `framework/utils/` | FND-03/04/07/08/11 |
| `framework/global_db/` | DATA-04 |
| `framework/debugger/` | CLI-05 |
| `hive/` | DATA-01 |
| `framework/agents/queen/nodes/`、`framework/agents/queen/` | DATA-15、RT-10 |
| `framework/agents/` | DATA-01/15 |
| `framework/pipeline/`、`pipeline/stages/` | RT-16 |
| `framework/observability/` | FND-09 |
| `framework/schemas/` | DATA-01/02 |
| `framework/tasks/`、`tasks/tools/` | DATA-06 |
| `framework/tracker/` | DATA-05 |
| `framework/maintenance/` | RT-15 |
| `framework/storage/` | DATA-03 |
| `framework/`（根） | FND-04/05/06 |
| `framework/agent_loop/`、`internals/` | RT-05/06 |
| `framework/host/`、`host/playbook/` | DATA-16、RT-11/12/18 |
| `framework/llm/` | RT-02/03/04 |
| `framework/loader/` | RT-07/08/23 |
| `framework/orchestrator/` | RT-13 |
| `framework/sentinel/` | RT-14 |
| `framework/server/` | SRV-*、RT-17/19/22/24 |
| `framework/skills/` | DATA-07、CLI-03 |
| `framework/tools/`、`tools/queen_lifecycle/` | RT-07/09/20 |
| `framework/credentials/**` | DATA-09/10/11、CLI-07 |
| `antigravity_auth.py`、`codex_oauth.py` | CLI-07（OAuth 辅助） |
| `hatch_build.py` | REL-01（构建元数据） |

## 变更日志

| 日期 | 变更 | 影响 |
| --- | --- | --- |
| 2026-11-29 | 建立 GOAL/MAP/ADR/契约/参考快照；W0 启动 | 基线 |

## 跨层接线缺口（G0–G4 残留，2026-11-30 复核）

> 这些 crate 级 verifier 已 PASS，但跨 crate 的运行时接线尚未完成；当前以显式 503/未移植
> 返回，不伪造成功（R-021）。每条完成前不得计入“已交付”。

| ID | 缺口 | 上游 | 判据（可通过/不通过） | 依赖 | 状态 |
| --- | --- | --- | --- | --- | --- |
| GAP-01 | 任务提醒 `reminders.py`（604 行，5 个 ReminderPoint、`reminder_state.json` 持久化、drift 触发） | `framework/tasks/reminders.py` | 5 个 ReminderPoint 各有黄金用例；`reminder_state.json` 字段/格式对等；drift 文本逐字一致；`is_task_turn`/`fingerprint_tasks` 单测 | DATA-06、RT-05 | 已实现，待 R14 独立验收（`hive-tasks` 142 tests；全工作区 2964 passed） |
| GAP-02 | Reaper/Janitor 之外的 tracker 工具接线（`tracker_tools.py`、`queen_lifecycle_tools.py` 936 行） | `framework/tools/tracker_tools.py`、`queen_lifecycle_tools.py` | 每个工具在 AgentLoop/Queen 上可调用；schema 与 `contracts/tool-definitions.json` 一致；错误路径有测试 | RT-07、DATA-05 | 进行中：`hive-tracker::agent_bridge` 适配进 `hive_tools`；`hive-server-runtime` 的 queen chat 现按会话构建注册表（builtins + colony 绑定的 tracker 工具）并注入 agentloop 执行器（测试覆盖有/无 colony）；worker 路径与其他入口待接 |
| GAP-03 | Worker 实时控制（`workers/stream`、`stop`、`stop-all`、reap） | `routes_colony_workers.py`、`host/` | SSE 帧与上游对齐；停止语义（进程组/清理）有集成测试；未注入保持 503 与 `UNIMPLEMENTED` 清单，注入后由 runtime 决定清单 | RT-11、SRV-04 | 已实现（ADR-024）：注入式 `WorkerControl` + `DiskWorkerControl`；SSE 五类事件；未注入仍 503；进程内 worker 取消与 queued/reap 待 runtime 注入（REG-111）；**R27 PASS；server-app 已注入默认 `DiskWorkerControl`（list/stream/stop-all 200） |
| GAP-04 | Worker profile / Queen 定义全量（`worker_definition.py`、`agents/queen/` 剩余） | `framework/agents/queen/worker_definition.py`（非 host/）、`framework/agents/queen/` | 字段/默认值/schema 对等；`worker-profile.schema.json` 契约测试 | DATA-01、RT-10 | **R39 PASS（可关闭）**：`worker_profile_schema` 与 `worker_schema_contract` 通过；8 字段 diff 一致；worker_definition 路径修正；queen 由 `hive-queen` verifier PASS 覆盖 |
| GAP-05 | G5 `senders/**`（provider/registry/rotation/sendlog/threads） | `tools/src/aden_tools/senders/` | 每个 sender 有契约测试；轮换/发件日志落盘格式对等；不访问公网 | TOOL-07 | 已实现（`hive-senders` 56 tests），待 R15 独立验收 |

> 完成顺序：GAP-01 → GAP-02 → GAP-03 → GAP-04 → GAP-05（依赖从内到外）。
> 每个 GAP 完成后必须新开独立 verifier 轮次，PASS 才可改状态。

### GAP-03 设计草案（worker 实时控制）

- **接口**：`hive-server-queens` 定义 `WorkerControl` trait（`list_live(session)`,
  `stop(worker_id)`, `stop_all(session)`, `stream(session) -> mpsc::Receiver<WorkerEvent>`），
  由 `hive-server-runtime` 注入；未注入时保持显式 503（当前行为）。
- **事件**：`WorkerEvent` 映射上游 SSE 帧（`worker.started`/`output`/`question`/
  `completed`/`failed`），与 `contracts/sse-frames/` 对齐；断线由 axum `Sse` 自动清理。
- **停止语义**：向 worker 进程组发 SIGTERM，5s 后 SIGKILL；更新 colony.db 状态并写
  eventbus 事件；`stop-all` 复用同一路径。
- **判据**：帧类型/顺序 golden 用例；stop 后进程组消失（集成测试）；503 清单移除对应
  条目；`cargo test --workspace` 无回归；独立 verifier PASS。

## MIG — 用户迁移验收（对齐 GOAL §6）

| ID | 任务 | 判据 | 状态 |
| --- | --- | --- | --- |
| MIG-01 | 同一 `HIVE_HOME` 启动与读取 | GOAL MIG-01 | 初查（真实 `~/.hive`）：colony list 逐字节一致；queen 键序差（REG-121）、session 非 ASCII 转义差（REG-122）→ 已修（REG-121/122）：queen/session/colony/mcp 真实对照逐字节一致；skill 除 20 个内置 `location`（REG-124）外一致；evidence: docs/evidence/2026-12-01-migration-cli.md；`scripts/migration-check.py` 7/7 PASS；R32 独立 PASS |
| MIG-02 | 配置兼容与保留未知键 | GOAL MIG-02 | 端点语义已对照（REG-126）；未知键保留测试 `config_preserve` 通过 → MIG-02 关闭 |
| MIG-03 | Fernet/存储后端互操作 | GOAL MIG-03 | Fernet 双向向量已过；凭据目录 114 specs 已生成并接入 browse/inspect（真实逐字节一致，ADR-026）；本地加密后端已端到端；aden/remote 待人工（云） |
| MIG-04 | SQLite schema/迁移互操作 | GOAL MIG-04 | ✅ tracker.db 与 colony.db 双向 PASS（sessions 为 JSON 文件，见 MIG-05） |
| MIG-05 | 磁盘格式对等 | GOAL MIG-05 | 技能双向写/删、colony metadata、冷会话（含 meta.json/浮点）已对照；worker `meta.json` 已实现（字段对应，跨实现脚本待补）；queen memory 双向已对照 |
| MIG-06 | CLI 对齐 | GOAL MIG-06 | ✅ migration-check 7/7（含冷会话与 hive-cred browse）；其余命令由契约测试覆盖 |
| MIG-07 | HTTP/SSE 兼容 | GOAL MIG-07 | todo（226/226 路由已覆盖，需前端/客户端对照） |
| MIG-08 | 前端 `dist` 托管不变 | GOAL MIG-08 | 已修并实测（R33）：`/` 200 且与 `core/frontend/dist/index.html` 字节一致，assets/SPA 200；本地文档已同步 |
| MIG-09 | Python/Rust 交替读写双跑 | GOAL MIG-09 | ✅ 技能/colony/会话/凭据/memory 双向通过（4 个 roundtrip 脚本） |

### GAP-02 设计草案（tracker/queen-lifecycle 工具接线）

- **转换层**：`hive-tracker` 增加 `to_agent_tool()`（把内部 `Tool` + evaluator 映射为
  `hive_tools::tool::Tool` 与 `ToolExecutor`），绑定 `BindingResolver` 由调用方传入。
- **装配点**：`hive-loader` 或 `hive-server-runtime` 在构建 queen/worker 会话时，按角色
  （queen/worker）与 colony 绑定注册：`tracker_sql`/`tracker_upsert`/`tracker_register`/
  `global_sql`/`global_upsert` 等；显式注册表（ADR-006），不动态发现。
- **判据**：工具在 AgentLoop 中可被模型调用（端到端用假 LLM + 本地 colony）；参数
  schema 与 `contracts/tool-definitions.json` 一致；无 colony 绑定时返回上游同款错误；
  `cargo test --workspace` 无回归；独立 verifier PASS。
