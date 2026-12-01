# 决策记录（ADR）

> 只追加；旧决策变更时新增 ADR 并写 `Supersedes`，永不重编号。每个 ADR 必须能追溯到 `GOAL.md` 的验收编号。

## ADR-001: 独立仓库与固定参考快照

Status: accepted (2026-11-29)

Context: 用户要求移植在 `./hive_rust` 独立维护、使用 git、并创建公开 GitHub 仓库；上游 `aden-hive`
仓库很大且包含前端、工具包和无关项目。rust-anything 的整机工作流默认把产物放在 `<repo>/rust/`。

Decision:

- `hive_rust` 自身是独立 git 仓库；上游源码只作为只读参考快照放在 `reference/`（不提交）。
- 用 `reference/SOURCE.md` + `reference/MANIFEST.sha256`（SHA-256 全量清单）固定上游提交
  `530c4756…` 与工作树内容；`scripts/fetch-reference.sh` 可重建。
- Rust 产物遵循 rust-anything 约定放在 `hive_rust/rust/`，以 `hive_rust` 作为整机工作流中的 `repo`。
- 公开仓库：`github.com/shark2202/hive-rust`（Apache-2.0）。

Consequences:

- 仓库可独立克隆、构建；参考快照可用哈希验证，但公开仓库不重分发上游源码。
- 录制/对等测试需要本地 `reference/`；CI 只跑已提交的 Rust 契约用例，不依赖 Python。

Trace: G0、D5、D6。

## ADR-002: v1 范围 = core 后端；tools 为 Phase 2

Status: accepted (2026-11-29)

Context: `core/framework` + `core/hive` 为 Hive 后端本体（93,692 行、292 个源文件）；
`tools/` 是独立发布包 `aden-tools`（104 个集成工具，依赖浏览器/PDF/OCR/SaaS SDK），
`core/frontend` 是 TypeScript dashboard，`startlux-decision` 与本产品无关。

Decision:

- v1（G0–G4）覆盖 `core/framework/**`、`core/hive/**`、OAuth 辅助服务；dashboard 继续作为构建产物托管，
  不重写前端。
- `tools/` 列入 G5 / Phase 2，目标仍是全量对等，不在 v1 发布承诺内。
- `go_hive/` 仅作为结构参考与契约来源，Rust 运行时不得依赖 Go。

Consequences:

- v1 可交付一个可独立运行的 Hive 后端（CLI + HTTP + 存储 + 运行时）。
- 工具类路由在 v1 必须返回与上游一致的“工具不可用/未配置”行为，不得伪造成功。
- 完整“后端全量”交付包含 G5；`GOAL.md` 已把 G5 写入总目标。

Trace: G5、范围章节。

## ADR-003: 对等基准 = 边界行为，而非源码逐行相似

Status: accepted (2026-11-29)

Context: Python 的动态特性（duck typing、动态导入、eval）无法逐行直译；LLM 输出本身非确定。
用户要求“对等”。

Decision:

- 对等以**可观察边界**定义：HTTP 状态/头/JSON 语义、CLI stdout/stderr/退出码、`HIVE_HOME` 文件格式、
  SQLite schema/查询结果、事件/SSE 序列、凭据加解密结果。
- JSON 键序：仅当上游消费者（dashboard/测试）依赖时保持；否则语义等价并在契约测试中规范化。
- 日志文本、堆栈文本、traceback 不是契约；错误码、错误信封字段是契约。
- 浮点：默认精确匹配；确需容差时新增 ADR，并在录制时写 `--float-tolerance`，不得为通过而放宽。
- LLM 行为：以“发给供应商的请求”和“对响应的处理”为对等对象；测试用本地假服务/录制回放。

Consequences:

- 不做 Python→Rust 的逐行镜像；允许更 Rust 化的结构，但边界必须完全一致。
- 每个单元必须有黄金用例或契约测试；仅“能编译”不算完成。

Trace: G1–G4。

## ADR-004: 兼容性契约不可破坏

Status: accepted (2026-11-29)

Context: 现有 dashboard、脚本、已有 `HIVE_HOME` 数据和凭据必须继续工作。

Decision: 以下为冻结契约，变更需新 ADR + 用户同意：

