# Verification: hive-server-app（复验：global/CRM+browser 组合，F1 修复后）

- Date: 2026-11-30
- Verifier: 独立 verifier（ADR-013 / R-030–R-035；默认 FAIL，只认运行结果）
- Verdict: **PASS**
- Commit: `a96c958`（修复 `0bfacf5` 的组合层 FAIL；上上轮 `85a08bb` PASS）
- Upstream: `reference/framework/server/app.py::create_app`（中间件顺序、`_setup_static_serving`、`frontend_dist_dir`、startup/shutdown 副作用）
- Reference: `go_hive/go-hive/internal/server/app.go`
- Contracts: `contracts/openapi.json`（226 操作）、`contracts/sse-frames/`
- MAP: SRV-01 / SRV-24（组合入口）

## 判据结果

| 判据 | 结果 | 证据（命令/行号/输出摘要） |
| --- | --- | --- |
| V1 构建与 lint | PASS | `bash scripts/verify-crate.sh hive-server-app 300`（03:38:15，`a96c958`）→ `V1a fmt` PASS、`V1b clippy -D warnings` PASS |
| V2 测试 | PASS（覆盖缺口仍在） | 同命令 → `V2a cargo test (10 passed, 1s)`；组合测试仍只覆盖 sessions/queens/config/显式 dist/marker，global/CRM 与 browser/discover 仅由本报告的真实进程证据覆盖 |
| V3 无桩 | PASS | 脚本 `V3 no todo!/unimplemented!` PASS |
| V4 无 unsafe | PASS | 脚本 `V4 no unsafe blocks` PASS；`src/lib.rs:7 #![forbid(unsafe_code)]` |
| V5 追踪标注 | PASS | `src/lib.rs:1-5`：`Trace: SRV-01, SRV-24` + 上游 `framework/server/app.py::create_app` |
| V6 行为抽检 | PASS | 五组代表路由全部实跑通过；未知路径 GET/非 GET（无 dist 与有 dist）状态与响应体均已与上游对齐（见下表） |
| V7 错误路径 | PASS | 无 token→401 JSON、`/api/queen-mail/*` 豁免、global 401 signed_out、CRM 501、crm grid 401、未知 API 路径 404 文本、非 GET 未知路径 404/405 文本、SIGTERM→exit 0 清 marker |
| V8 契约 | PASS | 226/226 路由覆盖（`scripts/check-route-coverage.py`）；跨 `hive-server*` crate 路径扫描无重复；Dashboard 单一 owner：core `spa_fallback`（`hive-server/src/app.rs:227-232`），app 只 merge `browser::router()`（`src/lib.rs:87`） |
| V9 无自证 | PASS | 组合测试断言具体值（13 个 queen、`Colony 'demo' not found`、config PUT 200 + 持久化、显式 dist body、marker pid/port）；本报告补充真实进程证据 |
| V10 清晰性 | PASS | 组合顺序/中间件栈单点定义；遗留 nit：`src/lib.rs:84-88` 仍给 `browser_state.frontend` 赋值，但 `browser::router()` 已不读取该字段，可删除 |

## 独立实跑（真实进程，`a96c958`）

`HIVE_HOME=<tmp> cargo build -p hive-app && ./target/debug/hive serve --port <free>`：

| 请求 | 实测 | 期望（上游） | 结论 |
| --- | --- | --- | --- |
| `GET /api/health` | 200，5 字段 | 200 | 一致 |
| `GET /api/sessions/history` | 200 `{"sessions":[]}` | sessions 组已挂载 | 一致 |
| `GET /api/queen/profiles` | 200，13 个内置 id | 13 | 一致 |
| `GET /api/config/llm` | 200，`provider:""` | config 组已挂载 | 一致 |
| `PUT /api/config/features` | 200 `{"features":{"stall_check":true},"colonies_applied":0}` | 200 + 持久化 | 一致 |
| `GET /api/colony/demo/notifications` | 404 `{"error":"Colony 'demo' not found"}` | 上游文案 | 一致 |
| `GET /api/global/data/tables` | 401 `{error:<上游原文>,signed_out:true}` | 401 signed_out | 一致 |
| `GET /api/global/crm/status` | 501 `{error:"CRM is not available in this build",code:"crm_unavailable"}` | 501 | 一致 |
| `GET /api/crm/grid/schema` | 401 | 401 | 一致 |
| `GET /api/browser/status` | 200 `{bridge:false,connected:false,connections:[],health:"offline"}` | 200 offline | 一致 |
| `GET /api/browser/contexts` | 200 `{available:false,reason:"gcu browser tools not loaded",contexts:[]}` | 上游同文 | 一致 |
| `GET /api/discover`（空 HOME） | 200 `{}` | 200 `{}` | 一致 |
| `GET /api/definitely-missing` | 404 `404: Not Found` | 404 文本 | 一致 |
| `GET /no-such-page`、`GET /`（无 dist） | 404 `404: Not Found` | 404 文本 | 一致 |
| **`POST /no-such-page`、`POST /api/definitely-missing`（无 dist）** | **404 `404: Not Found`，`content-type: text/plain; charset=utf-8`** | **404 文本**（aiohttp 3.13.5 实测） | **一致（F1 已修）** |
| **`POST /no-such-page`（显式 dist）** | **405 `405: Method Not Allowed` + `Allow: GET, HEAD` + text/plain** | **405 文本 + Allow** | **一致（F1 已修）** |
| `GET /`、`GET /client/route`（显式 dist） | 200 `INDEX` | SPA index | 一致 |
| 中间件（`HIVE_DESKTOP_TOKEN=secret123`） | 无 token→401 JSON；`X-Hive-Token`→200；queen-mail 豁免 | 上游 `desktop_auth_middleware` | 一致 |
| global 401 响应头 | `cache-control: no-store`、`x-request-id` | 上游 `no_cache_api_middleware` | 一致 |
| 运行中 `$HIVE_HOME/maintenance/server.lock` | `-rw-------`，`{pid,port,started_at}` | janitor live marker | 一致 |
| `hive janitor run --execute --tiers 2`（server live） | 拒绝，exit 1 | 上游 janitor | 一致 |
| `kill -TERM` | exit 0；marker 清除 | 上游 shutdown | 一致 |

