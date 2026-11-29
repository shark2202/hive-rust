# Verification: hive-server-browser（复验：F1–F4 修复）

- Date: 2026-11-30
- Verifier: 独立 verifier（ADR-013 / R-030–R-035；默认 FAIL，只认运行结果）
- Verdict: **PASS**
- Commit: `a96c958`（修复提交；上轮 FAIL 基于 `0bfacf5`）
- Upstream（语义源）: `reference/framework/server/app.py::{handle_browser_status, handle_browser_status_stream, handle_browser_tab_reveal, _browser_status_payload, _active_tab_for_profile, _probe_browser_bridge, _setup_static_serving, frontend_dist_dir}`、`reference/framework/server/routes_workers.py::{handle_browser_contexts, handle_browser_tabs, handle_close_browser_context}`、`reference/framework/server/routes_sessions.py::handle_discover`、`reference/framework/agents/discovery.py`
- Reference（结构参考）: `go_hive/go-hive/internal/server/routesbrowser/routes_browser_panel.go`、`routesapp`、`internal/agents/discovery.go`
- Contracts: `contracts/openapi.json`（`/api/browser/*`、`/api/discover`、`GET /`）
- MAP: SRV-04 / SRV-12

## 判据结果

| 判据 | 结果 | 证据（命令/行号/输出摘要） |
| --- | --- | --- |
| V1 构建与 lint | PASS | `bash scripts/verify-crate.sh hive-server-browser 300`（03:38:04，`a96c958`）→ `V1a fmt` PASS、`V1b clippy -D warnings` PASS |
| V2 测试 | PASS | 同命令 → `V2a cargo test (28 passed, 10s)`（新增 `duplicate_session_id_takes_the_first_value`），退出 0，< 300s |
| V3 无桩 | PASS | 脚本 `V3 no todo!/unimplemented!` PASS |
| V4 无 unsafe | PASS | 脚本 `V4 no unsafe blocks` PASS；`src/lib.rs:1 #![forbid(unsafe_code)]` |
| V5 追踪标注 | PASS | `src/lib.rs:2-27`：`Trace: SRV-04, SRV-12` + 上游/参考/契约路径 |
| V6 行为抽检 | PASS | status/contexts/tabs/close/reveal/discover 成功与 offline 信封对照上游一致；`python_title` 已按无大小写文字为词边界，真实进程 `colonies/销售agent` → name `销售Agent`（Python 一致） |
| V7 错误路径 | PASS | `tab_id:7.0`→400（Python 同）；无 dist 非 GET 未知路径→404 `404: Not Found`（上游同）；有 dist→405 文本 + `Allow: GET,HEAD`（上游同）；重复 `session_id`→200 取首值 |
| V8 契约 | PASS | `scripts/check-route-coverage.py` → `operations: 226/226 covered`；`router()`（7 条 API）+ `root_router()`（`/` 与 `/{*path}`）拆分后，组合层只合并 `router()` |
| V9 无自证 | PASS | 测试断言具体结果；`py_int_value(7.0)==None`、无大小写文字 title 用例已更新为 Python oracle；重复 query 用例仅断言 200（未暴露取首值的可观测点，取首值由代码审阅确认） |
| V10 清晰性 | PASS | root 注册移入 `root_router()` 并注明单 owner；`browser.rs` 手工查询解析有注释。遗留 nit：`hive-server-app` 仍给组合的 `GroupState.frontend` 赋值，但 `router()` 已不再读取（见 F5） |

## 上轮 FAIL 项与修复复验

| 上轮缺陷 | 修复（`a96c958`） | 独立证据 |
| --- | --- | --- |
| F1 无条件注册 `/`、`/{*path}`，与 core `spa_fallback` 双 owner；无 dist 非 GET 未知路径 405 空体（上游 404），有 dist 405 空体（上游 405 文本） | `src/lib.rs:65-89`：`router()` 只保留 API；root 移入 `root_router()`；`hive-server-app/src/lib.rs:87` 只 merge `router()`，Dashboard 由 `hive-server` 的静态 fallback 唯一拥有 | 真实进程（无 dist）：`POST /no-such-page`、`POST /api/definitely-missing` → **404 `404: Not Found`**（`content-type: text/plain; charset=utf-8`）；有 dist：`POST /no-such-page` → **405 `405: Method Not Allowed`** + `Allow: GET, HEAD` + text/plain；`GET /`、`GET /client/route` → 200 `INDEX` |
| F2 `python_title` 把 `is_alphabetic()` 当 cased，`销售agent` → `销售agent`（Python `销售Agent`） | `src/py.rs:61-79` 改为仅 `is_uppercase()||is_lowercase()`；测试补 `我 agent`、`агент тест` | 真实进程 `/api/discover`（colony `销售agent`）→ name **`销售Agent`**，与 Python `str.title()` 一致 |
| F3 `tab_id:7.0` 被接受（200），Python 400 | `src/py.rs:24-31` 只接受 `as_i64()`（bool 仍算 int）；测试 `py_int_value(7.0)==None` | 真实进程 `{"tab_id":7.0}` → **400 `{"ok":false,"error":"tab_id (int) is required"}`**；`{"tab_id":7}` → 200（无 bridge → `bridge unreachable`） |
| F4 重复 `session_id` → 400 | `src/browser.rs:299-316` `RawQuery` + `first_session_id` 取首值；新增集成测试（仅断言 200） | 真实进程 `?session_id=a&session_id=b` → **200**；`first_session_id` 逐对扫描并返回首个非空值（代码审阅） |

