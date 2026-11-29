# Verification: hive-server-browser

- Date: 2026-11-30
- Verifier: 独立 verifier（ADR-013 / R-030–R-035；默认 FAIL，只认运行结果）
- Verdict: **FAIL**
- Commit: `0bfacf5`（工作树另有与本次验收无关的未提交改动）
- Upstream（语义源）: `reference/framework/server/app.py::{handle_browser_status, handle_browser_status_stream, handle_browser_tab_reveal, _browser_status_payload, _active_tab_for_profile, _probe_browser_bridge, _setup_static_serving, frontend_dist_dir}`、`reference/framework/server/routes_workers.py::{handle_browser_contexts, handle_browser_tabs, handle_close_browser_context}`、`reference/framework/server/routes_sessions.py::handle_discover`、`reference/framework/agents/discovery.py`
- Reference（结构参考）: `go_hive/go-hive/internal/server/routesbrowser/routes_browser_panel.go`、`routesapp`、`internal/agents/discovery.go`
- Contracts: `contracts/openapi.json`（`/api/browser/*`、`/api/discover`、`GET /`）
- MAP: SRV-04 / SRV-12

## 判据结果

| 判据 | 结果 | 证据（命令/行号/输出摘要） |
| --- | --- | --- |
| V1 构建与 lint | PASS | `bash scripts/verify-crate.sh hive-server-browser 300`（03:21:47，`0bfacf5`）→ `V1a fmt` PASS、`V1b clippy -D warnings` PASS |
| V2 测试 | PASS | 同命令 → `V2a cargo test (27 passed, 10s)`，退出 0；套件 < 300s |
| V3 无桩 | PASS | 脚本 `V3 no todo!/unimplemented!` PASS；`src/` 无桩 |
| V4 无 unsafe | PASS | 脚本 `V4 no unsafe blocks` PASS；`src/lib.rs:1 #![forbid(unsafe_code)]` |
| V5 追踪标注 | PASS | `src/lib.rs:2-27`：`Trace: SRV-04, SRV-12` + 上游/参考/契约路径 |
| V6 行为抽检 | **FAIL** | status/contexts/tabs/close/reveal 的成功路径与 offline 信封与上游一致；但 `python_title` 对“无大小写字母”处理错误，`/api/discover` 名称与 Python 不同（见 F2，实测） |
| V7 错误路径 | **FAIL** | a) 无 dist 时非 GET 未知路径：Rust 405 空体，上游 404 `404: Not Found`；有 dist 时 405 空体，上游 405 文本+`Allow`（见 F1，实测）。b) `tab_id: 7.0` Rust 200，Python 400（见 F3，实测）。c) 重复 `session_id` Rust 400，Python 取首值 200（见 F4） |
| V8 契约 | PASS | `scripts/check-route-coverage.py` → `operations: 226/226 covered`；8 条 OpenAPI 操作均在 `src/lib.rs:65-85` 注册；额外 `/` 与 `/{*path}` 为 Dashboard 入口（但见 F1） |
| V9 无自证 | PASS（有注记） | 测试断言具体 JSON/表格形状；但 `src/py.rs:117-123` 的 `bool_is_an_int` 把 `7.0 → Some(7)` 当作期望，锁定了 Go 而非 Python 的语义（F3），属错误 oracle |
| V10 清晰性 | PASS | browser/discover/root/state/py 分层与上游函数一一对应；seam 注入清晰，无明显未完成分支 |

## 抽检的行为（对照 Python）

