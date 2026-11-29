# Verification: hive-storage

- Date: 2026-11-30
- Verifier: independent-verifier（ADR-013 / R-030–R-035；默认 FAIL）
- Verdict: **PASS**（首轮 `88491e2` 为 FAIL；REG-019 已修复并提交 `da6332f`）
- Commit: `da6332f`
- Upstream: `framework/storage/`（session_store、session_summary、checkpoint_store、conversation_store、concurrent、migrate_v2/v3/colony_sessions）、`framework/global_db/`
- Reference: `go_hive/go-hive/internal/storage/`、`internal/globaldb/`

## 判据结果

| 判据 | 结果 | 证据（命令/行号/输出摘要） |
| --- | --- | --- |
| V1 构建与 lint | PASS | `cargo fmt -p hive-storage -- --check` rc=0；clippy rc=0（`/tmp/final-clippy-hive-storage.log`） |
| V2 测试 | PASS | `cargo test -p hive-storage` rc=0：`140 passed; 0 failed`（`/tmp/reverify-test-hive-storage.log`，`da6332f`） |
| V3 无桩 | PASS | 非测试源码无 `todo!`/`unimplemented!`；未实现路径无占位 |
| V4 无 unsafe | PASS | `lib.rs` 含 `#![forbid(unsafe_code)]`；无 unsafe 块 |
| V5 追踪标注 | PASS | `src/lib.rs:1-6` 标注 `Trace: DATA-03/DATA-04` 与上游/参考路径 |
| V6 行为抽检 | PASS | 见「抽检的行为」（state.json 字节、summary、checkpoint、SQL builder 四组） |
| V7 错误路径 | PASS | 修复后迁移 `mkdir` 失败经 `?` 上抛、marker 不写：v2 探针 `Err(Io(Os { code: 17, ... }))`、marker 不存在；v3 探针 `Err(Not a directory (os error 20))`、marker 不存在（`migrations.rs:135-141, 145-150, 257-267, 272-286`） |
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
# state.json：无 extras 时 cmp → IDENTICAL；含 extras 键序不同（REG-023）
```

## 缺陷与缺口

1. **REG-019（已修复并提交 `da6332f`）**：首轮 `migrations.rs` 把中间目录 `create_dir_all` 失败吞掉后仍写 `.migrated-v2|v3`；现 `run_migration_v2/v3` 对子步骤用 `?` 传播，marker 仅在全部成功后写。独立复现（`/tmp/verify-interop/mig_rust2|3`）：v2 → `Err(Io(Os { code: 17, kind: AlreadyExists }))` 且无 `.migrated-v2`；v3 → `Err(Not a directory (os error 20))` 且无 `.migrated-v3`。与 Python 抛错/重试语义一致。
   ```sh
   mkdir -p /tmp/mig/exports/agentA /tmp/mig/home && echo x > /tmp/mig/exports/agentA/f && echo block > /tmp/mig/home/colonies
   # Rust 探针：migration-v2 /tmp/mig/home /tmp/mig/exports → Err；marker 不存在
   # v3：home/queens 为文件 + agents/queens/q1 存在 → run_migration_v3 → Err；marker 不存在
   ```
2. **REG-023（记录性）**：`SessionState` 含未知字段时键序与 pydantic 不同（见 hive-schemas 报告）。
3. 已知范围缺口（非本 crate 实现缺陷）：`global_db` 仅实现 HTTP 客户端 + SQL 构造器（`StorageError` 注入 transport），真实传输由 server/runtime 装配；`migrate_colony_sessions` 的 `create_dir_all(parent)` 路径已随 `da6332f` 一并改为 `?` 传播（需对应回归测试覆盖）。

## 复跑命令

```sh
cd /Users/mac/hive/hive_rust/rust
CARGO_TARGET_DIR=target-verifier cargo fmt -p hive-storage -- --check
CARGO_TARGET_DIR=target-verifier cargo clippy -p hive-storage --all-targets -- -D warnings
CARGO_TARGET_DIR=target-verifier cargo test -p hive-storage
CARGO_TARGET_DIR=target-verifier cargo test -p hive-storage failed_mkdir_does_not_write_the_v2_marker  # ok
# 迁移失败语义（见 REG-019 复现脚本）
```
