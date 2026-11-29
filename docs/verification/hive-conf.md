# Verification: hive-conf（复验）

- Date: 2026-11-30 00:44
- Verifier: 独立 verifier（Claude Code subagent，ADR-013）
- Verdict: PASS
- Commit: c486b21（干净 `git archive HEAD` 检出；REG-026 已修复，hive-mcp 已提交）

## 判据结果

| 判据 | 结果 | 证据（命令/行号/输出摘要） |
| --- | --- | --- |
| V1 构建与 lint | PASS | `bash scripts/verify-crate.sh hive-conf 180` → V1a/V1b PASS |
| V2 测试 | PASS | 同命令 → `running 15 tests`, `15 passed`，1s |
| V3 无桩 | PASS | 脚本 `PASS V3`；grep `todo!/unimplemented!` 无匹配 |
| V4 无 unsafe | PASS | 脚本 `PASS V4`；`lib.rs:10` `forbid(unsafe_code)` |
| V5 追踪标注 | PASS | `lib.rs:1-8` 标注 `framework/config.py::*` 与 `go_hive/internal/hiveconf` |
| V6 行为抽检 | PASS | 上轮 FAIL 的 `memory_reflection 2.0` 已修复且有反例测试；`max_tool_result_chars_raw` 断言 Python 原值；见下表 |
| V7 错误路径 | PASS | readers 不抛错而回退默认；缺文件/坏 JSON/非对象 → `{}` 有测试 |
| V8 契约 | PASS（残余缺口见下） | raw reader、整型 helper、retention、recall 均有对应点；catalog 回退仍明确留给 RT-02 |
| V9 无自证 | PASS | 无 `assert!(true)`/空测试；断言具体数值/Value |
| V10 清晰性 | PASS | 命名对应 GLOSSARY；raw/int 两个入口的语义在 doc 注释中区分 |

## 复验的修复（对照上轮 FAIL）

| 上轮缺陷 | 修复证据 | 独立探针 |
| --- | --- | --- |
| `memory_reflection.every_turns: 2.0` 取 2（Python/Go 回退 6） | `memory.rs:34-41` 只接受 `Value::Number::as_i64`（整值 float 不是 i64）；`memory.rs:134-141` 新增 2.0/3.0 → 默认值测试 | `{"every_turns":2.0,"long_every":3.0}` → `REFLECTION every_turns=6 long_every=4` |
| `max_tool_result_chars` 强制转换、无 Python 原值入口 | `lib.rs:298-325` 新增 `max_tool_result_chars_raw`（原值）；整型 helper 只接受 JSON int/bool；`lib.rs:398-426` 测试同时断言 raw 与 int | `4096.5` → `raw=Some(4096.5) int=30000` |

## 抽检的行为

| 上游 | Rust | 测试 | 结论 |
| --- | --- | --- | --- |
| `config.py:1040-1048` positive：仅 int、非 bool、≥1；`2.0` 回退 | `memory.rs:34-41` | `reflection_uses_defaults_for_missing_and_invalid`（含 2.0/3.0 反例） | 一致 |
| `config.py:708-717` 返回 `loop[key]` 原值 | `max_tool_result_chars_raw`（`lib.rs:301-303`） | `max_tool_result_chars_matches_python_raw_value`（9 组值逐一断言 raw） | 一致 |
| `config.py:217-230` 缺文件/坏 JSON → `{}`、UTF-8 BOM | `load()`（`lib.rs:28-37`） | `missing_or_bad_json_reads_as_empty`、`bom_is_stripped_and_sections_read` | 一致 |
| `config.py:1073-1100` recall env/类型规则 | `memory.rs:77-99` | `recall_config_validates_mode_and_wait` | 一致 |
| `config.py:1523-1553` retention exact-type + env | `retention.rs:68-143` | `config_values_require_exact_types`、`defaults_match_upstream` | 一致 |

## 缺陷与缺口（不阻断本轮）

1. `worker_max_tokens` / `worker_max_context_tokens` 的 model-catalog 回退仍未接入（`lib.rs:152,330-345` 注释明确留给 RT-02）。在 RT-02 前不能声称与 `get_worker_max_*` 全等。
2. Python `int()` 允许数字间下划线（`int("1_0")==10`），`numeric_env_int`/retention env 不接受；属边缘输入，建议随 RT 相关 reader 统一。
3. `section()` 对非对象 section 返回 `None`（Python 返回该值，随后调用方 `.get` 会抛 `AttributeError`）；属错误输入路径，当前更健壮。

## 复跑命令

```sh
cd /Users/mac/hive/hive_rust
bash scripts/verify-crate.sh hive-conf 180
cd rust && cargo test -p hive-conf
cd /tmp/hive-probe && cargo run -q   # 探针：REFLECTION 6/4；MAX_TRC raw=4096.5 int=30000
```
