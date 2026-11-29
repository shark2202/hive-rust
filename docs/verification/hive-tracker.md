# Verification: hive-tracker

- Date: 2026-11-30
- Verifier: independent-verifier（ADR-013 / R-030–R-035；默认 FAIL）
- Verdict: **PASS**
- Commit: `88491e2`（工作树含本 crate 两处**仅测试**改动：`pyjson.rs` 注释、`runtime_log.rs::end_run_does_not_reentrantly_lock` 回归钉；最终复跑通过）
- Upstream: `framework/host/tracker_db.py`、`framework/trackerdb/`、`framework/tracker/`
- Reference: `go_hive/go-hive/internal/tracker/`
- 契约：SQLite schema v3、`_tracker_registry/_tracker_meta/_tracker_changes`、change-log 触发器、denylist

## 判据结果

| 判据 | 结果 | 证据（命令/行号/输出摘要） |
| --- | --- | --- |
| V1 构建与 lint | PASS | `cargo fmt -p hive-tracker -- --check` rc=0；clippy rc=0（`/tmp/final-clippy-hive-tracker.log`） |
| V2 测试 | PASS | `cargo test -p hive-tracker` rc=0：`139 passed; 0 failed`（工作树最终态） |
| V3 无桩 | PASS | 非测试源码无 `todo!`/`unimplemented!` |
| V4 无 unsafe | PASS | `lib.rs` 含 `#![forbid(unsafe_code)]`；无 unsafe 块 |
| V5 追踪标注 | PASS | `src/lib.rs:1-9` 标注 `Trace: DATA-05`、上游文件、go 参考与契约 |
| V6 行为抽检 | PASS | 见「抽检的行为」（schema/触发器/denylist/execute/change-log/时间戳） |
| V7 错误路径 | PASS | 与上游一致的 log-and-continue 均逐点核对：`crm::advance_crm_watermark` 失败返回 `false`（`tracker_db.py:320-330`）、`patch_worker_configs` 逐文件捕获 OSError（`tracker_db.py:429-431`）、`prune_change_log` 吞错（`tracker_db.py:226-232`）；DB 打开/`executescript` 失败以 `?` 上抛（`db/mod.rs:125-140`） |
| V8 契约 | PASS | 用真实 SQLite 双向打开：Rust 建库 → Python `_connect` 读 `user_version=3`、meta；Python 建库（含触发器/数据）→ Rust 打开、写入、触发器记录；`sqlite_master` SQL 与上游 `_BOOTSTRAP_SCHEMA` **逐字一致** |
| V9 无自证 | PASS | 独立用 Python `tracker_db` 与 `sqlite3` CLI 重算（非 worker 报告）；见下 |
| V10 清晰性 | PASS | 命名符合 GLOSSARY（`Tracker`、`ColonyBinding`、`Denylist`）；`db/` 分层清晰 |

## 抽检的行为

| 上游（Python） | Rust | 测试 | 结论 |
| --- | --- | --- | --- |
| `_BOOTSTRAP_SCHEMA`：3 表 + `_tracker_changes_table_id` 索引；`PRAGMA user_version=3`；WAL/synchronous/foreign_keys/busy_timeout | `db/mod.rs:34-64` 字符串与上游逐字相同；`ensure_tracker_db` 设版本并写 `_tracker_meta.schema_version="3"` | `ensure_creates_fresh_schema_v3` 断言 journal_mode=wal、user_version、三表一索引、meta；`ensure_is_idempotent`；独立 `sqlite3 .schema` 对比 | 一致 |
| `install_change_triggers`：DROP+CREATE 两个触发器，`json_object(key, NEW."col")`，op=insert/update，`strftime('%Y-%m-%dT%H:%M:%SZ','now')` | `db/mod.rs:158-197`；引号/字符串转义与上游相同 | `change_log_records_worker_upserts_and_queen_sql`、`concurrent_upserts_keep_wal_and_triggers_consistent`；跨语言实测：Python 插入 → Rust 读到；Rust 插入/更新 → Python 读到 3 条 change 行 | 一致 |
| denylist：拒绝 ATTACH/DETACH/PRAGMA/VACUUM/REINDEX、`load_extension()`、`_*` 表写入；允许皇后 DDL/DML 与 `_*` SELECT；脚本原子拒绝 | `db/denylist.rs:47-140`（strip 注释/字符串、WITH 主语句解析、表名提取） | `allows_queen_ddl_dml_and_protected_selects`、`rejects_denied_leading_keywords_even_after_comments`、`rejects_load_extension_calls_but_not_strings_or_substrings`、`rejects_protected_namespace_mutations`、`rejects_a_script_atomically` 均断言具体错误文本 | 一致 |
| `execute_sql` 三种返回形状：rows（columns/rows/rowcount/truncated）、exec（rowcount/last_insert_rowid）、script；row_cap 截断 | `db/execute.rs:53-140` | `execute.rs` 测试断言具体 JSON 字段；跨语言实测返回 `{"kind":"exec","rowcount":1,...}` 与 Python 相同 | 一致 |
| `_now_iso`：`datetime.now(UTC).isoformat(timespec="seconds")`（`+00:00`） | `timeutil.rs:15-19`（`clock::now()` 为 `DateTime<Utc>`） | `now_iso_has_second_precision_and_offset`；实测 meta `2026-11-29T16:32:44+00:00` | 一致 |

### 独立互操作（V9）

```sh
# Python 建库+触发器+插入 → Rust 打开、写入、查询
PYTHONPATH=reference uv run --no-project python -c '...tracker_db.ensure_tracker_db/install_change_triggers...'
rust/target-verifier/debug/verify-interop-probe tracker-open /tmp/verify-interop/colony
rust/target-verifier/debug/verify-interop-probe tracker-exec  /tmp/.../tracker.db "INSERT INTO leads ..."
# Rust 建库 → Python 读 version/meta；sqlite3 .schema 与上游字符串一致
```

## 缺陷与缺口

1. 无确认的行为差异。
2. 记录性说明：本 crate 的 `tools.rs` 已实现 tracker 工具与 schema，但工具在 AgentLoop/Queen 上的接线属于 RT-09（MAP 中另列），不构成本 crate 缺陷。
3. 记录性说明：并行 worker 共用 `scripts/verify-crate.sh` 的固定 `/tmp/verify-test.log` 曾造成 V2b 假 FAIL（本次首轮复现）；该脚本已改为 `mktemp` 唯一日志（REG-013，已修），本报告最终证据使用独立 `CARGO_TARGET_DIR` 与私有日志。

## 复跑命令

```sh
cd /Users/mac/hive/hive_rust/rust
CARGO_TARGET_DIR=target-verifier cargo fmt -p hive-tracker -- --check
CARGO_TARGET_DIR=target-verifier cargo clippy -p hive-tracker --all-targets -- -D warnings
CARGO_TARGET_DIR=target-verifier cargo test -p hive-tracker
```
