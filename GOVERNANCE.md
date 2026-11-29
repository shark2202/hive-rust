# 全流程治理（GOVERNANCE）

> 目标：过程质量 + 结果质量 + 时间/效率治理。依据 ADR-013：**声明不是证据，独立检查才是**。

## 1. 角色与职责（RASCI）

| 角色 | 负责 | 不负责 |
| --- | --- | --- |
| Coordinator（主会话） | 目标/计划/波次、认领、集成、对外报告 | 给自己的实现打 PASS |
| Worker（实现 agent） | 按判据实现、提交证据候选、修复 FAIL | 最终验收、修改 verifier 报告 |
| Verifier（独立 agent） | 运行判据、语义抽检、写 `docs/verification/*.md` | 修改实现、接受 worker 自评 |
| CI/脚本 | 机械门禁（fmt/clippy/test/contracts/no-stubs） | 替代语义验收 |

## 2. 过程质量门禁（每个任务）

1. **开工前**：在 `MAP.md` 写判据（命令、覆盖点、边界、反例、退出条件）。没有判据不开工。
2. **WIP 限制**：每个 worker 只做一个 crate；同一 crate 同时只有一个实现者。
3. **收敛规则**：worker 超过 45 分钟仍未 `cargo test` 全绿 → 必须缩小范围、提交当前状态并报告；
   verifier 超过 20 分钟 → 只对已运行的判据出报告，剩余标 `UNVERIFIED`。
4. **证据候选**：worker 报告必须含命令与输出摘要；不得写“应该/看起来/已覆盖”而无命令。
5. **独立验收**：verifier 默认 FAIL；PASS 必须逐条给证据。FAIL 回到 worker，修复后重新验收。
6. **回归**：每个手工发现的缺陷登记 `docs/verification/regressions.md` 并变成自动检查。
7. **检查点**：每个波次结束刷新 `STATUS.md`、`MAP.md`、`TRACEABILITY.csv`，运行 `scripts/verify-all.sh`，
   提交并推送；未验收内容不得写“完成”。

## 3. 结果质量门禁（每个波次）

- 机械：`cargo fmt --check`、`cargo clippy -D warnings`、`cargo test --workspace`、`scripts/check-contracts.sh`、
  `scripts/check-no-stubs.sh`、`scripts/verify-all.sh` 全绿。
- 语义：涉及 OpenAPI/CLI/schema/磁盘格式/凭据/SSE 的改动有契约点与测试；上游错误分支有对应 `Err`。
- 可追溯：TRACEABILITY 100% 行、每个 in_progress/done 有 crate 与证据；ADR/RULES 记录决策与修正。
- 安全：无 `unsafe`（除非 ADR + SAFETY 注释）；无伪造成功；测试不访问公网；不泄漏 secret。

## 4. 时间治理

- 时间单位：一个“检查点”= 一个波次的可验收快照。
- 计划 vs 实际记录在 `TIME_LEDGER.csv`；事件（开始/结束/阻塞）记录在 `TIME_EVENTS.csv`。
- 每次检查点重算剩余工作量（按 crate 的 Python/Go 行数 × 已完成速率），只允许提前，不允许无理由延期。
- 效率规则：
  - 独立 crate 并行；共享接口先冻结；每个 agent 用独立 `CARGO_TARGET_DIR` 避免锁竞争。
  - 先纵切可运行（foundation → data → runtime → server → cli），不做无验收的横向铺开。
  - 任何超过 2 个波次仍未接入主流程的 crate 标记为 `blocked` 并写明原因。

## 5. 停止条件

- 所有 G0–G4 判据有独立 verifier PASS，G5 已交付或经用户同意转为外部依赖。
- 出现以下情况暂停并报告：契约冲突需用户裁决、不可逆外部动作超出授权、安全/法律风险、
  verifier 连续两轮同一 FAIL 且无法定位。

## 6. 每次检查点的固定动作

```sh
cd /Users/mac/hive/hive_rust
bash scripts/check-contracts.sh
bash scripts/check-no-stubs.sh
bash scripts/verify-all.sh
uv run --no-project python scripts/gen_traceability.py
# 刷新 STATUS.md / MAP.md / TIME_LEDGER.csv，提交并推送
```
