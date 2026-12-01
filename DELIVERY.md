# 交付报告（DELIVERY）

> 依据 ADR-013：**声明不是证据，独立检查才是**。本文件区分「已交付（verifier PASS）」
> 「已实现待验收」「未交付」。最后更新：2026-11-30。

## 0. 结论

Hive Python 后端（`core/framework` + `core/hive`）已有一份可运行的 Rust 重写：

- **37 个 crate + `hive-app` 二进制**，全部由独立 verifier 判定 `PASS`（38/38 报告）。
- **2758 tests / 100+ test targets**，`cargo fmt/clippy/test/contracts/no-stubs` 全绿。
- **OpenAPI 226/226 操作**都有 axum 路由；需要外部服务的路由返回上游一致的 401/501/503。
- `hive serve`、`hive open`、`hive chat` 与主要离线命令可运行；`hive --version` 与上游逐字节一致。
- `rust-anything app replay` 1/1（version）；queen/colony/session/mcp `--json` 与 Python 逐字节一致。
- 仓库：`https://github.com/shark2202/hive-rust`（公开）。

## 1. 已交付（独立验收 PASS）

verifier 报告在 `docs/verification/<crate>.md`，每条判据都有命令或 file:line 证据。

| 层 | crate |
| --- | --- |
| 基础设施 | `hive-types`、`hive-home`、`hive-conf`、`hive-foundation` |
| 数据/领域 | `hive-schemas`、`hive-storage`、`hive-tracker`、`hive-tasks`、`hive-skills`、`hive-credentials`、`hive-session`、`hive-triggers`、`hive-ratelimit`、`hive-memory`、`hive-eventbus` |
| 运行时 | `hive-llm`、`hive-llm-transport`、`hive-tools`、`hive-mcp`、`hive-agentloop`、`hive-queen`、`hive-orchestrator`、`hive-colony`、`hive-maintenance`、`hive-sentinel`、`hive-pipeline` |
| HTTP | `hive-server`、`hive-server-sessions`、`hive-server-queens`、`hive-server-config`、`hive-server-global`、`hive-server-browser`、`hive-server-app` |
| CLI/加载 | `hive-cli`、`hive-loader`、`hive-streamtoken`、`hive-channels`、`hive-app` |

## 2. 验收证据

```sh
cd rust
cargo fmt --all --check                                  # 0
cargo clippy --workspace --all-targets -- -D warnings    # 0
cargo test --workspace                                   # 2758 passed / 100+ targets

cd ..
bash scripts/check-contracts.sh                          # PASS
bash scripts/check-no-stubs.sh                           # PASS
uv run --no-project python scripts/check-route-coverage.py
# operations: 226/226 covered

rust-anything app replay .                               # 1/1 (original)
rust-anything app replay . --build rust/target/debug/hive  # 1/1 (Rust)
```

细节：`docs/evidence/2026-11-30-full-gates.md`、`docs/evidence/2026-11-30-route-coverage.md`、
`docs/evidence/2026-11-30-serve-composition.md`、`STATUS.md`。

## 3. 已知差异（合法、已记录）

- 版本：CLI `--version` 与上游一致（`1.0.15`）；移植修订 `1.0.15-rs.1` 在 build metadata（ADR-016）。
- CLI help 排版：clap vs argparse 不逐字一致；命令/参数/默认值/退出码由契约测试锁定（ADR-003）。
- 动态导入/eval：显式注册表替代（ADR-006）；`safe_eval` 有资源上限（ADR-015）。
- `SessionState` 含未知字段时键序不同（JSON 语义等价，REG-023）。
- `hive skill list --json` 的内置技能集合/路径仍有差异（见 `regressions.md`）。

## 4. 未完成 / 明确延期

| 项 | 状态 |
| --- | --- |
| **G5：`tools/`（`aden-tools`，104 个集成工具）** | **进行中**：契约 110 模块 / 910 action；已交付 36/110 模块、284/910 action（含 time/wikipedia/openmeteo/risk/subdomain/csv/dockerhub/http_headers/tech_stack/huggingface/web_search/arxiv/port/dns/ssl/similarweb/news/web_scrape/bigquery/snowflake/azure_sql/redshift/prometheus/duckduckgo/youtube/attach/image/email/linear/github/notion/jira/confluence/trello/stripe/slack），独立 verifier R36 PASS；另交付 GAP-05 `hive-senders`（56 tests）、GAP-01 任务提醒（hive-tasks 142 tests）、GAP-03 worker 控制（hive-server-queens 52 tests，注入式）；详见 `STATUS.md` §7、`MAP.md` P2 |
| `core/frontend` dashboard 源码重写 | 不重写；由服务端托管外部 `frontend/dist` |
| 真实 LLM/供应商端到端 | 测试用本地假服务；真实供应商需人工验收 |
| 更多 `rust-anything app` 用例 | 目前只有可移植的 version；状态型用例需可移植夹具 |
| `app lift` | 按 ADR-017 不适用：本移植从一开始就是纯 Rust，没有 Python fallback |
| GitHub Actions | workflow 存于 `docs/ci/ci.yml.pending`；token 需 `workflow` scope 后 `scripts/install-ci.sh` |

## 5. 复跑

```sh
cd /Users/mac/hive/hive_rust
bash scripts/check-contracts.sh
bash scripts/check-no-stubs.sh
bash scripts/verify-all.sh
bash scripts/checkpoint.sh --fast
```

独立验收以 `docs/verification/<crate>.md` 的 `Verdict` 为准；当前 38 份报告全部 PASS。
