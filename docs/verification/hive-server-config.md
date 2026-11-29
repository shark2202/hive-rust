# Verification: hive-server-config

- Date: 2026-11-30
- Verifier: 独立 verifier（ADR-013 / R-030–R-035；默认 FAIL）
- Verdict: **FAIL**
- Commit: `241ab3c`（本 crate 目录干净；仓库其他 crate 有并行未提交改动）
- Upstream: `reference/framework/server/routes_config.py`、`routes_credentials.py`、`routes_models.py`、`routes_logs.py`、`routes_maintenance.py`、`routes_sentinel.py`
- Reference: `/Users/mac/hive/go_hive/go-hive/internal/server/`（`llm_config.go`、`routes_credentials*.go`、`config_slots.go`、`routes_runtime_logs.go`、`routes_maintenance.go`、`routes_sentinel.go`）
- 契约: `contracts/openapi.json`（`/api/config*`、`/api/credentials*`、`/api/models*`、`/api/runtime-logs`、`/api/maintenance/*`、`/api/sentinel*`、`/api/colony/{id}/notifications*`）
- MAP: SRV-05 / SRV-07（host 装配与运行时 hook 由 server 层负责）

## 判据结果

| 判据 | 结果 | 证据（命令/行号/输出摘要） |
| --- | --- | --- |
| V1 构建与 lint | PASS | `bash scripts/verify-crate.sh hive-server-config 300` → `V1a fmt` PASS、`V1b clippy -D warnings` PASS |
| V2 测试 | PASS | 同命令 → `31 passed, 1s`，退出 0 |
| V3 无桩 | PASS | 脚本 `V3 no todo!/unimplemented!` PASS |
| V4 无 unsafe | PASS | 脚本 `V4 no unsafe blocks` PASS；`lib.rs:7 #![forbid(unsafe_code)]` |
| V5 追踪标注 | PASS | `src/lib.rs:1-17`：`Trace: SRV-05, SRV-07` + 全部上游/Go/契约路径 |
| V6 行为抽检 | **FAIL** | 抽检 4 组均通过；另发现 `GET /api/config/llm` 在无 `llm` 配置时字段与上游不同（缺陷 #1） |
| V7 错误路径 | **FAIL** | `llm` 为非对象时 Rust 返回 200 空值，Python `llm.get` 抛 `AttributeError` → 500（缺陷 #2）；janitor `tiers` 只接受数组（#3） |
| V8 契约 | **FAIL** | 配置路由 JSON 字段默认值不一致（`provider`/`model` 应为 `""`，Rust 为 `null`）；其余状态码/错误信封已对齐 |
| V9 无自证 | PASS | 测试断言精确状态码 + 完整 JSON；无 `assert!(true)`；凭据测试断言响应不含 secret |
| V10 清晰性 | PASS | 路由清单 `ROUTES` 与 `router()` 一致；`every_registered_method_is_dispatched` 遍历全部 49 条路由 |

## 抽检的行为（均实测 ok）

| 上游行为 | Rust | 测试 | 结论 |
| --- | --- | --- | --- |
| `GET /api/config/features` 默认 4 布尔；`PUT` 只收白名单、非布尔 → 400、空更新 → 400 精确 Supported 文本；返回 `{features, colonies_applied}` | `src/config.rs:798-878` | `features_defaults_and_round_trip`、`bad_bodies_keep_upstream_statuses`（逐字断言错误文本与 `colonies_applied: 0`） | 一致 |
| 凭据列表/详情只含 id/type/key_names/时间，绝不含 key 值；404/400/201 文本；非对象 JSON 走 500 | `src/credentials.rs:34-212` | `credentials_crud_never_returns_secret_values`（断言 `"sekret-value"`/`"new-secret"` 不在任何响应；404 文本；201 `{"saved":"new"}`；坏 JSON 500） | 一致 |
| Sentinel 通知：默认值、`enabled` 时 channel 校验、allowlist 类型、`classify_after_seconds` 正数；transport 错误脱敏 token | `src/sentinel.rs:23-180` | `sentinel_notifications_round_trip_and_validation`（逐字段）、`sentinel_transport_errors_redact_tokens`（`[redacted]` 且不含 `botSECRET123`） | 一致 |
| `GET /api/runtime-logs`：`after` 非法 → 0，`boot` 不匹配 → 全量；条目 seq/stream/text | `src/logs.rs:23-42` | `runtime_logs_cursor_and_boot`（seq 1/2、`after=1` 仅 1 条、`boot=stale` 2 条、非法 after 2 条） | 一致 |
| janitor：`execute` 默认 false；运行中 409；无 manager → 503 失败而非伪造成功 | `src/maintenance.rs:43-96` | `maintenance_uses_explicit_failures_and_dry_run`（`[4]`/`[]` 400 精确文本；无 runtime 503；dry-run `tiers:[1]`） | 一致（tiers 类型另见 #3） |

