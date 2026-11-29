# Verification: hive-tools

- Date: 2026-11-30
- Verifier: independent verifier (ADR-013 / R-030–R-035)
- Verdict: PASS
- Commit: 300947c + 3 uncommitted additive tests（`builtin/{mod,read,write}.rs` 测试模块，mtime 00:13–00:14，早于机械运行）

## 判据结果

| 判据 | 结果 | 证据（命令/行号/输出摘要） |
| --- | --- | --- |
| V0 workspace metadata | PASS | `PASS V0 workspace metadata loads` |
| V1 fmt + clippy | PASS | `PASS V1a`、`PASS V1b` |
| V2 tests | PASS | `cargo test -p hive-tools` → `144 passed, 6s`（含 `tests/runtime_parity.rs`、`tests/contract_parity.rs`） |
| V3 无桩 | PASS | 无 `todo!`/`unimplemented!`；未移植能力返回上游形状错误（`builtin/mod.rs:17`） |
| V4 无 unsafe | PASS | `lib.rs:21 #![forbid(unsafe_code)]` |
| V5 追踪标注 | PASS | `src/lib.rs:3 //! Trace: RT-07` |
| V6 Cargo 继承 | PASS | 继承 workspace |
| V7 错误路径 | PASS | 未知工具建议最近名（`registry.rs:351`）；无效参数 harness 包装（`invalid_arguments_use_harness_wrapper`）；路径穿越/绝对逃逸/符号链接逃逸/NUL/空（`paths.rs` 单测）；终端超时杀进程组（`timeout_kills_the_process_group`）；写保护拒绝未读/陈旧（`write.rs`） |
| V8 契约 | PASS | `contracts/tool-definitions.json`（561 KB）name/description/required/properties 逐项对齐（`tests/contract_parity.rs`）；context 参数从模型 schema 剥离 |
| V9 无自证 | PASS | 0 `assert!(true)`；断言具体输出（行号格式、envelope 字段、排序、拒绝文案） |
| V10 清晰性 | PASS | 模块对应 registry/gating/builtin（read/write/terminal/paths/file_state）/coerce/schema/difflib |

## 抽检的行为

| 上游 | Rust | 测试 | 结论 |
| --- | --- | --- | --- |
| 沙箱路径（相对锚根、绝对仅限根内、`~` 展开、符号链接（含新文件最深存在祖先）校验、`write_safe_root` 只放宽写） | `builtin/paths.rs` | `traversal_and_absolute_escape_are_rejected`、`symlink_escape_is_rejected_for_reads_and_new_writes`、`symlinked_parent_of_a_new_file_is_checked`、`safe_write_root_widens_writes_but_not_reads` | 与 Go `builtin/paths.go` 一致 |
| `read_file`（`%6d\t` 行号、2000 行/2000 rune/50 KiB、二进制检测、目录列举、offset 越界提示） | `builtin/read.rs` | `happy_path_uses_six_wide_numbers`、`paging_reports_continuation`、`binary_files_are_rejected`、`byte_budget_truncates_with_hint` | 与 Go `builtin/read.go:192` 逐字一致 |
| `write_file`（未读/陈旧守卫文案、原子写、父目录创建、`{:,}` 千分位） | `builtin/write.rs` | `unread_existing_file_is_refused`、`read_then_external_change_is_refused`、`success_text_matches_upstream_shape` | 与 Go `builtin/write.go:60` 一致 |
| `terminal_exec`（默认 60s/上限 600s、进程组 SIGTERM→SIGKILL、每流 256 KiB、env 清洗、信封 semantic_status） | `builtin/terminal/mod.rs` + `envelope.rs` | `captures_streams_and_cwd`、`timeout_kills_the_process_group`、`output_is_truncated_per_stream`、`classify_grep_exit_one_is_ok` | 与 Go `terminal_semantics.go:71` 一致 |
| `ToolRegistry`（覆盖保位、未知工具建议、coerce 前置、上下文注入、provider 索引、harness 组幂等） | `registry.rs` | `override_keeps_original_position`、`unknown_tool_suggests_close_match`、`input_is_coerced_before_dispatch`、`identity_env_reaches_terminal_style_tools` | 与 Python `tool_registry.py` 一致 |
| `get_close_matches`（SequenceMatcher.ratio、cutoff 0.6） | `difflib.rs` | `close_tool_name_is_suggested`、`non_ascii_names_are_compared_by_char` | 与 Go `difflib.go` 一致 |
| 参数宽松强制（integer/number/boolean/string/array/object、union、NaN/Inf 拒绝） | `coerce.rs` | `string_to_integer`、`fractional_string_is_not_an_integer`、`nan_and_inf_are_rejected` | 与 Go `coerce.go:81` 一致 |

手工核对（对照 Python `reference` 与 Go）：
- `format_read_output` 的 `(Showing lines X-Y of Z. Truncated by byte budget. Use offset=N to continue reading.)` 文案与 Go 完全一致（`read.go:237`）。
- 破坏性命令告警（`git reset --hard`、`rm -rf`、`git clean -fd` 等）顺序与文案（`envelope.rs:227`），`git clean -nd` 不告警。
- 契约测试对每个内置工具（read_file/write_file/terminal_exec）名字、描述、required、非 context 属性逐项 `assert_eq`（`contract_parity.rs:43`），防漂移。

## 缺陷与缺口

1. 无阻断缺陷。
2. 备注（范围裁剪，已文档化，非判据失分）：`terminal_exec` 未实现 Go-only P1 的「后台自动提升 / `output_handle` 溢出 / PTY-job 家族 / `shell=false` 直执行」；`timeout_sec=0` 使用 60s 默认而非上游「无限需提升」（`builtin/terminal/mod.rs:16` 明确标注）。缺失能力返回上游形状错误，不伪造成功（R-021）。
3. 备注：`file_state` 内容摘要用 FNV-1a 64 替代 SHA-256（`file_state.rs:12` Parity-exempt），拒绝未读/变更、接受同字节重写的可观察契约不变。
4. 备注：`difflib` 同分 tie 用名字排序以确定性（R-012），Python 用原序稳定排序——仅影响同分多候选的建议名。

## 复跑命令

```sh
cd /Users/mac/hive/hive_rust
bash scripts/verify-crate.sh hive-tools 300
```
