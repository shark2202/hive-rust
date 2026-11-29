# Verification: hive-agentloop

- Date: 2026-11-30（复验）
- Verifier: independent-verifier（ADR-013 / R-030–R-035；默认 FAIL）
- Verdict: **FAIL**（首轮 D1–D5 已修复并通过独立复验；复验发现残留同类吞错 N2 与行为差异 N1）
- Commit: `241ab3c`（agentloop 修复提交为 `f49cc36`；`f49cc36..241ab3c` 未再改动本 crate）
- Upstream: `core/framework/agent_loop/`（`agent_loop.py`、`conversation.py`、`reminders.py`、
  `memory_reminders.py`、`prompting.py`、`internals/`）
- Reference: `go_hive/go-hive/internal/agentloop`（结构 oracle，Python 为语义源，ADR-008）

## 复验摘要

| 首轮缺陷 | 修复 | 复验方式 | 结果 |
| --- | --- | --- | --- |
| D1 recoverable stream error 被吞、返回成功 | `loop_runner.rs:1162-1175` 空内容时返回 `stream_error` | 外部探针（下方） | **已修**：`success=false, stream_error, "Stream failed with recoverable error: connection reset"` |
| D2 空响应被判成功 | `loop_runner.rs:648-711` 空响应守卫：满足输出→完成，否则 nudge；达阈值→失败 | 外部探针 + crate 测试 | **已修**：`empty_responses`/`ghost_stream`；“输出已满足”仍能完成 |
| D3 compaction 破坏性确定性摘要 | 删除 `deterministic_summary`；`compact()` 无 compactor/无摘要时提前返回（`loop_runner.rs` compact） | 外部探针 | **已修**：600 字消息完整保留、无 `deterministic summary`、2 条消息 |
| D4 cursor/parts/partial 写失败被吞 | `loop_runner.rs:809-833` 传播 cursor；`:901` stale parts `?`；`:1072/:1098` partial 传播 | crate 测试 3 条 | **已修**（loop 层） |
| D5 per-turn deferral 文案 | 改为中性结果 + 合并 advisory，对齐 `agent_loop.py:5979-5993` | `per_turn_tool_budget_defers_remaining_calls` | **已修** |
| **N2 消息写穿仍吞错** | 未修 | 外部探针（`write_part` 失败） | **仍存在**：`success=true, completed, persisted_parts=0` |
| **N1 无 output_keys 空响应** | 与上游不同 | 代码对照 | **差异**：Rust 失败；Python 停车等用户输入 |

## 判据结果

| 判据 | 结果 | 证据（命令/行号/输出摘要） |
| --- | --- | --- |
| V0 workspace | PASS | `scripts/verify-crate.sh hive-agentloop 300` → `PASS V0` |
| V1 构建与 lint | PASS | `PASS V1a fmt`、`PASS V1b clippy -D warnings`（rc=0） |
| V2 测试 | PASS | `PASS V2a cargo test（139 passed, 2s）`；`--list \| grep -c ': test$'` → 139；无 `#[ignore]` |
| V3 无桩 | PASS | 脚本 `PASS V3 no todo!/unimplemented!` |
| V4 无 unsafe | PASS | `lib.rs #![forbid(unsafe_code)]`；`PASS V4` |
| V5 追踪标注 | PASS | `src/lib.rs:1-8` `Trace: RT-05/RT-06` + 上游/参考 |
| V6 行为抽检 | PASS（N1 记录） | 见「抽检的行为」；D1–D5 已与 Python 对齐，N1 为空流停车差异 |
| V7 错误路径 | **FAIL** | 消息写穿 `persist()`/`write_next_seq()` 仍 `let _ =` 吞掉 `write_part`/`write_meta`/`write_cursor`/`clear_partial`（`conversation.rs:1331-1343,1392-1399,1492`）；探针实测磁盘 0 条仍报成功（N2） |
| V8 契约 | PASS（N1 记录） | 空响应守卫文本、recoverable 文本、deferral advisory、compaction 非破坏性均对齐；N1 见下 |
| V9 无自证 | PASS | 新增测试断言具体 `exit_reason`/`error`/落盘内容；外部探针独立复算，不读录制 |
| V10 清晰性 | PASS | 命名对应 `GLOSSARY`；`StoreResult`/`StoreError` 新增导出，语义清晰 |

## 抽检的行为（复验）

