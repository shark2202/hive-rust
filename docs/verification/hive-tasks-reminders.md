# Verification: hive-tasks-reminders（GAP-01）

- Date: 2026-11-30
- Verifier: independent verifier (ADR-013 / R-030–R-035)
- Verdict: **PASS**
- Commit: `d5b21f7`（working tree；`rust/crates/hive-tasks/src/reminders.rs` 与 `lib.rs` 未提交）

## 范围

GAP-01：把上游 `/Users/mac/hive/core/framework/tasks/reminders.py`（604 行）移植为
`rust/crates/hive-tasks/src/reminders.rs`（2187 行，含 62 个测试）并在 `lib.rs` 接线。
对照物还包括上游 `core/framework/tasks/tests/test_reminders.py`（754 行）。
快照：`reminders.rs` sha256 `62d88ac7b8ac…`、`lib.rs` mtime 22:48:18。

## 判据结果

| 判据 | 结果 | 证据（命令 / 输出摘要） |
| --- | --- | --- |
| V1 构建与 lint | PASS | `cargo fmt --all --check` exit 0；`cargo clippy -p hive-tasks --all-targets -- -D warnings` exit 0 |
| V2 测试 | PASS | `cargo test -p hive-tasks` → **142 passed**（80 既有 + 62 新增），0 failed、0 ignored；`cargo test --workspace` → **2964 passed** |
| V3 无桩 | PASS | `grep -rn "todo!\|unimplemented!" src` → 无匹配 |
| V4 无 unsafe | PASS | 仅 `lib.rs:1 #![forbid(unsafe_code)]`（`scoping.rs:163` 为注释提及，非 unsafe 块） |
| V5 追踪标注 | PASS | `reminders.rs:3-4`：`Trace: GAP-01 / RT-05. Upstream: framework/tasks/reminders.py`，并给出 Go 参考 `go_hive/.../reminders.go` |
| V6 行为对等 | PASS | 直接执行上游函数与 Rust 黄金值逐项一致（见下节） |
| V7 错误路径 | PASS | `load_reminder_state` 对缺失/损坏 JSON/非对象返回 `None`；`state_path("")` 返回 `session_id must be a non-empty string`；`render_for_session("")` 返回 `None` |
| V8 契约 | PASS | `reminder_state.json` 字段名/顺序/默认/`null`/无尾换行/`0o600` 与上游逐字节一致；5 个 ReminderPoint；MAP GAP-01 文本真实 |
| V9 无自证 | PASS | 无 `assert!(true)`/空测试/`#[ignore]`；断言黄金值（SHA-1、JSON、逐字文案） |

## 抽检的行为（上游直接执行 vs Rust）

为取得运行证据，本次直接导入并执行上游 `framework.tasks.reminders`（`PYTHONPATH=/Users/mac/hive/core`），与 Rust 测试常量逐值比对：

