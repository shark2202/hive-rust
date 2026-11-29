# Verification: hive-pipeline（复验）

- Date: 2026-11-30
- Verifier: 独立 verifier（ADR-013 / R-030–R-035；默认 FAIL）
- Verdict: **FAIL**
- Commit: `241ab3c`（本 crate 目录干净；仓库其他 crate 有并行未提交改动；上一轮报告为 `7f1689d`）
- Upstream: `reference/framework/pipeline/`（`stage.py`、`runner.py`、`registry.py`、`stages/{cost_guard,input_validation,rate_limit}.py`）
- Reference: `/Users/mac/hive/go_hive/go-hive/internal/pipeline/`（`stage.go`、`runner.go`、`registry.go`、`values.go`、`stage_*.go`）
- MAP: RT-16（`in_progress`；infra stages 未接线）

## 判据结果

| 判据 | 结果 | 证据（命令/行号/输出摘要） |
| --- | --- | --- |
| V1 构建与 lint | PASS | `bash scripts/verify-crate.sh hive-pipeline 300` → `V1a fmt` PASS、`V1b clippy -D warnings` PASS |
| V2 测试 | PASS | 同命令 → `9 passed, 3s`，退出 0 |
| V3 无桩 | PASS | 脚本 `V3 no todo!/unimplemented!` PASS |
| V4 无 unsafe | PASS | 脚本 `V4 no unsafe blocks` PASS；`lib.rs:5 #![forbid(unsafe_code)]` |
| V5 追踪标注 | PASS | `src/lib.rs:1-4`：`Trace: RT-16` + Python/Go 路径 |
| V6 行为抽检 | **FAIL** | 上轮 6 项已修复；仍抽到 2 项与 Python/Go 不一致（见「缺陷」#1/#2） |
| V7 错误路径 | **FAIL** | 未知 schema 类型名 `matches_python_type(_, _) => true`（`src/lib.rs:396`）静默放行；Python `isinstance` 抛 `TypeError`，Go 返回 stage error |
| V8 契约 | **FAIL（部分）** | 顶层 `order` 已生效；但内置 stage 仍只有 3/7（`llm_provider`/`credential_resolver`/`mcp_registry`/`skill_registry` 缺失，MAP 已记录为待接线） |
| V9 无自证 | PASS | 测试断言具体 action/reason/error 变体，无 `assert!(true)` |
| V10 清晰性 | PASS | 命名与 GLOSSARY 一致；`PipelineRunError::{Rejected,Stage}` 区分拒绝与故障 |

## 上一轮 FAIL 的复验（均已修复）

| 上轮缺陷 | 本轮证据 | 结论 |
| --- | --- | --- |
| 顶层 `order` 被忽略 | `build_stage` 用 `OrderedStage` 覆盖（`src/lib.rs:149-159`）；`build_pipeline_from_config_sorts_stages` 断言 `[50, 250]` 通过；独立探针 `orders: [50, 250]` | 已修 |
| CostGuard 默认 0.50/文本 `cap` | 默认 `1.0`；`cost_guard_uses_upstream_budget_and_text` 断言 `0.75 → Continue`、`1.5 → "Estimated cost $1.5000 exceeds budget $1.0000"`；探针一致 | 已修 |
| 非数值成本静默 pass | 现返回 `Err`，文本 `'>' not supported between instances of 'str' and 'float'`（`src/lib.rs:470-477`）；测试与探针一致 | 已修 |
| InputValidation 用 `required_fields`/字节预算 | 改为 per-entry `schemas`（`src/lib.rs:355-366,403-425`）；测试断言缺失键/错误类型拒绝 | 已修（类型细节残留见 #1/#2） |
| RateLimit 固定 `llm` key、0 视为禁用 | key 为 `<entry_point_id>:<session_id>`，`0` 每次拒绝（`src/lib.rs:511-546`）；两条测试断言精确文本；探针 `Rate limit exceeded: 0 req/min for session 'default'` | 已修 |
| 拒绝使用 `stage[i]`、故障伪装为拒绝 | `stage.name()` 为类名（`CostGuardStage`/`RateLimitStage`）；故障返回 `PipelineRunError::Stage`（测试 `stage_errors_are_not_disguised_as_rejections`） | 已修 |

## 抽检的行为（独立探针 `/tmp/pipeline-probe`）

