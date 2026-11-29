# Verification: hive-colony

- Date: 2026-11-30
- Verifier: independent verifier (ADR-013; default FAIL)
- Verdict: **PASS**
- Commit: `215b9ce02ca2d655e5a547f2ae4ff53c74bf3985` (short `215b9ce`)
- Scope: RT-11 / RT-12 — Colony runtime (spawn/schedule/collect, bounded queue,
  cancel/stop, resume, overseer, colony.db, seeding, browser reap), host/binding.
- Upstream: `reference/framework/host/colony_runtime.py`, `worker.py`, `colony_binding.py`,
  `colony_metadata.py`; reference `go_hive/internal/colony`.

## 判据结果

| 判据 | 结果 | 证据（命令/行号/输出摘要） |
| --- | --- | --- |
| V1 构建与 lint | PASS | `scripts/verify-crate.sh hive-colony 300` → `V1a fmt` PASS、`V1b clippy -D warnings` PASS |
| V2 测试 | PASS | 同命令 → `V2a cargo test (96 passed, 1s)`；`V2b`、`V2c ≤300s` PASS |
| V3 无桩 | PASS | `V3 no todo!/unimplemented!` PASS |
| V4 无 unsafe | PASS | `V4 no unsafe blocks` PASS |
| V5 追踪标注 | PASS | `V5 lib.rs carries a Trace header` PASS（`src/lib.rs:1-36`） |
| V6 workspace 继承 | PASS | `V6 Cargo.toml inherits workspace settings` PASS |
| V7 错误路径 | PASS | not-running / still-active / no-saved-state / janitor-tombstone / no-transcript / cross-colony / duplicate-trigger / register-while-running 均有 `Err` 与精确断言（`tests/runtime_parity.rs:462-648, 776-802`） |
| V8 行为抽检 | PASS | ≥3 个边界行为逐条对照 Python 并通过（见下表） |
| V9 无自证 | PASS | 测试断言精确 status/元数据/注入内容/批次 id/事件 payload，非 `is_ok()` |
| V10 清晰性/契约 | PASS（有注） | 模块对应上游；未移植执行流在 `src/lib.rs:29-36` 明确登记 |

## 抽检的行为

| 上游 | Rust | 测试 | 结论 |
| --- | --- | --- | --- |
| `worker.py::_build_result`（606-676）无显式报告时合成 `partial` + `no_explicit_report` | `worker.rs::build_result`（689-733）、`run_lifecycle`（585-652） | `tests/runtime_parity.rs:212-251`（`status=partial`、tokens/tool_calls 透传） | 一致（摘要文本逐字相同） |
| 并发上限 + 有界队列 + 排空 | `runtime.rs:397-579`（`admit`/`drain_pending_queue`） | `tests/runtime_parity.rs:253-319`（cap=1 时 running=1/queue=2，放行后全部完成、queue=0） | 一致 |
| `resume_worker` 派生与拒绝语义（active / no-state / janitor / no-transcript / cross-colony） | `runtime.rs:1504-1680` | `tests/runtime_parity.rs:510-648`（错误文本、`budget_pinned`、注入 `[Resume guidance from the queen]`） | 一致 |
| `stop_all_workers`/`stop_worker`：取消排队 + 浏览器组回收 | `runtime.rs:835-1030` | `tests/runtime_parity.rs:321-368, 851-888`（`queued_cancelled=1`、`stopped=[id]`、`BrowserCloser` 收到 `COLONY_SHUTDOWN_REASON`/`default`） | 一致 |
| 批量 id 格式 `rpw_<UTC>_<8hex>` / `rsmw_`，batch_index 从 1、solo 为 0 | `runtime.rs:1712-1717`（`mint_batch_id`）、`spawn_batch`（672-725） | `tests/runtime_parity.rs:394-460, 692-717`（长度、前缀、1-based 编号、solo 坐标 0） | 一致 |
| `get_stats` 形状 | `runtime.rs:1219-1281` | `tests/runtime_parity.rs:247-251` | 一致 |
| 配置默认值与 loop override 白名单/边界 | `config.rs:24-258` | `config.rs` 单元测试；`DEFAULT_LOOP_CONFIG`（`worker_definition.py:70-77`）逐项相同 | 一致 |

## 缺陷与缺口

1. **[记录] 新 worker id 格式与两份参考都不同。** `runtime.rs:598` 生成 `w_<32 hex>`；Python
   `session_store.py::generate_session_id` 生成 `session_<YYYYMMDD_HHMMSS>_<8hex>`，Go `newIDLocked` 生成 `worker_<n>`。
   三者互不相同，说明 worker id 是**不透明标识**而非冻结契约；现有测试只锁定唯一性/可恢复，不锁定前缀。若下游（dashboard/日志
   关联）依赖 `session_` 前缀，需补 ADR 与测试。
2. **[记录] `run_lifecycle` 未捕获注入 run 的 panic。** Python `Worker.run` 用 `except Exception` → 生成
   `status=failed, summary="Worker crashed: …"`（`worker.py:521-538`）；Rust `worker.rs:594-652` 只有
   `tokio::select!`，若 `WorkerRun::run` panic 则该 worker 永远不是 terminal，`on_worker_terminal` 拿到 `None` 只排空队列。
   当前 trait 契约要求 run 不 panic（AgentLoop 返回 `AgentResult`），但缺少防御。
3. **[流程] 并发 verifier 期间出现一次瞬时 `V0 workspace metadata loads` FAIL**（其他 agent 正在创建
   `rust/crates/hive-server-*`），串行复跑即 PASS。

## 复跑命令

```sh
cd /Users/mac/hive/hive_rust
bash scripts/verify-crate.sh hive-colony 300
cargo test -p hive-colony --test runtime_parity
```
