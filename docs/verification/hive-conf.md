# Verification: hive-conf

- Date: 2026-11-30 00:22
- Verifier: 独立 verifier（Claude Code subagent，ADR-013）
- Verdict: FAIL
- Commit: 300947c（本 crate 工作树干净）

## 判据结果

| 判据 | 结果 | 证据（命令/行号/输出摘要） |
| --- | --- | --- |
| V1 构建与 lint | PASS | `bash scripts/verify-crate.sh hive-conf 180` → V1a/V1b PASS |
| V2 测试 | PASS | `cargo test -p hive-conf` → `running 15 tests`, `15 passed`，0s |
| V3 无桩 | PASS | 脚本 `PASS V3`；grep `todo!/unimplemented!` 无匹配 |
| V4 无 unsafe | PASS | 脚本 `PASS V4`；`lib.rs:10` `forbid(unsafe_code)` |
| V5 追踪标注 | PASS | `lib.rs:1-8` 标注 `framework/config.py::*` 与 `go_hive/internal/hiveconf` |
| V6 行为抽检 | **FAIL** | `memory_reflection.every_turns: 2.0` 应为默认 6（Python 与 Go 都拒绝整值 float），Rust 采 2；测试未覆盖该边界 |
| V7 错误路径 | PASS | 上游 readers 不抛错而是回退默认；“缺文件/坏 JSON/非对象 → `{}`”有测试（`missing_or_bad_json_reads_as_empty`） |
| V8 契约 | **FAIL** | `get_max_tool_result_chars` 与 Python 语义不符；`worker_max_context_tokens` 的 model-catalog 回退缺失（已注明 RT-02）；详见下表与缺陷 1 |
| V9 无自证 | PASS | 无 `assert!(true)`/空测试；每个用例断言具体数值 |
| V10 清晰性 | FAIL（轻） | `lib.rs:47-49` 注释称 “Python's numeric-reading rule”，但该规则只适用于部分 reader；`memory.rs` 复用 `json_int` 导致过宽 |

## 抽检的行为（`cargo run` 外部探针 /tmp/hive-probe，未改实现）

| 上游 | Rust | 测试/探针 | 结论 |
| --- | --- | --- | --- |
| `config.py:217-230` 缺文件/坏 JSON → `{}`；`encoding="utf-8-sig"` 去 BOM | `load()`（`lib.rs:28-37`）读文件、strip UTF-8 BOM、非对象→空 | `missing_or_bad_json_reads_as_empty`、`bom_is_stripped_and_sections_read` | 一致 |
| `config.py:1034-1068` `positive()`：仅 `isinstance(value,int) and not bool and >=1`；`2.0` 回退 6 | `memory.rs:34-41` `positive_int` 用 `json_int`，接受整值 float 与布尔 | **无测试**；探针输出 `REFLECTION every_turns=2 long_every=2`（Python/Go 期望 6/4） | **不一致（缺陷）** |
| `config.py:1073-1100` recall：env 合法模式优先，`wait_seconds` 接受 int/float 且 >0 | `memory.rs:77-99` 同序、同类型规则 | `recall_config_validates_mode_and_wait` | 一致 |
| `config.py:1523-1553` retention：字段 exact-type 覆盖 + env 覆盖（int 解析失败忽略） | `retention.rs:68-143` `is_i64/is_u64`、env 数字解析 | `config_values_require_exact_types`、`defaults_match_upstream` | 一致（`int("1_0")` 这类 Python 下划线形式未支持，见缺口 3） |
| `config.py:708-717` `get_max_tool_result_chars`：`return loop[key]` 原值 | `lib.rs:301-309` 经 `numeric_config_int` 强制转 int，非法回退 | `max_tool_result_chars_accepts_numeric_strings` 锁定 `"4096"→4096`、`4096.5→fallback` | **不一致（与 Go 相同，但非 Python）** |
| `config.py:556-578` worker context：worker 显式 → 模型目录 → llm 显式 → fallback | `lib.rs:319-331` 仅显式两段，目录回退缺失（注释承认） | `worker_context_prefers_worker_section_then_llm` | 部分（RT-02 前可接受，需保留缺口） |

## 缺陷与缺口

1. **memory_reflection 接受整值 float（真缺陷）**：Python `config.py:1040-1048` 与 Go `internal/server/chat_memory_wiring.go:333-347`（`strictJSONInteger`，注释明确 `2.0` 回退）都拒绝 `2.0`；Rust `memory.rs:34-41` 经 `json_int`（`lib.rs:50-68`）接受。探针复现：
   `{"memory_reflection":{"every_turns":2.0,"long_every":2.0}}` → Rust `2/2`，Python/Go `6/4`。已登记 REG-012。
2. **`max_tool_result_chars` 与 Python 不一致**：Python 返回原值（字符串/浮点/布尔原样，`config.py:715-716`），Rust 强制转 int 或回退（探针：`4096.5→30000`、`"4096"→4096`）。Go `hiveconf.go:103-140` 有意做同样强制并写测试，注释声称 “Python hands it to an int field”，但 Python 的 `LoopConfig` 是 dataclass（`internals/types.py:148`），不做校验。需 ADR 决定：保留 Go 的健壮化并记录差异，或按 Python 原值。已登记 REG-014。
3. **未覆盖的 Python 数字形式**：`retention` env 覆盖用 `numeric_env_int`（`lib.rs:82-97`），不接受 Python `int()` 允许的数字间下划线（`int("1_0")==10`）；`max_tool_result_chars` 的字符串分支同样拒绝 `"1_0"`（Go 的 `strconv.Atoi` 也拒绝，但与 Python 不同）。
4. **catalog 回退缺失**：`worker_max_tokens`/`worker_max_context_tokens` 尚未接入模型目录（`lib.rs:152,311-318` 注释），当前只覆盖显式 token 路径；在 RT-02 完成前不能声称 `get_worker_max_*` 全等。

## 复跑命令

```sh
cd /Users/mac/hive/hive_rust
bash scripts/verify-crate.sh hive-conf 180
cd rust && cargo test -p hive-conf
# 外部复现（未改实现）：
cd /tmp/hive-probe && cargo run -q
```
