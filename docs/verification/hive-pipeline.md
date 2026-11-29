# Verification: hive-pipeline

- Date: 2026-11-30
- Verifier: independent-verifier（ADR-013 / R-030–R-035；默认 FAIL）
- Verdict: **FAIL**
- Commit: `7f1689d`（机械门禁 2026-11-30 01:25 重跑；工作树含并行 worker 的未提交改动）
- Upstream: `framework/pipeline/`（`stage.py`、`runner.py`、`registry.py`、`stages/{cost_guard,input_validation,rate_limit,...}.py`）
- Reference: `go_hive/go-hive/internal/pipeline/`（`stage.go`、`runner.go`、`registry.go`、`stage_*.go`）
- MAP: RT-16（`in_progress`；infra stages 待接线）

> **并发修改说明（重要）**：本报告针对提交 `7f1689d`（01:25 机械门禁 PASS）。写入报告前发现工作树
> `rust/crates/hive-pipeline/src/lib.rs` 又出现未提交的并行改动（+67 行：`OrderedStage`、`PipelineStage::name()`、
> `PipelineRunError::{Rejected,Stage}`，正在修 #1/#6/#7）。该工作树当前 `cargo test -p hive-pipeline` **不编译**
> （`error[E0609]: no field stage_name/reason on PipelineRunError`，`src/lib.rs:632-633`）。
> 因此本报告的行号/结论对应 `7f1689d`；#1/#6/#7 可能已在下一提交修复，#2–#5 仍需在新提交上复跑确认。

## 判据结果

| 判据 | 结果 | 证据（命令/行号/输出摘要） |
| --- | --- | --- |
| V1 构建与 lint | PASS | `scripts/verify-crate.sh hive-pipeline 300`：V1a/V1b PASS（rc=0） |
| V2 测试 | PASS | 同上：`7 passed, 1s`（rc=0） |
| V3 无桩 | PASS | 脚本 V3 PASS；`src/lib.rs` 无 `todo!`/`unimplemented!` |
| V4 无 unsafe | PASS | 脚本 V4 PASS；`#![forbid(unsafe_code)]` |
| V5 追踪标注 | PASS | `src/lib.rs:1-6`：`Trace: RT-16` + Python/Go 路径 |
| V6 行为抽检 | **FAIL** | 抽检 7 项边界行为，其中 6 项与 Python（语义源）/ Go（oracle）不一致；见下表与「缺陷」#1–#6 |
| V7 错误路径 | **FAIL** | stage `process` 返回 `Err` 时被折叠成 `PipelineRejectedError`（`src/lib.rs:247-253`）；Python 原样抛出阶段异常，Go 返回独立 `StageError`；非数值 `estimated_cost` 被 `unwrap_or(0.0)` 吞成 pass（`src/lib.rs:371-378`） |
| V8 契约 | **FAIL** | 声明式配置契约 `{"type","order","config"}` 的顶层 `order` 被忽略（`src/lib.rs:140-160`）；内置 stage 的 config 键与上游不同（`schemas` vs `required_fields`/`max_input_bytes`） |
| V9 无自证 | PASS | 测试断言具体 action/error 文本，无录制写死 |
| V10 清晰性 | PASS（有保留） | 命名清晰；但 `stage_name` 用索引而非 stage 名，丢失可观察身份（见 #6） |

## 抽检的行为

复现探针：`/tmp/pipeline_probe.rs`（链接当前 `libhive_pipeline-*.rlib`；下方「复跑命令」给出编译方式）。Python 侧用真实参考实现直接运行。

