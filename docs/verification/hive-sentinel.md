# Verification: hive-sentinel

- Date: 2026-11-30
- Verifier: independent-verifier（ADR-013 / R-030–R-035；默认 FAIL）
- Verdict: **PASS**
- Commit: `7f1689d`（机械门禁 2026-11-30 01:25 重跑；工作树含并行 worker 对 `manager.rs` 测试的未提交改动）
- Upstream: `framework/sentinel/`（`manager.py`、`escalation_source.py`、`classifier.py`、`store.py`、`token.py`、`notifier.py`、`listeners.py`、`runtime_identity.py`）
- Reference: `go_hive/go-hive/internal/sentinel/`
- MAP: RT-14（`in_progress`；MAP 记“1 个 flaky 待修”，本轮 141 tests 全过）

## 判据结果

| 判据 | 结果 | 证据（命令/行号/输出摘要） |
| --- | --- | --- |
| V1 构建与 lint | PASS | `scripts/verify-crate.sh hive-sentinel 300`：V1a/V1b PASS |
| V2 测试 | PASS | 同上：`141 passed, 1-3s`（多次运行均绿） |
| V3 无桩 | PASS | 脚本 V3 PASS；无 `todo!`/`unimplemented!` |
| V4 无 unsafe | PASS | 脚本 V4 PASS；`#![forbid(unsafe_code)]` |
| V5 追踪标注 | PASS | `src/lib.rs:1-34`：`Trace: RT-14` + 上游模块/Go 参考 + 依赖策略 |
| V6 行为抽检 | PASS | 告警去重、冷却窗口、nudge 预算、loop-breaker、UI 抑制、token 已知向量、classifier 失败回退均与上游一致且测试断言具体值（见下表） |
| V7 错误路径 | PASS（有记录差异） | token 写失败回退内存并告警（`token.rs:98-146`）；classifier 异常 → `None`（不 nudge，`escalation_source.rs:374-387`）；notifier 缺 token/未知通道/HTTP 失败返回错误（`notifier.rs:280-460` 测试）；持久化失败被记录而非传播（见「记录性」#1） |
| V8 契约 | PASS | 通知 JSON（`notifications.json`）、escalation record 字段、`(ref: …)` 提取/剥离、Hive meta 字段、线程锚点与上游一致；token 与 Python 已知答案逐字相同 |
| V9 无自证 | PASS | 测试用脚本化 fake transport/completer，无网络（ADR-012）；token 用 Python 生成的已知向量；无录制写死 |
| V10 清晰性 | PASS | 模块/命名与上游一一对应（`EscalationSource`、`Manager`、`Notifier`、`TokenManager`） |

## 抽检的行为

