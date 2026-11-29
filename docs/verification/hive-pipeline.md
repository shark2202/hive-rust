# Verification: hive-pipeline（复验）

- Date: 2026-11-30
- Verifier: 独立 verifier（ADR-013 / R-030–R-035；默认 FAIL）
- Verdict: **PASS**
- Commit: `0574c08`（`fix(verify): reject malformed pipeline schemas; accept chat whitespace`；机械门禁 02:21:48 重跑）
- Upstream: `reference/framework/pipeline/`（`stage.py`、`runner.py`、`registry.py`、`stages/{cost_guard,input_validation,rate_limit}.py`）
- Reference: `/Users/mac/hive/go_hive/go-hive/internal/pipeline/`（`stage.go`、`runner.go`、`registry.go`、`values.go`、`stage_*.go`）
- MAP: RT-16（`in_progress`；infra stages 未接线，见 V8 记录）

> **提交状态**：REG-038 的修复已随 `0574c08` 提交（`tests::malformed_input_schemas_are_rejected_at_construction`）；本报告证据即该提交的实测。

## 判据结果

| 判据 | 结果 | 证据（命令/行号/输出摘要） |
| --- | --- | --- |
| V1 构建与 lint | PASS | `bash scripts/verify-crate.sh hive-pipeline 300`（02:21:48，`0574c08`）→ `V1a fmt` PASS、`V1b clippy -D warnings` PASS |
| V2 测试 | PASS | 同命令 → `11 passed, 0s`，退出 0 |
| V3 无桩 | PASS | 脚本 `V3 no todo!/unimplemented!` PASS |
| V4 无 unsafe | PASS | 脚本 `V4 no unsafe blocks` PASS；`lib.rs #![forbid(unsafe_code)]` |
| V5 追踪标注 | PASS | `src/lib.rs:1-4`：`Trace: RT-16` + Python/Go 路径 |
| V6 行为抽检 | PASS | 上轮 6 项 + float/未知类型名/畸形 schema 全部与 Python/Go 一致（见下） |
| V7 错误路径 | PASS | 畸形 schema 现在 `from_config` 返回 `Err`（工作树 `src/lib.rs:351-367`）；未知类型名 `matches_python_type` 返回 `Err`；非数值成本 Err |
| V8 契约 | PASS（记录缺口） | 顶层 `order` 生效；内置 stage 仅 3/7，`llm_provider`/`credential_resolver`/`mcp_registry`/`skill_registry` 未实现——**MAP RT-16 已明确记录为待接线**，不作为本 crate 完成依据 |
| V9 无自证 | PASS | 测试断言具体 action/reason/error 变体，无 `assert!(true)` |
| V10 清晰性 | PASS | 命名与 GLOSSARY 一致；`PipelineRunError::{Rejected,Stage}` 区分拒绝与故障 |

## 修复复验（全部通过）

| 缺陷 | 修复 | 独立证据 |
| --- | --- | --- |
| `"float"` 接受 JSON 整数 | `is_f64()` 且非 bool（`src/lib.rs:392-395`） | 探针：`float-vs-int: action=Reject reason=Some("Input key 'value' has type int, expected float")`；测试 `input_validation_rejects_int_for_float_and_unknown_type` ok |
| 未知类型名静默放行 | `matches_python_type` 返回 `Result`（`src/lib.rs:387-402`） | 探针：`unknown-type-name: Err(unsupported input schema type: widget)` |
| 畸形 schema 静默丢弃（REG-038） | `from_config` 对非对象 schema 项、非字符串类型名返回 `Err`（`src/lib.rs:351-367`） | 探针：`non-object-schema-entry: from_config Err(input_validation schemas["start"] must be an object)`；`non-string-expectation: from_config Err(... must be a type name)`；测试 `malformed_input_schemas_are_rejected_at_construction` ok |
| 类型名别名/空白 | `str/string`、`int/integer`、`bool/boolean`、`list/array`、`dict/object`、`none/nonetype/null`；`expected.trim()` | 工作树代码 + 测试 `malformed_input_schemas_are_rejected_at_construction` 接受 `" float "` |

上一轮其余 6 项（顶层 `order`、CostGuard `$1`/文本、非数值成本 Err、per-entry `schemas`、rate key/0、stage 名与故障分类）仍通过。探针实测：

```text
float-vs-int: action=Reject reason=Some("Input key 'value' has type int, expected float")
unknown-type-name: Err(unsupported input schema type: widget)
non-object-schema-entry: from_config Err(input_validation schemas["start"] must be an object)
non-string-expectation: from_config Err(input_validation schemas["start"]["value"] must be a type name)
orders: [50, 250]
cost rejection: Pipeline rejected by CostGuardStage: Estimated cost $1.5000 exceeds budget $1.0000
cost non-numeric: CostGuardStage: '>' not supported between instances of 'str' and 'float'
rate zero: Pipeline rejected by RateLimitStage: Rate limit exceeded: 0 req/min for session 'default'
stage error variant: FailingStage: boom
```

## 缺口（已记录，不阻断本 crate）

- `with_builtins()` 仍只注册 `input_validation`/`cost_guard`/`rate_limit`；`llm_provider`(10)、`credential_resolver`(40)、`mcp_registry`(50)、`skill_registry`(60) 未实现。MAP RT-16 已记录，RT-16 在 infra stages 接线前不能标 `done`。

## 复跑命令

```sh
cd /Users/mac/hive/hive_rust
bash scripts/verify-crate.sh hive-pipeline 300     # 11 passed；机械 PASS

cd rust
cargo test -p hive-pipeline input_validation_rejects_int_for_float_and_unknown_type
cargo test -p hive-pipeline malformed_input_schemas_are_rejected_at_construction
cargo test -p hive-pipeline build_pipeline_from_config_sorts_stages

# 行为探针（/tmp/pipeline-probe）
cd /tmp/pipeline-probe && CARGO_TARGET_DIR=/Users/mac/hive/hive_rust/rust/target cargo run -q
# 期望输出见上（float Reject / unknown Err / 两种畸形 schema 均 from_config Err）

# Python 对照（畸形 schema 应抛错）
cd /Users/mac/hive/hive_rust/reference && python3 -I - <<'PY'
import sys, os, asyncio
sys.path.insert(0, os.getcwd())
from framework.pipeline.stages.input_validation import InputValidationStage
from framework.pipeline.stage import PipelineContext
async def main():
    for schemas, data in (({"start": "x"}, {}), ({"start": {"value": 5}}, {"value": "x"})):
        try:
            r = await InputValidationStage(schemas=schemas).process(PipelineContext("start", data))
            print(schemas, r.action)
        except Exception as e:
            print(schemas, type(e).__name__, e)
asyncio.run(main())
# 实测：AttributeError 'str' object has no attribute 'items'；TypeError isinstance() arg 2 must be a type
PY
```