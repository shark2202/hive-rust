# 交付报告（DELIVERY）

> 依据 ADR-013：本文件区分「worker 证据」「独立 verifier PASS」「未交付」。最后更新：2026-11-30。

## 1. 已交付（独立验收 PASS，24 个 crate）

24 个 crate 由独立 verifier 运行判据并给出 `Verdict: PASS`：

- 基础设施：`hive-types`、`hive-home`、`hive-conf`、`hive-foundation`
- 数据层：`hive-schemas`、`hive-storage`、`hive-tracker`、`hive-tasks`、`hive-skills`、
  `hive-credentials`、`hive-session`、`hive-triggers`、`hive-ratelimit`、`hive-memory`、`hive-eventbus`
- 运行时：`hive-llm`、`hive-llm-transport`、`hive-tools`
- HTTP/CLI/加载：`hive-server-sessions`、`hive-server-queens`、`hive-cli`、`hive-app`、`hive-loader`、`hive-streamtoken`

证据：`docs/verification/*.md`、`docs/verification/regressions.md`、`STATUS.md`。

## 2. 已实现、待独立验收

| crate | 测试数 | 说明 |
| --- | ---: | --- |
| hive-agentloop | 139 | 已按 verifier FAIL 修复，待复验 |
| hive-mcp | 80 | PASS |
| hive-server | 64 | stall_check 已修，待复验 |
| hive-colony | 96 | PASS |
| hive-queen | 113 | 提示词黄金 fixture/ID/update_profile 已修，待复验 |
| hive-orchestrator | 72 | Draft7 schema/非对象错误已修，待复验 |
| hive-maintenance | 63 | PASS |
| hive-sentinel | 141 | PASS（flaky 已消除） |
| hive-pipeline | 9 | 已按 verifier FAIL 修复，待复验 |
| hive-server-config | 31 | verifier-g 进行中（1 ignored） |
| hive-channels | 81 | verifier-g 进行中 |
| hive-server-app | 6 | 组合入口；待 verifier |
| hive-server-sessions/queens/loader/streamtoken | 70/31/101/66 | PASS |

## 3. 当前全工作区门禁

`cargo fmt/clippy/test` + contracts + no-stubs 全 PASS；2664 tests / 100 targets；
OpenAPI 覆盖 197/226；`rust-anything app replay` 1/1（version）。证据：
`docs/evidence/2026-11-30-full-gates.md`。

## 3.1 进行中

- `hive-server-sessions`、`hive-server-queens`、`hive-server-config`：HTTP 路由组。
- `hive-loader`、`hive-channels`、`hive-streamtoken`。
- `hive-server-app` 组合入口、`hive serve/open/chat` CLI 接线。
- `rust-anything` 整机录制/回放、`app lift`。
- G5（`aden-tools` 104 个集成工具）仍为 Phase 2。

## 4. 已知差异（合法、已记录）

- 版本字符串 `1.0.15-rs.1`（ADR-014）。
- 日志文本/CLI help 排版与 argparse 不完全逐字一致（ADR-003）。
- 动态导入/eval 单元使用显式注册表（ADR-006）。
- `max_tool_result_chars` 提供 raw 值 + 整型 helper（REG-014）。
- `SessionState` 含未知字段时键序不同（JSON 语义等价，REG-023）。

## 5. 未交付 / 阻塞

- G5 `tools/` 包（104 个 SaaS/浏览器/PDF 工具）未开始。
- GitHub Actions 因创建仓库的 OAuth token 缺 `workflow` scope 暂存
  `docs/ci/ci.yml.pending`；本地门禁可复跑。
- 完整 226/226 OpenAPI 操作覆盖尚未达到；server 路由组进行中。
- `rust-anything app record/replay/lift` 尚未执行（依赖可运行 server）。

## 6. 复跑

```sh
cd /Users/mac/hive/hive_rust
bash scripts/check-contracts.sh
bash scripts/check-no-stubs.sh
bash scripts/verify-all.sh          # 机械门禁
bash scripts/checkpoint.sh --fast   # 计数快照
```

独立验收结论以 `docs/verification/<crate>.md` 的 `Verdict` 为准。
