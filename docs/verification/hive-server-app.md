# Verification: hive-server-app（复验：加入 global/CRM 与 browser 组合）

- Date: 2026-11-30
- Verifier: 独立 verifier（ADR-013 / R-030–R-035；默认 FAIL，只认运行结果）
- Verdict: **FAIL**
- Commit: `0bfacf5`（本轮新增合并 global/CRM、browser/discover 组；上轮 PASS 为 `85a08bb`）
- Upstream: `reference/framework/server/app.py::create_app`（中间件顺序、`_setup_static_serving`、`frontend_dist_dir`、startup/shutdown 副作用）
- Reference: `go_hive/go-hive/internal/server/app.go`
- Contracts: `contracts/openapi.json`（226 操作）、`contracts/sse-frames/`
- MAP: SRV-01 / SRV-24（组合入口）

## 判据结果

| 判据 | 结果 | 证据（命令/行号/输出摘要） |
| --- | --- | --- |
| V1 构建与 lint | PASS | `bash scripts/verify-crate.sh hive-server-app 300`（03:27:07，`0bfacf5`）→ `V1a fmt` PASS、`V1b clippy -D warnings` PASS |
| V2 测试 | PASS（有覆盖缺口） | 同命令 → `V2a cargo test (10 passed, 1s)`；但 `src/lib.rs:267-372` 的组合测试只覆盖 sessions/queens/config/显式 dist/marker，**没有** global/CRM 或 browser/discover 的组合断言 |
| V3 无桩 | PASS | 脚本 `V3 no todo!/unimplemented!` PASS |
| V4 无 unsafe | PASS | 脚本 `V4 no unsafe blocks` PASS；`src/lib.rs:7 #![forbid(unsafe_code)]` |
| V5 追踪标注 | PASS | `src/lib.rs:1-5`：`Trace: SRV-01, SRV-24` + 上游 `framework/server/app.py::create_app` |
| V6 行为抽检 | **FAIL** | 五个组代表路由全部实跑通过（见下表）；但非 GET 未知路径的状态/响应体与上游不一致，且 SPA fallback 出现双 owner（F1，实测复现） |
| V7 错误路径 | PASS | 实跑：global 401 `signed_out`、CRM 501、crm grid 401、未知 API 路径 404 文本、无 token 401 `{"error":"unauthorized"}`、SIGTERM→exit 0 且清理 marker；均与上游对齐 |
| V8 契约 | PASS（除 F1 归属） | 226/226 路由覆盖（`scripts/check-route-coverage.py`）；`hive-server*` 跨 crate 路径所有权扫描：**无跨 crate 重复路径**；5 个组 + core 全部在 `build_app_with_state` 合并（`src/lib.rs:72-97`） |
| V9 无自证 | PASS | 组合测试断言具体值（13 个 queen、`Colony 'demo' not found`、config `PUT` 非 405、显式 dist body、marker pid/port）；本报告另有真实进程证据 |
| V10 清晰性 | PASS | 组合顺序与中间件栈单点定义；`apply_global_layers` 只在最外层调用一次 |

## 独立实跑（真实进程，`0bfacf5`）

`HIVE_HOME=<tmp> cargo build -p hive-app && ./target/debug/hive serve --port <free>`：

| 请求 | 实测 | 期望（早前判据/上游） | 结论 |
| --- | --- | --- | --- |
| `GET /api/health` | 200，5 字段 | 200 | 一致 |
| `GET /api/sessions/history` | 200 `{"sessions":[]}` | sessions 组已挂载 | 一致 |
| `GET /api/queen/profiles` | 200，13 个内置 id | 13 | 一致 |
| `GET /api/config/llm` | 200，`provider:""` | config 组已挂载 | 一致 |
| `GET /api/global/data/tables` | 401 `{error:<上游原文>,signed_out:true}` | 401 signed_out | 一致 |
| `GET /api/global/crm/status` | 501 `{error:"CRM is not available in this build",code:"crm_unavailable"}` | 501 | 一致 |
| `GET /api/crm/grid/schema` | 401 | 401 | 一致 |
| `GET /api/browser/status` | 200 `{bridge:false,connected:false,connections:[],health:"offline"}` | 200 offline | 一致 |
| `GET /api/browser/contexts` | 200 `{available:false,reason:"gcu browser tools not loaded",contexts:[]}` | 上游同文 | 一致 |
| `GET /api/discover`（空 HOME） | 200 `{}` | 200 `{}` | 一致 |
| `GET /api/definitely-missing` | 404 `404: Not Found` | 404 文本 | 一致 |
| `GET /no-such-page`（无 dist） | 404 `404: Not Found` | 404 文本 | 一致 |
| `POST /no-such-page` / `POST /api/definitely-missing`（无 dist） | **405 空体**，`Allow: GET,HEAD` | **404 `404: Not Found`**（aiohttp 3.13.5 实测） | **不一致（F1）** |
| `POST /no-such-page`（显式 dist） | **405 空体、无 Content-Type** | **405 文本 `405: Method Not Allowed` + Allow**（aiohttp 实测） | **不一致（F1）** |
| 中间件（`HIVE_DESKTOP_TOKEN=secret123`） | 无 token→401 JSON；`X-Hive-Token`→200；`/api/queen-mail/*` 豁免 | 上游 `desktop_auth_middleware` | 一致 |
| `GET /api/global/data/tables` 响应头 | `cache-control: no-store`、`x-request-id` | 上游 `no_cache_api_middleware` | 一致 |
| 运行中 `$HIVE_HOME/maintenance/server.lock` | `-rw-------`，`{"pid","port","started_at"}` | janitor 的 live marker | 一致 |
| `hive janitor run --execute --tiers 2`（server live） | 拒绝，exit 1，提示 live runtime | 上游 janitor | 一致 |
| `kill -TERM` | exit 0；marker 清除 | 上游 shutdown | 一致 |