- HTTP：`contracts/openapi.json` 的 181 paths / 226 operations；错误信封、状态码、SSE 帧。
- CLI：`contracts/cli-surface.json` 的命令、参数、默认值、退出码。
- 配置/环境：`contracts/config-keys.json`、`contracts/env-vars.json`。
- 磁盘：`HIVE_HOME` 目录树、`meta.json`/`summary.json`/`worker.json`/`session` transcript 等 JSON 形态；
  SQLite schema（tracker v3 等）；凭据存储格式（Fernet）。
- Worker/Queen profile schema：`contracts/*.schema.json`。

Consequences:

- 兼容性测试优先于内部重构；任何“顺手改名”都算破坏契约。
- schema 演进只能在“上游也演进”时同步进行。

Trace: G1、G3、G4。

## ADR-005: 技术栈与依赖映射

Status: accepted (2026-11-29)

Context: rust-anything 分析列出 17 个 PyPI 依赖，其中 litellm/croniter/psutil/mcp 等 fit 为 unknown。

Decision:

| 上游 | Rust |
| --- | --- |
| asyncio / aiohttp | `tokio` + `axum` + `hyper` |
| httpx | `reqwest`（rustls） |
| pydantic | `serde` + `serde_json` + 手写校验（必要时 `garde`） |
| PyYAML | `serde_yaml`（仅读取 frontmatter/config） |
| sqlite3 | `rusqlite`（`bundled`，纯 Rust 构建链） |
| cryptography/Fernet | `fernet` 兼容实现（RustCrypto：`aes`、`cbc`、`hmac`、`sha2`、`base64`） |
| litellm | 自建供应商适配层（Anthropic/OpenAI/Gemini/OpenRouter/LiteLLM-compatible HTTP） |
| mcp / fastmcp / mcp2cli | `rmcp` 或按 MCP JSON-RPC 规范手写客户端；MCP server 复用 `rmcp` |
| croniter | `croner` 或 `cron` |
| psutil | `sysinfo`（按需） |
| jsonschema | `jsonschema` crate |
| watchfiles | `notify` |
| dotenv | `dotenvy`（仅 CLI 兼容） |
| regex 特性 | 默认 `regex`；lookaround/backref 用 `fancy-regex` |

- 所有第三方 crate 必须固定版本并记录理由；新增依赖需 ADR（对应仓库规则“依赖变更需明确批准”）。
- 密钥/随机：`getrandom` + `rand`，测试可注入。

Consequences:

- 不引入任何 Python 运行时、C 依赖或 cgo 等价物；`rusqlite bundled` 自带 SQLite C 源，仅构建期。
- `unsafe` 在 workspace 层 `forbid`；第三方 crate 的 unsafe 可接受。

Trace: G0、G2。

## ADR-006: 动态代码单元用显式注册表替代

Status: accepted (2026-11-29)

Context: 分析把 `framework/loader/`、`framework/server/`、`framework/tools/`、
`framework/host/playbook/` 标为 blocked：动态导入、`eval`、运行时改类。

Decision:

- 用**显式注册表**（编译期静态 map/trait 对象 + 配置驱动）替代动态导入与 eval。
- 每个替代点在 `RULES.md` 与对应任务中记录：原 Python 的动态行为、Rust 的注册点、契约测试。
- 不在 Rust 中实现通用 eval；需要“用户自定义表达式”的能力，改为受限 DSL 或明确报错（与上游错误行为对等）。

Consequences:

- 插件式扩展点从“任意 import”变为“注册已知实现”，这是唯一允许的语义差异；需在交付报告注明。
- 工具/技能/Queen 加载必须由契约测试覆盖所有内置条目。

Trace: G2、G3、G5。

## ADR-007: 多 crate workspace，按上游领域拆分

Status: accepted (2026-11-29)

Context: 单 crate 编译失败会阻塞所有并行工作；按 crate 隔离便于 `rust-anything gate`、独立测试和追溯。

Decision:

- `rust/` 为 Cargo workspace；`rust/app` 为 `hive` 二进制；`rust/crates/*` 按领域拆分：
  foundation/home/conf/types/schemas/storage/tracker/tasks/skills/memory/credentials/session/triggers/mcp/llm/agentloop/colony/server/cli。
