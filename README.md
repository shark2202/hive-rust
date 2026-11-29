# Hive Rust

Hive 后端（`aden-hive` 核心）的独立 Rust 重写。目标是与 Python 后端**行为对等**，最终以纯 Rust
二进制交付，不再依赖 Python 运行时。

- 上游源码（只读参考）：`aden-hive/hive`，提交 `530c47564a624af8c4731dc978a65b9820cbc6e5`
- 上游版本：`aden-hive 1.0.15`
- 本仓库：`github.com/shark2202/hive-rust`（公开）
- 许可证：Apache-2.0（见 `LICENSE`、`NOTICE`）

## 先读什么

| 文件 | 作用 |
| --- | --- |
| [`GOAL.md`](GOAL.md) | 交付契约：范围、验收标准（G0–G5）、质量门禁、可追溯性规范 |
| [`MAP.md`](MAP.md) | 任务分解与状态看板（唯一计划源，带依赖、证据、认领规则） |
| [`DECISIONS.md`](DECISIONS.md) | 架构决策记录（ADR，只追加、不重编号） |
| [`TRACEABILITY.csv`](TRACEABILITY.csv) | Python 单元 → Rust 目标 → 契约 → 测试 → 证据 的机器可读映射 |
| [`GLOSSARY.md`](GLOSSARY.md) | 领域术语与 Rust 命名约定 |
| [`RULES.md`](RULES.md) | 移植规则（每条行为修正都追加到这里） |
| [`STATUS.md`](STATUS.md) | 当前实测状态（每个检查点刷新；区分 worker 证据与独立验收） |
| [`GOVERNANCE.md`](GOVERNANCE.md) | 过程/结果/时间治理；独立验收与回归规则 |
| [`docs/analysis/whole-app-plan.md`](docs/analysis/whole-app-plan.md) | rust-anything 全量分析报告（47 个单元） |

## 目录

```
hive_rust/
├── GOAL.md / MAP.md / DECISIONS.md / GLOSSARY.md / RULES.md / STATUS.md
├── TRACEABILITY.csv
├── contracts/            # 对等验收契约（来自上游/go 移植的 OpenAPI、AsyncAPI、CLI surface 等）
├── reference/            # 固定版本的 Python 参考快照（不提交；用 scripts/fetch-reference.sh 重建）
│   ├── SOURCE.md
│   └── MANIFEST.sha256
├── docs/analysis/        # rust-anything 分析输出（可复现）
├── scripts/              # 参考快照、契约检查、对等统计
└── rust/                 # Cargo workspace（rust-anything 约定：<repo>/rust）
    ├── Cargo.toml
    ├── app/              # `hive` 二进制（Rust front door）
    ├── app-cases/        # rust-anything 录制的整机行为用例
    ├── crates/           # 按上游包/领域拆分的库
    └── MAP.md            # `rust-anything map --write` 生成的实测端口图
```

## 构建与验证

```sh
cd rust
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo build --release -p hive-app
```

契约与对等门禁：

```sh
./scripts/check-contracts.sh      # OpenAPI/CLI surface/traceability 覆盖率
./scripts/parity-report.sh        # 生成 STATUS 中的对等计数
```

## 状态

见 [`STATUS.md`](STATUS.md)。本仓库按 `MAP.md` 的波次推进；任何未验证项不得写成“已完成”。