| 上游行为 | Rust | 测试/独立证据 | 结论 |
| --- | --- | --- | --- |
| `app.py:810-836` status 三键（不可达）+ `health` 分类 healthy/stale/disconnected/offline | `browser.rs:63-86,224-236,274-298` | 真实进程 `/api/browser/status` → `{"bridge":false,"connected":false,"connections":[],"health":"offline"}` 200；测试覆盖 healthy/stale/disconnected 与 session 级 `active_tab` | 一致 |
| `routes_workers.py:274-289` 无 gcu → 200 `{available:false,reason:"gcu browser tools not loaded",contexts:[]}` | `browser.rs:388-406` | 真实进程 `/api/browser/contexts` → 与上游逐字段相同 | 一致 |
| `routes_workers.py:291-378` tabs 富化 `{id,windowId,groupId,isHiveGroup,url,title,discarded,active,audible,pinned}` + live/discarded/hive_group_count | `browser.rs:409-443` | 测试断言 `groupId:-1→null`、isHiveGroup、计数 | 一致 |
| `handle_close_browser_context`：`all` 真值 / profile 必填、逐 profile 结果、异常→`{profile,ok:false,error}` | `browser.rs:455-492` | 测试覆盖 profile/all/缺失/backend 失败 | 一致 |
| `handle_browser_tab_reveal`：`isinstance(tab_id, int)`（bool 算 int，float 不算） | `browser.rs:495-509`；`py::py_int_value` | `tab_id:true`→1 一致；`tab_id:7.0` Rust 200 / Python 400（F3） | **不一致** |
| `_browser_status_payload` 空 `session_id` 视为未限定 | `browser.rs:302-312` | 测试 `?session_id=` 不含 `active_tab`；真实流 `active_tab:null` | 一致 |
| `routes_sessions.py:2415-2446` discover 分组、字段、`path.resolve()`、`is_loaded` | `discover.rs:44-183` | 测试断言 13 字段、session/run 计数、软删除隐藏、坏配置跳过、`path`=canonical | 一致 |
| `discovery.py` 名称 `dir.replace("_"," ").title()`（Python `title()` 把无大小写字符当词边界） | `py::python_title`（`is_uppercase()||is_lowercase()||is_alphabetic()`） | 真实进程 `colonies/销售agent` → name `销售agent`；Python `"销售agent".title()`=`销售Agent` | **不一致（F2）** |

## 缺陷与缺口

### F1（FAIL）SPA catch-all 无条件注册：未知路径的非 GET 状态/响应体与上游不同

- 位置：`src/lib.rs:80-84` 无条件注册 `GET /` 与 `GET /{*path}`，与上游“仅当 `frontend/dist` 存在时才注册 catch-all”（`app.py:1213-1234`）不同；同时与 `hive-server` 的 `spa_fallback`（`crates/hive-server/src/static_files.rs:189-198`）形成双 owner。
- 复现（无 dist，默认部署）：

```sh
HIVE_HOME=$(mktemp -d) ./target/debug/hive serve --port 29090 &
curl -s -w '\n%{http_code}\n' -X POST http://127.0.0.1:29090/no-such-page          # Rust 405, 空体
curl -s -w '\n%{http_code}\n' -X POST http://127.0.0.1:29090/api/definitely-missing # Rust 405, 空体
```

- 上游（aiohttp，无 dist 不注册 catch-all，已用同版本 aiohttp 3.13.5 实测）：`POST /no-such-page` → **404 `404: Not Found`**。
- 有 dist 时：Rust 仍 `405` 空体、无 `Content-Type`；上游 `405` 文本 `405: Method Not Allowed` + `Allow: GET,HEAD`（aiohttp 实测）。即 `hive-server` 既有的 `method_not_allowed_text()` 被 browser catch-all 遮蔽。
- 影响：组合层 `hive serve` 的“未知路径 404”只在 GET 成立；非 GET 未知路径行为回归（加入 browser 组前由 core fallback 返回 404/405 文本）。

### F2（FAIL）`python_title` 把无大小写字母当作 cased，`/api/discover` 名称错误

- 位置：`src/py.rs:61-79`，`cased` 判断包含 `ch.is_alphabetic()`；Python `str.title()` 只把“有大小写”的字符视作词内字符，中文/阿拉伯等无大小写字母是词边界；Go 参考 `unicode.IsUpper||IsLower||IsTitle` 也与 Python 一致，Rust 多加了 `is_alphabetic`。
- 复现：