## 缺陷与缺口

1. **[FAIL] `GET /api/config/llm` 在缺省/空 `llm` 时返回 `provider: null, model: null`。** Python `handle_get_llm_config` 用 `llm.get("provider", "")` / `llm.get("model", "")`（`routes_config.py:368-371`）；Go 同样显式回落 `""`（`llm_config.go:278-287`）。Rust `src/config.rs:290-291` 用 `value_or_null(...)`。独立探针（`/tmp/config-probe`）实测：
   ```
   empty-config GET /api/config/llm: 200 OK {"provider":null,"model":null,...}
   llm-empty   GET /api/config/llm: 200 OK {"provider":null,"model":null,...}
   ```
   期望 `"provider":"","model":""`。需补 `get_llm_defaults_provider_and_model_to_empty_string` 测试。
2. **[FAIL] `llm` 为非对象时状态码不同。** Python `config.get("llm", {})` 得到 `[]` 后 `.get` 抛 `AttributeError`，被全局错误中间件转 500 `{"error":"Internal server error"}`；Rust `llm_section`（`py::section_object`）回落空对象并返回 200（探针：`llm-array GET /api/config/llm: 200 OK {... null ...}`）。同类的 `PUT` 路径已用 `decode_object` 对齐 500，GET 未对齐。
3. **[FAIL] janitor `tiers` 的接受范围比上游窄。** Python `{int(t) for t in raw_tiers}`（`routes_maintenance.py:39-44`）对字符串/字典等可迭代值也成立：`tiers="12"` → `{1,2}` 通过校验；Rust `parse_tiers` 要求 JSON 数组（`src/maintenance.rs:26-29`）。探针实测 `POST .../janitor/run {"tiers":"12"}` → `400 {"error":"invalid tiers: '12'"}`；Python 侧同一表达式实测 `tiers {1, 2} valid True`。dashboard 只发数组，但属于可观察边界差异；如需保留严格数组需在报告中记录（目前未记录）。
4. 记录性：`PUT /api/config/llm-sections` 回显 `section`（含 `api_key`）。上游 `_write_role_section` 同样“verbatim”回显（`routes_config.py:1245-1298`），测试 `llm_sections_and_provider_library` 断言了该形状，因此**不是相对上游的泄漏**；凭据路由的 secret 零泄漏已单独验证。
5. 记录性：`profile` 的全局记忆镜像、features 的 colony 热更新、sentinel/LLM 热切换均通过 `RuntimeHooks`；未接线时返回上游失败形态（503/500/计数 0），未伪造成功。

## 复跑命令

```sh
cd /Users/mac/hive/hive_rust
bash scripts/verify-crate.sh hive-server-config 300     # 31 passed；机械 PASS
cd rust
cargo test -p hive-server-config features_defaults_and_round_trip
cargo test -p hive-server-config credentials_crud_never_returns_secret_values
cargo test -p hive-server-config sentinel_notifications_round_trip_and_validation
cargo test -p hive-server-config sentinel_transport_errors_redact_tokens
cargo test -p hive-server-config runtime_logs_cursor_and_boot

# 缺陷 #1/#2/#3 探针（/tmp/config-probe）
cd /tmp/config-probe && CARGO_TARGET_DIR=/Users/mac/hive/hive_rust/rust/target cargo run -q
# 实测：
# empty-config GET /api/config/llm: 200 {"provider":null,"model":null,...}   (上游 "")
# llm-array   GET /api/config/llm: 200 {...}                                 (上游 500)
# janitor tiers-string: 400 {"error":"invalid tiers: '12'"}                  (上游接受 {1,2})

# Python 对照
cd /Users/mac/hive/hive_rust/reference && python3 -I - <<'PY'
config = {}
llm = config.get("llm", {})
print({"provider": llm.get("provider", ""), "model": llm.get("model", "")})  # {'provider': '', 'model': ''}
print({int(t) for t in "12"}, {int(t) for t in "12"} <= {1,2,3})             # {1, 2} True
PY
```