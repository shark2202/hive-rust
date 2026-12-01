# 实测状态（STATUS）

> 只写**实测**结果；未运行 = `未运行`。每个检查点刷新。证据命令必须可复跑。
> 最近更新：2026-11-29

## 0. 环境与工具链

| 项 | 实测 |
| --- | --- |
| rust-anything | `5.0.2`（`cargo install rust-anything --locked`，2026-11-29） |
| agent setup | Claude Code / Codex / OpenCode：MCP + skill 已注册（`rust-anything setup`） |
| doctor | 必需项全绿；`mcp server` 24 tools；`Claude Code mcp/skill` ok |
| Rust | cargo 1.97.1；edition 2024；MSRV 1.97 |
| Node | v24.21.0 |
| Python（参考） | 上游要求 3.11+；项目 `.python-version` = 3.11；通过 `uv` 运行 |
| Go（参考/契约） | go1.26.11 |

## 1. 源码基线

| 项 | 值 |
| --- | --- |
| 上游提交 | `530c47564a624af8c4731dc978a65b9820cbc6e5` |
| 快照文件 | 583（`reference/MANIFEST.sha256`） |
| rust-anything 分析 | 292 源文件 / 93,692 行 / 240 测试文件 / 47 单元 |
| 分析就绪度 | 17 ready / 26 caution / 4 blocked |
| 形态 | server（CLI：`hive`、`hive-cred`；HTTP：226 操作 / 181 paths） |
| 契约 | OpenAPI 181 paths / 226 ops；CLI surface `hive`、`hive-browser` |

## 2. 里程碑状态

| 验收 | 状态 | 证据 |
| --- | --- | --- |
| G0 基础设施 | 进行中（7/16 done，4 in_progress） | `cargo test --workspace` → 40 passed；clippy exit 0；contracts PASS |
| G1 数据/领域 | 未开始 | — |
| G2 运行时 | 未开始 | — |
| G3 HTTP | 未开始 | — |
| G4 CLI/整机 | 未开始 | — |
| G5 工具生态 | 未开始（Phase 2） | — |

### W1 数据层实测（worker 证据候选，待独立验收）

> 依据 ADR-013：以下数字是实现方/协调方运行结果，**不是最终验收**。
> 独立 verifier 报告在 `docs/verification/<crate>.md`；只有 `Verdict: PASS` 才可标 done。

| crate | tests | 状态 |
| --- | ---: | --- |
| hive-schemas | 56 | PASS |
| hive-storage | 139 | PASS |
| hive-skills | 232 | PASS |
| hive-credentials | 87 | PASS |
| hive-tasks | 79（W1 快照；GAP-01 提醒移植后 142） | PASS |
| hive-triggers | 59 | PASS |
| hive-ratelimit | 65 | PASS |
| hive-session | 15 | PASS（冷会话/状态，fork/report 待做） |
| hive-eventbus | 64 | PASS |
| hive-tracker | 编译中 | tracker agent 进行中 |
| hive-memory | 进行中 | memory agent |
| hive-llm / hive-llm-transport | 进行中 | llm agents |

合计（全工作区）：`2664` tests / 100 test targets；门禁见 `docs/evidence/2026-11-30-full-gates.md`。命令：
`cargo test -p <crate>`；汇总见 `scripts/parity-report.sh`。

### G0 实测明细（2026-11-29）

| 检查 | 结果 |
| --- | --- |
| `cargo fmt --all --check` | PASS |
| `cargo clippy --workspace --all-targets -- -D warnings` | PASS（exit 0） |
| `cargo test --workspace` | PASS：40 tests |
| `scripts/check-contracts.sh` | PASS（181 paths / 226 ops；536 rows / 536 ref files；0 incomplete） |
| `scripts/check-no-stubs.sh` | PASS |
| `hive --version` | `hive 1.0.15-rs.1` |
| `hive --help` | 10 个子命令 + `--model` 默认值 |
| `hive serve` | 显式报未实现，exit 2（不伪造成功） |
| 已移植 crate | hive-types、hive-foundation、hive-home、hive-conf、hive-cli、hive-app |

## 3. 已交付（有证据）