## 缺陷与缺口（非阻断 / 记录）

1. **F2 组合测试仍缺新组**：`src/lib.rs:267-372` 的 10 个测试未覆盖 global/CRM、browser/discover，也没有非 GET 未知路径断言；上轮 F1 正是因此未被自测发现。建议加五组代表路由与非 GET 未知路径（无 dist/有 dist）测试。
2. **F3 `STATUS.md` 仍过期**：`STATUS.md:117-118` 仍写“缺失集中在 browser/crm/global-data/…”，与 `0bfacf5` 已合并的事实不符（`cd34d8a` 只更新了 226/226 与测试数）。按 GOAL §8 由 worker 刷新。
3. **F4 已配置 cloud 仍走占位**：组合用 `GroupState::new()`（`src/lib.rs:83`）不注入 `StorageGlobalClient`；设置 `HIVE_CLOUD_JWT/HIVE_CLOUD_BASE` 后实跑仍 401/501。与 `docs/ROUTE_GAPS.md` 占位策略一致，G3“已配置 cloud 代理”需 host 注入真实 Transport 后再验收。
4. **F5 沿用上轮限制**：`GET /api/credentials/specs` → 500（REG-043）；`FrontendDist::discover()` 仅 cwd（REG-044）；browser bridge 属 G5（默认 offline/unavailable 信封）。
5. **F6 记录（core 既有）**：`POST /api/health`（已知 GET 路由的错误方法）仍为 axum 405 空体，上游为文本 `405: Method Not Allowed`；该行为早于本轮且属 `hive-server` core 跨切面，不在本次修复范围。

## 上两轮结论的关系

- `85a08bb`：config 合并、bundled queens、frontend_dist、marker/graceful shutdown → 本轮实跑仍成立。
- `0bfacf5`：browser 无条件注册 root 导致未知路径非 GET 行为回归与 SPA 双 owner → `a96c958` 将 root 移入 `root_router()`，app 只合并 `browser::router()`，Dashboard 由 core fallback 唯一拥有；本轮已用无 dist/有 dist 两种真实进程场景确认与上游一致。

## 无法判定

- axum graceful shutdown 的 in-flight 排空未用长请求实测（仅信号→exit 0→marker 清除）。
- 静态 dashboard 的 4 候选自动发现（REG-044）无法端到端复验（仓库无 dist 产物）。
- panic boundary 的真实进程 500 未触发（仅既有单元测试）。

## 复跑命令

```sh
cd /Users/mac/hive/hive_rust
bash scripts/verify-crate.sh hive-server-app 300             # 10 passed, 1s；机械 PASS
cd rust
cargo fmt -p hive-server-app -- --check
cargo clippy -p hive-server-app --all-targets -- -D warnings
cargo test -p hive-server-app
cargo build -p hive-app
export HIVE_HOME=$(mktemp -d)
./target/debug/hive serve --port 29100 &
curl -s -o /dev/null -w '%{http_code}\n' -X POST http://127.0.0.1:29100/no-such-page   # 404（上游一致）
curl -s -o /dev/null -w '%{http_code}\n' http://127.0.0.1:29100/api/discover             # 200
curl -s -w '\n%{http_code}\n' http://127.0.0.1:29100/api/global/data/tables               # 401 signed_out
curl -s -w '\n%{http_code}\n' http://127.0.0.1:29100/api/global/crm/status                # 501
kill -TERM %1; wait %1; test ! -e "$HIVE_HOME/maintenance/server.lock" && echo LOCK_CLEARED
```
