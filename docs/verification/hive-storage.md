# Verification: hive-storage

- Date: 2026-11-30
- Verifier: independent-verifier（ADR-013 / R-030–R-035；默认 FAIL）
- Verdict: **FAIL**
- Commit: `88491e2`
- Upstream: `framework/storage/`（session_store、session_summary、checkpoint_store、conversation_store、concurrent、migrate_v2/v3/colony_sessions）、`framework/global_db/`
- Reference: `go_hive/go-hive/internal/storage/`、`internal/globaldb/`

## 判据结果

| 判据 | 结果 | 证据（命令/行号/输出摘要） |
| --- | --- | --- |
| V1 构建与 lint | PASS | `cargo fmt -p hive-storage -- --check` rc=0；clippy rc=0（`/tmp/final-clippy-hive-storage.log`） |
| V2 测试 | PASS | `cargo test -p hive-storage` rc=0：`139 passed; 0 failed` |
| V3 无桩 | PASS | 非测试源码无 `todo!`/`unimplemented!`；未实现路径无占位 |
| V4 无 unsafe | PASS | `lib.rs` 含 `#![forbid(unsafe_code)]`；无 unsafe 块 |
| V5 追踪标注 | PASS | `src/lib.rs:1-6` 标注 `Trace: DATA-03/DATA-04` 与上游/参考路径 |
| V6 行为抽检 | PASS | 见「抽检的行为」（state.json 字节、summary、checkpoint、SQL builder 四组） |
| V7 错误路径 | **FAIL** | 迁移函数把 `create_dir_all` 失败当成“跳过该项”，随后仍写迁移 marker；Python 抛错且不写 marker（REG-011，含可复现实验） |
| V8 契约 | PASS（差异记录） | `state.json` 无 extras 时与 pydantic **逐字节一致**；`summary.json`/`tasks.json` 使用 Python `json.dump` 格式（无尾换行、ensure_ascii）；`tasks.json` 跨语言逐字节一致 |
| V9 无自证 | PASS | 独立执行 Python pydantic/真实 SQLite 对照（非仅读测试），见下 |
| V10 清晰性 | PASS | 命名符合 GLOSSARY（`SessionStore`、`CheckpointStore`、`FileConversationStore`、`ConcurrentStorage`） |

## 抽检的行为

| 上游（Python） | Rust | 测试 | 结论 |
| --- | --- | --- | --- |
| `SessionStore.write_state` 写 `model_dump_json(indent=2)`（无尾换行） | `session_store.rs:72-79` → `jsonfmt::write_pydantic_json` | `state_file_uses_pydantic_format_without_trailing_newline` 断言前缀/无尾换行；独立 `cmp` 通过 | 一致（无 extras 时字节相同） |
| `get_session_path` 用 `resolve()` + `is_relative_to` 防穿越 | `paths.rs:11-35` + `session_store.rs:57-65` | `path_traversal_is_rejected` 断言错误文本 `Invalid session ID: …`（含绝对路径用例） | 一致 |
| `session_summary.update/rebuild`：只统计 client-facing、120 字符截断、last assistant 片段、`summary.json` 无尾换行且 0600 | `session_summary.rs:46-230, 289-291` | `client_facing_predicate_matches_upstream`、`rebuild_counts_only_client_facing_parts`、`rebuild_truncates_long_message_by_characters`、`summary_file_uses_python_format_owner_only` | 一致 |
| `checkpoint_store`：缺失/损坏 index → `None`；删除失败 → `False`；prune 计数 | `checkpoint_store.rs:80-200` | `checkpoint_store.rs` 测试断言具体 `None`/`false`/计数 | 一致 |
| `grid_query.quote_ident/sql_literal`：标识符白名单、NUL 去除、`'`→`''`、非有限浮点报错 | `grid_query.rs:72-143` | `grid_query.rs:391-657`（22 个断言，含拒绝用例） | 一致 |
| `conversation_store`：`json.dump` 格式、`parts/{seq:010}.json`、损坏 part 跳过 | `conversation_store.rs:49-140` | 测试断言写读回与文件名格式 | 一致 |

### 独立互操作（V9）

```sh
# tasks.json：Python TaskListDocument.model_dump_json(indent=2) vs Rust serde pretty
cmp /tmp/verify-interop/py_tasks.json /tmp/verify-interop/rust_tasks.json   # → IDENTICAL
# state.json：无 extras 时 cmp → IDENTICAL；含 extras 键序不同（REG-015）
```

## 缺陷与缺口

1. **REG-011（中严重度，可能永久跳过迁移）**：`migrations.rs:149-153`（v2）与 `283-285, 365-368`（v3）把中间目录 `create_dir_all` 失败转为 `return/continue`，随后 `migrations.rs:155-156 / 265-266` 仍写 `.migrated-v2|v3`。Python（`migrate_v2.py:53`、`migrate_v3.py:114/184`）在同样失败时抛错、**不写 marker**，下次启动重试。Rust 行为导致一次瞬时/权限错误后迁移被永久标记完成，用户数据留在旧布局。
   复现（实测）：
   ```sh
   mkdir -p /tmp/mig/exports/agentA /tmp/mig/home && echo x > /tmp/mig/exports/agentA/f && echo block > /tmp/mig/home/colonies
   # Python
   HIVE_HOME=/tmp/mig/home PYTHONPATH=reference uv run --no-project python -c \
     'from pathlib import Path; from framework.storage import migrate_v2; migrate_v2.run_migration(exports_dir=Path("/tmp/mig/exports"))'
   # → FileExistsError；marker exists: False
   # Rust（探针调用 hive_storage::migrations::run_migration_v2）
   # → Ok(())；/tmp/mig/home/.migrated-v2 已写入
   ```
   模块文档“per-item errors are logged-and-skipped upstream”对上述 `mkdir` 不成立。
2. **REG-015（记录性）**：`SessionState` 含未知字段时键序与 pydantic 不同（见 hive-schemas 报告）。
3. 已知范围缺口（非本 crate 实现缺陷）：`global_db` 仅实现 HTTP 客户端 + SQL 构造器（`StorageError` 注入 transport），真实传输由 server/runtime 装配；`migrate_colony_sessions` 的 marker 写入路径同样存在 REG-011 类模式，建议一并复核。

## 复跑命令

```sh
cd /Users/mac/hive/hive_rust/rust
CARGO_TARGET_DIR=target-verifier cargo fmt -p hive-storage -- --check
CARGO_TARGET_DIR=target-verifier cargo clippy -p hive-storage --all-targets -- -D warnings
CARGO_TARGET_DIR=target-verifier cargo test -p hive-storage
# 迁移失败语义（见 REG-011 复现脚本）
```
