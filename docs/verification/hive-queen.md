# Verification: hive-queen

- Date: 2026-11-30
- Verifier: independent-verifier（ADR-013 / R-030–R-035；默认 FAIL）
- Verdict: **FAIL**
- Commit: `7f1689d`（机械门禁 2026-11-30 01:25 重跑）
- Upstream: `framework/agents/queen/`（`queen_profiles.py`、`nodes/__init__.py`、`soul.py`、`timeline.py`、`reflection_agent.py`、`memory_log.py`、`recall_selector.py` …）与 `framework/server/queen_orchestrator.py`（提示词装配）
- Reference: `go_hive/go-hive/internal/queen/`
- MAP: RT-10（`in_progress`）

## 判据结果

| 判据 | 结果 | 证据（命令/行号/输出摘要） |
| --- | --- | --- |
| V1 构建与 lint | PASS | `scripts/verify-crate.sh hive-queen 300`：V1a/V1b PASS |
| V2 测试 | PASS | 同上：`107 passed, 0-1s` |
| V3 无桩 | PASS | 脚本 V3 PASS；无 `todo!`/`unimplemented!` |
| V4 无 unsafe | PASS | 脚本 V4 PASS；`#![forbid(unsafe_code)]` |
| V5 追踪标注 | PASS | `src/lib.rs:1-2`（模块文档）+ `phase.rs`/`profile.rs` 顶部 `Trace: RT-10` 与上游路径 |
| V6 行为抽检 | **FAIL（部分通过）** | 阶段顺序、CRM gating、profile schema、slugify、retired title 均对；但两套阶段提示词与 Python **不是字节等价**，且现有测试未锁定上游黄金文本；`is_valid_queen_id` 的 `$` 语义与 Python 不同 |
| V7 错误路径 | PASS | profile YAML 语法/字段错误 → `QueenError`（`profile.rs:86-100,220-245`）；`list_queens` 跳过坏的磁盘 profile（`profile_store.rs:297-302`），与 Python `try/except` 一致；create 重名 → `AlreadyExists` |
| V8 契约 | **FAIL** | GOAL G2 要求“提示词装配有黄金用例”；当前测试仅断言片段/顺序（`phase.rs:589-615`），未与上游文本比对；`queen-profile.schema.json` 的字段校验仅在 `ProfileKind::Default` 生效（合理），但提示词装配契约缺位 |
| V9 无自证 | PASS | 测试断言具体字段/顺序/错误文本；无录制写死 |
| V10 清晰性 | PASS | 模块命名与 GLOSSARY 一致 |

## 抽检的行为

