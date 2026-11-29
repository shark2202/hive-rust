# Verification: hive-tasks

- Date: 2026-11-30
- Verifier: independent-verifier（ADR-013 / R-030–R-035；默认 FAIL）
- Verdict: **PASS**（首轮 `88491e2` 为 FAIL；REG-020 已修复并提交 `da6332f`）
- Commit: `da6332f`
- Upstream: `framework/tasks/`（models、store、scoping、events、hooks）
- Reference: `go_hive/go-hive/internal/tasks/`
- 契约：`{session}/tasks.json`（`TaskListDocument`，pydantic `model_dump_json(indent=2)`）

## 判据结果

| 判据 | 结果 | 证据（命令/行号/输出摘要） |
| --- | --- | --- |
| V1 构建与 lint | PASS | `cargo fmt -p hive-tasks -- --check` rc=0；clippy rc=0（`/tmp/final-clippy-hive-tasks.log`） |
| V2 测试 | PASS | `cargo test -p hive-tasks` rc=0：`80 passed; 0 failed`（`/tmp/reverify-test-hive-tasks.log`，`da6332f`） |
| V3 无桩 | PASS | 非测试源码无 `todo!`/`unimplemented!` |
| V4 无 unsafe | PASS | `lib.rs:1` `#![forbid(unsafe_code)]`；无 unsafe 块 |
| V5 追踪标注 | PASS | `src/lib.rs:2-9` 标注 `Trace: DATA-06`、上游文件、go 参考与契约 |
| V6 行为抽检 | PASS | 见「抽检的行为」（tasks.json 字节、状态机/幂等、归档标记、claim、事件/hook） |
| V7 错误路径 | PASS | 修复后 `claim_task_with_busy_check` 返回 `Result<ClaimResult, TaskError>`，写失败经 `?` 上抛：`chmod 0555` 探针 → `err=Permission denied (os error 13)`；新增 `claim_write_failure_is_an_error` 回归测试（`store.rs:699-741`） |
| V8 契约 | PASS | `tasks.json` 与 pydantic 输出**逐字节一致**（含 float 时间戳、Unicode、嵌套 metadata）；`HIVE_HOME` 三种 session 布局 + `_misc` 沙箱回退 |
| V9 无自证 | PASS | 独立用 pydantic 生成 `tasks.json` 后 `cmp`；claim 失败用 `chmod 0555` 实测 Python/Rust 双端 |
| V10 清晰性 | PASS | 命名符合 GLOSSARY（`Task`、`TaskStatus`、`ClaimResult`、`TaskStore`） |

## 抽检的行为

| 上游（Python） | Rust | 测试 | 结论 |
| --- | --- | --- | --- |
| `TaskListDocument.model_dump_json(indent=2)` 字段序/默认值/浮点 | `models.rs:88-208`（声明序、`now_seconds`、`next_id = max(ids,hwm)+1`） | `record_round_trip_preserves_fields_and_key_order`、`document_defaults_match_upstream`、`next_id_respects_highwatermark`；独立 `cmp` → IDENTICAL | 一致 |
| `is_task_idle`：仅 `in_progress` 且 `now-updated_at > 1800`（严格大于） | `models.rs:264-271` | `is_task_idle_threshold_and_status` 断言边界不触发、+0.001 触发 | 一致 |
| `_update_task_in_doc`：archived 时写 `archived_from/at/goal`，从 archived 恢复时清除；blocks/blocked_by 双向维护 | `store.rs:762-890` | `archive_completed_tasks`/`unarchive_tasks`/`blocks_cascade` 等断言 metadata 具体值与 `updated_at` 变化 | 一致 |
| `_claim_sync`：completed→already_completed；他人 owner→already_owned；未完成 blocker→blocked；否则 owner=claimant 并持久化 | `store.rs:697-745` | `claim_*` 测试断言 `kind` 与 payload；**写失败分支**见 REG-020 | 语义一致，错误路径不一致 |
| events/hooks：`task_created/updated/deleted` 数据形状；hook 顺序、阻塞回滚、非阻塞吞掉 | `events.rs:114-214`、`hooks.rs:92-145` | `task_created_emits_event`、`task_updated_without_fields_is_noop`、`serialize_record_shape`、`hooks_run_in_order_until_blocking`、`non_blocking_hook_is_ignored` 断言具体值 | 一致 |
| `scoping`：`session:{agent}:{session}` 按首个 `:` 分割；`unscoped:{agent}` 回退；`HIVE_TASK_LIST_ID` 覆盖 | `scoping.rs:98-166` | `parse_task_list_id`/`resolve_*` 测试断言各分支 | 一致 |

### 独立重算（V9）

```sh
# 1) tasks.json 字节一致
cmp /tmp/verify-interop/py_tasks.json /tmp/verify-interop/rust_tasks.json   # → IDENTICAL
# 2) claim 写失败语义
# Python: chmod 0555 <session_dir>; claim → PermissionError [Errno 13]
# Rust:   claim → "rust claim kind=not_found"
```

## 缺陷与缺口

1. **REG-020（已修复并提交 `da6332f`）**：首轮 `claim_task_with_busy_check` 把 `write_doc` 失败折叠为 `ClaimResult::NotFound`；现返回 `Result<ClaimResult, TaskError>` 并以 `?` 传播，调用方（`run_worker` 盖章）可感知磁盘/权限错误。独立复现：`chmod 0555 /tmp/verify-interop/tasks_home/_misc/s1` → `rust claim err=Permission denied (os error 13)`（Python 同为 `PermissionError`）。新增测试 `claim_write_failure_is_an_error`。
2. **范围缺口（记录，不属于本 crate 代码缺陷）**：MAP DATA-06 中的 `framework/tasks/reminders.py`（604 行）与 `framework/tasks/tools/`（936 行）未在 `hive-tasks` 中；MAP 已标 “reminders/async 接线待 RT”。若以 DATA-06 全量验收，此 crate 不能单独算完成，需 RT 任务收口。

## 复跑命令

```sh
cd /Users/mac/hive/hive_rust/rust
CARGO_TARGET_DIR=target-verifier cargo fmt -p hive-tasks -- --check
CARGO_TARGET_DIR=target-verifier cargo clippy -p hive-tasks --all-targets -- -D warnings
CARGO_TARGET_DIR=target-verifier cargo test -p hive-tasks
CARGO_TARGET_DIR=target-verifier cargo test -p hive-tasks claim_write_failure_is_an_error  # ok
```
