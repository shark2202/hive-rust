# Verification: hive-server

- Date: 2026-11-30
- Verifier: independent verifier (ADR-013; default FAIL)
- Verdict: **PASS**
- Commit: `716a848`（重验；此前证据 `215b9ce`、`241ab3c`）
- Scope: SRV-01 / SRV-02 / SRV-12 — Axum composition root, global middleware,
  health/startup/features endpoints, static dashboard hosting, SSE transport.
- Upstream: `reference/framework/server/app.py`, `boot_status.py`, `sse.py`,
  `routes_config.py::handle_get_features`; reference `go_hive/internal/server`.

## 判据结果

| 判据 | 结果 | 证据（命令/行号/输出摘要） |
| --- | --- | --- |
| V1 构建与 lint | PASS | `scripts/verify-crate.sh hive-server 300`（Commit 716a848）→ `V1a fmt` PASS、`V1b clippy -D warnings` PASS |
| V2 测试 | PASS | 同命令 → `V2a cargo test (64 passed, 0s)` 退出 0；`V2b`、`V2c ≤300s` PASS |
| V3 无桩 | PASS | `V3 no todo!/unimplemented!` PASS |
| V4 无 unsafe | PASS | `V4 no unsafe blocks` PASS |
| V5 追踪标注 | PASS | `V5 lib.rs carries a Trace header` PASS（`src/lib.rs:1-24`） |
| V6 workspace 继承 | PASS | `V6 Cargo.toml inherits workspace settings` PASS |
| V7 错误路径 | PASS | 404 / 405(+Allow) / 413 / 401 `{"error":"unauthorized"}` / panic→500 `{"error":"Internal server error"}` 均有断言（`tests/server.rs:500-516, 637-722`） |
| V8 行为抽检 | PASS | `stall_check` 采用 Python `bool()` 真值语义（`features.rs:61-88`），版本返回 `PORT_VERSION`（`routes/meta.rs:40-46`）；见下表 |
| V9 无自证 | PASS | 无 `assert!(true)`；`stall_check_uses_python_truthiness`（`features.rs:194-216`）断言具体真值（`1→true`、`0→false`、`"true"→true`、`""→false`、`null→false`、`[true]→true`、env `"0"→false`） |
| V10 清晰性/契约 | PASS | 路由清单与 `contracts/openapi.json` 由测试核对；port-only 路由显式标注；`base_router` 拆分不改变 `build_router` 行为 |

## 抽检的行为

| 上游 | Rust | 测试 | 结论 |
| --- | --- | --- | --- |
| `app.py::handle_health`（570-597） | `health.rs:327-357` | `tests/server.rs:175-258`（精确字段、字段顺序、`agents_loaded` 计 `colony_id is not None` 含空串） | 一致 |
| `app.py::handle_resources`（614-636） | `health.rs:359-429`（`full=1/true/yes`、`history` 默认/非法/0/N） | `tests/server.rs:291-316`（`?full=TRUE`→None；`history=bogus`→120；`history=0`→0） | 一致 |
| `sse.py::SSEResponse`（帧顺序 `id`/`event`/`data`、headers、`: keepalive`） | `sse.rs:61-110, 328-352` | `sse.rs:360-503`（精确帧文本、数值拼写、心跳、背压、断连清理） | 一致 |
| `app.py` 中间件（CORS localhost、desktop token、`/api/*` no-store、panic 500、access log） | `middleware.rs` + `app.rs:232-241`（顺序 request id→CORS→access→auth→no-store→panic→route） | `tests/server.rs:537-784`（CORS/204、401、红色查询脱敏、panic 不泄漏、413、runtime-logs 静默） | 一致 |
| `routes_config.py::handle_get_features` + `config.py` getters | `features.rs:61-128`（`json_truthy` + `resolve_truthy_with_env` 仅用于 `stall_check`；其余三项仍严格 `Value::Bool`） | `features.rs:183-216`（`non_boolean_file_values_fall_through_to_default`、`stall_check_uses_python_truthiness`） | 一致 |
| `boot_status.py::get_status` | `boot_status.rs:71-157` | `boot_status.rs:163-223`（默认 `Starting runtime`、32 条上限、`at==updated_at`） | 一致 |
| `/api/version`（port-only，无上游路由；ADR-014 后缀） | `routes/meta.rs:40-46` 返回 `hive_foundation::version::PORT_VERSION`（`1.0.15-rs.1`） | `tests/server.rs:353-364`（`version == "1.0.15-rs.1"`、`upstream == "aden-hive 1.0.15"`、40 位 commit） | 一致 |

## 缺陷与缺口

1. **[已修复/验证] `stall_check` 非布尔配置语义**（曾为 FAIL）：`features.rs:61-88` 用 `json_truthy`
   复刻 Python `bool()`，仅对 `stall_check` 生效，其余三项仍严格 `isinstance(value, bool)` 语义；
   `features.rs:194-216` 新增回归测试并通过。
2. **[已修复/验证] `/api/version` 与版本常量不一致**（曾为 V2 FAIL）：`routes/meta.rs:40-46` 现返回
   `PORT_VERSION`（`1.0.15-rs.1`），与 `tests/server.rs:360` 及 ADR-014 对齐；`cargo test -p hive-server`
   现 64 passed。
3. **[范围/记录] OpenAPI 覆盖率仍仅 4/226（`hive-server` 自身）。** `routes/mod.rs` 未变
   （`upstream_route_count() == 4`、`REGISTERED_ROUTES.len() == 6`）。SRV-03…SRV-11 的路由由后续
   `hive-server-*` 组合 crate 提供，**G3「226/226」需按组合后的 workspace 另行验收**，本报告仅覆盖
   `hive-server` 声明的 SRV-01/02/12 范围。
4. **[记录] SSE 仅提供传输层（`SseHub`/帧/headers），未挂到任何路由**；SRV-08 的实时事件流仍待接入。

## 复跑命令

```sh
cd /Users/mac/hive/hive_rust
bash scripts/verify-crate.sh hive-server 300
cargo test -p hive-server
cargo test -p hive-server --test server version_reports_port_and_upstream_pin   # 现 PASS
uv run --no-project python -c 'print(bool({"stall_check": 1}.get("stall_check", False)))'  # True
```