| 上游行为 | 上游证据 | Rust 现状 | 结论 |
| --- | --- | --- | --- |
| 顶层 `order` 覆盖 stage 顺序 | `reference/framework/pipeline/registry.py:85-91`（`stage.order = spec["order"]`）；Go `registry.go` `BuildStage`→`overrideOrder` | `build_stage` 只把 `config` 交给工厂（`src/lib.rs:152-160`），顶层 `order` 从未读取；测试 `build_pipeline_from_config_sorts_stages` 用的 100/300 恰等于默认值，未覆盖 | **不一致**：探针 `orders=[100, 300]`，Python 实跑 `orders=[50, 250]` |
| `CostGuardStage` 默认预算 `1.0`、拒绝文本 `"Estimated cost ${:.4f} exceeds budget ${:.4f}"` | `stages/cost_guard.py:20-36`；Go `stage_cost_guard.go:28-31,63-67` | 默认 `0.50`（`src/lib.rs:355-361`），文本 `"estimated cost {:.4} exceeds cap {:.4}"`（`src/lib.rs:374-378`） | **不一致**：`estimated_cost=0.75` 时 Python `continue`，Rust `Reject`；探针复现 |
| 非数值 `estimated_cost`：Python `estimated > budget` 抛 `TypeError`；Go 返回 stage error | `stages/cost_guard.py:31-36`；`stage_cost_guard.go:60-63` | `as_f64().unwrap_or(0.0)` 静默当 0 并 pass（`src/lib.rs:371-378`） | **不一致**（吞错/伪造通过）；探针 `Ok(Continue)` |
| `InputValidationStage(schemas={entry_point: {key: python_type}})`，按入口与类型校验；无 schema 则 pass | `stages/input_validation.py:17-52`；Go `stage_input_validation.go:25-66` | 改为全局 `required_fields` 列表 + `max_input_bytes` 字节预算（`src/lib.rs:288-343`）；配置键与 Python 构造参数完全不兼容 | **不一致**：Python 实跑无 schema → `continue`；Rust 探针 10 字节上限 → `Reject` |
| `RateLimitStage` 以 `<entry_point_id>:<session_id>` 分桶、60s 滑窗；`max_requests_per_minute=0` 则**每次**拒绝 | `stages/rate_limit.py:23-52` | 复用 `hive_ratelimit::call::CallLimiter`，固定 key `"llm"`（`src/lib.rs:395-414`），且 `0` 被 `filter(|l| *l > 0)` 视为“禁用”→放行 | **不一致**：Python 实跑 `reject "Rate limit exceeded: 0 req/min for session 'default'"`；Rust 探针 `Ok(Continue)`；不同 entry/session 共享同一 "llm" 桶（探针第二请求被限流） |
| 拒绝错误携带 stage 名（Python 类名；Go `Name()`） | `runner.py:71-75`（`stage.__class__.__name__`）；Go `stage.go` `RejectedError` | `stage_name(index)` → `"stage[0]"`（`src/lib.rs:278-281`，调用点 `:240,:249`） | **不一致**：探针 `"Pipeline rejected by stage[1]: estimated cost ..."`，上游为 `"CostGuardStage"`/`"cost_guard"` |
| stage `process` 抛错：Python 原异常传播；Go `StageError` 区分“拒绝/故障” | `runner.py:82-88`；Go `runner.go` | 统一折成 `PipelineRejectedError { reason: error.to_string() }`（`src/lib.rs:247-253`） | **不一致**：调用方无法区分“被拒绝”与“阶段故障” |
| 内置 stage 集合：`llm_provider(10)`、`credential_resolver(40)`、`mcp_registry(50)`、`skill_registry(60)`、`input_validation(100)`、`rate_limit(200)`、`cost_guard(300)` | `stages/__init__.py`、`registry.py:_ensure_builtins_registered` | `with_builtins()` 仅 3 个（`src/lib.rs:170-195`） | **缺口**（MAP 已记 “infra stages 待接线”）；本 crate 尚不能装配上游默认 pipeline |

### 复跑（Python 侧，真实参考实现）

```sh
cd /Users/mac/hive/hive_rust/reference && PYTHONPATH=. python3 -I - <<'PY'
import asyncio
from framework.pipeline.registry import build_pipeline_from_config
from framework.pipeline.stages.cost_guard import CostGuardStage
from framework.pipeline.stages.rate_limit import RateLimitStage
from framework.pipeline.stages.input_validation import InputValidationStage
from framework.pipeline.stage import PipelineContext

print([s.order for s in build_pipeline_from_config([
    {"type": "cost_guard", "order": 250},
    {"type": "input_validation", "order": 50},
]).stages])  # [50, 250]

async def main():
    cg = CostGuardStage()
    print(await cg.process(PipelineContext("start", {"message": "hi"}, metadata={"estimated_cost": 0.75})))  # continue
    try:
        await cg.process(PipelineContext("start", {}, metadata={"estimated_cost": "0.75"}))
    except Exception as e:
        print(type(e).__name__, e)  # TypeError
    print(await RateLimitStage(max_requests_per_minute=0).process(PipelineContext("start", {})))
    print(await InputValidationStage(schemas={}).process(PipelineContext("start", {"message": "hi"})))
asyncio.run(main())
PY
```