- 依赖方向单向：foundation/home/conf/types → 其余；server/cli 只能依赖下层，不得反向。
- 每个 crate 的 `lib.rs` 顶部标注对应的 Python 单元、go 参考包与契约。

Consequences:

- 允许按 crate 并行；接口 crate 先冻结。
- 单元 crate 可单独 `rust-anything gate`；最终由 `rust/app` 装配。

Trace: G0–G4。

## ADR-008: 参考 go_hive 的结构与契约，不参考其运行时

Status: accepted (2026-11-29)

Context: `go_hive` 已完成 226/226 OpenAPI 路由、2,238 条对等测试、六平台构建。它是同一上游的
已验证移植，包含大量边界行为与契约夹具（`contracts/`、`api-responses/`、`sse-frames/`）。

Decision:

- Rust 实现以 Python 为语义源，以 go_hive 为**结构参考与对等 oracle**：
  - 复用其 OpenAPI/AsyncAPI/CLI surface/invariants/config/env 契约。
  - 逐包对照 Go 实现理解边界行为；测试用例优先复用其 `Parity:` 引用。
- 不复制 Go 代码；不把 Go 运行时作为依赖；Rust 代码保持独立实现。

Consequences:

- 显著降低“重新发现边界行为”的成本，对等测试有现成语料。
- 必须防止照搬 Go 的实现细节而偏离 Python；冲突时以 Python + 契约测试为准。

Trace: G1–G4。

## ADR-009: 可追溯性与证据链

Status: accepted (2026-11-29)

Context: 用户要求“目标需要落盘维护、支持可追溯”。规模大、跨会话、多人/多 agent。

Decision:

- `MAP.md` 为计划与认领；`STATUS.md` 为实测；`TRACEABILITY.csv` 为机器可读映射；
  `DECISIONS.md` 为决策；`RULES.md` 为行为修正；`docs/evidence/` 存每次检查点的命令输出摘要。
- 每个 `done` 任务必须在 `Evidence` 列给出可复跑命令；CI 校验 TRACEABILITY 覆盖率 100%。
- `rust-anything map --write` 生成的 `rust/MAP.md` 作为实测端口图，定期与本文件核对。

Consequences:

- 文档更新是门禁的一部分，不是可选动作。
- 任何“口头完成”视为未完成。

Trace: D5、G0。

## ADR-010: 自主推进与检查点

Status: accepted (2026-11-29)

Context: 用户明确要求“自主推进直到任务完成，目标交付，不要等或者停”。rust-anything 默认在每个
单元后等待批准；本项目的用户指令覆盖该等待点。

Decision:

- 按 `MAP.md` 波次自主推进，不逐单元等待批准；每完成一个波次/检查点提交并推送，刷新
  `STATUS.md`、`MAP.md`、`TRACEABILITY.csv`。
- 只有以下情况暂停：不可逆且超出授权的外部动作（删除数据、支付、发布到非指定仓库）、
  契约冲突需要用户裁决、安全/法律风险。
- 公开仓库创建与推送已由用户明确授权（`hive_rust`、公开），按 ADR-001 执行。

Consequences:

- 进度快，但必须以证据与门禁兜底；未验证项不得标 `done`。
- 每个检查点仍向用户报告已交付/未交付/风险。

Trace: 全项目。

## ADR-011: 发布与许可

Status: accepted (2026-11-29)

Context: 上游 Apache-2.0；用户要求公开仓库。

Decision:

- 许可证 Apache-2.0；保留上游版权声明，新增 `NOTICE` 与 `THIRD_PARTY_NOTICES.md`。
- 不提交 `reference/` 上游源码；仅提交 SOURCE/MANIFEST 与获取脚本。
- 发布二进制附带版本、commit、构建时间与 SHA-256。

Consequences:

- 公开仓库合规且体积可控；参考快照可验证重建。
- 若未来需要分发参考源码，需单独 ADR。

Trace: D6、G4。

## ADR-012: 测试中的 LLM 与外部副作用

Status: accepted (2026-11-29)

Context: AgentLoop/Queen 的行为依赖非确定 LLM 响应；真实调用不适合 CI。

Decision:

- CI 一律使用本地假 LLM HTTP 服务或录制回放；禁止访问公网供应商。
- 对等测试断言“请求形状 + 响应处理 + 消息投影 + 事件序列”，不断言模型文本。
- `app record` 录制出站 HTTP（`--effects http`）与数据库写入；敏感值脱敏。

Consequences:

- 可在离线环境复现；真实供应商仅做人工验收（不打 CI 门禁）。
- 需要维护假服务与录制夹具，属于 G2/G3 交付物。

Trace: G2、G3、QA-03。

## ADR-013: 证据优先与独立验收

Status: accepted (2026-11-30)

Context: 多 agent 并行时，worker 的“测试通过/已完成”只是声明；自评会系统性高估覆盖面，
且同类错误会在不同 crate 重复出现。

Decision:

- 每个任务开工前在 `MAP.md` 写**可通过/不通过的判据**（命令、覆盖点、边界、反例）。
- worker 只提交实现与“证据候选”，**不给自己打 PASS**；不得把自测结果写成最终验收。
- 由**独立 verifier**（不同 agent/不同会话，默认结论 `FAIL`）执行判据：
  运行命令、打开产物、重算结果、对照 Python/Go 抽检；写入 `docs/verification/<task>.md`。
- 主会话只接受带命令输出与判据逐条的 verifier PASS；`FAIL` 项回到 worker。
- 手工发现的每个缺陷立即变成一条可重复检查（测试、脚本断言或契约检查），并登记到
  `docs/verification/regressions.md`；同一缺陷第二次出现视为流程失败。
- verifier 不得修改实现；只写验收报告。实现方不得修改验收报告。

Consequences:

- 交付速度可能下降，但“完成”不再依赖自述；`STATUS.md` 明确区分
  “worker 证据候选”与“独立验收 PASS”。
- 需要维护 verifier 报告与回归检查清单；CI 应尽量把判据机械化。

Trace: D5、G0–G4。

## ADR-014: 版本字符串保留移植后缀

Status: accepted (2026-11-30)

Context: 上游 `hive --version` 输出 `hive 1.0.15`；本移植需要可区分的版本标识，同时保持
`<program> <version>` 形状与退出码对等。

Decision:

- 二进制版本为 `1.0.15-rs.1`（上游版本 + `-rs.<port revision>`），`--version` 输出
  `hive 1.0.15-rs.1` / `hive-cred 1.0.15-rs.1`；脚本若解析版本号，必须允许后缀。
- 该差异由 `hive-cli` 的 golden 测试锁定（包含 `1.0.15-rs.1`）。
- 上游版本升级时同步更新 `UPSTREAM_VERSION`、`PORT_VERSION` 与测试。

Consequences:

- 与上游版本字符串不完全相同，但可区分移植版本；接口/退出码不变。
- 打包与 release note 必须使用同一版本常量。

Trace: G4、CLI-10。

## ADR-015: safe_eval 的刻意资源上限

Status: accepted (2026-11-30)

Context: Python `safe_eval` 允许任意精度整数（如 `1 << 5000`）与较大的重复计数；Rust 实现为避免
内存/CPU 放大，对移位大小、重复计数（`1<<20`）和超出 `i64` 的结果返回 `ValueError`
（verifier 探针已复现）。

Decision:

- 保留这些上限，作为**有意的安全差异**；错误类型/消息与上游 `ValueError` 可区分。
- 所有上限在 `hive-orchestrator::eval` 模块文档列出，并有测试锁定。
- 若调用方确实需要大数表达式，必须显式提高上限或改用受限 DSL，不得静默放行。

Consequences:

- `1 << 5000` 等极端表达式与上游结果不同；普通算式对等。
- 交付报告与 `DELIVERY.md` 记录该差异。

Trace: RT-13、G2。

## ADR-016: `--version` 输出与上游完全一致（supersedes ADR-014）

Status: accepted (2026-11-30), supersedes ADR-014

Context: rust-anything 的整机 replay 比对 `hive --version` 的字节输出；G0 也要求版本文本对等。
ADR-014 的 `-rs.1` 后缀使这两个门禁无法通过。

Decision:

- `hive --version` / `hive-cred --version` 输出上游版本：`hive 1.0.15`、`hive-cred 1.0.15`。
- 移植版本 `1.0.15-rs.1` 保存在 `hive_foundation::version::PORT_VERSION`，写入 README/发布元数据，
  不占用 CLI 契约。
- golden 测试锁定 `hive 1.0.15`。

Consequences:

- 与上游版本输出逐字节一致；移植身份从版本字符串移到仓库/发布说明。
- 取代 ADR-014。

Trace: G0、G4、CLI-10。

## ADR-017: 直接构建纯 Rust 应用，不使用 front-door fallback

Status: accepted (2026-11-30)

Context: rust-anything 的整机流程默认先由 `rust/app` 接管入口、把未移植路径回落到 Python，
最后 `app lift` 删除回落。本项目的目标是**纯 Rust 重新实现**，不在生产路径调用 Python；
`rust/app` 从第一天就是最终二进制，没有可删除的 fallback。

Decision:

- 不生成 `rust/app/rust-anything.json`，不运行 `app front-door` / `app lift`；这些命令针对
  “先混合、后提纯”的迁移方式，与 ADR-007 的直接实现方式不匹配。
- 仍使用 rust-anything 的分析（47 单元）、`app record/replay`（整机行为证据）与
  `gate` 的完成判据思路；验收以 contracts + 独立 verifier 为准。
- `app replay` 的 1/1（version）与手工 JSON 对等抽检作为整机证据；更多用例在录制可移植夹具后追加。

Consequences:

- `app lift` 会报 “run app front-door first”，这是预期行为，不是缺陷。
- 交付报告明确说明未使用 front-door/lift，不虚报为已 lift。

Trace: G4、D1。

## ADR-018: 新依赖 `chrono-tz`（固定 0.10）用于 IANA 时区对等

Status: accepted (2026-11-30)

Context: G5 的 `time_tool.get_current_time` 接受 IANA 时区名（`America/New_York`、
`Asia/Kolkata` 等），Python 用 `zoneinfo.ZoneInfo` 解析。Rust 标准库与 `chrono` 只提供
固定偏移（`FixedOffset`），无法表达 DST 规则与半小时间隔。

Decision:

- 固定依赖 `chrono-tz = "0.10"`（`rust/crates/hive-integrations/Cargo.toml`），仅用于
  时区名解析；不用它做时间运算以外的功能。
- 拒绝的替代方案：只支持固定偏移（行为不对等）；读取系统 tzdata 手写解析（需要
  `unsafe`/外部进程，违反 R-011/R-023）。
- 时区数据库随 crate 编译进二进制，符合“最终二进制不依赖 Python/系统运行时”。

Consequences:

- 二进制体积增加约 1–2 MiB；可接受（R-024 只要求不明显退化）。
- 时区数据库版本随 `chrono-tz` 版本固定；升级需按 RULES R-023 记录。

Trace: G5、TOOL-03。

## ADR-019: 工具体系以契约生成 + 显式注册表 + 注入式传输实现

Status: accepted (2026-11-30)

Context: G5 要移植 110 个模块 / 910 个 action。上游是 FastMCP 装饰器 + 动态 import；
R-019/ADR-006 要求用显式注册表替代动态发现。工具行为必须可对照、可门禁、可并行开发。

Decision:

- `scripts/gen-integration-tools.py` 用 `ast` 扫描上游源码，生成
  `contracts/integration-tools.json`（name/description/参数名/JSON 类型/必填/默认值），
  作为唯一 schema 事实源。
- Rust 侧每个模块导出 `ToolDef` + handler，`tools::registry()` 显式登记；契约测试
  （`tests/contract.rs`）与 `scripts/check-tool-coverage.py` 双向比对。
- 外部 HTTP 通过 `HttpClient` trait 注入：生产用 `ReqwestClient`，测试用
  `MockHttpClient`（R-020，测试不访问公网）。
- 上游 `{"error": ...}` 字典作为返回值原样保留（R-021），不用 panic 表达预期失败。
- 已移植模块的全部 action 必须存在（`check-tool-coverage.py` 门禁）；未移植模块计入
  覆盖率，不静默跳过。

Consequences:

- 新增工具 = 生成契约 → 实现 handler → 契约测试自动覆盖 schema 对等。
- 覆盖率门禁可增量启用（`--require-complete` 用于 G5 收口）。