| 交付 | 证据 |
| --- | --- |
| rust-anything 安装与 agent 配置 | `rust-anything --version` → `5.0.2`；`rust-anything doctor` → 必需项全绿，24 tools |
| 上游参考快照固定 | `reference/MANIFEST.sha256`（583 行）；`shasum -a 256 -c` 待跑 |
| 整机分析报告 | `docs/analysis/whole-app-plan.md`、`docs/analysis/whole-app.json` |
| 目标/计划/决策/规则/术语落盘 | `GOAL.md`、`MAP.md`、`DECISIONS.md`、`RULES.md`、`GLOSSARY.md` |
| 对等契约快照 | `contracts/`（OpenAPI/AsyncAPI/CLI/配置/环境/Schema/SSE） |

## 4. 当前前沿

- W0：Cargo workspace、foundation crates、`hive` 二进制骨架、CI。
- 公开仓库：`github.com/shark2202/hive-rust`（初始化后推送）。

## 4.1 独立验收（ADR-013，verifier 报告）

**PASS：38/38 个已实现 crate**（含 `hive-app`）。报告在 `docs/verification/*.md`，
每个 verdict 都有命令/行号证据；修复历史见 `docs/verification/regressions.md`。

代表性结果：

- 基础设施/数据层：foundation、home、conf、types、schemas、storage、tracker、tasks、
  skills、credentials、session、triggers、ratelimit、memory、eventbus 全 PASS。
- 运行时：llm、llm-transport、tools、mcp、agentloop、queen、orchestrator、colony、
  maintenance、sentinel、pipeline 全 PASS。
- HTTP/CLI/加载：server、server-sessions、server-queens、server-config、server-app、
  loader、streamtoken、channels、cli、app 全 PASS。

> 全工作区 `cargo test --workspace`：2758 tests / 100+ targets 全绿；
> fmt/clippy/contracts/no-stubs 全 PASS。数字只是证据候选，完成以 verifier PASS 为准。

## 4.2 路由覆盖（source scan vs contracts/openapi.json）

```
$ uv run --no-project python scripts/check-route-coverage.py
operations: 226/226 covered
```

已合并进 `hive serve` 的路由组：server core、sessions、queens、config、
global-data/CRM、browser/discover、channels/queen-mail；OpenAPI 226/226。

运行时接线（2026-11-30）：`hive-server-runtime` 已把真实 AgentLoop + LLM transport
接到 create/chat/SSE；无 provider 时仍诚实 503。worker 控制（stream/stop）、触发器、技能/soul、colony import、
channels/queen-mail 等 36 条 queen 组路由仍为显式 501/503；queen 会话创建、
worker 磁盘列表、colony tracker data 已实现。
`scripts/verify-all.sh`：37/37 crate 机械 PASS。

## 5. 已知差异 / 风险

| 项 | 状态 |
| --- | --- |
| `reference/` 不提交，需本地重建 | 按 ADR-001 |
| 4 个 blocked 单元（动态代码） | 按 ADR-006 用显式注册表替代 |
| LLM 非确定性 | 按 ADR-012 用假服务/录制 |
| `tools/`（G5）未开始 | Phase 2，总目标仍包含 |
| GitHub CI 尚未激活 | token 缺 `workflow` scope；`docs/ci/ci.yml.pending` 已保存，`gh auth refresh -s workflow` 后执行 `scripts/install-ci.sh` |

## 6. 复跑命令

```sh
cd /Users/mac/hive/hive_rust
rust-anything --version
rust-anything doctor
cd reference && shasum -a 256 -c MANIFEST.sha256 | tail -3
cd ../rust && cargo fmt --all --check && cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace
```

## 7. G5 工具体系（Phase 2，2026-11-30 启动）

> 本节只写实测；worker 证据候选与独立验收分开记录（R-034）。

