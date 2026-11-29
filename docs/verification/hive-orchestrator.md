# Verification: hive-orchestrator

- Date: 2026-11-30（首轮 FAIL `7f1689d` → 复审 `f49cc36`）
- Verifier: independent-verifier（ADR-013 / R-030–R-035；默认 FAIL）
- Verdict: **PASS**
- Commit: `f49cc36`（复核时仓库 HEAD `241ab3c`；`f49cc36..HEAD` 未改动本 crate）
- Upstream: `framework/orchestrator/`（`node.py::DataBuffer`、`validator.py::OutputValidator`、`safe_eval.py`、`orchestrator.py::ExecutionResult`）
- Reference: 会话备份中的 `internal/orchestrator` Go 端口（结构/oracle；Python 仍为语义源）
- MAP: RT-13（`in_progress`）

## 判据结果

| 判据 | 结果 | 证据（命令/行号/输出摘要） |
| --- | --- | --- |
| V1 构建与 lint | PASS | `scripts/verify-crate.sh hive-orchestrator 300`（01:44）：V1a/V1b PASS |
| V2 测试 | PASS | 同上：`72 passed, 1s`（首轮 66） |
| V3 无桩 | PASS | 脚本 V3 PASS；无 `todo!`/`unimplemented!` |
| V4 无 unsafe | PASS | 脚本 V4 PASS；`#![forbid(unsafe_code)]` |
| V5 追踪标注 | PASS | `src/lib.rs`：`Trace: RT-13` + 上游/Go/契约说明 |
| V6 行为抽检 | PASS | 30 例 JSON Schema 与 Python `jsonschema.Draft7Validator` 对照：28 例 success+错误串逐字相同；2 例为显式记录的偏差（见「记录性」）；`safe_eval` 9 条越权表达式仍全部拒绝 |
| V7 错误路径 | PASS | `safe_eval` 错误类型/文本与 Python 相同；schema 错误 → `ValidationResult.errors`；非对象 `validate_no_hallucination` 返回失败结果，消息与 Python `AttributeError` 相同（R-011 异常→Result 映射）；未知关键字/远程 `$ref` 返回显式错误而非放行 |
| V8 契约 | PASS | Draft7 关键字集与 `jsonschema` 语义对齐（数组/对象/数字/字符串/组合器/条件/布尔 schema/本地 `$ref`）；`safe_eval` 资源上限由 ADR-015 接受 |
| V9 无自证 | PASS | 30 例用 Python `jsonschema 4.25.1` 独立生成期望；`safe_eval` 用 Python 参考模块逐条对照；无录制写死 |
| V10 清晰性 | PASS | 命名与模块划分清晰；偏差在 `validator.rs:1-41` 明确列出 |

## 首轮 FAIL 的修复复核

| 首轮缺陷 | 修复 | 独立复核证据 |
| --- | --- | --- |
| `validate_schema` 忽略未实现关键字（`oneOf` 等）并返回 `success=true`（REG-029） | `validator.rs` 实现 Draft7 关键字集：`$ref`（本地 JSON Pointer）、`allOf/anyOf/oneOf/not`、`if/then/else`、布尔 schema、`multipleOf`/`exclusive*`、`uniqueItems`/`contains`、`patternProperties`/`dependencies`/`propertyNames`、`additionalProperties` schema、`additionalItems` 等 | 30 例对照见下；`oneOf` 空对象、`anyOf`、`allOf`、`not`、`if/then/else`、`False` schema、`$ref` 等全部与 Python 同为 invalid；测试 `schema_combinators_and_references`、`schema_object_array_number_keywords`、`schema_conditionals_and_boolean_schemas`（`tests/validator.rs:342,409,539`） |
| schema 错误文本用 JSON repr（`"x"`/`true`） | 改为 Python `repr`（`'x'`/`True`/`None`） | 30 例中 28 例 `error` 串与 Python 完全相同，如 `root: 'x' is too short`、`root: True is not of type 'string'`、`root: {'a': 1, 'b': 2} is valid under each of ...`（仅多解排序差异，见记录性 #2）、`root: 'b' is a dependency of 'a'`、`root: Additional items are not allowed (2 was unexpected)` |
| 非对象 `validate_no_hallucination` 静默成功 | 返回失败结果，消息 `'<python类型>' object has no attribute 'items'` | 测试 `validate_no_hallucination_non_object`（`tests/validator.rs:285-303`）覆盖 `None/int/float/str/list/bool`；Python 实测抛 `AttributeError` 同文本 |
| `safe_eval` 资源上限差异无 ADR | 新增 **ADR-015**（`DECISIONS.md:318-337`）接受上限 | `1 << 5000` → Rust `ValueError: Shift operation exceeds safe size limit`（Python 返回大整数）；`2 ** 1001` 文本仍与 Python 相同；ADR 明确记录 |

### 30 例独立对照（Python `jsonschema 4.25.1` vs Rust 探针）

