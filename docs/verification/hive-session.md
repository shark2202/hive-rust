# Verification: hive-session

- Date: 2026-11-30 00:26
- Verifier: 独立 verifier（Claude Code subagent，ADR-013）
- Verdict: FAIL
- Commit: 300947c（本 crate 工作树干净）

## 判据结果

| 判据 | 结果 | 证据（命令/行号/输出摘要） |
| --- | --- | --- |
| V1 构建与 lint | PASS | `bash scripts/verify-crate.sh hive-session 180` → V1a/V1b PASS |
| V2 测试 | PASS | `cargo test -p hive-session` → `running 15 tests`, `15 passed`，0.09s |
| V3 无桩 | PASS | 脚本 `PASS V3`；无 `todo!/unimplemented!` |
| V4 无 unsafe | PASS | 脚本 `PASS V4`；`lib.rs:7` `forbid(unsafe_code)` |
| V5 追踪标注 | PASS | `lib.rs:1-6` 标注 `session_manager.py`/`session.go`（但 `state.rs` 未标注真正的上游 schema，见 V8） |
| V6 行为抽检 | PASS | 见下表；测试断言具体路径/序列/字段，非 `is_ok()` |
| V7 错误路径 | **FAIL** | 无“用上游真实 `state.json` 夹具打开”的测试（G1 要求）；`read_state` 对上游形状直接报错（探针）；`checkpoint` 空 id、负 seq、路径穿越有测试 |
| V8 契约 | **FAIL** | `state.json` JSON 形状与 `framework/schemas/session_state.py` 不兼容；文件权限 0644 vs 上游 `atomic_write` 0600；`partials` 键与上游不一致 |
| V9 无自证 | PASS | 无 `assert!(true)`/空测试；无读取录制写死实现 |
| V10 清晰性 | **FAIL** | `state.rs` 的 `Progress/ResultBody/Metrics` 字段名（`current_step/total_steps/percent`、`output: String`、`iterations/tool_calls`）不对应上游 `SessionProgress/SessionResult/SessionMetrics`（`current_node/...`、`output: dict`、`decision_count/...`） |

## 抽检的行为（外部探针 /tmp/hive-probe 未改实现）

| 上游 | Rust | 测试/探针 | 结论 |
| --- | --- | --- | --- |
| `session_manager.py:35-38` `session_{YYYYmmdd_HHMMSS}_{uuid.hex[:8]}` | `store.rs:38-41` 同格式，小写 hex 前 8 位 | `generated_ids_match_pattern`（正则+segment 校验） | 一致 |
| `conversation_store.py:69-104` parts 文件名 `{seq:010d}.json`，排序读、坏文件跳过 | `conversation.rs:73-127` 同格式、同排序/跳过 | `parts_follow_highest_sequence_and_skip_corrupt` | 一致 |
| `conversation_store.py:106-118` partials 以 **seq** 为键、`read_all_partials` 恢复 | `conversation.rs:152-186` partials 以 **call_id 字符串**为键，无 `read_all_partials` | `partials_are_sanitized_and_deleted`（用 `"../call/1"`） | **不一致** |
| `session_summary.py:180-246` 重建 summary：客户端可见 parts、assistant 文本 120 字符、`last_part_seq=max(seq)` | `cold.rs:236-309` 同规则 | `summary_rebuild_uses_client_facing_parts`、`cold_list_sorts_desc_and_skips_colony_forks` | 内容一致 |
| `schemas/session_state.py:85-175` `SessionState`（`timestamps.started_at/updated_at`、`progress.current_node/...`、`result.success: bool|None`、`result.output: dict`、`metrics.decision_count/...`） | `state.rs:19-88` 另一套形状（`timestamps.created_at`、`progress.current_step/total_steps/percent`、`result.output: String`、`metrics.iterations/tool_calls`） | `serializes_lowercase_status_and_skips_empty` 只验证自身形状 | **不兼容** |
| `storage/session_store.py:88-105` 经 `utils/io.py::atomic_write`（mkstemp 0600）写 `state.json`；`session_summary.py:121` 同样 0600 | `store.rs:124-128`、`cold.rs:306-307` 等统一 `Some(0o644)` | `unix_permissions_are_applied` 只测 foundation 的显式 perm | **不一致** |

探针输出（`cd /tmp/hive-probe && cargo run -q`）：

```
MODE state.json = 644
MODE conversations/meta.json = 644
READ_UPSTREAM ERR: missing field `current_step` at line 1 column 594
```

即：用 Python `SessionState` 序列化出的合法 `state.json`，Rust `read_state` 直接反序列化失败；反过来 Rust 写出的 `state.json` 缺 `timestamps.started_at`，Python Pydantic 也会拒绝。

## 缺陷与缺口

1. **`state.json` schema 错误（阻断级）**：`state.rs` 建模的是 Go `internal/session.State`（`session.go:30-77`），不是上游 `framework/schemas/session_state.py`，也不是 Go 的正确端口 `internal/schemas/session_state.go:209-235`。后果：无法读取现有 `HIVE_HOME` 会话、无法被 dashboard/Python 消费；破坏 ADR-004 冻结的磁盘契约。修复应删除 `state.rs` 的 `Progress/ResultBody/Metrics` 字段集，按 `internal/schemas/session_state.go` 重建（含 `input_data/checkpoint_enabled/latest_checkpoint_id/active_triggers/trigger_tasks/worker_configured` 与 `memory` 别名），并加“上游夹具 round-trip”测试。已登记 REG-010。
2. **文件权限 0644（安全/契约）**：上游所有 `atomic_write` 路径创建 0600；Rust `store.rs:127,238,258`、`conversation.rs:77,134,144,156`、`cold.rs:307` 均 0644。至少 `summary.json` 含会话摘录，Go 明确写 0600（`storage/session_summary.go:269`），Rust 偏离。已登记 REG-011。
3. **partials 键不一致**：上游以 seq（`conversation_store.py:106-118`，测试 `test_node_conversation.py:965-985` 断言 `read_partial(99) is None`、按 seq 排序），Rust 以 call_id（`conversation.rs:152-186`）。且缺少 `read_all_partials`，恢复流程无法使用。Rust 实际照搬了 Go 另一套 `internal/session`（`session.go:404`），而 agent loop 用的是 `internal/storage/conversation_store.go`（seq）。
4. **会话 ID 校验过严/过宽**：`store.rs:18-20` 强制 `[a-z0-9]{8}`；上游 `uuid.uuid4().hex[:8]` 恒为 hex，但导入的旧会话（如测试夹具 `session_20260101_000000_aaaaaaaa`）符合；无问题。`list` 只接受匹配该正则的目录（`store.rs:162`），上游 `list_sessions` 可能接受其他 id；需核对。暂列观察。
5. **缺失功能**：`read_meta`/`read_cursor` 在损坏时返回默认/空 Map（`conversation.rs:139-150`），上游返回 `None`；调用方语义不同。fork/标题/报告包按 STATUS 仍待做。

## 复跑命令

```sh
cd /Users/mac/hive/hive_rust
bash scripts/verify-crate.sh hive-session 180
cd rust && cargo test -p hive-session
cd /tmp/hive-probe && cargo run -q   # 复现上游 state 读取失败与 0644
```
