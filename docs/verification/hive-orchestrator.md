# Verification: hive-orchestrator

- Date: 2026-11-30
- Verifier: independent-verifier（ADR-013 / R-030–R-035；默认 FAIL）
- Verdict: **FAIL**
- Commit: `7f1689d`（机械门禁 2026-11-30 01:25 重跑；工作树含并行 worker 对 `safe_eval/{eval,tests}.rs` 的未提交改动）
- Upstream: `framework/orchestrator/`（`node.py::DataBuffer`、`validator.py::OutputValidator`、`safe_eval.py`、`orchestrator.py::ExecutionResult`）
- Reference: 会话备份中的 `internal/orchestrator` Go 端口（结构/oracle；Python 仍为语义源）
- MAP: RT-13（`in_progress`）

## 判据结果

| 判据 | 结果 | 证据（命令/行号/输出摘要） |
| --- | --- | --- |
| V1 构建与 lint | PASS | `scripts/verify-crate.sh hive-orchestrator 300`：V1a/V1b PASS |
| V2 测试 | PASS | 同上：`66 passed, 0s` |
| V3 无桩 | PASS | 脚本 V3 PASS；无 `todo!`/`unimplemented!` |
| V4 无 unsafe | PASS | 脚本 V4 PASS；`#![forbid(unsafe_code)]`（`src/lib.rs:1`） |
| V5 追踪标注 | PASS | `src/lib.rs:1-19`：`Trace: RT-13` + 上游/Go/契约说明 |
| V6 行为抽检 | **FAIL（部分通过）** | `safe_eval` 沙箱 9 项攻击表达式与 Python 完全一致；`DataBuffer` 权限/筛选一致；但 `validate_schema` 对未实现关键字静默放行（见 #1） |
| V7 错误路径 | **FAIL** | 未支持的 JSON Schema 关键字不产生错误（`validate_schema` 仅遍历已实现关键字，`src/validator.rs:185-189`）；`validate_no_hallucination` 对非对象返回成功，Python 抛 `AttributeError` |
| V8 契约 | **FAIL** | 上游用 `jsonschema.Draft7Validator`（`reference/.../validator.py:198-218`），Rust 为子集且错误文本的 `repr` 不同（`"x"` vs `'x'`、`true` vs `True`） |
| V9 无自证 | PASS | 测试断言具体错误文本/结果；沙箱探针独立复跑 |
| V10 清晰性 | PASS | 命名与模块划分清晰；差异在模块文档有记录 |

## 抽检的行为

| 上游行为 | 上游证据 | Rust 现状 | 结论 |
| --- | --- | --- | --- |
| `safe_eval` 私有属性一律拒绝 | `safe_eval.py:245-249`（`attr.startswith("_")` → `ValueError`） | `eval.rs:202-209`，探针 `x.__class__`/`s.__class__`/`s.split('b').__class__`/`[1,2][0].__class__` 均 `ValueError: Access to private attribute ... is not allowed` | 一致 |
| `safe_eval` 非白名单名字/函数拒绝 | `safe_eval.py:232-237,288-321` | `eval.rs:222-227,248-286`；探针 `open('x')`、`__import__('os')`、`getattr(...)` 均 `NameError` | 一致 |
| `_safe_pow` 指数/结果位宽限制 | `safe_eval.py:13-27` | `eval.rs:485-540`；探针 `2 ** 1001` → `ValueError: Power exponent exceeds safe limit (1000)`，`99 ** 1000` → `Power operation exceeds safe size limit`（测试 `tests.rs:176-178`） | 一致 |
| `_execution_timeout`：默认 100ms，`timeout_ms=0` 为 `ValueError`，超时 `TimeoutError` | `safe_eval.py:29-83,325-356` | `eval.rs:35-120`；`tests.rs:188-237` 用注入时钟断言 `TimeoutError` 文本含 `1ms`/`5ms` | 一致（Rust 用轮询代替 SIGALRM，已记录 Parity-exempt） |
| `DataBuffer` 读写权限（空集合=不限）、`>5000` 字符代码检测、错误文本 | `node.py:254-331,333-410` | `buffer.rs:1-260`；测试 `tests/buffer.rs:178-260` 断言权限视图、5000/5001 边界、非 ASCII 字符计数；错误文本逐字一致 | 一致 |
| `validate_output_keys`：非 dict、缺失/None/空白、nullable/allow_empty | `validator.py:98-146` | `validator.rs:112-151`；测试 `tests/validator.rs:74-104` 断言 `"Output is not a dict, got NoneType"`、`"Missing required output key: 'missing'"` 等具体文本 | 一致 |
| `validate_no_hallucination`：仅检查字符串；超长报错 | `validator.py:148-193` | `validator.rs:153-181`；测试断言 50000 上限与代码指示词 | 一致（非对象输入见 #3） |
| `validate_schema`：`jsonschema.Draft7Validator` 全量关键字 | `validator.py:195-218` | 子集（type/enum/const/minLength/maxLength/pattern/minimum/maximum/properties/required/additionalProperties/items，`validator.rs:185-350`）；其他关键字忽略 | **不一致**：探针 `{"oneOf":[...]}` 校验 `{}` → Rust `success=true`；Python `jsonschema` → invalid |
| schema 错误文本 | `jsonschema` 消息（Python `repr`） | `value_repr` 用 JSON（`validator.rs:468-471`） | **不一致**：`minLength` 失败 → Rust `"root: \"x\" is too short"`，Python `"root: 'x' is too short"` |