```sh
export HIVE_HOME=$(mktemp -d)
mkdir -p "$HIVE_HOME/colonies/销售agent"
printf '{"name":"w","tools":[]}' > "$HIVE_HOME/colonies/销售agent/worker.json"
./target/debug/hive serve --port 29093 &
curl -s http://127.0.0.1:29093/api/discover   # name = "销售agent"
python -c 'print("销售agent".title())'        # Python 期望 "销售Agent"
```

- 现有测试 `tests/discover.rs` 仅用 ASCII 目录名，`src/py.rs:126-129` 的 `title_cases_words` 也未覆盖无大小写文字。

### F3（FAIL）`tab_id` 接受整值浮点，Python `isinstance(int)` 拒绝

- 位置：`src/py.rs:24-37` 对 `Number` 回退到 `as_f64()` 且 `fract()==0` 时接受；Python `isinstance(7.0, int)` 为 `False`（`app.py:799-806`）。
- 复现：

```sh
curl -s -w '\n%{http_code}\n' -H 'Content-Type: application/json' \
  -d '{"tab_id":7.0}' http://127.0.0.1:29090/api/browser/tab/reveal
# Rust: 200 {"ok":false,"error":"bridge unreachable"}；Python: 400 {"ok":false,"error":"tab_id (int) is required"}
```

- `src/py.rs:117-123` 的测试把 `py_int_value(7.0)==Some(7)` 写成期望，需按 Python 语义改为 `None`；route 测试应加 `7.0` 反例。

### F4（FAIL，低）重复 `session_id` 查询参数被 400 拒绝

- 位置：`src/browser.rs:300-320` 用 `Query<StatusQuery>`；serde_urlencoded 对重复键报 `duplicate field`，axum 返回 400 纯文本。
- 上游 `request.query.get("session_id")` 取首个值 → 200。
- 复现：`curl -s -w '\n%{http_code}\n' 'http://127.0.0.1:29090/api/browser/status?session_id=a&session_id=b'` → Rust 400 `Failed to deserialize query string: duplicate field \`session_id\``。

### F5（记录，低）`contexts/close` 坏 JSON 体在“有 backend”时与上游不同

- 上游 `await request.json()` 未包 try（`routes_workers.py:396`），坏体 → 500；Rust `object_body` 容忍为 `{}` → 400 `profile (or all=true) is required`（`browser.rs:447-459`）。无 backend 时两者都在解析前返回 200 unavailable，故默认部署不可见。

## 无法判定

- `contexts` 的 `available:true` 行形状（`profile/group_id/name/tab_count/active_tab_id`）按 Go 参考与 `routes_workers.py` 注释核对，但 `gcu.browser.tools.lifecycle.list_active_contexts` 未在参考目录中，无法直接对照 Python 行键。
- 真实 GCU bridge 行为属 G5；`/api/browser/status/stream` 的 15s keepalive、SSE 头与断连清理仅验证了首帧与 `Connection: keep-alive`/`X-Accel-Buffering: no`；`Cache-Control` 被全局 no-store 覆盖，与上游 `no_cache_api_middleware` 一致。
- `FrontendDist::discover()` 仅查 cwd（REG-044），本仓库无 dist 产物，自动发现未端到端复验。

## 复跑命令

```sh
cd /Users/mac/hive/hive_rust
bash scripts/verify-crate.sh hive-server-browser 300         # 27 passed, 10s；机械 PASS
cd rust
cargo fmt -p hive-server-browser -- --check
cargo clippy -p hive-server-browser --all-targets -- -D warnings
cargo test -p hive-server-browser
cargo build -p hive-app
HIVE_HOME=$(mktemp -d) ./target/debug/hive serve --port 29090 &
curl -s -w '\n%{http_code}\n' http://127.0.0.1:29090/api/browser/status   # 200 offline
curl -s -w '\n%{http_code}\n' -X POST http://127.0.0.1:29090/no-such-page  # 405（距上游 404）
curl -s -w '\n%{http_code}\n' -H 'Content-Type: application/json' -d '{"tab_id":7.0}' \
  http://127.0.0.1:29090/api/browser/tab/reveal                            # 200（距上游 400）
kill -TERM %1
```
