# 证据：MIG-02/07/08 真实 `~/.hive` HTTP 对照（2026-12-01）

方法：同一 `HIVE_HOME=/Users/mac/.hive`，Python `./hive serve --port 18882` 与 Rust
`hive serve --port 18881` 并行启动，curl 比较。

| 端点 | Python | Rust | 结论 |
| --- | --- | --- | --- |
| `/api/config/features` | 200 | 200 | 字段/值一致；**JSON 空白不同**（Python `json_response` 用默认分隔符 `, ` `: `，Rust 紧凑）→ REG-126 |
| `/api/config/llm` | 200 | 200 | 同上（语义一致） |
| `/api/config/models` | 200 | 200 | 同上 |
| `/api/config/rate-limits` | 200 | 200 | 同上 |
| `/api/health` | 200 JSON | 200 JSON | 字段一致（Python 多 `?`/时间字段；同为 JSON 语义） |
| `/`（dashboard） | 200（`core/frontend/dist/index.html`） | **200**（修复 REG-125 后） | **字节一致**（sha256 相同，450 B）；assets 与 SPA 路由均 200 |

说明：HTTP JSON 的空白/转义差异不影响前端（JSON 解析语义一致），按 REG-126 记录；
dashboard 已修复（REG-125）：`/` 与 dist/index.html 字节一致，assets/SPA 200 → MIG-08 关闭。

## 补充：`/api/credentials/specs`（MIG-03 / REG-043）

- Python 200，115 行；Rust（ADR-026 目录注入后）200，115 行。
- 修复后：115 行、id 集合一致、**全字段 0 diff**（freshdesk tools 17、credential_group 10 行、None 语义均对齐）。
- 字节差异来自空白、非 ASCII 转义与 specs 行序（前端自行排序）；同集合/同字段/同值（REG-126）。

## MIG-07：核心端点九项对照（2026-12-01）

同一 `HIVE_HOME` 并行启动 Python/Rust，`curl` 后 JSON 深比较：

| 端点 | 结果 |
| --- | --- |
| `/api/health`、`/api/sessions`、`/api/queens`、`/api/colonies` | 语义一致 |
| `/api/config/features`、`/api/config/models`、`/api/config/rate-limits` | 语义一致 |
| `/api/skills` | 195/195 同名同序；checkout 场景下内置 `location` 已对齐，**字段 0 diff**（REG-124 修复后复测） |
| `/api/version` | Python 无该路由（SPA fallback HTML）；Rust 返回 JSON（REG-134） |

说明：JSON 空白差异按 REG-126；日志文本按 ADR-025。

## MIG-08 补充：独立安装布局（2026-12-01）

把 `hive` 二进制与 `frontend/dist` 放在同一安装目录（`<install>/bin/hive`、
`<install>/frontend/dist/index.html`），从无关 cwd 启动：`GET /` → **200** 且返回该
`index.html`，验证 `discover_with` 的二进制侧候选可用（REG-125 修复的安装形态）。