| # | 上游（Python） | Rust | 证据 | 结论 |
| --- | --- | --- | --- | --- |
| 1 | recoverable error 且无内容 → `ConnectionError("Stream failed with recoverable error: …")`（`agent_loop.py:4665-4672`） | `loop_runner.rs:1162-1175` | 探针：`success=false, exit_reason=stream_error, "Stream failed with recoverable error: connection reset"`；`recoverable_stream_error_without_content_fails` | **一致** |
| 2 | 空响应：outputs 满足才接受，否则 nudge，达阈值失败（`:2468-2570`） | `loop_runner.rs:648-711` | 探针：`empty_finish → empty_responses（3 次）`；`empty_finish_with_satisfied_outputs_completes`+独立探针→`completed, answer=42` | **一致**（有 output_keys 路径） |
| 3 | LLM 摘要是唯一压缩；不可用则保持会话（`compaction.py:481-500`） | `compact()` 无 compactor/`None` 提前返回 | 探针：`msgs=2, first_ends_with_600x=true, contains_deterministic_summary=false`；`compaction_without_compactor_leaves_conversation_intact`、`compactor_returning_none_leaves_conversation_intact` | **一致** |
| 4 | 初始消息 `str()`、`set_output` 撤回文本、doom-loop 文本、流式事件顺序、续跑提示 | 见首轮记录 | 相关测试逐字节断言 | **一致** |
| 5 | 无 output_keys 空响应达阈值 → `_await_user_input(reason=EMPTY_RESPONSES)` 后重置计数（`agent_loop.py:2549-2564`） | `loop_runner.rs:692-698` 返回 `AgentResult::failure(..., "empty_responses")` | `empty_finish_without_output_keys_fails_after_threshold` 断言失败 | **不一致（N1）** |

## 缺陷与缺口

### N2（阻塞，同类吞错仍存在）消息写穿错误被吞，磁盘与内存不一致

`NodeConversation::persist()`（`conversation.rs:1331-1343`）对
`persist_meta()`、`write_part()`、`write_next_seq()`、`clear_partial()` 全部 `let _ =`；
`write_next_seq()`（`:1392-1399`）又 `let _ = store.write_cursor(...)`；
`evict_old_images`（`:1323`）与另一处 `clear_partial`（`:1492`）同样忽略 `Err`。
Python `_persist`（`conversation.py:1688-1700`）逐项 `await`，`write_meta`/`write_part`/
`write_cursor` 失败会从 `add_user_message`/`add_assistant_message` 向上抛（仅 `clear_partial`
的 `AttributeError` 被忽略）。因此 Rust 在 `write_part` 失败时仍继续并可能报成功，恢复时丢失消息。

独立复现（`write_part` 失败、其余成功）：

```sh
# /tmp/alprobe 使用自定义 ConversationStore，write_part -> Err，其余委托 MemoryConversationStore
cd /tmp/alprobe && cargo run -q
# 实测：success=true exit_reason=completed error=None persisted_parts=0
```

Python 等价场景会在首条 `add_user_message` 的 `_persist` 抛错而失败，不会静默成功。
建议：`persist()`/`write_next_seq()`/`evict_old_images` 返回 `StoreResult<()>` 并在 loop 调用点传播
（`add_user_message`/`add_assistant_message`/`add_tool_result_with`），补“write_part 失败 → persistence_error”测试。

### N1（差异，建议对齐）无 output_keys 的持久空流：上游停车，Rust 失败

Python `agent_loop.py:2549-2564`：永久节点连续空响应达阈值后调用
`await self._await_user_input(ctx, reason=ParkReason.EMPTY_RESPONSES)` 并重置计数（等待用户输入），
不使整次运行失败。Rust `loop_runner.rs:692-698` 返回 `exit_reason="empty_responses"`。
两者都不再伪造成功，但退出行为不同（park vs fail）。若本 crate 暂不实现 EMPTY_RESPONSES park，
应在报告/ADR 记录该差异；否则应在有 `supports_direct_user_io` 时改为 `awaiting_user` park。

### 已修复项（留档）

D1 recoverable 吞错、D2 空响应伪造成功、D3 破坏性确定性摘要、D4 loop 层 cursor/parts/partial 吞错、
D5 deferral 文案：均已在 `f49cc36` 修复，本报告上方「复验摘要」与「抽检的行为」给出独立探针/测试证据。
建议为 D1–D5 与 N1/N2 补 `docs/verification/regressions.md` 条目（本次修复提交未登记 agentloop 的 REG）。

## 复跑命令

```sh
cd /Users/mac/hive/hive_rust
bash scripts/verify-crate.sh hive-agentloop 300

cd rust
cargo fmt -p hive-agentloop -- --check
cargo clippy -p hive-agentloop --all-targets -- -D warnings
cargo test -p hive-agentloop
cargo test -p hive-agentloop -- --list | grep -c ': test$'   # 139

# 独立探针（不改实现）：
#   recoverable/空响应/满足输出/compaction 四类场景 + N2 write_part 失败场景
#   源码见本次验收记录；/tmp/alprobe 可直接 cargo run -q
```
