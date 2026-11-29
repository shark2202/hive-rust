# Verification: hive-maintenance

- Date: 2026-11-30
- Verifier: independent-verifier（ADR-013 / R-030–R-035；默认 FAIL）
- Verdict: **PASS**
- Commit: `7f1689d`（机械门禁 2026-11-30 01:25 重跑）
- Upstream: `framework/maintenance/`（`janitor.py`、`retention.py`、`archive.py`、`cli.py`）
- Reference: `go_hive/go-hive/internal/maintenance/`
- MAP: RT-15（`in_progress`）

## 判据结果

| 判据 | 结果 | 证据（命令/行号/输出摘要） |
| --- | --- | --- |
| V1 构建与 lint | PASS | `scripts/verify-crate.sh hive-maintenance 300`：V1a/V1b PASS |
| V2 测试 | PASS | 同上：`63 passed, 1s` |
| V3 无桩 | PASS | 脚本 V3 PASS；无 `todo!`/`unimplemented!` |
| V4 无 unsafe | PASS | 脚本 V4 PASS；`#![forbid(unsafe_code)]` |
| V5 追踪标注 | PASS | `src/lib.rs:1-18`：`Trace: RT-15` + 上游文件/Go 参考 |
| V6 行为抽检 | PASS | 5 个边界行为与上游一致，测试断言具体文件/报告/错误文本（见下表） |
| V7 错误路径 | PASS | archive 失败不删源（`tests/janitor_test.rs:450-467`）；权限拒绝计为 skipped（`retention.rs:800-806`）；`assert_safe_target` 拒绝越界/受保护目标（`retention.rs:278-305`，测试 `retention_test.rs:234-265`）；dry-run 不落盘 |
| V8 契约 | PASS | `HIVE_HOME` 顶层布局、`maintenance/{report,manifest,server.lock}` 形状、archive 目录/成员路径、`janitor-<stamp>/NNNNN-<name>.tar.gz` 与上游一致；`report_json_shape_matches_upstream`（`tests/janitor_test.rs:741`） |
| V9 无自证 | PASS | 测试在真实文件树上运行；archive 另用系统 `gzip`/`tar` 独立解包验证（见下），未读取录制 |
| V10 清晰性 | PASS | 模块/函数与 `GLOSSARY` 一致；常量与上游同名 |

## 抽检的行为

| 上游行为 | 上游证据 | Rust 现状 | 结论 |
| --- | --- | --- | --- |
| archive 模式：每个目标单独 tarball，完整写入+fsync+rename 后才删除源；失败不删源 | `archive.py:20-89` | `archive.rs:1-140`；测试 `archive_mode_round_trip`（`janitor_test.rs:386-424`）、`archive_failure_keeps_source`（`:450-467`）断言成员内容与非 ASCII 名称、失败时源仍在 | 一致；**独立验证**：对 Rust 生成的 `00001-w1.tar.gz` 执行 `gzip -t` OK，`tar -tzf` 列出 `colonies/c1/workers/w1/{meta.json,中文.txt}`，`tar -xzf` 后内容逐字一致 |
| active grace：`idle < max(age_gate, active_grace_hours*3600)` 时即使 retention=0 也不删；partials 需 2× 窗口 | `retention.py:384-420` | `retention.rs:602-650`；测试 `active_grace_blocks_a_young_session_even_with_zero_day_retention`（`retention_test.rs:268-295`）实测通过；`partials_require_double_the_idle_window`（`:297-325`） | 一致 |
| 保护目标：`KEEP_ALWAYS` 14 项拒绝；目标逃出 `HIVE_HOME` 拒绝；符号链接解析 | `retention.py:52-69,155-165` | `retention.rs:34-65,278-305`；测试 `assert_safe_target_refuses_protected_and_escaping_paths`、`refuses_symlink_escape_but_allows_inside`（`retention_test.rs:234-265`） | 一致（常量逐项相同） |
| tier-1：按文件名时间戳（`YYYYMMDD_HHMMSS.jsonl` / compaction / epoch-ms）回退 mtime；保留 `keep_newest` 与运行中打开的文件 | `retention.py:88-105,464-560` | `retention.rs:100-222,744-838`；测试 `prune_aged_dir_keep_newest_survives_even_if_old`、`prune_aged_dir_skips_files_written_since_process_start`、`tier1_filename_timestamp_parsers`（`retention_test.rs:26-180`） | 一致（`format_days` 见「记录性」） |
| tier-2：先写 tombstone 再删除 transcript；`meta.json/tasks.json/result.json` 保留；已清理幂等；`crash_resume_keeps_existing_tombstone` | `retention.py:648-730` | `retention.rs:1009-1165`；测试 `deep_clean_writes_tombstone_then_removes_transcript`、`crash_resume_keeps_existing_tombstone`、`deep_clean_already_cleaned_is_a_noop`（`retention_test.rs:380-460`） | 一致 |
| tier-3：加会话锁 → **刷新** live/protected 集合 → `ignore_janitor_lock=true` 再判安全 → 重写 events → release | `retention.py:1000-1030`（`safety.refresh()` 在锁内重检前） | `retention.rs:1522-1642` 同序（锁内 `safety.refresh()` + `is_safe_to_prune(..., true)`）；测试 `refresher_blocks_mid_run_resume_and_releases_lock`（`retention_test.rs:663-696`） | 一致 |
| server marker：离线执行 destructive tiers 时若 live server owns `HIVE_HOME` 则拒绝 | `janitor.py:216-231` | `janitor.rs:321-360`；测试 `offline_execute_refused_when_server_marker_live`（`janitor_test.rs:594-628`） | 一致 |
| 全局锁：单飞、2h 过期接管、disposer 构造失败不泄漏锁 | `janitor.py:140-160,236-245` | `janitor.rs:211-245`；测试 `global_lock_single_flight_and_stale_takeover`、`global_lock_not_leaked_on_disposer_setup_failure`（`janitor_test.rs:47-70,647-671`） | 一致 |

