# Verification: hive-app

- Date: 2026-11-30 00:29
- Verifier: 独立 verifier（Claude Code subagent，ADR-013）
- Verdict: FAIL
- Commit: 300947c（本 crate 工作树干净；当前 `cargo build -p hive-app` 因 hive-cli 未提交重写而失败）

## 判据结果

| 判据 | 结果 | 证据（命令/行号/输出摘要） |
| --- | --- | --- |
| V1 构建与 lint | PASS（HEAD 快照） | `cargo fmt -p hive-app -- --check` rc=0；`cargo clippy -p hive-app --all-targets -- -D warnings` rc=0；HEAD 快照 `cargo build -p hive-app` 成功 |
| V2 测试 | **FAIL** | `cargo test -p hive-app` → 两个 bin 各 `running 0 tests`, `0 passed`；不满足 V2b “测试数 > 0” |
| V3 无桩 | PASS | 两个 bin 仅转发 `hive_cli::run_*`，未实现时返回 exit 2；无 `todo!/unimplemented!` |
| V4 无 unsafe | PASS | `src/bin/hive.rs:5`、`src/bin/hive-cred.rs:5` 均 `#![forbid(unsafe_code)]` |
| V5 追踪标注 | PASS（适配） | 无 `lib.rs`（纯 bin crate）；`src/bin/hive.rs:3` `Trace: CLI-01`、`src/bin/hive-cred.rs:3` `Trace: CLI-07` |
| V6 行为抽检 | **FAIL** | crate 自身零测试；CLI 行为只能靠 hive-cli 的库测试或手工运行，不满足“本 crate 测试断言结果” |
| V7 错误路径 | PASS | `main` 将 `CliError` 映射到进程退出码（`hive.rs:8-15`）；实测未实现命令 rc=2 |
| V8 契约 | **FAIL** | `hive --version` 输出 `1.0.15-rs.1` ≠ 上游 `1.0.15`；继承 hive-cli 的 `serve` flag 缺失；无 golden 测试 |
| V9 无自证 | PASS | 无测试可自证；无录制读取 |
| V10 清晰性 | PASS | 入口极薄、命名清晰；`hive`/`hive-cred` 与契约一致 |

## 抽检的行为（HEAD 快照构建实测）

| 上游 | Rust | 测试/实测 | 结论 |
| --- | --- | --- | --- |
| `hive --version` → `hive 1.0.15`（cli.py:61-64） | `hive 1.0.15-rs.1` | 实测，rc=0 | **文本不等** |
| `hive` 无子命令 → argparse usage error rc=2 | clap `arg_required_else_help` | 实测 rc=2 | 退出码一致 |
| 未实现命令不得伪造成功（R-021） | `run_hive` → `NotImplemented`，exit 2 | 实测 `hive serve` 输出 `hive: 'serve' is not implemented...` rc=2 | 一致（行为显式） |
| `hive-cred` 三子命令 | `hive_cred_command()` | 实测 `--help` 列出 `token/browse/inspect`，rc=0 | 一致 |

## 缺陷与缺口

1. **零测试（V2 失败）**：`app/` 只有两个 16 行入口，没有 `tests/`、没有 `#[test]`。README 要求每个 crate 测试数 > 0；`scripts/verify-crate.sh` 对 hive-app 还会因路径假设（`rust/crates/hive-app/src`）而误报 V3–V6，需给脚本增加 `app` 特例或独立脚本。已登记 REG-015（脚本缺陷）。
2. **无 CLI 集成测试**：G0 要求 `hive --version` / `hive --help` 文本与退出码对等；当前没有任何测试用真实二进制对比 `contracts/cli-surface.json`。建议在 `app/tests/cli_surface.rs` 用 `assert_cmd`/`std::process::Command` 加 golden。
3. **版本文本**：同 `hive-cli` 缺陷 3；这是 G0 的验收点，不是内部细节。
4. **当前工作树构建失败**：`cargo build -p hive-app` 因 `hive-cli` 未提交重写报 E0609；HEAD 快照可构建。

## 复跑命令

```sh
cd /Users/mac/hive/hive_rust/rust
cargo fmt -p hive-app -- --check
cargo clippy -p hive-app --all-targets -- -D warnings
cargo test -p hive-app            # 0 tests
# HEAD 快照（推荐）：
cd /tmp/hive-verify-300947c/rust && cargo run -p hive-app --bin hive -- --version
```