| 上游行为 | 上游证据 | Rust 实测 | 结论 |
| --- | --- | --- | --- |
| 顶层 `order` 覆盖顺序 | `registry.py:85-91`；Go `registry.go` | `[50, 250]` | 一致 |
| 默认预算 $1，拒绝文本 `$x.4f ... budget $y.4f` | `cost_guard.py:20-36`；Go `stage_cost_guard.go` | `Estimated cost $1.5000 exceeds budget $1.0000` | 一致 |
| 非数值 `estimated_cost` 抛错 | `cost_guard.py:31`（`TypeError`） | `Stage` 错误，文本同上游 `TypeError` | 一致（错误包装为 `PipelineRunError::Stage`） |
| `max_requests_per_minute=0` 每次拒绝 | `rate_limit.py:46-52` | `Rate limit exceeded: 0 req/min for session 'default'` | 一致 |
| `schemas` 按入口校验，`float` 不接受 `int` | `input_validation.py:38-47`；Go 测试 `TestInputValidationPassesAndKeepsIsinstanceQuirks` | `{"value": 1}` 对 `"float"` → **`Continue`** | **不一致（#1）** |
| 未知 schema 类型名应报错 | Python `isinstance(v, "widget")` → `TypeError`；Go `values.go:115` 返回错误 | `{"value": "anything"}` 对 `"widget"` → **`Continue`** | **不一致（#2）** |
| stage 故障不伪装为拒绝 | `runner.py:82-88` 原样传播 | 探针 `/tmp/pipeline-probe`：`stage error variant: FailingStage: boom` | 一致（变体可区分） |

Python 对照实测：

```text
orders: [50, 250]
cost 0.75: continue
cost 1.5: reject Estimated cost $1.5000 exceeds budget $1.0000
cost str: TypeError '>' not supported between instances of 'str' and 'float'
cost none: continue
rate 0: reject Rate limit exceeded: 0 req/min for session 'default'
iv missing: reject Missing required input key: 'count'
iv float-for-int: reject Input key 'count' has type float, expected int
iv bool-for-int: continue
iv int-for-float: reject Input key 'value' has type int, expected float
iv no schema: continue
reject name: PipelineRejectedError Pipeline rejected by RateLimitStage: ...
```

## 缺陷与缺口

1. **[FAIL] `float` schema 接受整数。** `src/lib.rs:392` 用 `value.as_f64()` 判断，JSON `1` 也被接受；Python `isinstance(1, float)` 为 `False`（实测 `iv int-for-float: reject ... expected float`），Go `pythonIsInstance` 明确 `int` 不满足 `float`（`values.go:92-102`，`stage_input_validation_test.go` 同名用例）。探针：`float-vs-int: action=Continue`。建议改为只接受 `serde_json::Number.is_f64()` 且非 bool，并加 `int_for_float_rejects` 回归测试。
2. **[FAIL] 未知 schema 类型名静默放行。** `src/lib.rs:396` 的 `_ => true` 把 `"widget"` 等未知类型当作匹配；Python `isinstance` 抛 `TypeError`（stage 故障），Go 返回 `unsupported input schema type`（`values.go:115`，`TestInputValidationUnknownTypeNameErrors`）。探针：`unknown-type-name: action=Continue`。这违反 R-011/R-021（不伪造成功），应返回 `Err` 并补回归测试。
3. **缺口（MAP 已记录，非新缺陷）**：`with_builtins()` 仍只注册 `input_validation`/`cost_guard`/`rate_limit`；`llm_provider`(10)、`credential_resolver`(40)、`mcp_registry`(50)、`skill_registry`(60) 未实现，RT-16 不能标 `done`。
4. 记录性：Go 的 `pythonIsInstance` 还接受 `str/string`、`nonetype/none` 别名；Rust 只认 6 个名字。与上一条一并修。

## 复跑命令

```sh
cd /Users/mac/hive/hive_rust
bash scripts/verify-crate.sh hive-pipeline 300     # 9 passed；机械 PASS
cd rust
cargo test -p hive-pipeline build_pipeline_from_config_sorts_stages
cargo test -p hive-pipeline cost_guard_uses_upstream_budget_and_text
cargo test -p hive-pipeline rate_limit
cargo test -p hive-pipeline stage_errors_are_not_disguised_as_rejections

# 行为探针（本报告实测）
cd /tmp/pipeline-probe && CARGO_TARGET_DIR=/Users/mac/hive/hive_rust/rust/target cargo run -q
# 实测：
# float-vs-int: action=Continue                     (上游 reject / Go reject)
# unknown-type-name: action=Continue                (上游 TypeError / Go error)
# orders: [50, 250]
# cost rejection: Pipeline rejected by CostGuardStage: Estimated cost $1.5000 exceeds budget $1.0000
# cost non-numeric: CostGuardStage: '>' not supported between instances of 'str' and 'float'
# rate zero: Pipeline rejected by RateLimitStage: Rate limit exceeded: 0 req/min for session 'default'
# stage error variant: FailingStage: boom
```