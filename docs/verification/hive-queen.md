# Verification: hive-queen

- Date: 2026-11-30（首轮 FAIL `7f1689d` → 复审 `f49cc36`）
- Verifier: independent-verifier（ADR-013 / R-030–R-035；默认 FAIL）
- Verdict: **PASS**
- Commit: `f49cc36`（复核时仓库 HEAD `241ab3c`；`f49cc36..HEAD` 未改动本 crate）
- Upstream: `framework/agents/queen/`（`queen_profiles.py`、`nodes/__init__.py`、`soul.py`、`timeline.py`、`reflection_agent.py`、`memory_log.py`、`recall_selector.py` …）与 `framework/server/queen_orchestrator.py`（提示词装配）
- Reference: `go_hive/go-hive/internal/queen/`
- MAP: RT-10（`in_progress`）

## 判据结果

| 判据 | 结果 | 证据（命令/行号/输出摘要） |
| --- | --- | --- |
| V1 构建与 lint | PASS | `scripts/verify-crate.sh hive-queen 300`（01:44）：V1a/V1b PASS |
| V2 测试 | PASS | 同上：`113 passed, 1s`（首轮 107） |
| V3 无桩 | PASS | 脚本 V3 PASS；无 `todo!`/`unimplemented!` |
| V4 无 unsafe | PASS | 脚本 V4 PASS；`#![forbid(unsafe_code)]` |
| V5 追踪标注 | PASS | `src/lib.rs:1-33`：`Trace: RT-09/RT-10` + 上游/Go/契约 |
| V6 行为抽检 | PASS | 提示词逐字节与 Python 一致（8 个文件）；id `$` 语义、profile CRUD/update 均对齐；见下表 |
| V7 错误路径 | PASS | profile YAML 语法/字段错误 → `QueenError`（`profile.rs:86-100,220-245`）；`list_queens` 跳过坏磁盘 profile（`profile_store.rs:394-397`）；create 重名 → `AlreadyExists`；update 非 mapping → `QueenError::message("... not a mapping")`（Python 对应分支抛 `AttributeError`，R-011 映射为 `Err` 并保留语义） |
| V8 契约 | PASS | `contracts/queen-profile.schema.json` 字段校验；提示词黄金 fixture 覆盖 GOAL G2；profile.yaml 读写为上游字段集合；差异均已记录（见「记录性」） |
| V9 无自证 | PASS | 测试断言具体字段/错误文本；提示词 fixture 由独立 AST 复算验证（非自产自验） |
| V10 清晰性 | PASS | 模块命名与 GLOSSARY 一致 |

## 首轮 FAIL 的修复复核

| 首轮缺陷 | 修复 | 独立复核证据 |
| --- | --- | --- |
| 阶段提示词与 Python 仅空白归一化后相等，缺黄金用例（REG-030） | 提示词片段移入 `src/phase_prompts_data.rs`（由 `tests/fixtures/phase_prompts/generate.py` 从上游 `nodes/__init__.py` 生成）；新增 `tests/phase_prompts_golden.rs` 对 4 组 `(has_vision, crm)` × 2 阶段逐字节比较 | ① 独立用 Python `ast` 求值上游模块（不复用生成器/fixture）写出 8 个文件：`/tmp/py_prompts/*.txt`；② 与提交的 fixture `cmp` **8/8 完全相同**（如 independent_crm0 18926B、colony_crm1 24493B）；③ 链接 `libhive_queen` 的探针写出 `build_phase_prompts` 输出，与 `/tmp/py_prompts` **8/8 MATCH**；④ `cargo test -p hive-queen --test phase_prompts_golden` → `1 passed` |
| `is_valid_queen_id("abc\n")` 与 Python `$` 语义不符（REG-031） | `profile.rs:366-378`：只剥离恰好一个末尾 `\n` 再匹配 | 探针 `"abc"→true`、`"abc\n"→true`、`"abc\r\n"→false`（与 Python `re` 一致）；测试 `queen_id_allows_one_trailing_newline_like_python_dollar`（`profile.rs:600-610`）覆盖 `abc\n`/`abc\n\n`/`abc\r\n`/`\nabc`/`abc\nx`/`\n` |
| `update_queen_profile` 未移植 | `profile_store.rs:285-346`：缺文件先 materialize；顶层浅合并、对象值一级深合并（`data[key].update(value)` 语义）；原子写并返回合并结果 | 测试 `update_merges_shallow_and_deep_merges_objects`（`profile_store.rs:665-703`）、`update_replaces_when_types_differ_and_adds_new_keys`、`update_materializes_default_when_missing`、`update_rejects_unknown_traversal_and_non_mapping`（`:705-780`）断言具体字段与落盘内容 |

## 抽检的行为

