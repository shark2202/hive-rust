# Verification: hive-ratelimit

- Date: 2026-11-30
- Verifier: independent verifier (ADR-013 / R-030–R-035)
- Verdict: PASS
- Commit: 300947c

## 判据结果

| 判据 | 结果 | 证据（命令/行号/输出摘要） |
| --- | --- | --- |
| V0 workspace metadata | PASS | `PASS V0 workspace metadata loads` |
| V1 fmt + clippy | PASS | `PASS V1a`、`PASS V1b` |
| V2 tests | PASS | `cargo test -p hive-ratelimit` → `65 passed, 2s` |
| V3 无桩 | PASS | 无 `todo!`/`unimplemented!` |
| V4 无 unsafe | PASS | `lib.rs:17 #![forbid(unsafe_code)]` |
| V5 追踪标注 | PASS | `src/lib.rs:3 //! Trace: DATA-14` |
| V6 Cargo 继承 | PASS | 继承 workspace |
| V7 错误路径 | PASS | `RateLimitError::{Home,Sqlite,Io}`（`lib.rs:47`）；`record_is_atomic_per_statement` 断言触发器拒绝后不留半行 |
| V8 契约 | PASS | `actions` 表 + `idx_actions_lookup` 索引逐字对齐 Python `_SCHEMA`（`social.rs:25`）；`CheckResult` JSON 键序（`social.rs:151`）；`HIVE_RATE_*` 环境变量 |
| V9 无自证 | PASS | 0 `assert!(true)`；断言具体 count/limit/retry_after/键序 |
| V10 清晰性 | PASS | 模块对应 social/call/limits/stage |

## 抽检的行为

| 上游 | Rust | 测试 | 结论 |
| --- | --- | --- | --- |
| `_LIMITS` 8 行表（linkedin profile_view/invite/message/comment、x reply/dm/post、instagram dm） | `limits.rs::LIMITS` | 与 `reference/framework/rate_limiter.py:38` 逐行核对 | 完全一致 |
| `SocialRateLimiter.check`（min-delay→hourly→daily→weekly；`{w}_limit_reached`；retry_after=oldest+window-now 截 0；halt=非 hourly） | `social.rs::check` | `daily_limit_blocks`、`hourly_limit_trips_before_daily`、`min_delay_blocks_too_fast`（含键序） | 一致 |
| `_resolve_limit`（env > config > default；env 夹天花板；config 下限 1 不夹天花板） | `limits.rs::LimitPolicy::resolve` | `env_var_clamped_to_ceiling`、`configuration_sits_between_env_and_defaults` | 一致 |

手工核对（对照 `reference/framework/rate_limiter.py`）：
- 窗口秒数 3600/86400/604800 与 `check` 的 SQL 谓词 `performed_at >= now-window` 一致（`social.rs:309`）。
- `round(remaining,1)` 半偶数舍入：`py_round1`（`limits.rs:280`）单测 `0.15→0.1`、`2.25→2.2`、`9.95→9.9`。
- `record` 小写化 platform/action（`social.rs:358`），测试 `record_normalizes_platform_and_action`。
- 调用限流 `CallLimiter`（per-minute 滑动窗 + min-interval + wait budget）测试 `per_minute_returns_retryable_error`、`refuses_beyond_wait_budget`、`window_boundary_is_inclusive`。

## 缺陷与缺口

1. 无阻断缺陷。Rust `record` 依赖 rusqlite 自动提交（未显式 `commit()`），Python 显式 `commit()`；`actions_persist_across_instances` 证明持久化等价，属 ADR-003 语义等价。
2. 备注：`no_weekly_limit_for_actions_without_one` 验证未定义窗口返回 `None`（JSON null），与上游一致。

## 复跑命令

```sh
cd /Users/mac/hive/hive_rust
bash scripts/verify-crate.sh hive-ratelimit 300
```
