# 实测状态（STATUS）

> 只写**实测**结果；未运行 = `未运行`。每个检查点刷新。证据命令必须可复跑。
> 最近更新：2026-11-29

## 0. 环境与工具链

| 项 | 实测 |
| --- | --- |
| rust-anything | `5.0.2`（`cargo install rust-anything --locked`，2026-11-29） |
| agent setup | Claude Code / Codex / OpenCode：MCP + skill 已注册（`rust-anything setup`） |
| doctor | 必需项全绿；`mcp server` 24 tools；`Claude Code mcp/skill` ok |
| Rust | cargo 1.97.1；edition 2024；MSRV 1.97 |
| Node | v24.21.0 |
| Python（参考） | 上游要求 3.11+；项目 `.python-version` = 3.11；通过 `uv` 运行 |
| Go（参考/契约） | go1.26.11 |

## 1. 源码基线

| 项 | 值 |
| --- | --- |
| 上游提交 | `530c47564a624af8c4731dc978a65b9820cbc6e5` |
| 快照文件 | 583（`reference/MANIFEST.sha256`） |
| rust-anything 分析 | 292 源文件 / 93,692 行 / 240 测试文件 / 47 单元 |
| 分析就绪度 | 17 ready / 26 caution / 4 blocked |
| 形态 | server（CLI：`hive`、`hive-cred`；HTTP：226 操作 / 181 paths） |
| 契约 | OpenAPI 181 paths / 226 ops；CLI surface `hive`、`hive-browser` |

## 2. 里程碑状态

| 验收 | 状态 | 证据 |
| --- | --- | --- |
| G0 基础设施 | 进行中（7/16 done，4 in_progress） | `cargo test --workspace` → 40 passed；clippy exit 0；contracts PASS |
| G1 数据/领域 | 未开始 | — |
| G2 运行时 | 未开始 | — |
| G3 HTTP | 未开始 | — |
| G4 CLI/整机 | 未开始 | — |
| G5 工具生态 | 未开始（Phase 2） | — |

### W1 数据层实测（worker 证据候选，待独立验收）

> 依据 ADR-013：以下数字是实现方/协调方运行结果，**不是最终验收**。
> 独立 verifier 报告在 `docs/verification/<crate>.md`；只有 `Verdict: PASS` 才可标 done。

| crate | tests | 状态 |
| --- | ---: | --- |
| hive-schemas | 56 | PASS |
| hive-storage | 139 | PASS |
| hive-skills | 232 | PASS |
| hive-credentials | 87 | PASS |
| hive-tasks | 79 | PASS |
| hive-triggers | 59 | PASS |
| hive-ratelimit | 65 | PASS |
| hive-session | 15 | PASS（冷会话/状态，fork/report 待做） |
| hive-eventbus | 64 | PASS |
| hive-tracker | 编译中 | tracker agent 进行中 |
| hive-memory | 进行中 | memory agent |
| hive-llm / hive-llm-transport | 进行中 | llm agents |

合计（已绿）：`1163` tests；Rust 198 文件 / 77,519 行。命令：
`cargo test -p <crate>`；汇总见 `scripts/parity-report.sh`。

### G0 实测明细（2026-11-29）

| 检查 | 结果 |
| --- | --- |
| `cargo fmt --all --check` | PASS |
| `cargo clippy --workspace --all-targets -- -D warnings` | PASS（exit 0） |
| `cargo test --workspace` | PASS：40 tests |
| `scripts/check-contracts.sh` | PASS（181 paths / 226 ops；536 rows / 536 ref files；0 incomplete） |
| `scripts/check-no-stubs.sh` | PASS |
| `hive --version` | `hive 1.0.15-rs.1` |
| `hive --help` | 10 个子命令 + `--model` 默认值 |
| `hive serve` | 显式报未实现，exit 2（不伪造成功） |
| 已移植 crate | hive-types、hive-foundation、hive-home、hive-conf、hive-cli、hive-app |

## 3. 已交付（有证据）

| 交付 | 证据 |
| --- | --- |
| rust-anything 安装与 agent 配置 | `rust-anything --version` → `5.0.2`；`rust-anything doctor` → 必需项全绿，24 tools |
| 上游参考快照固定 | `reference/MANIFEST.sha256`（583 行）；`shasum -a 256 -c` 待跑 |
| 整机分析报告 | `docs/analysis/whole-app-plan.md`、`docs/analysis/whole-app.json` |
| 目标/计划/决策/规则/术语落盘 | `GOAL.md`、`MAP.md`、`DECISIONS.md`、`RULES.md`、`GLOSSARY.md` |
| 对等契约快照 | `contracts/`（OpenAPI/AsyncAPI/CLI/配置/环境/Schema/SSE） |

## 4. 当前前沿

- W0：Cargo workspace、foundation crates、`hive` 二进制骨架、CI。
- 公开仓库：`github.com/shark2202/hive-rust`（初始化后推送）。

## 4.1 独立验收（ADR-013，verifier 报告）

| crate | Verdict | 依据 |
| --- | --- | --- |
| hive-foundation | PASS | docs/verification/hive-foundation.md |
| hive-home | PASS | docs/verification/hive-home.md |
| hive-eventbus | PASS | docs/verification/hive-eventbus.md |
| hive-llm | PASS | docs/verification/hive-llm.md |
| hive-llm-transport | PASS | docs/verification/hive-llm-transport.md |
| hive-memory | PASS | docs/verification/hive-memory.md |
| hive-ratelimit | PASS | docs/verification/hive-ratelimit.md |
| hive-tools | PASS | docs/verification/hive-tools.md |
| hive-triggers | PASS | docs/verification/hive-triggers.md |
| hive-conf | FAIL → 已修复，待复验 | REG-012/014；`max_tool_result_chars_raw`、float 拒绝 |
| hive-session | FAIL → 已修复，待复验 | REG-010/011/016；权威 state schema、0600、seq partials |
| hive-types | FAIL → 已修复，待复验 | 新增 id 校验与精确版本测试 |
| hive-app | FAIL → 已修复，待复验 | 新增 7 个二进制契约测试 |
| hive-cli | FAIL → 已修复，待复验 | 命令树由契约生成（47 路径） |
| hive-schemas/storage/tracker/tasks/skills/credentials | 待 verifier-b | — |
| hive-agentloop / hive-mcp | 机械 PASS，待语义 verifier | 132 / 80 tests |

**当前 23 个 crate，1854 tests（worker 证据候选）**；`scripts/verify-crate.sh` 机械门禁 17/23 通过，进行中的 crate 见 MAP。

## 5. 已知差异 / 风险

| 项 | 状态 |
| --- | --- |
| `reference/` 不提交，需本地重建 | 按 ADR-001 |
| 4 个 blocked 单元（动态代码） | 按 ADR-006 用显式注册表替代 |
| LLM 非确定性 | 按 ADR-012 用假服务/录制 |
| `tools/`（G5）未开始 | Phase 2，总目标仍包含 |
| GitHub CI 尚未激活 | token 缺 `workflow` scope；`docs/ci/ci.yml.pending` 已保存，`gh auth refresh -s workflow` 后执行 `scripts/install-ci.sh` |

## 6. 复跑命令

```sh
cd /Users/mac/hive/hive_rust
rust-anything --version
rust-anything doctor
cd reference && shasum -a 256 -c MANIFEST.sha256 | tail -3
cd ../rust && cargo fmt --all --check && cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace
```
