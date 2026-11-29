# Verification: hive-cli

- Date: 2026-11-30 00:28
- Verifier: 独立 verifier（Claude Code subagent，ADR-013）
- Verdict: FAIL
- Commit: 300947c（**注意**：验收末尾工作树出现未提交的 hive-cli 重写，当前无法编译，见缺口 1）

## 判据结果

| 判据 | 结果 | 证据（命令/行号/输出摘要） |
| --- | --- | --- |
| V1 构建与 lint | PASS（仅 commit 300947c） | 在 `git archive HEAD` 快照运行 `scripts/verify-crate.sh hive-cli 180` → V1a/V1b PASS；当前工作树 `cargo build -p hive-app` → `E0609: no field 'placeholder' on FlagSpec`（`src/lib.rs:205`） |
| V2 测试 | PASS（仅 commit 300947c） | 快照 `running 5 tests`, `5 passed`；当前工作树无法编译，测试不可运行 |
| V3 无桩 | PASS | 脚本 `PASS V3`；命令未实现时返回显式错误（`lib.rs:143-160`），非桩 |
| V4 无 unsafe | PASS | 脚本 `PASS V4`；`lib.rs:10` `forbid(unsafe_code)` |
| V5 追踪标注 | PASS | `lib.rs:1-8` `Trace: CLI-01, CLI-07. Contract: contracts/cli-surface.json` |
| V6 行为抽检 | PASS | 见下表；测试断言子命令集合、版本串、exit code 2、cred 子命令，非 `is_ok()` |
| V7 错误路径 | PASS | 未实现子命令 → `CliError::NotImplemented`，exit 2，有测试 `unimplemented_commands_do_not_report_success`；无参数 → clap exit 2 |
| V8 契约 | **FAIL** | `contracts/cli-surface.json` 的 `hive serve` 有 8 个 flag，Rust 只有 `--port`；`--version` 文本与上游不等；详见缺陷 2–3 |
| V9 无自证 | PASS | 无 `assert!(true)`/录制读取 |
| V10 清晰性 | PASS | 命令名/帮助文本对应 contract 的 description；错误类型命名清晰 |

## 抽检的行为（HEAD 快照构建的 `target/debug/hive`）

| 上游 | Rust | 测试/实测 | 结论 |
| --- | --- | --- | --- |
| 子命令集合 `{serve,open,queen,colony,session,chat,skill,debugger,mcp,janitor}`（cli.py:78-90） | `lib.rs:52-123` 同名 10 个 | `root_command_has_expected_subcommands` | 一致 |
| `--model` 默认 `claude-haiku-4-5-20251001`（cli.py:63-66） | `lib.rs:16,36-42` 同默认值 | `--help` 实测 `[default: claude-haiku-4-5-20251001]` | 一致 |
| `hive serve` flags：`--host --port --colony --model --open --verbose --debug`（契约） | 仅 `--port`（`lib.rs:52-62`） | 实测 `hive serve --help` 只有 `--port` | **缺失 6 个** |
| `hive --version` → `hive 1.0.15`（cli.py:61-64） | `hive 1.0.15-rs.1`（`hive_foundation::version::VERSION`） | 实测 | **文本不等** |
| 未实现命令不得伪造成功（R-021） | `run_hive` 一律 `Err(NotImplemented)`，exit 2 | `unimplemented_commands_do_not_report_success`；实测 `hive serve` rc=2 | 一致 |
| `hive-cred` 子命令 `token/browse/inspect` | `lib.rs:126-140` | `cred_command_has_expected_subcommands` 精确断言 | 一致 |

## 缺陷与缺口

1. **当前工作树不可编译（阻断）**：`git status` 显示 `rust/crates/hive-cli/src/lib.rs` 有未提交的 270 行重写；`cargo build -p hive-app` 失败：
   `error[E0609]: no field 'placeholder' on type '&FlagSpec' --> crates/hive-cli/src/lib.rs:205`。
   在恢复编译前，本 crate 的 V1/V2 不能 PASS。若这是另一个 agent 的进行中工作，应等其提交后再验收；verifier 以 commit 300947c 快照给出语义结论。
2. **CLI 表面不完整（V8）**：`serve`/`open` 缺 `--host/--colony/--model/--open/--verbose/--debug`；`skill`/`mcp`/`debugger`/`janitor` 只注册了父命令，没有契约中的子命令/flag；`queen list/show/sessions` 无 `--json` 等。Rust 侧当前的作用域是“命令树 + 全局选项”脚手架，但 `serve` 的命令树本身也不完整。G4/CLI-01 未完成。
3. **版本文本**：`hive 1.0.15-rs.1` ≠ 上游 `hive 1.0.15`（GOAL G0 要求文本对等，只允许程序名差异）。需要 ADR 明确 port 后缀，或输出上游版本并另设 `--version --verbose` 暴露 port 版本。
4. **帮助文本格式**：clap 输出 `Usage: hive [OPTIONS] <COMMAND>`，argparse 为 `usage: hive [-h] ... {serve,...} ...`；`--help` 是可选路径而非错误，退出码对齐，但文本不是逐字一致。按 ADR-003 可记录为格式差异。
5. **无二进制级契约测试**：5 个测试都调用库函数，没有把 `hive --help`/`hive serve --help` 与 `contracts/cli-surface.json` 做 golden 比较；因此 V8 的缺失没有被测试发现。建议增加 help golden。

## 复跑命令

```sh
cd /Users/mac/hive/hive_rust
# HEAD 快照（不受其他 agent 未提交改动影响）
rm -rf /tmp/hive-verify-300947c && mkdir -p /tmp/hive-verify-300947c
git archive HEAD | tar -x -C /tmp/hive-verify-300947c
cd /tmp/hive-verify-300947c && bash scripts/verify-crate.sh hive-cli 180
cd rust && cargo build -p hive-app && ./target/debug/hive --version && ./target/debug/hive serve --help
# 当前工作树状态
cd /Users/mac/hive/hive_rust/rust && cargo build -p hive-app   # 复现 E0609
```
