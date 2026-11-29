# Verification: hive-memory

- Date: 2026-11-30
- Verifier: independent verifier (ADR-013 / R-030–R-035)
- Verdict: PASS
- Commit: 300947c

## 判据结果

| 判据 | 结果 | 证据（命令/行号/输出摘要） |
| --- | --- | --- |
| V0 workspace metadata | PASS | `PASS V0 workspace metadata loads` |
| V1 fmt + clippy | PASS | `PASS V1a`、`PASS V1b` |
| V2 tests | PASS | `cargo test -p hive-memory` → `71 passed, 1s` |
| V3 无桩 | PASS | 无 `todo!`/`unimplemented!` |
| V4 无 unsafe | PASS | `lib.rs:14 #![forbid(unsafe_code)]` |
| V5 追踪标注 | PASS | `src/lib.rs:3 //! Trace: DATA-08` |
| V6 Cargo 继承 | PASS | 继承 workspace |
| V7 错误路径 | PASS | `MemoryError::{OwnerWritten,TooLarge,NoChange,InvalidPath}`（`lib.rs:23`）；测试 `she_cannot_overwrite_or_retire_what_the_owner_wrote`、`content_over_the_byte_limit_is_refused`、`restore_reports_a_change_that_does_not_exist` |
| V8 契约 | PASS | 记忆文件 frontmatter、`log.jsonl` Python `json.dumps` 间距、`search_messages`/`search_timeline` 工具信封 |
| V9 无自证 | PASS | 0 `assert!(true)`；断言具体排序、字段、错误码 |
| V10 清晰性 | PASS | 模块对应 memory/log/recall/search/timeline/reflection |

## 抽检的行为

| 上游 | Rust | 测试 | 结论 |
| --- | --- | --- | --- |
| `search_messages`（最近会话优先、同会话序号升序；total/max_matches/context/role） | `search.rs::search_messages` | `search_orders_recent_sessions_and_offsets_matches`（断言 matches[0..2] 会话与顺序） | 与 Go `search.go:625` sort.SliceStable 一致 |
| `search_timeline`（大小写不敏感、kind/日期过滤、order 排序、truncated） | `search.rs::search_timeline` | `timeline_search_filters_kind_dates_and_is_case_insensitive`（断言 when/顺序/truncated） | 与 Go `search_timeline.go:143` 字典序 cmp 一致 |
| `parse_frontmatter`/`scan_memory_files`/`slugify`/`build_memory_document`/`format_memory_manifest` | `memory.rs` | 与 `reference/.../queen_memory_v2.py:66..214` 逐函数核对；`frontmatter_is_lenient_*`、`scan_sorts_newest_first_*`、`document_and_manifest_match_*` | 一致 |
| `memory_log.write/retire/restore`（owner 守卫、learned 保留、confirmed 推进、log 前置/后置） | `log.rs` | `a_rewrite_keeps_learned_and_moves_confirmed`、`tidying_a_file_does_not_confirm_it_again`、`retire_and_restore_round_trip` | 与 `memory_log.py` 一致 |
| `select_memories`（profile 固定、别名归一、去重、上限） | `recall.rs::select_memories` | `selection_dedupes_aliases_and_profiles_fill_the_rest` | 与 `recall_selector.py` 一致 |

手工核对（对照 Python 与 Go）：
- `search_session_messages` 按写序编号，`client_output_delta` 同 turn 快照「后写覆盖」`），只记最后一个（`search.rs:448`），测试 `session_messages_keep_user_assistant_tool_order_and_last_snapshot`（断言 0..4 序号与角色）。
- 矢量搜索排序：`hits.sort_by` 按 `started_at` 降序再 `ordinal` 升序（`search.rs:678`）。
- 非 ASCII：`narrow_and_turn_context_trim_around_the_match_with_non_ascii` 断言按字符裁剪。

## 缺陷与缺口

1. 无阻断缺陷。`format_relative_age` 用 `confirmed`（缺失回退 mtime），测试锁定 9 天/6 天/≤2 天不显示。
2. 备注：`file_state`/digest 等实现用 FNV-1a 替代 SHA-256（`file_state.rs` 注释，Parity-exempt，内部细节，不改可观察契约）。

## 复跑命令

```sh
cd /Users/mac/hive/hive_rust
bash scripts/verify-crate.sh hive-memory 300
```
