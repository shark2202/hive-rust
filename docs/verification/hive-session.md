# Verification: hive-session（复验）

- Date: 2026-11-30 00:44
- Verifier: 独立 verifier（Claude Code subagent，ADR-013）
- Verdict: PASS
- Commit: c486b21（干净 `git archive HEAD` 检出；REG-026 已修复）

## 判据结果

| 判据 | 结果 | 证据（命令/行号/输出摘要） |
| --- | --- | --- |
| V1 构建与 lint | PASS | `bash scripts/verify-crate.sh hive-session 180` → V1a/V1b PASS |
| V2 测试 | PASS | `cargo test -p hive-session` → `running 19 tests`, `19 passed`，1s |
| V3 无桩 | PASS | 脚本 `PASS V3`；无 `todo!/unimplemented!` |
| V4 无 unsafe | PASS | 脚本 `PASS V4`；`lib.rs:7` `forbid(unsafe_code)` |
| V5 追踪标注 | PASS | `lib.rs:1-6`；`state.rs:1-5` 明确 `framework/schemas/session_state.py` 为权威上游，并注明不采用 `internal/session/session.go` |
| V6 行为抽检 | PASS | 上轮 FAIL 的三项均修复并由测试/探针复证；见下表 |
| V7 错误路径 | PASS | `upstream_fixture_round_trips`（`state.rs:326-393`）证明上游 state 可读；`read_partial(99)→None`；`delete_partial` NotFound→Ok；路径穿越拒绝 |
| V8 契约 | PASS（残余边缘见下） | `state.json` 形状、0600 权限、seq partials、`read_meta`/`read_cursor` 的 `Option` 语义均与上游对齐 |
| V9 无自证 | PASS | 无 `assert!(true)`/空测试；夹具是上游形状的独立 JSON，不是读取录制实现 |
| V10 清晰性 | PASS | `SessionTimestamps/SessionProgress/SessionResult/SessionMetrics` 字段名与上游一一对应 |

## 复验的修复（对照上轮 FAIL）

| 上轮缺陷 | 修复证据 | 独立探针（`cd /tmp/hive-probe && cargo run -q`） |
| --- | --- | --- |
| `state.json` schema 不兼容（`missing field current_step`） | `state.rs:25-178` 按 `framework/schemas/session_state.py` 重建；`state.rs:326-393` 上游夹具 round-trip；`state.rs:395-404` `memory` 别名 | `READ_UPSTREAM ok status=Paused current_node=Some("n1") data=Some(1) resumable=true extra=Some(1000)` |
| 文件 0644（上游 `atomic_write` 0600） | `store.rs:102,213,233`、`conversation.rs:80,134,144,164`、`cold.rs:307` 全部 `Some(0o600)`；测试 `state_file_is_private`、`conversation_files_are_private` | `MODE state.json=600`、`meta.json=600`、parts=600、partials=600 |
| partials 以 call_id 为键、缺 `read_all_partials` | `conversation.rs:157-212` 改为 seq 键（`{seq:010}.json`）、新增 `read_all_partials`；测试 `partials_are_keyed_by_seq_and_restored_in_order` | `PARTIALS count=1 seq=Number(3) missing99=None` |
| `read_meta`/`read_cursor` 返回空 Map/默认值 | `conversation.rs:139-154` 改为 `SessionResult<Option<...>>`，与上游 `None` 语义一致 | `META Some? true`、`CURSOR None? true` |

## 抽检的行为

| 上游 | Rust | 测试 | 结论 |
| --- | --- | --- | --- |
| `schemas/session_state.py:85-175` 全字段（含 `input_data/checkpoint_enabled/latest_checkpoint_id/active_triggers/trigger_tasks/worker_configured`、`memory` 别名、计算字段） | `state.rs:128-178` + `extra` flatten | `upstream_fixture_round_trips`（含 `duration_ms`/`is_resumable` 计算字段保留）、`memory_alias_is_accepted` | 一致 |
| `storage/session_store.py:88-105` `atomic_write` 0600 | 所有写入 `Some(0o600)` | `state_file_is_private`（`store.rs:295-320`）、`conversation_files_are_private`（`conversation.rs:296-311`）、`cold.rs:307` | 一致 |
| `conversation_store.py:106-118` partials 按 seq、`read_all_partials` 排序、缺失→`None` | `conversation.rs:157-212` | `partials_are_keyed_by_seq_and_restored_in_order` | 一致 |
| `session_manager.py:35-38` id 形状；`conversation_store.py:76-104` parts `{seq:010}.json` | `store.rs:40-46`、`conversation.rs:73-127` | `generated_ids_match_pattern`、`parts_follow_highest_sequence_and_skip_corrupt` | 一致 |
| `session_summary.py:180-246` summary 重建与 0600 | `cold.rs:236-309` | `summary_rebuild_uses_client_facing_parts`、`cold_list_sorts_desc_and_skips_colony_forks` | 一致 |

## 缺陷与缺口（残余，不阻断本轮）

1. **`data_buffer` 与 `memory` 同时出现**：Rust `#[serde(alias="memory")]` 报 `duplicate field data_buffer`；Python Pydantic `AliasChoices` 接受并保留 `data_buffer`、把 `memory` 放入 extra。探针已复现（`BOTH ERR: duplicate field data_buffer`；Python `accepted {'a':1} {'memory':{'b':2}}`）。上游自身只写 `data_buffer`，故不影响上游产物；已由另一位 verifier 登记为 REG-018，建议加 both-present 自定义反序列化。
2. `SessionState::validate` 额外要求 `started_at`/`updated_at` 非空字符串；Python Pydantic 只要求字段存在。属更严格校验，空字符串输入（非上游产物）会被拒。
3. `list` 仍只接受匹配 `session_...` 正则的目录；上游 `list_sessions` 是否列其它命名目录需后续对照（当前无上游夹具证据）。
4. 工作树中 `hive-cli` 有其它 agent 的未提交 WIP（`cred.rs` 等），与本 crate 无关；本报告基于 commit da6332f（验证明细见交付阻断 REG-026）。

## 复跑命令

```sh
cd /Users/mac/hive/hive_rust
bash scripts/verify-crate.sh hive-session 180
cd rust && cargo test -p hive-session
cd /tmp/hive-probe && cargo run -q   # 上游 state 读取、0600、seq partials、both-alias 边缘
```