| 项 | 实测 |
| --- | --- |
| 上游分析 | rust-anything 5.0.2 `analyze tools --whole-app`：390 文件 / 76,144 行 / 133 单元 / 0 blocked（`docs/analysis/g5-tools-plan.md`） |
| 工具契约 | `contracts/integration-tools.json`：110 模块 / **910 唯一 action**（915 条定义）/ 120 文件 / 5 显式排除（`csv_sql` DuckDB；4 个重复名以首个定义为准） |
| 基座 crate | `hive-integrations`：ToolDef/ParamDef、注入式 `HttpClient`、`CredentialAdapter` 接缝、显式 registry |
| 已移植模块 | `time_tool`（1）、`wikipedia_tool`（1）、`openmeteo_tool`（2）、`risk_scorer`（1）、`subdomain_enumerator`（1）、`csv_tool`（4，`csv_sql` 排除）、`docker_hub_tool`（7）、`http_headers_scanner`（1）、`tech_stack_detector`（1）、`huggingface_tool`（9）、`web_search_tool`（1）、`arxiv_tool`（2）、`port_scanner`（1）、`similarweb_tool`（29）、`news_tool`（7）、`web_scrape_tool`（1）、`dns_security_scanner`（1）、`ssl_tls_scanner`（1）、`bigquery_tool`（2）、`snowflake_tool`（3）、`azure_sql_tool`（5）、`redshift_tool`（5）、`prometheus_tool`（2）、`duckduckgo_tool`（3）、`youtube_transcript_tool`（2）、`attach_file_tool`（1）、`image_gen_tool`（1）、`email_tool`（2）、`linear_tool`（21）、`github_tool`（19）、`notion_tool`（13）、`jira_tool`（9）、`confluence_tool`（8）、`trello_tool`（12）、`stripe_tool`（54）、`slack_tool`（51）、`cloudflare_tool`（54）、`freshdesk_tool`（17）、`attio_tool`（15）、`hubspot_tool`（15）、`telegram_tool`（13）、`google_docs_tool`（11）、`intercom_tool`（11）、`microsoft_graph_tool`（11）、`pipedrive_tool`（13）、`redis_tool`（11）、`gmail_tool`（10）、`google_sheets_tool`（10）、`airtable_tool`（9）、`asana_tool`（9）、`brevo_tool`（9）、`calcom_tool`（9）、`gitlab_tool`（9）、`greenhouse_tool`（9）、`pinecone_tool`（9） |
| 契约覆盖 | `check-tool-coverage.py` → `538/910 actions (55/110 modules ported)`，PASS |
| crate 测试 | `cargo test -p hive-integrations` → **795 passed**（31 单元 + 8 行为 + 14 arXiv + 11 Azure SQL + 12 BigQuery + 7 BigQuery Auth + 5 CSV + 5 DNS + 11 DuckDuckGo + 10 Email + 17 GitHub + 15 HTTP + 30 HuggingFace + 6 Attach File + 11 Image Gen + 15 Confluence + 10 Jira + 13 Linear + 18 News + 4 Port Scanner + 18 Notion + 11 Prometheus + 10 Redshift + 7 扫描 + 7 SimilarWeb + 10 Snowflake + 9 SSL/TLS + 25 Stripe + 5 Tech Stack + 19 Trello + 11 Web Scrape + 12 Web Search + 13 YouTube Transcript + 4 契约），0 ignored |
| 凭据目录 | AST 生成 114 specs 并注入 CLI 与 server；真实 `/api/credentials/specs` 200/115 行，与上游**同集合/同字段同值**（REG-130/131；字节差含空白/转义/行序，REG-126） |
| GAP-05 senders | 新 crate `hive-senders`：providers/registry/rotation/sendlog/threads/setup + 原子写；56 tests；全工作区 3729 passed |
| 门禁 | `cargo fmt --all --check` exit 0；`cargo clippy -p hive-integrations --all-targets -D warnings` exit 0；`scripts/check-contracts.sh` PASS（含 integration-tools 门禁） |
| 回归 | REG-051–069 全部可复跑；记录性差异见 REG-056、REG-070 |
| 独立验收 | R1 FAIL → R2 **PASS** → R3 FAIL → R4 FAIL → R5 FAIL → R6 FAIL（REG-066）→ **R7 PASS**（58/18/910）→ R8 FAIL（cookie 映射、空头，REG-068/069）→ R9 FAIL（计数笔误）→ **R10 PASS**（93/28/910）→ R11 FAIL（arxiv 重试，REG-073）→ R12 FAIL（download 重试、空页语义、并发上限，REG-075/076/077）→ **R13 PASS**（125/32/910）→ **R14 PASS**（similarweb + GAP-01 reminders）→ R15–R17 FAIL → **R18 PASS**（162/3050）→ R19 FAIL → **R20 PASS**（182/3070）→ R21 FAIL → **R22 PASS**（233/3121）→ R23 FAIL → R24 FAIL → 已修 → **R25 PASS**（268/3156）→ attach/image/email + GAP-03 worker 控制已实现，待 R26 |
| REL-04 二进制 | darwin/arm64 release 构建通过（hive 15M / hive-cred 1.4M，`--version` 1.0.15）；linux/windows 与 Release 发布待 CI |
| GAP-04 profiles | **R39 PASS 关闭**：两个 schema 契约测试通过；worker_definition 路径修正为 `framework/agents/queen/` |
| GAP-03 worker 控制 | `WorkerControl` trait + `DiskWorkerControl`（SIGTERM→5s→SIGKILL、SSE 五类事件、Drop 退订）；**server-app 默认注入**（workers list/stream/stop-all 实测 200）；进程内 worker 取消待 runtime 注入（REG-111） |