### 独立验证 archive 互操作

```sh
# 1) 用 Rust ArchiveDisposer 生成真实归档（探针 /tmp/archive_probe.rs）
#    PROBE archive=.../archive/janitor-20261130_012423 freed=(2, 13) source_exists=false
# 2) 标准工具验证
gzip -t  .../janitor-20261130_012423/00001-w1.tar.gz     # OK
tar -tzf .../janitor-20261130_012423/00001-w1.tar.gz
#   colonies/c1/workers/w1/
#   colonies/c1/workers/w1/meta.json
#   colonies/c1/workers/w1/中文.txt
tar -xzf ... -C /tmp/arch-extract && cat /tmp/arch-extract/colonies/c1/workers/w1/中文.txt  # 内容
```

> 实现用 std 的 stored-DEFLATE gzip + USTAR（`archive.rs:7-15`）；标准 `gzip`/`tar` 可读，满足“解包回 HIVE_HOME 布局”的契约。

## 缺陷与缺口

未发现阻断验收的语义缺陷。记录性差异：

1. `format_days`（`retention.rs:840-843`）用 `format!("{days}")`，Python 用 `f"{days:g}"`。对整数天数（配置常态）输出相同；非整数/极大浮点（如 `1e20`、`7.1234567`）文本会不同，仅出现在 `reason`/manifest 文本。
2. 报告写入失败：Python 末尾 `_write_manifest`/`_save_report` 会抛异常；Rust 把失败记入 `report.error` 并返回（`janitor.rs` 末尾注释声明 Parity-exempt）。属错误路径的显式偏差，已有注释；建议后续补一条失败注入测试。
3. `run_once` 没有 Python 的 `try/except Exception` 包裹；Rust 的 tier 函数以 `TargetReport.errors` 返回错误而非抛出，正常错误路径等价；panic 仍会跳过 `release_global_lock`（由 2h TTL 兜底）。
4. Python `DeleteDisposer.dispose_dir` 用 `shutil.rmtree(ignore_errors=True)`，Rust 同样 `let _ = remove_dir_all`（`retention.rs:496-504`），语义一致；这是上游故意吞掉的删除错误。

## 复跑命令

```sh
cd /Users/mac/hive/hive_rust
bash scripts/verify-crate.sh hive-maintenance 300          # 机械门禁：PASS（63 tests）
cd rust
cargo test -p hive-maintenance --test retention_test active_grace_blocks -- --nocapture
cargo test -p hive-maintenance --test janitor_test archive_mode_round_trip
cargo test -p hive-maintenance --test janitor_test archive_failure_keeps_source
cargo test -p hive-maintenance --test retention_test refresher_blocks_mid_run_resume_and_releases_lock
```

> `verify-crate.sh` 已覆盖 V1–V6；上述定向测试给出每条边界的具体断言证据。