## 抽检的其他行为（未回归）

| 上游行为 | Rust | 独立证据 |
| --- | --- | --- |
| status 三键 + `health` 四分类 | `browser.rs:63-86,224-236,274-298` | 真实进程 `/api/browser/status` → `{"bridge":false,"connected":false,"connections":[],"health":"offline"}` 200 |
| 无 gcu → contexts/tabs 200 `available:false` + reason + 空数组 | `browser.rs:388-443` | 真实进程 `/api/browser/contexts` → `{"available":false,"reason":"gcu browser tools not loaded","contexts":[]}` 200 |
| discover 分组/13 字段/软删除隐藏/canonical path | `discover.rs:44-183` | 真实进程空 HOME → `{}`；带 colony → 字段与 Python 一致（28 tests 亦覆盖） |

## 残留记录项（非阻断）

1. **F5 手工查询解析不做百分号解码**：`first_session_id`（`src/browser.rs:299-311`）直接用原始子串比较；Python `request.query.get` 先解码。`?session_id=a%20b` 在 Rust 中为 `"a%20b"`、Python 为 `"a b"`；且 `?session_id=&session_id=b` 时 Python 取首值 `""`（未限定），Rust 跳过空值取 `"b"`（限定）。实际 session/profile id 为 `[A-Za-z0-9_]`，正常客户端不编码，影响极低；已登记 REG-050。
2. **F6 已有 GET 路由的错误方法**：`POST /api/health` 仍为 axum 空体 405，上游 aiohttp 为文本 `405: Method Not Allowed`。属 `hive-server` core 既有跨切面行为（上轮已存在，非 browser 修复引入），本轮不改判据。
3. `hive-server-app` 组合仍给 `browser_state.frontend` 赋值但 `router()` 已不读取（`src/lib.rs:84-88`），属清理项（见 app 报告）。

## 无法判定

- `contexts` 的 `available:true` 行键（`profile/group_id/name/tab_count/active_tab_id`）按 Go 参考与上游注释核对；`gcu` 未在参考目录，无法直接对照 Python 行形状。
- 真实 GCU bridge 行为属 G5；SSE 15s keepalive/断连清理仅验证首帧与头（`Cache-Control` 被全局 no-store 覆盖，与上游 `no_cache_api_middleware` 一致）。
- `FrontendDist::discover()` 仅查 cwd（REG-044），仓库无 dist 产物，自动发现未端到端复验。

## 复跑命令

```sh
cd /Users/mac/hive/hive_rust
bash scripts/verify-crate.sh hive-server-browser 300          # 28 passed, 10s；机械 PASS
cd rust
cargo fmt -p hive-server-browser -- --check
cargo clippy -p hive-server-browser --all-targets -- -D warnings
cargo test -p hive-server-browser
cargo build -p hive-app
export HIVE_HOME=$(mktemp -d)
mkdir -p "$HIVE_HOME/colonies/销售agent"; printf '{"name":"w","tools":[]}' > "$HIVE_HOME/colonies/销售agent/worker.json"
./target/debug/hive serve --port 29100 &
curl -s -w '\n%{http_code}\n' -X POST http://127.0.0.1:29100/no-such-page   # 404 文本（上游一致）
curl -s -w '\n%{http_code}\n' -H 'Content-Type: application/json' -d '{"tab_id":7.0}' \
  http://127.0.0.1:29100/api/browser/tab/reveal                           # 400（上游一致）
curl -s -o /dev/null -w '%{http_code}\n' 'http://127.0.0.1:29100/api/browser/status?session_id=a&session_id=b'  # 200
curl -s http://127.0.0.1:29100/api/discover | python -c 'import json,sys;print(json.load(sys.stdin)["Your Agents"][0]["name"])'  # 销售Agent
kill -TERM %1
```
