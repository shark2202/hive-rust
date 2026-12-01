# 证据：MIG-04 tracker DB 双向互操作（2026-12-01）

脚本：`scripts/mig-tracker-roundtrip.py`（从仓库根运行）。

1. **Python 创建**：`framework.host.tracker_db.ensure_tracker_db(colony)` 生成
   `{colony}/tracker/tracker.db`（`PRAGMA user_version=3`，表 `_tracker_meta`/
   `_tracker_registry`/`_tracker_changes`），写入 `mig_python_key=python-value`。
2. **Rust 打开并写入**：`cargo run -p hive-tracker --example mig_roundtrip` 校验
   `user_version==3`、三张表存在、读到 Python 写入的 meta；随后写入
   `mig_rust_key=rust-value` 与 `mig_probe` 行。
3. **Python 读回**：确认 `user_version=3`、`mig_rust_key=rust-value`、
   `mig_probe.note=written-by-rust`。

实测输出：

```
rust probe ok: version=3 tables=["_tracker_changes", "_tracker_meta", "_tracker_registry"]
python read-back ok: version=3, rust meta + probe row visible
mig-tracker-roundtrip: PASS
```

## 补充：colony.db 双向（MIG-04）

`scripts/mig-colony-db-roundtrip.py`：Python `record_playbook_run` 建库写入 `py-run` →
Rust `list_playbook_runs` 读到并写入 `rust-run`（`hive-colony` example）→ Python
`list_playbook_runs` 同时看到两行、字段一致。实测 `mig-colony-db-roundtrip: PASS`。
