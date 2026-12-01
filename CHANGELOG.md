# Changelog

All notable changes to the Hive Rust port. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/); versions follow the
upstream `aden-hive` release with the `-rs.N` port revision (ADR-016).

## [Unreleased]

### Added

- **G5 工具体系（Phase 2）基座**：新 crate `hive-integrations`。
  - `contracts/integration-tools.json`：由 `scripts/gen-integration-tools.py` 从上游 Python
    AST 生成（110 模块 / 910 action / 120 文件 / 1 显式排除）。
  - `scripts/check-tool-coverage.py`：Rust 注册表与契约双向比对（schema/必填/默认值/描述）。
  - 注入式 `HttpClient`（生产 `reqwest`、测试 `MockHttpClient`）与 `CredentialAdapter` 接缝；
    上游 `{"error": ...}` 字典原样返回（R-021）。
  - 首批移植模块：`time_tool.get_current_time`、`wikipedia_tool.search_wikipedia`、
    `openmeteo_tool.weather_get_current` / `weather_get_forecast`。
- ADR-018（`chrono-tz` 固定依赖）、ADR-019（契约生成 + 显式注册表 + 注入传输）。

## [Unreleased]

### Added

- G5 `tools/` (Phase 2): 36/110 modules, 284/910 actions implemented in
  `hive-integrations` (time/wikipedia/openmeteo/risk/subdomain/csv/docker_hub/
  http_headers/tech_stack/huggingface/web_search/arxiv/port_scanner/dns/ssl/
  similarweb/news/web_scrape/bigquery/snowflake/azure_sql/redshift/prometheus/
  duckduckgo/youtube_transcript/attach_file/image_gen/email/linear/github/
  notion/jira/confluence/trello/stripe/slack), 485 crate tests.
- Generated contract `contracts/integration-tools.json` + coverage gate.
- Generated credential catalog `contracts/credential-specs.json` (114 specs)
  wired into `hive-cred` and `/api/credentials/specs` (all fields match
  upstream).
- GAP-01 task reminders, GAP-03 worker control (injectable), GAP-05 senders,
  GAP-02 tracker tools bridged into the runtime (queen chat).
- Migration (MIG): CLI byte parity (queen/colony/mcp/session/skill,
  hive-cred), real-HIVE_HOME endpoint comparison, tracker DB round-trip,
  skill/colony double-run, checkout dashboard serving.

### Changed

- ADR-025/R-036: log and diagnostic text exempt from byte parity; structured
  contracts (JSON/CLI --json/disk/SQLite/Fernet/SSE) remain exact.

## [1.0.15-rs.1] — 2026-11-30

### Added

- **G0–G4 后端重写**：39 个 crate（38 库 + `hive-app` 二进制），2758+ 测试，38/38 独立
  verifier PASS。
  - 基础设施：`hive-types`、`hive-home`、`hive-conf`、`hive-foundation`。
  - 数据/领域：`hive-schemas`、`hive-storage`、`hive-tracker`、`hive-tasks`、`hive-skills`、
    `hive-credentials`、`hive-session`、`hive-triggers`、`hive-ratelimit`、`hive-memory`、
    `hive-eventbus`。
  - 运行时：`hive-llm`、`hive-llm-transport`、`hive-tools`、`hive-mcp`、`hive-agentloop`、
    `hive-queen`、`hive-orchestrator`、`hive-colony`、`hive-maintenance`、`hive-sentinel`、
    `hive-pipeline`。
  - HTTP/CLI：`hive-server*`、`hive-cli`、`hive-loader`、`hive-streamtoken`、`hive-channels`。
- HTTP 契约：OpenAPI 226/226 操作有 axum 路由（`scripts/check-route-coverage.py`）。
- `hive serve` / `hive open` / `hive chat` 与主要离线命令；`hive --version` 与上游逐字节一致。
- `rust-anything app replay` 1/1（原版与 Rust 二进制）。
- 公开仓库 https://github.com/shark2202/hive-rust（CI workflow 待 `workflow` scope 后启用）。

### Known limitations

- `tools/`（`aden-tools`）为 Phase 2（G5），进行中（见 Unreleased）。
- CLI help 排版与 argparse 不逐字一致（ADR-003）；`hive skill list --json` 的内置技能
  `location` 指向 `HIVE_HOME/cache/skills/bundled`（实现方式差异，已记录）。
- 真实 LLM 供应商端到端未验收（测试使用本地假服务）。
- 三平台 release 二进制未构建；`CHANGELOG` 之外的发布材料（REL-04）待做。
