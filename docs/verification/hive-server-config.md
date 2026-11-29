# Verification: hive-server-config（复验）

- Date: 2026-11-30
- Verifier: 独立 verifier（ADR-013 / R-030–R-035；默认 FAIL）
- Verdict: **PASS**
- Commit: `0574c08`（本 crate 代码自 `036cbbf` 起未变；机械门禁 02:21:49 重跑）
- Upstream: `reference/framework/server/routes_config.py`、`routes_credentials.py`、`routes_models.py`、`routes_logs.py`、`routes_maintenance.py`、`routes_sentinel.py`
- Reference: `/Users/mac/hive/go_hive/go-hive/internal/server/`（`llm_config.go`、`routes_credentials*.go`、`config_slots.go`、`routes_runtime_logs.go`、`routes_maintenance.go`、`routes_sentinel.go`）
- 契约: `contracts/openapi.json`（`/api/config*`、`/api/credentials*`、`/api/models*`、`/api/runtime-logs`、`/api/maintenance/*`、`/api/sentinel*`、`/api/colony/{id}/notifications*`）
- MAP: SRV-05 / SRV-07（host 装配与运行时 hook 由 server 层负责）

## 判据结果

| 判据 | 结果 | 证据（命令/行号/输出摘要） |
| --- | --- | --- |
| V1 构建与 lint | PASS | `bash scripts/verify-crate.sh hive-server-config 300`（02:21:49，`0574c08`）→ `V1a fmt` PASS、`V1b clippy -D warnings` PASS |
| V2 测试 | PASS | 同命令 → `33 passed, 1s`，退出 0（新增 `llm_config_empty_shape_and_non_object_errors`、`janitor_accepts_string_tiers_like_python`） |
| V3 无桩 | PASS | 脚本 `V3 no todo!/unimplemented!` PASS |
| V4 无 unsafe | PASS | 脚本 `V4 no unsafe blocks` PASS；`lib.rs:7 #![forbid(unsafe_code)]` |
| V5 追踪标注 | PASS | `src/lib.rs:1-17`：`Trace: SRV-05, SRV-07` + 全部上游/Go/契约路径 |
| V6 行为抽检 | PASS | 修复后 `GET /api/config/llm` 空配置 `provider/model=""`；features/credentials/sentinel/logs/janitor 抽样均与上游一致 |
| V7 错误路径 | PASS | `llm` 非对象 → 500（`src/config.rs:289-293`）；janitor `tiers:"12"` 通过校验后因无 manager 返回 503（不伪造成功）——两处测试断言具体状态码 |
| V8 契约 | PASS | 配置路由 JSON 字段默认值与 Python/Go 一致；残余 `tiers` 对象差异已记录（见「记录项」） |
| V9 无自证 | PASS | 测试断言精确状态码 + 完整 JSON；无 `assert!(true)`；凭据测试断言响应不含 secret |
| V10 清晰性 | PASS | 路由清单 `ROUTES` 与 `router()` 一致；`every_registered_method_is_dispatched` 遍历全部 49 条路由 |

## 本轮修复复验（通过）

| 上轮缺陷 | 修复 | 独立证据 |
| --- | --- | --- |
| 缺省/空 `llm` 返回 `provider:null,model:null` | 缺失键回落 `Value::String("")`（`src/config.rs:296-303`） | 探针：`empty-config GET /api/config/llm` 与 `llm-empty` 均 `{"provider":"","model":""...}`；`llm_config_empty_shape_and_non_object_errors` 断言 `body["provider"]==""`、`body["model"]==""` |
| `llm` 非对象返回 200 空值 | 先判断 `config["llm"]` 非对象 → `internal()` 500（`src/config.rs:289-293`） | 探针：`llm-array GET /api/config/llm: 500 Internal Server Error {"error":"Internal server error"}`；同测试断言 500 |
| janitor `tiers` 只接受数组 | 字符串逐字符解析（`src/maintenance.rs:26-48`） | 探针：`{"tiers":"12"}` → `503 janitor run requires a runtime session manager`（已过 tiers 校验）；`janitor_accepts_string_tiers_like_python` 断言非 400 且为 503 |

## 抽检的行为（实测 ok）

| 上游行为 | Rust | 测试 | 结论 |
| --- | --- | --- | --- |
| `GET /api/config/features` 默认 4 布尔；`PUT` 白名单/非布尔 400/空更新 400 精确文本；返回 `{features, colonies_applied}` | `src/config.rs:798-878` | `features_defaults_and_round_trip`、`bad_bodies_keep_upstream_statuses` | 一致 |
| 凭据列表/详情只含 id/type/key_names/时间；404/400/201 文本；非对象 JSON 500 | `src/credentials.rs:34-212` | `credentials_crud_never_returns_secret_values`（断言 secret 字符串不在响应） | 一致 |
| Sentinel 通知默认值/校验/脱敏 | `src/sentinel.rs:23-180` | `sentinel_notifications_round_trip_and_validation`、`sentinel_transport_errors_redact_tokens` | 一致 |
| runtime-logs `after`/`boot` 游标 | `src/logs.rs:23-42` | `runtime_logs_cursor_and_boot` | 一致 |
| janitor `execute` 默认 false、409 并发、无 manager 503 | `src/maintenance.rs:57-96` | `maintenance_uses_explicit_failures_and_dry_run` | 一致 |

## 记录项（非阻断）

1. **janitor `tiers` 为 JSON 对象**：Python `{int(t) for t in raw_tiers}` 迭代键（`{"1":true}` → `{1}` 通过）；Rust 只接受数组/字符串，返回 400。Go `janitorTiers` 同样只接受数组（`routes_maintenance.go:158-168`），且 `contracts/openapi.json` 该路由请求 schema 为 `partial`、未声明 `tiers` 形状，故按 Go oracle + 契约记录为“有意收紧”，不阻断。
2. `PUT /api/config/llm-sections` 回显 `section`（含 `api_key`）与上游 verbatim 行为一致（`routes_config.py:1245-1298`），不是相对上游的泄漏；凭据路由 secret 零泄漏已单独验证。
3. `profile` 全局记忆镜像、features colony 热更新、sentinel/LLM 热切换经 `RuntimeHooks`；未接线时返回上游失败形态，未伪造成功。

## 复跑命令

```sh
cd /Users/mac/hive/hive_rust
bash scripts/verify-crate.sh hive-server-config 300     # 33 passed；机械 PASS
cd rust
cargo test -p hive-server-config llm_config_empty_shape_and_non_object_errors
cargo test -p hive-server-config janitor_accepts_string_tiers_like_python
cargo test -p hive-server-config features_defaults_and_round_trip
cargo test -p hive-server-config credentials_crud_never_returns_secret_values
cargo test -p hive-server-config sentinel_transport_errors_redact_tokens

# 探针（/tmp/config-probe）
cd /tmp/config-probe && CARGO_TARGET_DIR=/Users/mac/hive/hive_rust/rust/target cargo run -q
# 实测：
# empty-config / llm-empty: {"provider":"","model":""...}
# llm-array: 500 {"error":"Internal server error"}
# janitor tiers-string: 503 {"error":"janitor run requires a runtime session manager"}
# janitor tiers-object: 400 {"error":"invalid tiers: {'1': True}"}   （记录项 #1）
```