| 上游行为 | 上游证据 | Rust 现状 | 结论 |
| --- | --- | --- | --- |
| 提示词装配顺序：independent = character+role+tool+always+independent；colony = character+role+tool+colony+always | `framework/server/queen_orchestrator.py:1170-1185` | `phase.rs:176-204`；`phase_prompts_keep_upstream_ordering`（`phase.rs:369-384`） | 一致 |
| 提示词**字节**（character/role/tools/behavior/delegation/CRM，含 `CRM_IN_THIS_BUILD` 拼接） | `nodes/__init__.py:151-771` | `phase_prompts_data.rs` + `build_phase_prompts` | 一致：8/8 文件与独立 Python 复算逐字节相同 |
| CRM 开关：independent/colony CRM 段落 + `crm_summary` 工具 | `nodes/__init__.py:139-144,256-257,750`；`queen_orchestrator.py:1184` | `phase.rs:77-131,206-232`；`crm_flag_gates_crm_passages_and_tool`（`phase.rs:387-407`） | 一致 |
| legacy phase：`working/reviewing→colony`、`incubating→independent` | `framework/tools/queen_lifecycle_tools.py:94-107` | `phase.rs:74-83`；测试 `legacy_phase_names_normalize` | 一致 |
| default profile 校验（name/title、hidden_background、portrait、triggers/examples、未知字段拒绝） | `contracts/queen-profile.schema.json` | `profile.rs:124-245`；5 个测试断言具体错误文本 | 一致 |
| `_persona_only` 去 capability 键 | `queen_profiles.py:74,141-143` | `profile.rs:111-122`；`persona_only_strips_capabilities_and_round_trips` | 一致 |
| `_slugify_queen_id`（ASCII/CJK、40 字符、queen_ 前缀、空串回退） | `queen_profiles.py:281-292` | `profile.rs:399-424`；`slugify_ascii_and_cjk_are_deterministic` | 一致（CJK 回退见「记录性」#1） |
| `_SUPERSEDED_TITLES`（仅 queen_sales "Head of Sales"） | `queen_profiles.py:347-360` | `profile_store.rs:198-213` | 一致 |
| `_QUEEN_ID_RE` + Python `re.match` 的 `$` | `queen_profiles.py:278,312` | `profile.rs:366-378` + 新测试 | 一致（含 `abc\n` 边界） |
| `update_queen_profile`：顶层浅合并 + 一级 dict 深合并 + 原子写 | `queen_profiles.py:392-427` | `profile_store.rs:285-346` + 4 个测试 | 一致（非 mapping 的异常→`Err` 映射见「记录性」#3） |

### 复跑命令

```sh
cd /Users/mac/hive/hive_rust
bash scripts/verify-crate.sh hive-queen 300               # 113 tests, PASS
cd rust
cargo test -p hive-queen --test phase_prompts_golden      # 1 passed

# 独立复算（不经过仓库生成器）：
uv run --no-project --python 3.12 python -I /tmp/py_queen_prompts.py
for f in /tmp/py_prompts/*.txt; do b=$(basename "$f"); cmp "$f" \
  "crates/hive-queen/tests/fixtures/phase_prompts/$b" && echo "MATCH $b"; done

# Rust 运行时输出 vs 独立 Python：
R=$(ls -t target/debug/deps/libhive_queen-*.rlib | head -1)
rustc --edition 2024 /tmp/queen_prompt_probe.rs -L dependency=target/debug/deps \
  --extern hive_queen="$R" -o /tmp/queen_prompt_probe && /tmp/queen_prompt_probe
for f in /tmp/rs_prompts/*.txt; do b=$(basename "$f"); cmp "$f" "/tmp/py_prompts/$b" && echo "MATCH $b"; done

rustc --edition 2024 /tmp/queen_id_probe.rs -L dependency=target/debug/deps \
  --extern hive_queen="$R" -o /tmp/queen_id_probe && /tmp/queen_id_probe   # abc\n -> true
```

## 缺陷与缺口

无阻断项。记录性差异（均已在代码/测试记录，不改变可观察主路径）：

1. CJK slug 回退用 FNV-1a，Python 用进程盐化 `hash()`（`profile.rs:14-17,396-398`）。上游本身跨进程不稳定，确定性 FNV 是可移植的替代。
2. `DefaultQueens::from_dir` 对坏 YAML “首错即返回”，Python `_load_default_queens` 记录并跳过（`profile_store.rs:30-34` 注释）。磁盘 catalog 的 `list_queens` 仍跳过坏 profile，与 Python 一致。
3. `update_queen_profile` 遇到非 mapping 的 YAML：Python `data.get` 抛 `AttributeError`，Rust 返回 `QueenError`（R-011 的异常→`Err` 映射）；未发现调用方依赖异常类型。
4. 上游 `queen_node.system_prompt` 在 import 时构造（独立提示词组合）；Rust `queen_node_spec` 同步构造，`node_spec_tools_are_sorted_and_deduplicated` 覆盖。
5. YAML 落盘文本由 `serde_yaml` 生成，与 PyYAML 的引号/折行风格可能不同；上游按 `safe_load` 后内容比较（customized 判定），语义一致。

## 结论

首轮两项 FAIL（提示词字节、id `$`）与一项缺口（`update_queen_profile`）均已修复并有独立证据；机械门禁 113 tests 全绿。**Verdict: PASS**（RT-10 的 MAP 状态由主会话决定是否更新）。