| 上游行为 | 上游证据 | Rust 现状 | 结论 |
| --- | --- | --- | --- |
| 两阶段提示词装配顺序：independent = character+role+tool+**always+independent**；colony = character+role+tool+**colony+always** | `framework/server/queen_orchestrator.py:1170-1185` | `phase.rs:163-195` 完全同序；测试 `phase_prompts_keep_upstream_ordering`（`phase.rs:589-603`）断言 `# Tools` < `# System Rules` < `## Independent execution`，colony `## Delegation loop` < `# System Rules` | 顺序一致 |
| 提示词**文本**（character core / role / tools / behavior / delegation / CRM 段落） | `nodes/__init__.py:151-771` 的模块级字符串；CRM 段落由 `CRM_IN_THIS_BUILD` 拼接 | `phase.rs:278-537` 的 `QUEEN_*` 常量；`role_prompt`/`behavior_always`/`behavior_colony` 拼接 | **不一致（仅空白布局）**：以 Python `ast` 求值模块常量、Rust `r#"..."#` 正则提取后比较，4 个完整提示词 `normalized_equal=True` 但 `exact_equal=False`。例：`QUEEN_TOOLS_INDEPENDENT` Python 长度 1788、Rust 1762，首个差异 `wants   persistent`（Python，反斜杠续行保留缩进空格）vs `wants persistent`（Rust） |
| CRM 开关：independent 提示词出现 “GTM work plans the CRM”，colony 出现 “shared team CRM”，工具集追加 `crm_summary` | `nodes/__init__.py:257,750`；`queen_orchestrator.py:1184` | `phase.rs:77-131,196-232`；测试 `crm_flag_gates_crm_passages_and_tool`（`phase.rs:607-627`）断言包含/排除与工具集合 | 一致 |
| legacy phase：`working/reviewing→colony`、`incubating→independent`，当前名直通 | `framework/tools/queen_lifecycle_tools.py:94-107` | `phase.rs:61-70` 逐项相同；测试 `legacy_phase_names_normalize`（`phase.rs:555-575`） | 一致 |
| default profile 校验：name/title 非空、hidden_background 三字段、portrait 四基础字段、behavior_triggers/examples 至少 1、未知字段拒绝 | `contracts/queen-profile.schema.json` | `profile.rs:124-245`（`deny_unknown_fields` + `issues`）；测试 `missing_name_and_title_are_reported`、`missing_hidden_background_field_is_reported`、`portrait_requires_all_four_base_fields`、`empty_behavior_triggers_and_examples_are_invalid`、`unknown_top_level_field_is_rejected`（`profile.rs:472-552`）均断言具体错误文本 | 一致 |
| `_persona_only` 去掉 `default_tool_categories`/`default_preset_skills` | `queen_profiles.py:74,141-143` | `profile.rs:104-115`；测试 `persona_only_strips_capabilities_and_round_trips`（`profile.rs:570-580`） | 一致 |
| `_slugify_queen_id`：`[^a-z0-9]+→_`、`strip("_")[:40]`、非空加 `queen_`、空串回退 `custom_<5位>` | `queen_profiles.py:281-292` | `profile.rs:394-421`；测试 `slugify_ascii_and_cjk_are_deterministic`（`profile.rs:595-603`）断言 `Head of Growth→queen_head_of_growth`、`queen_growth→queen_growth`、CJK `queen_custom_#####` | 一致；CJK 回退用 FNV-1a 而非 Python 的进程盐化 `hash()`（已在 `profile.rs:14-17` 记录） |
| `_SUPERSEDED_TITLES`：仅 `queen_sales: {"Head of Sales"}` 被替换为 catalog title | `queen_profiles.py:347-360` | `profile_store.rs:198-213` | 一致 |
| `_QUEEN_ID_RE = ^[a-z0-9][a-z0-9_-]{0,62}$` + `re.match` | `queen_profiles.py:278,312` | `profile.rs:362-376` 用 `regex::Regex::is_match` | **不一致（边界）**：Python `$` 也匹配末尾换行，`"abc\n"` 通过；Rust regex `$` 只匹配串尾，`"abc\n"` 拒绝（探针见下） |

### 独立复跑（提示词与 ID）

提示词比较脚本：`/tmp/verify_queen_prompts.py`（Python `ast` 求值 `nodes/__init__.py` 的 `_queen_*` 常量，含 `CRM_IN_THIS_BUILD` 分支；Rust 侧用 `const QUEEN_*: &str = r#"..."#` 提取，再按 `queen_orchestrator.py:1170-1185` 的顺序拼接）。实测输出：

```text
MATCH  QUEEN_CHARACTER_CORE py=529 rs=529
DIFF   QUEEN_ROLE_INDEPENDENT py=2012 rs=2016
   py='... clarifications. When the user clearly wants persistent...'
   rs='... clarifications.\n\nWhen the user clearly wants persistent...'
DIFF   QUEEN_TOOLS_INDEPENDENT py=1788 rs=1762
   py='... the user wants   persistent / recurring ...'
   rs='... the user wants persistent / recurring ...'
DIFF   QUEEN_BEHAVIOR_ALWAYS_REST py=7565 rs=7541
DIFF   QUEEN_ROLE_COLONY_CRM py=1959 rs=1935
DIFF   QUEEN_DELEGATION_STEPS py=2782 rs=2671
DIFF   QUEEN_PROMOTE_STEP_CRM py=354 rs=342
DIFF   QUEEN_COLONY_RULES py=2139 rs=2095
DIFF   QUEEN_BEHAVIOR_ALWAYS(base) py=3485 rs=3485 (position 1491: "renders them " vs "renders them\n")
DIFF   prompt independent crm=False py=18820 rs=18774 normalized_equal=True
DIFF   prompt independent crm=True  py=19275 rs=19229 normalized_equal=True
DIFF   prompt colony crm=False      py=20869 rs=20690 normalized_equal=True
DIFF   prompt colony crm=True       py=24350 rs=24135 normalized_equal=True
```