已记录决策：ADR-018（`chrono-tz` 固定依赖）、ADR-019（契约生成 + 显式注册表 + 注入传输）、ADR-020（`csv` 固定依赖）。

复跑：

```sh
cd /Users/mac/hive/hive_rust
uv run --no-project python scripts/gen-integration-tools.py --check
uv run --no-project python scripts/check-tool-coverage.py
uv run --no-project python scripts/check-doc-counts.py
uv run --no-project python scripts/migration-check.py --python ../hive --rust rust/target/debug/hive
cd rust && cargo test -p hive-integrations
```

## 8. 迁移验收（MIG，2026-12-01 起）

> 目标：原 Hive 用户无痛无损迁移；前端不变。判据见 `GOAL.md` §6。

| ID | 实测（2026-12-01） |
| --- | --- |
| MIG-01 | 真实 `~/.hive`：queen/colony/mcp/session/skill `list --json` 经 `scripts/migration-check.py` **PASS 7/7**（新增冷会话与 hive-cred browse；R32 独立 PASS 5/5）；归一化：uptime 采样 REG-123、内置 skill location REG-124；evidence: `docs/evidence/2026-12-01-migration-cli.md` |
| MIG-02 | 端点语义一致（REG-126 按 ADR-025）；**未知键保存保留**已由 `config_preserve` 测试证明（read-modify-write 全量 Map） |
| MIG-03 | Fernet 双向黄金向量已有；**凭据目录**（114 specs，AST 生成）已接入 `hive-cred browse/inspect`，真实 `~/.hive` 上 browse 5115 B **逐字节一致**、inspect 三例一致（ADR-026）；本地加密后端读取已端到端；面板写入已实现（REG-137 已修：Rust 写→Python 解密、Python 写→Rust inspect 双向通过）；aden/remote 依赖云，离线不可验 |
| MIG-04 | ✅ 双向：tracker.db（v3）与 colony.db（playbook_runs）均 Python→Rust→Python PASS；证据 `docs/evidence/2026-12-01-migration-tracker-db.md` |
| MIG-05 | 部分：CLI 读路径、技能双向写/删、colony metadata 双向读写与 delete、内置技能 location、**冷会话列表（含浮点精度，REG-136）** 已逐字节对照；worker `meta.json` 写入已实现且字段对应（REG-143 更正）；queen memory log.jsonl 双向已对照 |
| MIG-06 | ✅ 真实 HOME 7 项 CLI 字节一致（queen/colony/mcp/session/冷会话/skill/hive-cred browse）+ 其余命令契约测试；JSON 已按 `ensure_ascii`/分隔符对齐 |
| MIG-07 | 226/226 路由已覆盖（G3）；九端点 + dashboard 实跑对照通过；前端 dist 字节一致；真实 LLM 会话的 SSE 端到端待人工（无供应商凭据） |
| MIG-08 | 已修 REG-125：`discover()` 候选为 cwd/frontend/dist → cwd/core/frontend/dist → 二进制侧；真实 `~/.hive` 下 `/` 返回 index.html **字节一致**，assets/SPA 200 |
| MIG-09 | ✅ 技能、colony、会话（双向创建）、凭据（写读双向）、queen memory 均已完成 Python↔Rust 双跑（脚本见 `docs/evidence/2026-12-01-migration-*`）；差异均已登记 |

复跑：`uv run --no-project python scripts/migration-check.py --python ../hive --rust rust/target/debug/hive`