| 上游行为（实测） | Rust | 测试 | 结论 |
| --- | --- | --- | --- |
| `fingerprint_tasks([])` → `da39a3ee5e6b` | `fingerprint_tasks(&[])` | `fingerprint_empty_and_known_value` 断言 `da39a3ee5e6b` | 一致 |
| `sha1("1:pending:a")[:12]` → `d791d436eaa7`（标准 hashlib 复核） | 同 | `fingerprint_empty_and_known_value` | 一致 |
| `sha1("7:in_progress:数据库迁移 🚀")[:12]` → `7051957d2db0` | 同 | `fingerprint_hashes_non_ascii_as_utf8` | 一致（UTF-8） |
| 按 id 排序后 `sha1("1:in_progress:a\n2:pending:b")[:12]` → `f743f12464dd` | `fingerprint_tasks` 排序拼接 | `fingerprint_changes_on_status_and_rename_and_sorts_by_id` | 一致 |
| `ReminderState().to_dict()` + `json.dumps(indent=2)` → 8 字段、`last_snapshot_fingerprint: null`、无尾换行 | `serde_json::to_vec_pretty(state)` | `reminder_state_json_golden` 断言同一字符串 | 一致 |
| 文件权限：上游 `tempfile.mkstemp`（默认 `0o600`）+ `replace` | `atomicfs::write_file(..., Some(0o600))` | `reminder_state_file_matches_upstream_format` 断言 `mode & 0o777 == 0o600` | 一致 |
| `is_task_turn`：`task_create`/`task_update` true；`task_list`/`task_get` false | 同 | `is_task_turn_only_counts_mutating_tools` | 一致 |
| `drift_trigger`：warm-up → cooldown（含 soft-cap back-off）→ `too_many_completed` 优先 → `untracked` → `all_done`（`turns_since_task_op>=1`）→ `stale` | `ReminderState::drift_trigger` 同顺序 | `drift_respects_warmup`、`drift_respects_cooldown`、`soft_cap_backs_off_instead_of_silencing`、`too_many_completed_takes_priority_*`、`all_done_not_on_the_completing_write_turn`、`untracked_trigger_*`、`stale_trigger_*` | 一致 |
| `_snapshot_lines`：`Goal: …` + 空行 + `Here are the existing tasks:` + 空行 + `#id. [status] subject`（前 12 条）+ `... and N more` | `snapshot_lines` | `snapshot_lines_order_cap_and_goal` 断言 `... and 2 more`、空 goal 不前缀 | 一致 |
| `render_block(all_done, include_snapshot=True)` → `Goal: …\n\n<all_done 文案>`，**不重列已完成列表** | `render_block` | `render_block_all_done_omits_the_completed_list` 断言不含 `Here are the existing tasks:`/条目 | 一致 |
| drift 文案（untracked/all_done/too_many_completed/stale 含 in_progress 行）逐字 | `drift_lines` | `*_nudge_text_is_verbatim`（常量逐字断言） | 一致 |
| `_env_int`：Python `int()` 语义（空白、`+/-`、单下划线分组；非法回退默认） | `parse_python_int`/`env_i64` | `python_int_parsing_matches_upstream_env_override` | 一致 |
| 5 个 ReminderPoint：SESSION_START/USER_PROMPT_SUBMIT/POST_TOOL_USE/POST_COMPACT/STOP，各有黄金用例 | `ReminderPoint` + `TaskReminderSource::points()` | `source_declares_exactly_the_five_points` 及各点 golden 测试 | 一致 |
| `applies_to`/`observe_turn`/`_ensure_loaded`/`render_for_session`/聊天应用抑制 drift/恢复后计数持久化 | `TaskReminderSource` | `applies_to_requires_a_task_write_tool`、`chat_app_suppresses_drift_but_not_the_list`、`reminder_state_survives_resume`、`read_records_excludes_archived_and_reads_goal` | 一致 |

补充：SHA-1 为内置 FIPS 180-4 实现（无 hash 依赖），已用标准向量 `""`/`"abc"` 与非 ASCII 黄金值验证。

## 缺陷与缺口

1. **记录性（REG-080）：运行时接线暂缓。** `ReminderHub`/`ReminderSource` trait 适配因 `hive-agentloop` 反向依赖成环，`TaskReminderSource::render_for_session` 由调用方传入 `records`/`goal`（而非像上游那样在 `render` 内读取 store）；`read_records`/`read_goal` 已就绪，agentloop 侧薄适配留待 RT-05。GAP-01 的验收项（5 点黄金用例、state 文件对等、drift 逐字、is_task_turn/fingerprint 单测）均已满足。
2. **轻微：`from_dict` 类型宽容度。** 上游 `ReminderState.from_dict` 用 dataclass 直接接受任意类型（畸形值会被保留）；Rust 对错类型回退默认/整型强制（Go 风格）。仅影响损坏文件，合法持久化数据不受影响；已文档化。
3. **轻微：环境量边界。** 负的 `HIVE_TASK_SNAPSHOT_ITEMS` 上游走 Python 负切片，Rust 截到 0；属配置误用边角。
4. **轻微：STATUS 历史表。** `STATUS.md` 的 W1 快照表仍写 `hive-tasks | 79`；当前实测 142（MAP GAP-01 已记录 142），该表标注为 W1 worker 证据候选，建议后续刷新。

## 复跑命令

```sh
cd /Users/mac/hive/hive_rust

cd rust && cargo fmt --all --check \
  && cargo clippy -p hive-tasks --all-targets -- -D warnings \
  && cargo test -p hive-tasks && cd ..

# 全工作区
cd rust && cargo test --workspace && cd ..

# 上游黄金值（对照用）
cd /Users/mac/hive && PYTHONPATH=/Users/mac/hive/core ./.venv/bin/python - <<'PY'
import json, hashlib
import framework.tasks.reminders as R
from framework.tasks.models import TaskRecord, TaskStatus
print(R.fingerprint_tasks([]))                       # da39a3ee5e6b
print(json.dumps(R.ReminderState().to_dict(), indent=2))
print(hashlib.sha1("7:in_progress:数据库迁移 🚀".encode()).hexdigest()[:12])
PY
```
