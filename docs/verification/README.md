# 独立验收（Verification）

> 依据 ADR-013 / RULES R-030–R-035：实现者不自评；verifier 默认 `FAIL`，只认运行结果。

## 判据（每个 crate 必查）

| # | 判据 | 通过条件 |
| --- | --- | --- |
| V1 | 构建与 lint | `cargo fmt -p <crate> -- --check` 与 `cargo clippy -p <crate> --all-targets -- -D warnings` 退出 0 |
| V2 | 测试 | `cargo test -p <crate>` 退出 0，且测试数 > 0；完整套件在 180s 内结束 |
| V3 | 无桩 | 源码无 `todo!()` / `unimplemented!()`；未实现路径返回显式错误 |
| V4 | 无 unsafe | 源码无 `unsafe` 块/函数（`forbid(unsafe_code)` 除外） |
| V5 | 追踪标注 | `lib.rs` 顶部有 `//! Trace: <task-id>` 与上游/参考路径 |
| V6 | 行为抽检 | 对照 Python（语义源）与 Go（结构参考）抽取 ≥3 个边界行为，确认测试真的断言了结果（不是只断言 `is_ok()`） |
| V7 | 错误路径 | 上游抛错/返回错误的分支有对应 Rust `Err` 与测试 |
| V8 | 契约 | 涉及的 OpenAPI/CLI/schema/磁盘格式在实现中有对应点；差异记录在报告 |
| V9 | 无自证 | 测试不读取录制结果写死实现；不把 `assert!(true)`/空测试计入覆盖 |
| V10 | 清晰性 | 模块与函数命名对应 GLOSSARY；没有明显复制粘贴的未完成分支 |

任一判据缺证据 → 报告 `FAIL`。verifier 不修改实现，只写 `docs/verification/<crate>.md`。

## 报告模板

```markdown
# Verification: <crate>

- Date: YYYY-MM-DD
- Verifier: <name>
- Verdict: PASS | FAIL
- Commit: <sha>

## 判据结果

| 判据 | 结果 | 证据（命令/行号/输出摘要） |
| --- | --- | --- |
| V1 | PASS/FAIL | ... |
...

## 抽检的行为

| 上游 | Rust | 测试 | 结论 |
| --- | --- | --- | --- |

## 缺陷与缺口

1. ...

## 复跑命令

```sh
...
```
```

## 规则

- verifier 默认 `FAIL`，只有全部判据都有命令证据才可 `PASS`。
- worker 的报告只能作为线索，不能作为证据。
- 发现缺陷后，由实现方补测试/检查；verifier 在下一轮重新运行。
- 每个手工发现的缺陷登记到 [`regressions.md`](regressions.md)。