Trace: G5、TOOL-01、TOOL-02。

## ADR-020: 新依赖 `csv`（精确固定 =1.4.0）用于 CSV 工具对等

Status: accepted (2026-11-30)

Context: `csv_tool` 的 4 个 action（read/write/append/info）依赖 Python `csv` 模块的
`DictReader`/`DictWriter` 语义（引号、换行、缺失列 `""`、多余列忽略）。手写 RFC 4180
解析器会引入与标准库不一致的边界（嵌入换行、双引号转义、BOM）。

Decision:

- 固定依赖 `csv = "=1.4.0"`（精确版本，R-023）（`rust/crates/hive-integrations/Cargo.toml`）。
- `csv_sql` 保持排除（DuckDB 原生依赖，见契约 `excluded`）。
- 写路径按上游行为：`csv_write` 覆盖写、`csv_append` 以 `OpenOptions::append` 追加，
  不使用会截断文件的 `File::create`。

Consequences:

- 新增一个小型纯 Rust 依赖（无 unsafe、无系统库）。
- 解析错误文本与 Python `csv.Error` 不同（记录性差异，错误文本不在字节契约内）。

Trace: G5、TOOL-06。

## ADR-021: 网络扫描类工具的依赖与测试策略（DNS / TLS / 端口）

Status: accepted (2026-11-30)

Context: B3 剩余单元里，`dns_security_scanner` 需要解析 TXT/MX/NS/DNSSEC 与区域传送，
`ssl_tls_scanner` 需要握手并读取证书（subject/issuer/有效期/SAN/指纹/弱套件），
`port_scanner` 需要 TCP connect 探测与并发限流。上游分别用 `dnspython`、stdlib `ssl/socket`、
`asyncio`；Rust 标准库不提供 DNS 记录级 API，`tokio` 提供 TCP 但无 TLS 证书解析。

Decision:

- `port_scanner`：只用 `tokio::net::TcpStream` + `tokio::time::timeout`，并发信号量 20，
  不引入新依赖。
- `dns_security_scanner`：固定依赖 `hickory-resolver`（精确版本在实现批次锁定并在 ADR 更新），
  只做记录查询与区域传送尝试；测试用本地 UDP/TCP 假 DNS 服务或录制的响应字节。
  实际版本：`hickory-resolver =0.26.4`（`default-features=false`, `system-config`,`tokio`）。
- `ssl_tls_scanner`：固定依赖 `rustls` + `x509-parser` + `webpki-roots`（精确版本同批锁定），
  证书校验失败时按上游语义降级为「继续采集并记录 critical finding」；测试用本地 TLS 服务与
  生成的测试证书，不访问公网（R-020）。实际版本：`rustls =0.23.46`（`ring`,`std`,`tls12`）、
  `x509-parser =0.18.1`、`webpki-roots =1.0.12`、`sha2 =0.10.9`。
- 三个工具的传输探测都通过可注入接口（`PortProbe`/`DnsProbe`/`TlsProbe`）暴露给测试；
  生产实现是上述默认实现。注入点加到 `ToolContext` 的构造器默认值里，不改变现有调用方。

Consequences:

- 三个新依赖均纯 Rust（hickory 的 TLS 特性关闭、rustls 用 rustls-tls），无系统库、无 unsafe 暴露。
- 测试完全离线；真实网络路径仅由人工验收覆盖。
- 依赖升级需按 R-023 记录理由。

Trace: G5、TOOL-03。

## ADR-022: 新 crate `hive-senders` 与传输 seam（GAP-05）

Status: accepted (2026-11-30)

Context: 上游 `tools/src/aden_tools/senders/**`（provider 构建、注册表、轮换、发送日志、
线程、setup）是独立发布面；Aden 云客户端与 SMTP 生产协议属于外部依赖。

Decision:

- 新建 crate `hive-senders`（workspace 继承版本/edition/lint），按上游文件拆分模块。
- 云端与 SMTP 通过 trait 注入（`SenderCloud`/`SmtpTransport`），生产实现待
  `framework/credentials/aden`（DATA-11）与 SMTP 依赖决策；未注入时返回显式错误（R-021）。
