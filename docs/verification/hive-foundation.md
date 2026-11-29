# Verification: hive-foundation

- Date: 2026-11-30 00:16
- Verifier: 独立 verifier（Claude Code subagent，ADR-013）
- Verdict: PASS
- Commit: 300947c（工作树中本 crate 无未提交改动；并发 verifier 见“缺口 5”）

## 判据结果

| 判据 | 结果 | 证据（命令/行号/输出摘要） |
| --- | --- | --- |
| V1 构建与 lint | PASS | `bash scripts/verify-crate.sh hive-foundation 180` → `PASS V1a cargo fmt --check`、`PASS V1b cargo clippy -D warnings` |
| V2 测试 | PASS | 同命令 → `running 47 tests`, `test result: ok. 47 passed; 0 failed`，耗时 1s（≤180s） |
| V3 无桩 | PASS | 同命令 `PASS V3 no todo!/unimplemented!`；另 `grep -rniE 'todo!|unimplemented!|TODO|FIXME' crates/hive-foundation/src` → 无匹配 |
| V4 无 unsafe | PASS | 同命令 `PASS V4 no unsafe blocks`；`lib.rs:5` `#![forbid(unsafe_code)]` |
| V5 追踪标注 | PASS | `src/lib.rs:1-5` `//! Trace: FND-02–FND-09, FND-11–FND-13. Upstream: ...` |
| V6 行为抽检 | PASS | 见下表；每个抽样都有断言具体输出的单元测试（非 `is_ok()`） |
| V7 错误路径 | PASS | `pyenv::parse_int/parse_float` 非法输入→`None`（`pyenv.rs:158-185`）；`home` 的空根→`Err` 在 hive-home；`netguard` 非法 URL/内网/DNS 均返回契约文本（`netguard.rs:201-250`）。未测分支见缺口 3 |
| V8 契约 | PASS（有记录差异） | `HIVE_HOME/logs/hive-server.log`、`HIVE_NO_FILE_LOG`、ANSI/JSON/human 日志形状、SSRF 拒绝文案均有实现；差异见缺口 1–2 |
| V9 无自证 | PASS | 无 `assert!(true)`/`#[ignore]`/读取录制；`grep -rnE 'assert!\(true\)|#\[ignore\]' src` 无匹配 |
| V10 清晰性 | PASS | 模块名对应 GLOSSARY（`RuntimeHealth`、`HiveHome` 相关、`Parity` 注解）；无复制粘贴未完成分支 |

## 抽检的行为

| 上游 | Rust | 测试 | 结论 |
| --- | --- | --- | --- |
| `framework/utils/io.py::atomic_write`：唯一临时文件 + fsync + `os.replace` | `atomicfs::write_file`（`atomicfs.rs:29-53`）用 `NamedTempFile::new_in` + `sync_all` + `persist` | `overwrite_is_atomic_and_complete`、`unix_permissions_are_applied`（断言 0600） | 一致 |
| Python `int()`/`float()` 的空白、正负号、数字间下划线、`inf/nan` 语义 | `pyenv::parse_int/parse_float`（`pyenv.rs:29-95`） | `int_accepts_python_spellings`、`int_rejects_python_invalid_spellings`（`1__0`/`_1`/`1_`/`0x10`/溢出）、`float_accepts_exponents_and_inf` | 一致 |
| `framework/host/runtime_health.py`：12 条 marker、`reason[:240]`、`since_epoch` 只记首次 | `runtimehealth.rs:10-23` marker 逐条相同；`chars().take(240)` | `detects_network_markers_case_insensitively`、`lifecycle_records_reason_and_truncates`（断言 240）、`healthy_when_already_healthy_keeps_last_event` | 一致 |
| `framework/utils/text.py::humanize_slug` = `replace("_"," ").title()` | `text.rs:10-27` 复刻 `str.title()` 的词边界 | `humanizes_slug_like_python_title`、`non_letters_start_a_new_word`（`they're`→`They'Re`、`café`） | 一致 |
| Go `internal/netguard`：私网/元数据/CGNAT/ULA/允许-拒绝列表与文案 | `netguard.rs` 文案、列表、`is_internal_v4/v6` 与 Go `netguard.go:74-115,250-257` 一致 | `internal_ranges_are_blocked`、`metadata_and_internal_suffixes_are_blocked`、`host_lists_win_in_order`、`allow_private_hosts_does_not_override_deny_list` | 一致 |
| `framework/utils/attachments.py`（参考 `tools/`）：去目录、保留字符、200 字符、去重 | `attachments.rs:91-156` | 10 个测试断言精确文件名（含 REG-003 反斜杠、断链符号链接） | 一致 |

## 缺陷与缺口

1. **版本文本与上游不同**：`version.rs:10-14` `version_line("hive") == "hive 1.0.15-rs.1"`；上游 `framework/cli.py:61-64` + `pyproject.toml` 为 `hive 1.0.15`。GOAL G0 要求 `--version` 文本对等；需 ADR 明确后缀，或改为对等文本。影响 `hive` / `hive-cred`。
2. **日志轮转边界**：Python `RotatingFileHandler.shouldRollover` 用 `>= maxBytes`，`logging.rs:67` 用 `> max_bytes`；写入后恰好等于上限时上游轮转、Rust 不轮转。缺边界测试。
3. **未测错误分支**：`netguard` 的 “DNS resolution failed” 分支（`netguard.rs:58-61`）与 `atomicfs` 的写失败传播没有单元测试；`pyenv::configure_child` 的子进程 env 清理也没有集成测试（REG-008 只测纯函数）。
4. **RecentLogs 文本形状**：`observability.rs:69-84` 存调用方传入的原始 `text`；上游 `RecentLogs.emit` 用 formatter 生成 `asctime [LEVEL] message`（`observability/logging.py:174-196`）。当前无调用方（SRV-07 待接线），接线时必须对齐。
5. **并发验证污染**：首次运行本脚本曾读到 `103 passed`、hive-home 读到 `0 passed`，与 isoloated 重跑（47/5）不符；根因是 `scripts/verify-crate.sh:33,40` 使用固定 `/tmp/verify-*.log`，多个 verifier 并发时互相覆盖。见 `regressions.md` REG-013。

## 复跑命令

```sh
cd /Users/mac/hive/hive_rust
bash scripts/verify-crate.sh hive-foundation 180
cd rust && cargo test -p hive-foundation
grep -rnE 'todo!|unimplemented!|assert!\(true\)|#\[ignore\]' crates/hive-foundation/src
```
