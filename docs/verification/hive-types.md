# Verification: hive-types

- Date: 2026-11-30 00:25
- Verifier: 独立 verifier（Claude Code subagent，ADR-013）
- Verdict: FAIL
- Commit: 300947c（本 crate 工作树干净）

## 判据结果

| 判据 | 结果 | 证据（命令/行号/输出摘要） |
| --- | --- | --- |
| V1 构建与 lint | PASS | `bash scripts/verify-crate.sh hive-types 180` → V1a/V1b PASS |
| V2 测试 | PASS | `cargo test -p hive-types` → `running 2 tests`, `2 passed` |
| V3 无桩 | PASS | 脚本 `PASS V3`；无 `todo!/unimplemented!` |
| V4 无 unsafe | PASS | 脚本 `PASS V4`；`lib.rs:5` `forbid(unsafe_code)` |
| V5 追踪标注 | PASS | `lib.rs:1-3` `Trace: DATA-01. Upstream: core/hive/__init__.py, framework/schemas/` |
| V6 行为抽检 | **FAIL** | 全 crate 仅 2 个测试；`version_matches_upstream_contract` 只断言 `starts_with("1.0.")`（`lib.rs:48`），未锁定 1.0.15；`UPSTREAM_COMMIT` 只断言长度（`lib.rs:56`），未断言 SHA。不足 3 个有精确断言的边界行为 |
| V7 错误路径 | PASS | 无上游异常语义；`HiveError::message` 保留文本有测试（`lib.rs:52-56`） |
| V8 契约 | **FAIL** | 头部声称 DATA-01（公共类型/错误/ID），但 `MAP.md` 中 DATA-01 为 `todo`；crate 未提供 session/colony/worker/queen 的 ID/类型/序列化契约点 |
| V9 无自证 | PASS（但弱） | 无 `assert!(true)`；两条断言方向正确但强度不足（前缀/长度） |
| V10 清晰性 | **FAIL** | `lib.rs` 的 Trace 与上游范围（`framework/schemas/` 931 行）不匹配；命名虽对应 GLOSSARY，但 crate 实际只是版本常量 + 通用错误枚举 |

## 抽检的行为

| 上游 | Rust | 测试 | 结论 |
| --- | --- | --- | --- |
| `pyproject.toml: version = "1.0.15"` | `UPSTREAM_VERSION = "1.0.15"`（`lib.rs:12`） | 仅 `starts_with("1.0.")` | 值正确，断言过弱 |
| 本 port 版本 `<upstream>-rs.<n>` | `PORT_VERSION = "1.0.15-rs.1"`（`lib.rs:16`） | `assert_eq!` | 精确 |
| 上游异常 → `HiveError`，消息保留类型名/文本（R-011） | `HiveError::Message(String)`（`lib.rs:22-37`） | `message_preserves_text` 精确断言 | 一致（仅字符串变体；`Io`/`Json` 变体无测试） |

## 缺陷与缺口

1. **范围与 Trace 不符**：DATA-01 的目标是 `framework/schemas/`（931 行、31 个继承）到 Rust 的公共类型/错误/ID；本 crate 只有 3 个常量 + 1 个错误枚举，其余 crate 各自定义错误类型（如 `HomeError`、`SessionError`、`CliError`），存在重复与不一致。STATUS.md 把 hive-types 列为“已移植 crate”会误导；建议改标 scaffold 或把 DATA-01 拆成实际任务。
2. **版本 pin 测试过弱**：`lib.rs:48` 的 `starts_with("1.0.")` 无法发现 `1.0.16` 之类的漂移；应 `assert_eq!(UPSTREAM_VERSION, "1.0.15")`。`UPSTREAM_COMMIT` 应断言完整 SHA（与 GOAL.md 一致），而不是 `len()==40`。
3. **无 schema/ID 行为可抽检**：V6 要求每个 crate 至少 3 个边界行为；本 crate 只有常量与字符串错误。若它确实是 foundation scaffold，应在 README/STATUS 明确其“非验收单元”状态，否则按 ADR-013 只能 FAIL。

## 复跑命令

```sh
cd /Users/mac/hive/hive_rust
bash scripts/verify-crate.sh hive-types 180
cd rust && cargo test -p hive-types -- --list
```