| 上游行为 | 上游证据 | Rust 现状 | 结论 |
| --- | --- | --- | --- |
| 告警去重：相同 `(kind, question_text)` 连续报告折叠；非 progress 报告置 `_held`，`reset()` 清空 nudge/冷却/签名 | `escalation_source.py:284-334,136-140` | `escalation_source.rs:390-461`（签名在入队前写入）、`:612-615` reset；测试 `escalate_dedups_until_reset`（`:1216-1235`）断言去重后的 `nudge_count`、`identical_consecutive_reports_collapse`（`:1337-1363`） | 一致 |
| 冷却：同一 `budget`（classify_after_seconds，默认 300s，最小 1s）窗口内最多评估一次；每族覆盖全局 | `escalation_source.py:168-187`；`store.py:55-60` | `escalation_source.rs:492-519`；测试 `rate_limited_within_window`（`:1236-1250`，断言 nudge_count 1→1→2）、`per_colony_budget_overrides_global`（`:998-1010`） | 一致；定向实跑均 ok |
| nudge 预算：`nudge_count >= max_nudges_before_escalate` → heartbeat；`max_nudges` 默认 5、最小 1 | `escalation_source.py:247-258`；`store.py:63-68` | `escalation_source.rs:354-373`；测试 `escalates_after_max_nudges`（`:1254-1272`）、`nudge_budget_escalates_as_heartbeat`（`:1035-1049`） | 一致 |
| loop-breaker：`TURN_DONE` 且无 open tasks 且已 nudge ≥1 → 单个 heartbeat | `escalation_source.py:260-266` | `escalation_source.rs:368-372`；测试 `loop_breaker_stops_nudging_done_queen`（`:1093-1109`）、`loop_breaker_does_not_fire_with_open_tasks`（`:1110-1123`） | 一致 |
| UI attached 抑制：非 hive 通道且 `escalate_when_ui_attached=false` 且 UI 在线 → 不报告；progress 仅 Inbox | `escalation_source.py:294-312` | `escalation_source.rs:400-412`；测试 `escalate_suppressed_when_ui_attached`（`:984-995`）、`progress_report_is_hive_only_but_still_nudges`（`:1299-1335`） | 一致 |
| classifier 失败/未知 verdict → 本周期不 nudge（None），不制造报告 | `escalation_source.py:247-274` | `escalation_source.rs:374-387`；测试 `classifier_error_does_not_nudge_twice`（`:1075-1091`）、classifier 测试 `bad_json/llm_exception/unknown_verdict_defaults_continue` | 一致 |
| token：HMAC-SHA256(secret, escalation_id) → base32 去 padding 小写取 16 字符；secret 0600、base64、懒创建 | `token.py:35-92` | `token.rs:98-215`；测试 `token_matches_python_known_answers`（`:241-252`，`esc_abc123→xxljbrwdb52qaoq7`、`esc_x→hokz3jljqgqppbrj`）、`secret_created_lazily_with_0600_and_reloaded`（`:306-324`）、`secret_refuses_symlink` | 一致 |
| 报告文本：blocker/progress/done/heartbeat 的 emoji/换行/措辞；Hive title；TG `message_id` 数字化 | `manager.py:294-349` | `manager.rs:664-696,721-750`；测试 `format_message_blocker_vs_heartbeat_and_mrkdwn`（`:1614-1634`）、`reply_anchor_per_channel`（`:1745-1756`）、notifier 线程/鉴权测试 | 一致（Unicode 数字边界见「记录性」#2） |
| 去重/冷却状态是 per-source（reset 后从零），`_last_eval_at` 在 held 判定前写入 | `escalation_source.py:136-140,176-201` | `escalation_source.rs:270-285,463-521`（同序） | 一致 |

### 定向测试实跑

```text
cargo test -p hive-sentinel identical_consecutive_reports_collapse  → ok
cargo test -p hive-sentinel rate_limited_within_window              → ok
cargo test -p hive-sentinel token_matches_python_known_answers      → ok（141 套件内）
```

## 缺陷与缺口

未发现阻断验收的语义缺陷。记录性差异：

1. **持久化失败处理**：`manager.rs:615-621` 对 `store.write_escalation` 失败只打印并继续；`:641` 对 `update_notifications_thread` 失败用 `let _ =` 丢弃。Python `_handle_escalation` 中 `store.write_escalation(rec)`/`update_notifications_thread(...)` 不捕获，异常由 `_drain_escalations` 的 `except Exception` 统一记录并中止本次处理（`manager.py:219-229,284,292`）。净效果：消息已发出、记录未落盘时，Rust 仍设置内存 `by_token`/继续 alert sink，Python 中止。建议补失败注入测试并决定是否与上游一致（记录为差异，不阻断本轮）。
2. **Telegram 锚点数字判定**：Python `str(message_id).isdigit()`（Unicode 数字也为真，`int()` 可解析）；Rust 仅 ASCII 数字（`manager.rs:728-738`）。非 ASCII 数字的 `message_id` 会保持字符串而非整数；测试 `reply_anchor_per_channel` 已锁定 ASCII 行为。
3. 日志通过 `eprintln!`/`store::warn` 输出，上游用 `logging`。日志文本不属于可观察契约（ADR-003），不影响验收。
4. `resolve_escalation` 返回 `bool` 并在写失败时 `warn` + `false`（`store.rs:652-676`）；Python 在写失败时抛 `OSError`。与 #1 同源。
5. MAP 提到“1 个 flaky 待修”；本轮连续两次 `verify-crate.sh`（01:13、01:25）均 141/141 通过，未复现 flaky。建议保留 `scripts/verify-crate.sh` 的 180s/300s 超时门禁。

## 复跑命令

```sh
cd /Users/mac/hive/hive_rust
bash scripts/verify-crate.sh hive-sentinel 300             # 机械门禁：PASS（141 tests）
cd rust
cargo test -p hive-sentinel identical_consecutive_reports_collapse
cargo test -p hive-sentinel rate_limited_within_window
cargo test -p hive-sentinel escalates_after_max_nudges
cargo test -p hive-sentinel escalate_suppressed_when_ui_attached
cargo test -p hive-sentinel token_matches_python_known_answers
```