### 独立复跑（探针输出）

```text
PROBE oneOf_empty success=true errors=[]        # Python jsonschema: invalid
PROBE minLength_short success=false errors=["root: \"x\" is too short"]   # Python: root: 'x' is too short
PROBE non_object_hallucination success=true     # Python: AttributeError
```

Python 对照（`jsonschema 4.25.1`）：

```text
>>> Draft7Validator({"type": "integer"}).is_valid(1.0)   # True — 与 Rust 的整值浮点判定一致
>>> Draft7Validator({"oneOf": [...]}).is_valid({})       # False — Rust 返回 success
```

## 缺陷与缺口

1. **[FAIL] JSON Schema 关键字子集静默放行。** `validate_schema` 只实现约 10 个关键字；`oneOf`/`anyOf`/`allOf`/`not`/`$ref`/`patternProperties`/`dependencies`/`if-then-else` 等被忽略，校验失败会返回 `success=true`。上游在安装 `jsonschema` 时会真正校验（参考环境已安装）。模块文档称“matching the Go reference's subset”，但 ADR-003 规定 Python 为语义源、边界行为需对等；Go 的省略不是豁免依据。探针与 Python 实跑见上。
2. **[FAIL] schema 错误文本与 `jsonschema` 不同。** Rust 用 JSON repr（双引号、`true`/`null`），Python 用 `repr`（单引号、`True`/`None`）。错误串会进入 `ValidationResult.error` 并被调用方/接口观察。
3. **[记录] 非对象输入的 `validate_no_hallucination`。** Python 直接对非 dict 调 `.items()` 抛 `AttributeError`；Rust 返回成功。属输入前置条件差异，建议明确并加测试。
4. **[需裁决] `safe_eval` 的 Parity-exempt 硬化。** 探针 `1 << 5000`：Python 返回大整数，Rust `ValueError: Shift operation exceeds safe size limit`（`eval.rs:31-32,540-565`）；重复计数上限 `1<<20`、超出 `i64` 报 `ValueError` 同理。模块文档已声明，但 `DECISIONS.md` 无对应 ADR；按 ADR-003/「变更控制」需 ADR 或显式接受，否则属行为不等。
5. **缺口（MAP 已记录）**：RT-13 的 `in_progress` 反映本 crate 仅含 DataBuffer/validator/safe_eval/ExecutionResult 原语；若 RT-13 的“输出校验全量对等”是验收项，需补齐 schema 关键字或写 ADR 限定。
6. 记录性：`nodes_with_failures`/`retry_details`/`node_visit_counts` 用有序容器（R-012），Python 为 set/dict 顺序不定；已在 `result.rs:10-18` 记录。

## 复跑命令

```sh
cd /Users/mac/hive/hive_rust
bash scripts/verify-crate.sh hive-orchestrator 300     # 机械门禁：PASS（66 tests）

cd rust
R=$(ls -t target/debug/deps/libhive_orchestrator-*.rlib | head -1)
J=$(ls -t target/debug/deps/libserde_json-*.rlib | head -1)
rustc --edition 2024 /tmp/orch_probe.rs -L dependency=target/debug/deps \
  --extern hive_orchestrator="$R" --extern serde_json="$J" -o /tmp/orch_probe && /tmp/orch_probe
rustc --edition 2024 /tmp/safe_eval_probe.rs -L dependency=target/debug/deps \
  --extern hive_orchestrator="$R" -o /tmp/safe_eval_probe && /tmp/safe_eval_probe

# Python 对照
python3 - <<'PY'
import jsonschema
print(jsonschema.Draft7Validator({"oneOf":[{"required":["a"]},{"required":["b"]}]}).is_valid({}))
PY
```

> 探针源码：`/tmp/orch_probe.rs`、`/tmp/safe_eval_probe.rs`（临时文件）。建议把 `oneOf` 放行与错误文本固化为回归测试（REG-029）。
