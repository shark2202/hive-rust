# Verification: hive-server

- Date: 2026-11-30
- Verifier: independent verifier (ADR-013; default FAIL)
- Verdict: **FAIL**（stall_check 已修复并通过；但 HEAD 上测试套件有 1 条回归失败，见 #1）
- Commit: `241ab3c`（重验；上一轮证据为 `215b9ce`）
- Scope: SRV-01 / SRV-02 / SRV-12 — Axum composition root, global middleware,
  health/startup/features endpoints, static dashboard hosting, SSE transport.
- Upstream: `reference/framework/server/app.py`, `boot_status.py`, `sse.py`,
  `routes_config.py::handle_get_features`; reference `go_hive/internal/server`.

## 判据结果

| 判据 | 结果 | 证据（命令/行号/输出摘要） |
| --- | --- | --- |
| V1 构建与 lint | PASS | `scripts/verify-crate.sh hive-server 300`（Commit 241ab3c）→ `V1a fmt` PASS、`V1b clippy -D warnings` PASS |
| V2 测试 | **FAIL** | 同命令 → `V2a cargo test (63 passed, 3s)` 退出非 0：`version_reports_port_and_upstream_pin` 失败（`tests/server.rs:360`，`left="1.0.15"` vs `right="1.0.15-rs.1"`）。lib 41/41、集成 22/23 通过 |
| V3 无桩 | PASS | `V3 no todo!/unimplemented!` PASS |
| V4 无 unsafe | PASS | `V4 no unsafe blocks` PASS |
| V5 追踪标注 | PASS | `V5 lib.rs carries a Trace header` PASS（`src/lib.rs:1-24`） |
| V6 workspace 继承 | PASS | `V6 Cargo.toml inherits workspace settings` PASS |
| V7 错误路径 | PASS | 404 / 405(+Allow) / 413 / 401 `{"error":"unauthorized"}` / panic→500 `{"error":"Internal server error"}` 均有断言（`tests/server.rs:500-516, 637-722`） |
| V8 行为抽检 | PASS | `features::resolve_truthy_with_env` 现对 `stall_check` 采用 Python `bool()` 真值语义；`json_truthy` 覆盖 null/bool/number/string/array/object，与 Python 一致（见下表最后一行） |
| V9 无自证 | PASS | 无 `assert!(true)`；`stall_check_uses_python_truthiness`（`features.rs:194-216`）断言具体真值（含 `1→true`、`0→false`、`"true"→true`、`""→false`、`null→false`、`[true]→true`、env `"0"→false`） |
| V10 清晰性/契约 | PASS | 路由清单与 `contracts/openapi.json` 由测试核对；port-only 路由显式标注；`base_router` 拆分保持 `build_router` 行为不变 |

## 抽检的行为

| 上游 | Rust | 测试 | 结论 |
| --- | --- | --- | --- |
| `app.py::handle_health`（570-597） | `health.rs:327-357` | `tests/server.rs:175-258`（精确字段、字段顺序、`agents_loaded` 计 `colony_id is not None` 含空串） | 一致 |
| `app.py::handle_resources`（614-636） | `health.rs:359-429`（`full=1/true/yes`、`history` 默认/非法/0/N） | `tests/server.rs:291-316`（`?full=TRUE`→None；`history=bogus`→120；`history=0`→0） | 一致 |
| `sse.py::SSEResponse`（帧顺序 `id`/`event`/`data`、headers、`: keepalive`） | `sse.rs:61-110, 328-352` | `sse.rs:360-503`（精确帧文本、数值拼写、心跳、背压、断连清理） | 一致 |
| `app.py` 中间件（CORS localhost、desktop token、`/api/*` no-store、panic 500、access log） | `middleware.rs` + `app.rs:232-241`（顺序 request id→CORS→access→auth→no-store→panic→route） | `tests/server.rs:537-784`（CORS/204、401、红色查询脱敏、panic 不泄漏、413、runtime-logs 静默） | 一致 |
| `routes_config.py::handle_get_features` + `config.py` getters | `features.rs:61-128`（`json_truthy` + `resolve_truthy_with_env` 仅用于 `stall_check`；其余三项仍严格 `Value::Bool`） | `features.rs:183-216`（`non_boolean_file_values_fall_through_to_default`、`stall_check_uses_python_truthiness`） | 一致（修复已验证） |
| `boot_status.py::get_status` | `boot_status.rs:71-157` | `boot_status.rs:163-223`（默认 `Starting runtime`、32 条上限、`at==updated_at`） | 一致 |
| `/api/version`（port-only，无上游路由） | `routes/meta.rs:40-46` 返回 `hive_foundation::version::VERSION`（现为 `"1.0.15"`） | `tests/server.rs:353-364` 仍期望 `"1.0.15-rs.1"` | **不一致（#1）** |

## 缺陷与缺口

1. **[FAIL] `version_reports_port_and_upstream_pin` 在 HEAD 上失败。**
   提交 `e3d286b` 把 `hive-foundation/src/version.rs:7` 的 `VERSION` 从 `"1.0.15-rs.1"` 改为
   `"1.0.15"`（以便 `hive --version` 精确匹配上游），并新增 `PORT_VERSION = "1.0.15-rs.1"`；
   但 `hive-server` 的 `/api/version` 路由（`routes/meta.rs:40-46`）仍返回 `VERSION`，而集成测试
   `tests/server.rs:360` 仍断言 `body["version"] == "1.0.15-rs.1"`。复现：
   ```
   cargo test -p hive-server --test server version_reports_port_and_upstream_pin
   # left: String("1.0.15")   right: "1.0.15-rs.1"
   ```
   需要裁决并二选一：`/api/version` 返回 `PORT_VERSION`（保留 port 区分，符合 ADR-014 原意），
   或把测试期望改为 `VERSION`（与 `--version` 一致），并同步 `routes/meta.rs` 的文档注释。
2. **[已修复/验证] `stall_check` 非布尔配置语义**（上一轮 FAIL）：现 `features.rs:61-88` 用
   `json_truthy` 复刻 Python `bool()`，`features.rs:194-216` 新增回归测试；`cargo test -p hive-server` 中
   该组测试通过。`uv run --no-project python -c 'print(bool({"stall_check":1}.get("stall_check",False)))'`
   → `True`，与 Rust 现行为一致。
3. **[范围/记录] OpenAPI 覆盖率仍仅 4/226。** `routes/mod.rs` 未变（`upstream_route_count() == 4`、
   `REGISTERED_ROUTES.len() == 6`）。这是 SRV-03…SRV-11 尚未接线的已登记状态，不是本 crate 声明范围内的缺陷，
   但 **G3「226/226」尚未达成**，验收报告不得据此判 G3 完成。
4. **[记录] SSE 仅提供传输层（`SseHub`/帧/headers），未挂到任何路由**；SRV-08 的实时事件流仍待接入。

## 复跑命令

```sh
cd /Users/mac/hive/hive_rust
bash scripts/verify-crate.sh hive-server 300
cargo test -p hive-server --test server version_reports_port_and_upstream_pin   # 当前 FAIL
cargo test -p hive-server --lib features::tests                                  # stall_check 修复通过
uv run --no-project python -c 'print(bool({"stall_check": 1}.get("stall_check", False)))'
```