- `reqwest` 工作区依赖新增 `blocking` feature（仅发送器 MIME/HTTP 构建用）；版本不变，
  二进制体积影响已评估。
- 本地 `sends.json` 为 Go 适配扩展（上游仅云端），格式镜像 `go_hive`（0600、2 空格缩进）。

Consequences:

- 发送器逻辑（轮换/日志/线程/错误文本）可离线全量测试（56 用例）。
- 真实发信需注入云/SMTP 实现并做人工验收；不伪造成功。

Trace: G5、GAP-05、TOOL-07。

## ADR-023: BigQuery 服务账号 OAuth 与精确依赖 `ring`/`base64`

Status: accepted (2026-12-01)

Context: 上游 BigQuery 通过 `google-cloud-bigquery` 用服务账号私钥做 RS256 JWT 交换
access token，并从凭据 JSON 推断 `project_id`。此前移植直接把凭据当 Bearer token，不等价。

Decision:

- 显式固定 `ring = "=0.17.14"`（本已由 rustls 传递引入）做 RS256 签名，
  `base64 = "=0.22.1"`（hive-credentials 已在用）做 PEM/JWT 编码；不引入新的加密大依赖。
- 凭据来源：`bigquery` 适配器值优先，其次 `GOOGLE_APPLICATION_CREDENTIALS`；支持内联 JSON、
  JSON 文件路径、以及旧的已铸造 token 兼容入口。
- JWT：头 `typ/alg` 且当 `private_key_id` 非空时加 `kid`（对齐 google-auth）；`scope=.../auth/bigquery`、`aud=token_uri`、`iat/exp(1h)`；POST
  `grant_type=urn:ietf:params:oauth:grant-type:jwt-bearer`。
- 项目优先级：显式参数 → `bigquery_project`/`BIGQUERY_PROJECT_ID` → 凭据 `project_id`。
- token 缓存：进程内、键为 `sha256(client_email+token_uri+private_key)`、容量 32、
  `expires_in-60s` 过期；密钥不入键与日志（R-018）。

Consequences:

- 不再需要手工铸造 token；服务账号 JSON 可直接使用。
- 仍不支持 gcloud `authorized_user`/ADC 链、自定义 scope/universe、quota project
  （与 Go 参考一致），已登记 REG-097。

Trace: G5、TOOL-04。

## ADR-024: Worker 实时控制以 `WorkerControl` 注入，未注入保持 503

Status: accepted (2026-12-01)

Context: 上游 `/workers/stream|stop|stop-all` 操作 in-process asyncio 任务；Rust 的
`hive-colony` worker 目前为进程内任务且不写 pid/pgid，默认层无法安全取消。

Decision:

- `hive-server-queens` 定义 `WorkerControl` trait（list_live/stop/stop_all/stream/
  reap_timeline），`GroupState::with_worker_control` 注入；未注入时路由保持显式 503 且
  `UNIMPLEMENTED` 清单不删除（R-021）。
- 默认 `DiskWorkerControl` 只停止磁盘记录了 `pid`/`process_group` 的 worker：
  SIGTERM → 5s → SIGKILL（经 `kill` 子进程，无 unsafe），写 `control.json` 并发布
  `subagent_report`；无进程信息的 worker 返回 `Unsupported`（503），不伪造成功。
- SSE 使用五类生命周期事件（started/output/question/completed/failed），`Drop` 时退订，
  15s keepalive；上游仅有 2s `snapshot`，差异登记 REG-110。
- 进程内 worker 的取消、queued 取消、浏览器 reap 需后续 runtime-backed 实现（REG-111）。

Consequences:

- 路由从“全部 503”推进为“可注入+可测试”，未注入仍诚实报错。
- 默认层对进程内 worker 仍是 503；交付文档明确标注。

Trace: GAP-03、SRV-04。

## ADR-025: 日志/诊断文本不要求两侧逐字一致（用户决定）

Status: accepted (2026-12-01, 用户明确指示)

Context: Python 与 Rust 的运行时、库与异常消息天然不同；用户明确表示：因语言差异，
**不要求 `hive`（Python）与 `hive_rust` 两侧日志逐字一致**。

Decision:

- “日志”包括：tracing/logging 输出、诊断/警告文本、库异常 message、帮助文本排版、
  非契约的错误描述；这些允许与上游不同，只需**语义等价、可定位**。
- 仍要求逐字/逐字节对等的部分（不受本 ADR 放松）：结构化数据 —— HTTP JSON 的字段/类型/
  状态码/错误信封结构、CLI `--json` 输出（MIG-06 已对齐的字段与值）、`HIVE_HOME` 磁盘
  文件格式、SQLite schema、Fernet 密文、SSE 帧字段。
- 已在 REG-056/070/079/081/089–093/100/104–106/118/120 等登记的“库消息文本差异”，
  按本 ADR 保持记录性，不阻塞验收；若某处**错误文本被契约/测试当作语义**，仍以契约为准。

Consequences:

- verifier 不再因日志/异常措辞判 FAIL；只对结构化契约、行为结果与安全语义判 FAIL。
- 交付报告中的“已知差异”可合并为“日志/诊断文本差异（ADR-025）”，减少噪音。

Trace: MIG-07、R-010、ADR-003。

## ADR-026: 凭据规格目录由上游 AST 生成（MIG-03 / TOOL-04）

Status: accepted (2026-12-01)

Context: `hive-cred browse` 需要上游 `aden_tools.credentials.CREDENTIAL_SPECS`（114 条）。
手写会漂移；Python 目录按 `__init__.py` 合并模块、字典键为 provider 名，`credential_id`
是存储 ID（两者可不同，如 `cloudflare` → `cloudflare_api_token`）。

Decision:

- `scripts/gen-credential-specs.py` 解析 `credentials/*.py` AST（含模块常量与 `None` 语义），
  仅取 `__init__.py` 合并的模块，保留字典键为 `name`、`credential_id` 为存储 ID；可选字段
  （`aden_provider_name`/`health_check_*`/`credential_group`）用 `Option`；生成
  `contracts/credential-specs.json` 与 `rust/crates/hive-credentials/src/specs_generated.rs`。
- `hive-cred browse/inspect` 使用生成表；`scripts/check-contracts.sh` 增加 `--check`
  防漂移。未导入的模块（如 `x.py`）不进入目录，与上游一致。
- 服务端 `/api/credentials/specs`（REG-043）后续复用同一生成表。

Consequences:

- 真实 `~/.hive` 上 `hive-cred browse --json` 与上游**逐字节一致**（5115 B）；
  `inspect` 对 slack/cloudflare/airtable_pat 三例逐字节一致。
- 上游新增凭据只需重新生成（同一提交内 `--check` 会拦住漂移）。

Trace: MIG-03、G5/TOOL-04、REG-043。

## ADR-027: 迁移验收以可复跑脚本 + 真实 HOME 对照为准

Status: accepted (2026-12-01)

Context: “无痛无损迁移”必须可复跑、可对照，而不是口头声明。真实 `~/.hive` 与临时
HOME 都存在；日志文本按 ADR-025 不同要求。

Decision:

- 迁移证据由脚本产生并按判据归档：
  - `scripts/migration-check.py`：真实 HOME 上 Python/Rust CLI 字节对照（现 7 项：
    queen/colony/mcp/session/session --cold/skill/hive-cred browse），仅归一化已登记差异；
  - `scripts/mig-tracker-roundtrip.py`、`scripts/mig-colony-db-roundtrip.py`：
    Python 建库 → Rust 读写 → Python 读回的 SQLite 互操作；
  - `docs/evidence/2026-12-01-migration-*.md`：命令与输出留档。
- 对照严格分三层：结构化契约（必须对等：JSON 字段值、CLI --json、磁盘格式、SQLite、
  Fernet、SSE）；语义等价（JSON 空白/转义/顺序，前端不依赖）；日志/诊断文本（ADR-025 放宽）。
- 新发现差异立即登记 REG 并注明“已修/记录性/待办”，不得以脚本通过与否代替逐条判据。

Consequences:

- MIG 状态只能由脚本实测 + verifier 复核共同决定；verifier 可按 REPORT 复跑同一脚本。
- 临时 HOME 脚本会在结束后清理；真实 HOME 对照只读。

Trace: MIG-01..09、R-030/R-031。
