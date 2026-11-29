# Verification: hive-server

- Date: 2026-11-30
- Verifier: independent verifier (ADR-013; default FAIL)
- Verdict: **FAIL**
- Commit: `215b9ce02ca2d655e5a547f2ae4ff53c74bf3985` (short `215b9ce`)
- Scope: SRV-01 / SRV-02 / SRV-12 — Axum composition root, global middleware,
  health/startup/features endpoints, static dashboard hosting, SSE transport.
- Upstream: `reference/framework/server/app.py`, `boot_status.py`, `sse.py`,
  `routes_config.py::handle_get_features`; reference `go_hive/internal/server`.

## 判据结果

| 判据 | 结果 | 证据（命令/行号/输出摘要） |
| --- | --- | --- |
| V1 构建与 lint | PASS | `scripts/verify-crate.sh hive-server 300` → `V1a fmt` PASS、`V1b clippy -D warnings` PASS |
| V2 测试 | PASS | 同命令 → `V2a cargo test (63 passed, 1s)`；`V2b`、`V2c ≤300s` PASS |
| V3 无桩 | PASS | `V3 no todo!/unimplemented!` PASS |
| V4 无 unsafe | PASS | `V4 no unsafe blocks` PASS |
| V5 追踪标注 | PASS | `V5 lib.rs carries a Trace header` PASS（`src/lib.rs:1-24`） |
| V6 workspace 继承 | PASS | `V6 Cargo.toml inherits workspace settings` PASS |
| V7 错误路径 | PASS | 404 / 405(+Allow) / 413 / 401 `{"error":"unauthorized"}` / panic→500 `{"error":"Internal server error"}` 均有断言（`tests/server.rs:500-516, 637-722`） |
| V8 行为抽检 | **FAIL** | `features::resolve_flag_with_env` 对 `stall_check` 的非布尔配置语义与 Python 不一致（见下 #1，可复现） |
| V9 无自证 | PASS（有注） | 无 `assert!(true)`；但 `features.rs:158-171` 的测试**把错误期望写成了断言**（见 #1） |
| V10 清晰性/契约 | PASS | 路由清单与 `contracts/openapi.json` 由测试核对；port-only 路由显式标注 |

## 抽检的行为

| 上游 | Rust | 测试 | 结论 |
| --- | --- | --- | --- |
| `app.py::handle_health`（570-597） | `health.rs:327-357` | `tests/server.rs:175-258`（精确字段、字段顺序、`agents_loaded` 计 `colony_id is not None` 含空串） | 一致 |
| `app.py::handle_resources`（614-636） | `health.rs:359-429`（`full=1/true/yes`、`history` 默认/非法/0/N） | `tests/server.rs:291-316`（`?full=TRUE`→None；`history=bogus`→120；`history=0`→0） | 一致 |
| `sse.py::SSEResponse`（帧顺序 `id`/`event`/`data`、headers、`: keepalive`） | `sse.rs:61-110, 328-352` | `sse.rs:360-503`（精确帧文本、数值拼写、心跳、背压、断连清理） | 一致 |
| `app.py` 中间件（CORS localhost、desktop token、`/api/*` no-store、panic 500、access log） | `middleware.rs` + `app.rs:232-241`（顺序 request id→CORS→access→auth→no-store→panic→route） | `tests/server.rs:537-784`（CORS/204、401、红色查询脱敏、panic 不泄漏、413、runtime-logs 静默） | 一致 |
| `routes_config.py::handle_get_features` + `config.py` getters | `features.rs:46-114` | `features.rs:116-209` | **`stall_check` 不一致**（见 #1）；其余三项一致 |
| `boot_status.py::get_status` | `boot_status.rs:71-157` | `boot_status.rs:163-223`（默认 `Starting runtime`、32 条上限、`at==updated_at`） | 一致 |

## 缺陷与缺口

1. **[FAIL] `stall_check` 对非布尔配置值的解析与 Python 不一致。**
   Python `config.py:1001-1012` 的 `get_stall_check_enabled` 最后一行是
   `return bool(get_hive_config().get("stall_check", False))`——即 `configuration.json` 中
   `"stall_check": 1` 或 `"stall_check": "true"` 会被 `bool()` 判为 **true**。
   Rust `features.rs:55-58` 统一用 `match config.get(key) { Some(Value::Bool(b)) => *b, _ => default }`，
   非布尔值一律回退默认 **false**。可复现：
   ```
   Python: bool(1) == True  → /api/config/features 返回 stall_check=true
   Rust:   1 不匹配 Value::Bool → 返回 stall_check=false
   ```
   且 `features.rs:158-171` 的测试 `non_boolean_file_values_fall_through_to_default` 断言
   `stall_check: 1 → false`，**把缺陷写成了期望**（V9 风险）。需修正解析（`stall_check` 用 Python `bool()` 语义）
   并改正该测试。
2. **[范围/记录] OpenAPI 覆盖率仅 4/226。** `routes/mod.rs:32-94` 与 `tests/server.rs:808-860` 明确：
   `OPENAPI_OPERATION_TOTAL = 226`，`upstream_route_count() == 4`（`/api/health`、`/api/health/resources`、
   `/api/startup-status`、`/api/config/features`），`REGISTERED_ROUTES.len() == 6`。这是 SRV-03…SRV-11 尚未接线的
   已登记状态，不是本 crate 声明范围内的缺陷，但 **G3「226/226」尚未达成**，验收报告不得据此判 G3 完成。
3. **[记录] SSE 仅提供传输层（`SseHub`/帧/headers），未挂到任何路由**；SRV-08 的实时事件流仍待接入。

## 复跑命令

```sh
cd /Users/mac/hive/hive_rust
bash scripts/verify-crate.sh hive-server 300
cargo test -p hive-server
# 复现 stall_check 语义：
uv run --no-project python -c 'print(bool({"stall_check": 1}.get("stall_check", False)))'
```