ID 探针（链接 `libhive_queen-*.rlib`）：

```text
PROBE "abc"     true
PROBE "abc\n"   false      # Python: true
```

## 缺陷与缺口

1. **[FAIL] 阶段提示词与上游不是字节等价，且没有黄金用例。** 4 个完整提示词在折叠空白后与 Python 完全相同（内容未丢失），但换行/空格布局不同（例如 Python 反斜杠续行把多行压成一行，Rust 保留/插入了 `\n\n`）。系统提示词是发给 LLM 的请求体（ADR-003：LLM 行为以“发给供应商的请求”为对等对象），GOAL G2 明确要求“提示词装配有黄金用例”。现有测试只断言顺序/片段，无法发现此类漂移。建议：把上游提示词按 `(has_vision, crm)` 生成黄金 fixture，测试逐字节比较；若团队接受空白归一化，则需新增 ADR 记录该差异并冻结归一化规则。
2. **[FAIL] `is_valid_queen_id` 的 `$` 语义与 Python 不同。** Python `re.match(r"^...$", "abc\n")` 为 true（`$` 可匹配末尾换行），Rust `regex` 为 false。影响 `create_queen_profile` / `load_queen_profile` / `materialize_default_queen` / `set_queen_removed` 的边界接受行为。复现：`/tmp/queen_id_probe`；Python `re` 对照。建议改为显式拒绝/接受并在测试中锁定，或改用 `\z` 并对齐上游。
3. **缺口（未在 RT-10 声明范围）**：`update_queen_profile`（Python `queen_profiles.py:392-427`，浅合并 + dict 深合并 + 原子写）未移植；若 SRV-04 的 profile PATCH 需要，需补实现与测试。
4. 记录性：CJK 名称回退 id 用 FNV-1a（Python 为进程盐化 `hash()`）；意图是跨进程确定性，已记录，但严格说同一输入会产生与上游不同的 id（上游自身跨进程也不稳定）。需用户/ADR 确认。
5. 记录性：`DefaultQueens::from_dir` 对坏文件“首错即返回”，Python `_load_default_queens` 是“记录并跳过”。差异在 `profile_store.rs:30-34` 有注释；仅影响自带目录的损坏场景，磁盘 catalog 的 `list_queens` 仍跳过坏 profile。

## 复跑命令

```sh
cd /Users/mac/hive/hive_rust
bash scripts/verify-crate.sh hive-queen 300        # 机械门禁：PASS（107 tests）

uv run --no-project --python 3.12 python -I /tmp/verify_queen_prompts.py   # 提示词字节比较
cd rust
R=$(ls -t target/debug/deps/libhive_queen-*.rlib | head -1)
rustc --edition 2024 /tmp/queen_id_probe.rs -L dependency=target/debug/deps \
  --extern hive_queen="$R" -o /tmp/queen_id_probe && /tmp/queen_id_probe
python3 - <<'PY'
import re
r = re.compile(r"^[a-z0-9][a-z0-9_-]{0,62}$")
print(bool(r.match("abc\n")))   # True
PY
```

> 探针源码：`/tmp/verify_queen_prompts.py`、`/tmp/queen_id_probe.rs`（临时文件）。建议把“提示词黄金 fixture”与“`abc\n` id”固化为测试（REG-030/REG-031）。
