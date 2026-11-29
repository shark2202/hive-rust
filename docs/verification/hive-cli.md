# Verification: hive-cli（最终复验）

- Date: 2026-11-30 01:05
- Verifier: 独立 verifier（Claude Code subagent，ADR-013）
- Verdict: PASS
- Commit: c486b21（干净 `git archive HEAD` 检出；REG-026 已修复）

## 判据结果（干净 HEAD 归档）

| 判据 | 结果 | 证据（命令/行号/输出摘要） |
| --- | --- | --- |
| V0 workspace metadata | PASS | `git archive HEAD` 后 `cargo metadata --no-deps` rc=0（hive-mcp/hive-colony/hive-server 已在 HEAD 跟踪） |
| V1 构建与 lint | PASS | `/tmp/hive-verify-c486b21` 内 `scripts/verify-crate.sh hive-cli 180` → V1a/V1b PASS |
| V2 测试 | PASS | `running 57 tests`, `57 passed`，60s（≤180s） |
| V3 无桩 | PASS | 无 `todo!/unimplemented!`；未移植的 `serve/open` 返回显式 `NotImplemented` + exit 2 |
| V4 无 unsafe | PASS | `lib.rs:11` `forbid(unsafe_code)` |
| V5 追踪标注 | PASS | `lib.rs:1-8` Trace CLI-01/07/10 + `contracts/cli-surface.json` |
| V6 行为抽检 | PASS | 57 个测试 + 独立全量二进制脚本；`every_contract_command_path_builds`/`every_contract_flag_and_positional_exists`/`every_contract_command_help_succeeds` 断言具体树/flag/`--help` rc |
| V7 错误路径 | PASS | `skill fork myname` rc=1 `Error: skill 'myname' not found.`；`serve` rc=2 显式未实现；`hive-cred token foo` rc=4 结构化 JSON 错误 |
| V8 契约 | PASS | 46 条非根契约路径 `--help` 全部 rc=0 且 flag 齐全；版本差异由 ADR-014 解决 |
| V9 无自证 | PASS | 无 `assert!(true)`/录制读取；测试启动真实二进制 |
| V10 清晰性 | PASS | 命令树由契约生成；REG-024 的冲突 id 已用前缀修复 |

## 独立二进制抽检（干净 HEAD 构建）

```
paths 46 issues []
['skill', 'fork', '--help'] rc 0 ['Usage: hive skill fork [OPTIONS] <name>']
['skill', 'fork', 'myname'] rc 1 ["Error: skill 'myname' not found."]
['serve'] rc 2 ["hive: 'serve (needs the HTTP server)' is not implemented in this build; see MAP.md CLI-01"]
['queen', 'list'] rc 0 ['ID                                NAME                      TITLE']
['--version'] rc 0 ['hive 1.0.15-rs.1']        # ADR-014
[] rc 2
hive-cred --help rc 0; token/browse/inspect 均列出
hive-cred token foo rc 4; {"ok":false,"error":{"code":"not_found",...}}
```

## 已修复的上轮问题

| 上轮缺陷 | 本轮证据 |
| --- | --- |
| `skill fork` 重复 arg id panic（REG-024） | `build_flag` 冲突时加 `flag-` 前缀；`skill fork --help` rc=0，`fork myname` rc=1 真实错误；47 路径全量脚本 0 issue |
| 提交缺 `hive-mcp`（REG-026） | c486b21 已跟踪 `rust/crates/hive-mcp`；干净归档 `cargo metadata` rc=0 |
| `serve` flags 缺失 | 契约生成；全量脚本验证 flag 齐全 |
| `--version` 文本 | ADR-014 明确 `-rs.1` 后缀，`app/tests` golden 锁定 |

## 缺陷与缺口（不阻断）

1. `hive serve`/`open` 仍返回 exit 2，依赖 SRV-01 HTTP server；MAP 未完成，属显式未实现（R-021），不是伪造成功。
2. 帮助文本为 clap 格式（argparse 格式不同）；ADR-003 允许，需在 G4 差异清单记录。
3. 全量脚本只验证 long flag 出现；short flag（如 `-p`）由库测试覆盖一部分，可再补。
4. 工作树有未提交的 `cred.rs` WIP；不影响本报告（基于 c486b21 归档）。

## 复跑命令

```sh
cd /Users/mac/hive/hive_rust
rm -rf /tmp/hive-verify-c486b21 && mkdir -p /tmp/hive-verify-c486b21
git archive HEAD | tar -x -C /tmp/hive-verify-c486b21
cd /tmp/hive-verify-c486b21 && bash scripts/verify-crate.sh hive-cli 180
cd rust && cargo build -p hive-app && ./target/debug/hive skill fork --help; echo rc=$?
```