## 缺陷与缺口

### F1（FAIL，组合层）SPA fallback 双 owner，未知路径非 GET 行为回归

- 位置：`src/lib.rs:88` 合并 `hive_server_browser::router()`，其 `src/lib.rs:80-84` 无条件注册 `GET /` 与 `GET /{*path}`；`hive-server` 的 `base_router` 同时带 `fallback(spa_fallback)`（`rust/crates/hive-server/src/app.rs:227-232`、`static_files.rs:189-198`）。
- 后果：组合后 core fallback 在 GET 上被完全遮蔽，在非 GET 上由 axum 的路由 method-match 直接回 405 空体：
  - 无 dist：上游（不注册 catch-all）对任何未知路径非 GET 返回 `404: Not Found`；Rust 返回 405 空体。
  - 有 dist：上游 405 文本 `405: Method Not Allowed` + `Allow: GET,HEAD`；Rust 405 空体、无 `Content-Type`，既有的 `method_not_allowed_text()` 不再生效。
- 复现：

```sh
export HIVE_HOME=$(mktemp -d)
cd rust && cargo build -p hive-app
./target/debug/hive serve --port 29090 &
curl -s -o /dev/null -w '%{http_code}\n' -X POST http://127.0.0.1:29090/no-such-page             # 405（上游 404）
curl -s -o /dev/null -w '%{http_code}\n' -X POST http://127.0.0.1:29090/api/definitely-missing    # 405（上游 404）
# 有 dist 时：405 空体 vs 上游 "405: Method Not Allowed"
```

- 归属：根因在 `hive-server-browser` 的无条件注册（同 crate 报告 F1），组合层需决定唯一 SPA owner（core fallback 或 browser catch-all 二选一，并保持“无 dist 不注册 catch-all”）。修复后本报告需复跑。

### F2（缺口）新增组没有组合测试

- `src/lib.rs:267-372` 的 10 个测试未覆盖 global/CRM、browser/discover；`GET /api/definitely-missing` 的 404 测试也只覆盖 GET。F1 正是因此未被自测发现。建议加入：五组代表路由各 1 条、非 GET 未知路径状态断言（无 dist/有 dist 两种）。

### F3（记录，文档一致性）`STATUS.md` 与实际组合不符

- `STATUS.md:117-118` 仍写“已合并 … sessions、queens、config、channels/queen-mail；缺失集中在 browser/crm/global-data/…”，但 `0bfacf5` 已合并 global/CRM 与 browser；按 GOAL §8 / ADR-013，检查点应刷新 `STATUS.md`（worker 负责，不在本 verifier 改动范围）。

### F4（记录，范围）已配置 cloud 的请求仍走占位错误

- 组合层用 `hive_server_global::GroupState::new()`（`src/lib.rs:83`），不注入 `StorageGlobalClient`；设置 `HIVE_CLOUD_JWT/HIVE_CLOUD_BASE` 后实跑仍 401/501（上游会发起 HTTP）。与 `docs/ROUTE_GAPS.md` 的占位策略一致，但 G3“已配置 cloud 代理”未交付；需 host 注入真实 Transport 后再验收。

### F5（记录，沿用上轮）已知 G5/G3 限制

- `GET /api/credentials/specs` → 500（REG-043）；`FrontendDist::discover()` 仅 cwd（REG-044）；browser bridge 属 G5，所有 browser 路由默认 offline/unavailable 信封（与上游“工具未加载”一致）。

## 上轮（85a08bb）结论与本轮关系

上轮 F1–F5（config 挂载、bundled queens、frontend_dist、marker/graceful shutdown、组合测试）本轮独立复跑仍成立（`GET /api/queen/profiles` 13；`PUT /api/config/features` 非 405；显式 dist 由 `tests/server.rs` 与真实进程验证；marker 0600 + janitor 拒绝 + SIGTERM 清理）。本轮新增的两组导致 F1 回归，故整体 FAIL。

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
./target/debug/hive serve --port 29090 &
for p in /api/health /api/sessions/history /api/queen/profiles /api/config/llm \
         /api/browser/status /api/browser/contexts /api/discover; do
  printf '%s ' "$p"; curl -s -o /dev/null -w '%{http_code}\n' "http://127.0.0.1:29090$p"
done
curl -s -w '\n%{http_code}\n' http://127.0.0.1:29090/api/global/data/tables   # 401 signed_out
curl -s -w '\n%{http_code}\n' http://127.0.0.1:29090/api/global/crm/status    # 501 crm_unavailable
curl -s -w '\n%{http_code}\n' -X POST http://127.0.0.1:29090/no-such-page      # 405（上游 404；F1）
ls -l "$HIVE_HOME/maintenance/server.lock"
kill -TERM %1; wait %1; test ! -e "$HIVE_HOME/maintenance/server.lock" && echo LOCK_CLEARED
```
