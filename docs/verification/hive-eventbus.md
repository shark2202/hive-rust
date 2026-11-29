# Verification: hive-eventbus

- Date: 2026-11-30
- Verifier: independent verifier (ADR-013 / R-030–R-035)
- Verdict: PASS
- Commit: 300947c

## 判据结果

| 判据 | 结果 | 证据（命令/行号/输出摘要） |
| --- | --- | --- |
| V0 workspace metadata | PASS | `PASS V0 workspace metadata loads` |
| V1 fmt + clippy | PASS | `PASS V1a`、`PASS V1b` |
| V2 tests | PASS | `cargo test -p hive-eventbus` → `64 passed, 1s` |
| V3 无桩 | PASS | 无 `todo!`/`unimplemented!` |
| V4 无 unsafe | PASS | `lib.rs:28 #![forbid(unsafe_code)]` |
| V5 追踪标注 | PASS | `src/lib.rs:3 //! Trace: RT-01` |
| V6 Cargo 继承 | PASS | 继承 workspace |
| V7 错误路径 | PASS | handler panic 不阻塞其它 handler（`event_bus.rs:299`）；坏 JSONL 行被跳过（`history.rs:299`）；resolver panic 被 `catch_unwind`（`bus.rs:254`） |
| V8 契约 | PASS | `EventType` 77 值 + Python 名 + wire 值；`session_snapshot` 键序（`snapshot.rs`）；`events.jsonl` 磁盘形状（`to_disk_dict`） |
| V9 无自证 | PASS | 0 `assert!(true)`；断言具体 seq/顺序/字节偏移 |
| V10 清晰性 | PASS | 模块对应 bus/history/snapshot/policy/event_type/event_log |

## 抽检的行为

| 上游 | Rust | 测试 | 结论 |
| --- | --- | --- | --- |
| `_read_events_tail`（小文件前扫 deque / 大文件反向 64KB；total 换行计数，无尾换行 +1） | `history.rs::read_events_tail` / `count_events_total` | `tests/history.rs::tail_*`（含无尾换行、空行、损坏行） | 与 `reference/.../routes_sessions.py:1851` 一致 |
| `_read_events_page`（`upper=min(before,size)`、`line_starts`、`start_offset`、cursor 页 total=-1） | `history.rs::read_events_page` | `small_file_paging_*`、`first_page_is_the_tail_and_cursor_pages_report_minus_one`、`large_file_paging_crosses_threshold_in_six_pages` | 逐行对齐（无缝隙/重叠断言） |
| `EventType`（77 值）与 `to_dict`/`_event_to_disk_dict` | `event_type.rs` / `event.rs` | `event_type_extension_is_complete_and_lookupable`（77、去重、serde）、`to_dict_preserves_key_presence` | 一致（Python `class EventType` 计 77） |
| `compute_session_snapshot`（activity 仅取粘性 cell；300s 陈旧→interrupted；tool 投影） | `snapshot.rs` | `tests/snapshot.rs` 全部（互斥标志、陈旧、ring 淘汰仍存活、tool 投影） | 一致 |
| 有界 history（newest-first、`max_history=0` 保留全部） | `bus.rs::get_history` | `max_history_trims_and_zero_keeps_everything` | 一致 |

手工核对（对照 `reference/framework/server/routes_sessions.py`）：
- `truncate_large_event`：`_EVENTS_HISTORY_STRIPPED_FIELDS=["full_request"]`、`MAX_FIELD_BYTES=64KiB`、`_truncated` 标记（`history.rs:276`）与 Python`:1790` 一致。
- `tool_index` 按 execution 递增、completion 复用（`bus.rs:404`），测试 `tool_index_is_stamped_per_execution_and_shared_by_completion`。
- 并发 publish 无丢事件/重复 seq（`concurrent_publish_has_no_lost_events_or_duplicate_seqs`，200 事件、seq 1..=200）。

## 缺陷与缺口

1. 无阻断缺陷。`write_session_log` 首次写失败后 `write_broken` 静默后续（`bus.rs:627`）——为上游「一次告警」行为的等价实现，非吞错。
2. 备注：`read_events_page` 的 cursor 页 `total=-1` 与 Python 一致（跳过全文件扫描）。

## 复跑命令

```sh
cd /Users/mac/hive/hive_rust
bash scripts/verify-crate.sh hive-eventbus 300
```
