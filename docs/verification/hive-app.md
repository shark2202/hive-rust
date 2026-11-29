# Verification: hive-app（最终复验）

- Date: 2026-11-30 01:05
- Verifier: 独立 verifier（Claude Code subagent，ADR-013）
- Verdict: PASS
- Commit: c486b21（干净 `git archive HEAD` 检出；REG-026 已修复）

## 判据结果（干净 HEAD 归档）

| 判据 | 结果 | 证据（命令/行号/输出摘要） |
| --- | --- | --- |
| V0 workspace metadata | PASS | `git archive HEAD` 后 `cargo metadata` rc=0 |
| V1 构建与 lint | PASS | `scripts/verify-crate.sh hive-app 180` → V1a `cargo fmt --check` PASS、V1b clippy PASS |
| V2 测试 | PASS | `cargo test -p hive-app` → `running 8 tests`, `8 passed`（`tests/cli_surface.rs`） |
| V3 无桩 | PASS | 两 bin 转发 `hive_cli::run_*`；无 `todo!/unimplemented!` |
| V4 无 unsafe | PASS | `src/bin/hive.rs:5`、`hive-cred.rs:5` `forbid(unsafe_code)` |
| V5 追踪标注 | PASS（bin 适配） | `hive.rs:3` Trace CLI-01；`hive-cred.rs:3` Trace CLI-07 |
| V6 行为抽检 | PASS | 8 个真实二进制测试：`--version` 精确、根帮助、serve 7 flags、`mcp add` choices、无参 rc=2、未实现 rc=2、hive-cred 子命令、**47 条契约路径 `--help` rc=0** |
| V7 错误路径 | PASS | `skill fork --help` rc=0；`skill fork myname` rc=1 显式错误；`serve` rc=2 显式未实现 |
| V8 契约 | PASS | 47 路径 `--help` 全通；serve flags 齐全；版本后缀由 ADR-014 解决 |
| V9 无自证 | PASS | 测试启动真实二进制断言 stdout/stderr/退出码，无录制写死 |
| V10 清晰性 | PASS | 入口极薄；测试按 REG 编号组织 |

## 独立复验

```
cargo test -p hive-app → 8 passed
cargo fmt -p hive-app -- --check → rc=0
cargo clippy -p hive-app --all-targets -- -D warnings → rc=0
./target/debug/hive skill fork --help → rc=0
./target/debug/hive skill fork myname → rc=1 "Error: skill 'myname' not found."
./target/debug/hive --version → hive 1.0.15-rs.1   # ADR-014
```

## 已修复的上轮问题

| 上轮缺陷 | 本轮证据 |
| --- | --- |
| `cargo fmt -p hive-app -- --check` rc=1（REG-025） | 现 rc=0；`app/tests/cli_surface.rs` 已格式化 |
| 继承 `skill fork` panic（REG-024） | 修订后 `every_contract_command_help_succeeds` 覆盖 47 路径；8 tests passed |
| 提交缺 `hive-mcp`（REG-026） | c486b21 已跟踪；干净归档可构建 |

## 缺陷与缺口（不阻断）

1. `hive serve` 仍返回未实现 exit 2（依赖 SRV-01）；MAP 待办、显式报错。
2. 工作树有其它 agent 的未提交 WIP（`cred.rs`、tools/tracker 等），不影响本报告（基于 c486b21 归档）。

## 复跑命令

```sh
cd /Users/mac/hive/hive_rust
rm -rf /tmp/hive-verify-c486b21 && mkdir -p /tmp/hive-verify-c486b21
git archive HEAD | tar -x -C /tmp/hive-verify-c486b21
cd /tmp/hive-verify-c486b21/rust
cargo fmt -p hive-app -- --check && cargo test -p hive-app
```
