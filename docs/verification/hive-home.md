# Verification: hive-home

- Date: 2026-11-30 00:16
- Verifier: 独立 verifier（Claude Code subagent，ADR-013）
- Verdict: PASS
- Commit: 300947c（本 crate 工作树干净）

## 判据结果

| 判据 | 结果 | 证据（命令/行号/输出摘要） |
| --- | --- | --- |
| V1 构建与 lint | PASS | `bash scripts/verify-crate.sh hive-home 180` → V1a/V1b PASS（isolated 重跑） |
| V2 测试 | PASS | `cargo test -p hive-home` → `running 5 tests`, `5 passed`，0s |
| V3 无桩 | PASS | 脚本 `PASS V3`；`grep -rniE 'todo!|unimplemented!|TODO|FIXME'` 无匹配 |
| V4 无 unsafe | PASS | 脚本 `PASS V4`；`lib.rs:6` `#![forbid(unsafe_code)]` |
| V5 追踪标注 | PASS | `lib.rs:1-4` `//! Trace: FND-04. Parity: framework/config.py; go_hive/.../hivehome` |
| V6 行为抽检 | PASS | 见下表；路径断言为 `Path` 精确相等，非只 `is_ok()` |
| V7 错误路径 | PASS | `HomeError` 显式变体（`lib.rs:19-28`）；`resolve_at("") -> Empty` 有测试（`lib.rs:295-298`）；`expand_user` 对未知用户返回 `NoSuchUser`。`NoHome`/`NoSuchUser`/`Io` 分支无测试，见缺口 2 |
| V8 契约 | PASS（有记录缺口） | `HIVE_HOME` 解析、`~` 展开、`~/.hive` 默认、磁盘目录树与 `framework/config.py:42-205` 逐项对应；缺口 1 |
| V9 无自证 | PASS | 无弱断言/空测试；`layout_paths_match_upstream` 断言 15 条精确路径 |
| V10 清晰性 | PASS | 命名对应 GLOSSARY（`Home`/`Colony`/`HiveHome` 前缀）；`queen_*`/`colony_*` 与上游函数同名 |

## 抽检的行为

| 上游 | Rust | 测试 | 结论 |
| --- | --- | --- | --- |
| `config.py:42-46`：`HIVE_HOME` 非空则 `expanduser()`，否则 `Path.home()/".hive"` | `resolve()`（`lib.rs:95-103`）用 `var_os` 且过滤空串；`default_root()` = home/.hive | `resolve_at_makes_absolute`；空串过滤逻辑无直接测试 | 一致（补测见缺口 2） |
| `config.py:86-205` 路径矩阵（queen/colony/tracker/seed/worker/memory） | `Home` 方法（`lib.rs:158-281`） | `layout_paths_match_upstream` 逐条断言（`/queens/q/sessions/s`、`colonies/c/tracker/tracker.db` 等 15 条） | 一致 |
| Python `Path.expanduser()`：`~`、`~/x`、绝对路径、相对路径不动 | `expand_with_home`（`lib.rs:57-73`） | `expand_common_forms` 四个分支 | 一致 |
| 凭据/密钥目录私有（Go `hivehome.EnsureDirs`；上游无等价 Python） | `ensure_dirs` 创建 10 个目录，`unix` 下 credentials/secrets `0700`（`lib.rs:134-156`） | `ensure_dirs_creates_private_dirs` 断言 `mode & 0o777 == 0o700` | 一致（Go 参考） |

## 缺陷与缺口

1. **缺少上游路径助手**：`framework/config.py` 的 `colony_queen_sessions_dir`（`config.py:170-173`）、`resolve_hive_paths_in_text` / `resolve_hive_paths_deep`（`config.py:56-83`）在 Rust 中无对应；前者可由已有 `colony_queen_session_dir` 组合，后者（`~/.hive` 文本替换）在 hive-home/hive-conf 均未实现。FND-04 标 `done`，建议补任务或降级状态。
2. **错误分支缺测试**：`NoHome`（HOME/USERPROFILE 均空）、`NoSuchUser`（`~unknown/x`）、`ensure_dirs` 的 `Io` 分支没有单元测试；`resolve()` 对空 `HIVE_HOME` 回退默认根也无测试。行为实现存在，证据不足。
3. **`platform()` 与 `Home::platform` 重复**：hive-home `lib.rs:129-131` 与 hive-foundation `platform::platform_tag` 输出格式相同（`os/arch`），需确定唯一来源，避免后续分叉。
4. `ensure_dirs` 的 0700 是 Go 行为而非 Python `config.py` 行为；属扩展，需在差异清单标注（R-016 安全方向正确）。

## 复跑命令

```sh
cd /Users/mac/hive/hive_rust
bash scripts/verify-crate.sh hive-home 180
cd rust && cargo test -p hive-home
```
