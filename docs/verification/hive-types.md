# Verification: hive-types（复验）

- Date: 2026-11-30 00:44
- Verifier: 独立 verifier（Claude Code subagent，ADR-013）
- Verdict: PASS
- Commit: c486b21（干净 `git archive HEAD` 检出；REG-026 已修复）

## 判据结果

| 判据 | 结果 | 证据（命令/行号/输出摘要） |
| --- | --- | --- |
| V1 构建与 lint | PASS | `bash scripts/verify-crate.sh hive-types 180` → V1a/V1b PASS |
| V2 测试 | PASS | `cargo test -p hive-types` → `running 5 tests`, `5 passed` |
| V3 无桩 | PASS | 脚本 `PASS V3`；无 `todo!/unimplemented!` |
| V4 无 unsafe | PASS | 脚本 `PASS V4`；`lib.rs:10` `forbid(unsafe_code)` |
| V5 追踪标注 | PASS | `lib.rs:1-8` 标注 `session_state.py` / `session_manager.py` / `config.py` |
| V6 行为抽检 | PASS | 见下表：版本/commit 精确断言、SessionId 形状正反例、segment 穿越拒绝、serde 透明往返；不再是前缀/长度弱断言 |
| V7 错误路径 | PASS | `IdError` 五种变体（`lib.rs:44-56`）；空/`.`/`..`/分隔符/NUL/超长/错误形状均有 `is_err` 测试；`serde` 读取时同样拒绝 |
| V8 契约 | PASS | DATA-01 的 ID/错误原语已落地；路径段规则对齐 `session_manager.py` 的目录穿越校验；未知用户输入不会成为路径 |
| V9 无自证 | PASS | 无 `assert!(true)`；版本与序列化断言精确 |
| V10 清晰性 | PASS | `SessionId`/`ColonyId`/`WorkerId`/`QueenId` 命名对应 GLOSSARY；宏生成减少重复 |

## 抽检的行为

| 上游 | Rust | 测试 | 结论 |
| --- | --- | --- | --- |
| `session_manager.py:35-38` `session_YYYYMMDD_HHMMSS_<uuid hex[:8]>` | `SessionId`（`lib.rs:124-151`）严格 32 字符、小写 hex | `session_ids_follow_the_upstream_shape`：合法值；大写 hex、错日期段、错前缀、非 hex 均拒绝 | 一致 |
| `session_manager` 会话目录不得逃出 sessions 根 | `validate_segment`（`lib.rs:58-72`）：空/`.`/`..`/`/`/`\`/NUL/≤255 | `segment_ids_reject_traversal_and_separators`（空、`.`、`..`、`a/b`、`a\b`、`a\0b`、256 字符） | 一致（`\` 为跨平台更严格） |
| 序列化契约：id 以字符串形态进出 | `#[serde(try_from="String", into="String")]`（`lib.rs:76-77,125-126`） | `ids_serialize_transparently_and_validate_on_read`：精确 JSON `"colony-1"`；反序列化 `"../escape"`/`"not-a-session"` 拒绝 | 一致 |
| `pyproject.toml` 1.0.15 + 固定 commit | `UPSTREAM_VERSION` / `UPSTREAM_COMMIT`（`lib.rs:17-22`） | `version_and_commit_are_exact` 精确断言两者 | 一致 |

## 缺陷与缺口（不阻断本轮）

1. 错误变体测试目前多用 `is_err()`，未断言具体变体（如 `Err(IdError::Separator{..})`）。行为正确，证据强度可再提高。
2. `validate_segment` 在 Unix 上禁止 `\`，比 Python 文件名规则更严；属 R-016 跨平台防护，已记录。
3. `SessionId` 只校验形状，不校验日期/时间是否合法（Python 生成端同样不校验），属记录性。

## 复跑命令

```sh
cd /Users/mac/hive/hive_rust
bash scripts/verify-crate.sh hive-types 180
cd rust && cargo test -p hive-types
```