实测输出：`[50, 250]`；`continue`；`TypeError`；`reject Rate limit exceeded: 0 req/min ...`；`continue`。

## 缺陷与缺口

1. **[FAIL] 顶层 `order` 被忽略。** `src/lib.rs:140-160` 只构造 `config` 并调用工厂，未读取 `spec["order"]`。上游 `registry.py:88-91` 与 Go `registry.go` 都会覆盖。复现：探针 `orders=[100, 300]`；Python `[50, 250]`。现有测试 `build_pipeline_from_config_sorts_stages`（`src/lib.rs:590-601`）因默认 order 恰为 100/300 而漏检。
2. **[FAIL] `CostGuardStage` 默认预算与错误文本不符。** 默认 `0.50` vs 上游 `1.0`；文本无 `$`、`budget`→`cap`。`0.75` 在 Python 通过、Rust 拒绝。
3. **[FAIL] 非数值成本被静默当作 0。** 违反 R-011/R-021：上游抛 `TypeError`（Go 返回 stage error），Rust 返回 `Continue`。
4. **[FAIL] `InputValidationStage` 语义整体替换。** 上游按 `entry_point_id` 的 `schemas`（键→Python 类型）校验并拒绝缺失/类型错误；Rust 只检查全局必填键并施加字节上限。配置键 `schemas` 不被读取，`required_fields`/`max_input_bytes` 上游不存在。
5. **[FAIL] `RateLimitStage` 分桶与 0 值语义不符。** 上游 key 为 `<entry_point_id>:<session_id>`；Rust 固定 `"llm"`，跨入口/会话共享。上游 `max_requests_per_minute=0` 每次拒绝；Rust 视为禁用。
6. **[FAIL] 可观察阶段身份丢失。** `PipelineRejectedError.stage_name` 为 `stage[i]`，上游为类名/注册名；同时 `run()` 把阶段故障伪装成“被拒绝”。
7. **缺口（MAP 已记录）**：`llm_provider`/`credential_resolver`/`mcp_registry`/`skill_registry` 四个 infra stage 未实现；RT-16 不能标 done。
8. 记录性：`run_post` 的“记录并跳过”与 Python `runner.py:117-140` 一致；未知 stage 类型的错误文本与 Python `KeyError` 文本一致（错误类型不同，Python 为 `KeyError`，Rust 为 `PipelineError`）。

## 复跑命令

```sh
cd /Users/mac/hive/hive_rust
bash scripts/verify-crate.sh hive-pipeline 300     # 机械门禁：PASS（7 tests）

# 行为探针（当前工作树构建产物）：
cd rust
R=$(ls -t target/debug/deps/libhive_pipeline-*.rlib | head -1)
J=$(ls -t target/debug/deps/libserde_json-*.rlib | head -1)
T=$(ls -t target/debug/deps/libtokio-*.rlib | head -1)
rustc --edition 2024 /tmp/pipeline_probe.rs -L dependency=target/debug/deps \
  --extern hive_pipeline="$R" --extern serde_json="$J" --extern tokio="$T" -o /tmp/pipeline_probe
/tmp/pipeline_probe
# 期望（当前实现）:
# order_override orders=[100, 300]            (上游 [50, 250])
# rejection_message stage_name="stage[1]" ...  (上游 CostGuardStage/cost_guard)
# cost_guard_default budget=0.5 action@0.75=Reject (上游 1.0/continue)
# cost_guard_non_numeric result=Ok(Continue)   (上游 TypeError / Go stage error)
# input_validation_max_bytes action=Reject     (上游无字节预算)
# rate_limit_zero action=Ok(Continue)          (上游 reject)
# rate_limit_bucket ... Err(RateLimit(key:"llm")) (上游按入口/会话分桶)
```

> 探针源码：`/tmp/pipeline_probe.rs`（临时文件；核心断言见「抽检的行为」）。建议由实现方把上述 6 条固化为 `hive-pipeline` 单元测试（REG-027/REG-028）。