```sh
python3 /tmp/py_validator_cases.py          # 生成 /tmp/validator_cases.json + 打印期望
# Rust:
R=$(ls -t target/debug/deps/libhive_orchestrator-*.rlib | head -1)
J=$(ls -t target/debug/deps/libserde_json-*.rlib | head -1)
rustc --edition 2024 /tmp/validator_probe.rs -L dependency=target/debug/deps \
  --extern hive_orchestrator="$R" --extern serde_json="$J" -o /tmp/validator_probe
/tmp/validator_probe
```

覆盖：`oneOf`(0/2 解)、`anyOf`、`allOf`、`not`、`if/then/else`、`False`/`True` schema、`minLength`、integer vs `1.0`、`enum`/`const` 的 bool-vs-int、`multipleOf`、`exclusiveMaximum`、`uniqueItems`、`contains`、`patternProperties`、`dependencies`、`propertyNames`、本地 `$ref`、`additionalProperties` schema、tuple `items`+`additionalItems`、`minItems`、`maxProperties`、`format`（Draft7 默认不校验）、多条 `required`、type 数组。

结果：**28/30 的 success 与 error 串逐字相同**；差异仅：
- #21 `{"unknownKeyword": true}`：Python 忽略 → valid；Rust 报 `unsupported schema keyword 'unknownKeyword'`（显式 fail-closed，见记录性 #1）。
- #01 `oneOf` 多解消息中有效子 schema 的列举顺序：Rust 排序（`{'required': ['a']}, {'required': ['b']}`），`jsonschema` 为其内部顺序（`{'required': ['b']}, {'required': ['a']}`）；集合内容相同且 Rust 确定性更强（R-012）。

## 抽检的行为（首轮通过项，复跑仍成立）

| 上游行为 | 上游证据 | Rust 现状 | 结论 |
| --- | --- | --- | --- |
| `safe_eval` 私有属性/非白名单名字拒绝 | `safe_eval.py:232-249,288-321` | `eval.rs:202-286`；探针 `x.__class__`、`s.split('b').__class__`、`[1,2][0].__class__` → `ValueError`；`open`/`__import__`/`getattr` → `NameError` | 一致 |
| `_safe_pow` / 超时 / 错误文本 | `safe_eval.py:13-83` | `eval.rs:35-120,485-540`；`tests.rs` 断言 `Power exponent exceeds safe limit (1000)`、`TimeoutError` 含 `1ms` | 一致 |
| `DataBuffer` 权限、5000 字符代码筛选、错误文本 | `node.py:254-410` | `buffer.rs`；`tests/buffer.rs:178-260` 断言权限视图/5000-5001 边界/非 ASCII 字符计数 | 一致 |
| `ExecutionResult` 聚合与 quality（clean/degraded/failed） | `orchestrator.py:52-84,1680-1733` | `result.rs`；`tests/result.rs` 16 个测试断言具体输出/错误合并/terminal 回退 | 一致（有序容器为 R-012 记录差异） |

## 缺陷与缺口

无阻断项。记录性差异（已在 `validator.rs:1-41` 或 ADR 记录）：

1. **未知 schema 关键字 fail-closed**：Python `jsonschema` 忽略未知注解，Rust 报 `unsupported schema keyword '...'`（`validator.rs:349-356`，测试 `schema_unknown_keyword_is_error`）。这是比上游更严格的显式选择，模块文档注明“the verifier's requirement; upstream ignores unknown annotations”。若上游/用户的 schema 使用自定义注解（如 OpenAPI `nullable`、`x-*`），Rust 会判失败而 Python 通过；需产品确认是否接受。所有 Draft7 标准关键字均已实现并在允许列表。
2. **`oneOf` 多解错误串的子 schema 顺序**：Rust 排序，`jsonschema` 使用内部顺序；内容一致。若要求错误串逐字节对等，可按 `jsonschema` 的 context 顺序复刻（其顺序并非输入顺序）。
3. **非对象 `validate_no_hallucination`**：Python 抛 `AttributeError`，Rust 返回失败 `ValidationResult`（同文本），符合 R-011 的异常→Result 约定；调用方需检查 `success` 而非依赖 panic。
4. **`$ref`** 仅支持本地 JSON Pointer；远程/循环引用、未知 type、非法正则返回 `ValidationResult` 错误（Python 抛异常/`SchemaError`）。已在模块文档记录。
5. **`safe_eval` 资源上限**（移位/重复/i64 溢出）与上游不同，已由 **ADR-015** 接受。
6. 记录性：`nodes_with_failures`/`retry_details`/`node_visit_counts` 用有序容器（R-012）。

## 结论

首轮两项 FAIL（schema 关键字放行、错误文本）已修复；30 例独立对照 28 例逐字一致，剩余 2 项为显式记录的选择；机械门禁 72 tests 全绿。**Verdict: PASS**。
