# Verification: hive-skills

- Date: 2026-11-30
- Verifier: independent-verifier（ADR-013 / R-030–R-035；默认 FAIL）
- Verdict: **PASS**（首轮 `88491e2` 为 FAIL；REG-021 已修复并提交 `da6332f`）
- Commit: `da6332f`
- Upstream: `framework/skills/`（parser、models、discovery、trust、overrides、config、defaults、catalog、manager、installer、install_requests、live_reload、tool_gating、registry、skill_writer、external）
- Reference: `go_hive/go-hive/internal/skills/`

## 判据结果

| 判据 | 结果 | 证据（命令/行号/输出摘要） |
| --- | --- | --- |
| V1 构建与 lint | PASS | `cargo fmt -p hive-skills -- --check` rc=0；clippy rc=0（`/tmp/final-clippy-hive-skills.log`） |
| V2 测试 | PASS | `cargo test -p hive-skills` rc=0：`233 passed; 0 failed`（`/tmp/reverify-test-hive-skills.log`，`da6332f`） |
| V3 无桩 | PASS | 非测试源码无 `todo!`/`unimplemented!` |
| V4 无 unsafe | PASS | `lib.rs` 含 `#![forbid(unsafe_code)]`；无 unsafe 块 |
| V5 追踪标注 | PASS | `src/lib.rs:1-10` 标注 `Trace: DATA-07` 与上游文件/参考 |
| V6 行为抽检 | PASS | 见「抽检的行为」（frontmatter、discovery、trust、overrides、tool gating、installer） |
| V7 错误路径 | PASS | 修复后 `TrustedRepoStore::trust/revoke` 返回 `io::Result` 并传播保存失败，`TrustGate::filter_and_gate` 亦返回 `std::io::Result`；只读目录探针 → `err=Permission denied (os error 13)`；新增 `trust_save_failure_is_reported` 测试。其余错误路径（git clone 超时/非零、只读 EnvVarStorage、installer 清理）与上游一致 |
| V8 契约 | PASS | `SKILL.md` frontmatter 语义（含 `_try_fix_yaml`、`metadata.visibility`、`allowed-tools` 标量提升）与 Python 输出逐字段一致；`trusted_repos.json`/`skills_overrides.json` 形状一致 |
| V9 无自证 | PASS | 独立用 Python `parse_skill_md` 解析同一文件并对比字段；trust 写失败用只读目录实测 |
| V10 清晰性 | PASS | 命名符合 GLOSSARY（`Skill`、`ParsedSkill`、`TrustGate`、`Provenance`） |

## 抽检的行为

| 上游（Python） | Rust | 测试 | 结论 |
| --- | --- | --- | --- |
| `parse_skill_md`：`split("---",2)`、YAML 失败后 `_try_fix_yaml`、缺 description 返回 `None`、缺 name 回退目录名、`metadata.visibility` 标量/列表归一 | `parser.rs:32-177` | `happy_path`、`missing_description_returns_none`、`unquoted_colon_values_are_fixed_up`、`missing_name_falls_back_to_directory`、`visibility_*`、`bom/crlf/non_ascii` 断言具体字段；独立 Python 对比：`name/description/license/compatibility/allowed_tools/visibility/metadata/body` **完全相同** | 一致 |
| `SkillDiscovery`：扫描序 framework→preset→user(.agents→external→HIVE_HOME)→extra→project(.agents→.hive)，后写覆盖；`_SKIP_DIRS`；`max_depth/max_dirs`；碰撞保留首位置 | `discovery.rs:20-324` | `scan_order_matches_contract`（8 个目录顺序）、`project_overrides_user_cross_client`、`hive_specific_overrides_cross_client_in_same_scope`、`skips_git_and_node_modules`、`max_depth_limit`、`max_dirs_limit_keeps_first_skills`、`follows_symlinked_skill_directories_only` | 一致 |
| `TrustedRepoStore`：加载缺失/损坏为空；`trust` 覆盖同 key 保位置；`_normalize_remote_url`（SCP/URL/.git/lower）；localhost/own_remotes 匹配；trust gate 分类与 headless 拒绝 | `trust.rs:60-460` | 测试断言分类枚举、repo_key 归一化、glob 匹配、headless 决策；见 REG-021 的写失败差异 | 语义一致，错误路径不一致 |
| `SkillOverrideStore`：`is_disabled` 主开关 + 显式 enabled 反转；`upsert` 抬墓碑；`save` 排序键、无尾换行、0600 | `overrides.rs:183-299` | `upsert_save_roundtrip`、`is_disabled_*`、`save_*` 断言具体 JSON/行为 | 一致 |
| `augment_catalog_for_tools`：前缀匹配、body 去 frontmatter、block 顺序、空 base 无前导空行 | `tool_gating.rs:56-136` | `browser_tool_appends_stripped_body`、`preset_skill_is_found_and_empty_base_has_no_leading_blank`、`blocks_follow_table_order`、`missing_bundled_root_leaves_catalog_unchanged` | 一致 |
| `installer`：git clone 深度/超时/错误文本、`_rewrite_name_in_skill_md` 尽力而为、notice sentinel 写失败吞掉 | `installer.rs:470-640` | `installer.rs` 测试断言 `SkillError` 文本与降级行为 | 一致 |

### 独立重算（V9）

```sh
# 同一 SKILL.md 的 Python/Rust 字段对比（含 unquoted colon 自动修复 + visibility 去空白）
cd reference && PYTHONPATH=. uv run --no-project --with 'pyyaml==6.*' python -c \
 'from pathlib import Path; from framework.skills.parser import parse_skill_md; p=parse_skill_md(Path("/tmp/verify-interop/skills/demo/SKILL.md"),"project"); print(p.name,p.description,p.compatibility,p.allowed_tools,p.visibility,p.metadata,p.body)'
# Rust 探针输出逐字段相同
# trust 写失败：只读目录下 Python 抛 PermissionError；Rust trust() 静默
```

## 缺陷与缺口

1. **REG-021（已修复并提交 `da6332f`）**：首轮 `trust/revoke` 用 `let _ = self.save()` 吞掉持久化失败，且注释误称上游为 best-effort；实测 Python `_save` 抛 `PermissionError`。现 `trust` 返回 `io::Result<()>`、`revoke` 返回 `io::Result<bool>`、`filter_and_gate` 返回 `std::io::Result<Vec<ParsedSkill>>` 并传播，新增 `trust_save_failure_is_reported`。独立复现：只读目录 → `rust trust err=Permission denied (os error 13)`（Python 同为 `PermissionError`）。
2. 记录性说明：`overrides.save()` 返回 `io::Result`，错误可传播；未发现其它吞掉上游错误的分支。
3. 记录性说明：Python 在解析/发现时通过 `log_skill_error` 输出 warning；Rust 无对应日志（不可观察契约，ADR-003），不影响验收。

## 复跑命令

```sh
cd /Users/mac/hive/hive_rust/rust
CARGO_TARGET_DIR=target-verifier cargo fmt -p hive-skills -- --check
CARGO_TARGET_DIR=target-verifier cargo clippy -p hive-skills --all-targets -- -D warnings
CARGO_TARGET_DIR=target-verifier cargo test -p hive-skills
CARGO_TARGET_DIR=target-verifier cargo test -p hive-skills trust_save_failure_is_reported  # ok
```
