# Verification: hive-agentloop

- Date: 2026-11-30
- Verifier: independent-verifier（ADR-013 / R-030–R-035；默认 FAIL）
- Verdict: **FAIL**
- Commit: `215b9ce`
- Upstream: `core/framework/agent_loop/`（`agent_loop.py`、`conversation.py`、`reminders.py`、
  `memory_reminders.py`、`prompting.py`、`internals/`）
- Reference: `go_hive/go-hive/internal/agentloop`（结构与对等 oracle，Python 为语义源，ADR-008）
- 契约面：消息投影、流式事件序列、工具循环、取消、compaction、recoverable stream error、
  cursor 持久化、stall/doom-loop、初始消息文本

## 判据结果

| 判据 | 结果 | 证据（命令/行号/输出摘要） |
| --- | --- | --- |
| V0 workspace | PASS | `scripts/verify-crate.sh hive-agentloop 300` → `PASS V0 workspace metadata loads` |
| V1 构建与 lint | PASS | 同命令：`PASS V1a cargo fmt --check`、`PASS V1b cargo clippy -D warnings`（rc=0） |
| V2 测试 | PASS | `PASS V2a cargo test（132 passed, 1s）`；`cargo test -p hive-agentloop -- --list \| grep -c ': test$'` → `132` |
| V3 无桩 | PASS | 脚本 `PASS V3 no todo!/unimplemented!` |
| V4 无 unsafe | PASS | `lib.rs:21 #![forbid(unsafe_code)]`；脚本 `PASS V4 no unsafe blocks` |
| V5 追踪标注 | PASS | `src/lib.rs:1-8` 标注 `Trace: RT-05/RT-06` 与上游/参考路径 |
| V6 行为抽检 | **FAIL** | ≥3 个边界行为一致（见「抽检的行为」第 1–5 行），但空响应与 compaction 两个边界与 Python 语义相反（缺陷 D1–D3） |
| V7 错误路径 | **FAIL** | recoverable stream error 被吞并返回成功（`loop_runner.rs:1053-1061`）；cursor 写失败被 `let _ =` 吞掉（`loop_runner.rs:741`、`821`） |
| V8 契约 | PASS（差异已记录） | `set_output` 文本、doom-loop 文本、初始消息 `str()`、续跑提示均逐字节一致；compaction 回退与 Python 相反（D3） |
| V9 无自证 | **FAIL** | recoverable/空响应路径无测试；`compaction_fires_at_threshold_and_emits_event`、`injected_compactor_summary_replaces_deterministic_fallback` 固化了与上游相反的破坏性回退；外部探针实测为伪造成功（D1/D2） |
| V10 清晰性 | PASS | 模块/函数对应 `GLOSSARY`（`AgentLoop`、`NodeConversation`、`ReminderHub`、`Compactor`）；无复制粘贴未完成分支（`grep todo!` 为空） |

## 抽检的行为

| # | 上游（Python / Go） | Rust | 测试 | 结论 |
| --- | --- | --- | --- | --- |
| 1 | `_build_initial_message`（`agent_loop.py:6293-6305`）用 Python `str(value)` 拼接 `key: value`，空则 `Hello`，并加 `[时间戳]` 前缀（`:1562-1574`） | `loop_runner.rs:1640+ build_initial_message` / `python_display`、`stamp_local` | `initial_message_uses_input_order_and_python_str`、`initial_message_empty_when_no_input` 断言完整字符串 `task: write docs\ncount: 3\npayload: {'a': [1, 'x'], 'b': None}\n\nGoal: ship it` | **一致** |
| 2 | `set_output` 撤回文本（`agent_loop.py:4861-4864`） | `loop_runner.rs:45 SET_OUTPUT_WITHDRAWN`（`:1388` 使用） | `set_output_is_refused_with_upstream_message` 断言完整文本 | **一致** |
| 3 | `is_tool_doom_loop` 描述 `Doom loop detected: N identical consecutive tool calls (names)`（`stall_detector.py:101`） | `stall.rs:112-118` | `repeated_identical_tool_turns_trip_the_doom_loop_breaker` 断言 `Doom loop detected: 3`、`exit_reason=doom_loop`、3 次 provider 调用 | **一致** |
| 4 | 流式事件顺序：text delta → turn complete → tool started → tool completed → 下轮 text（`internals/event_publishing.py`） | `loop_runner.rs:930-1090` 的 emit 顺序 | `streaming_event_order_is_text_then_tool_then_result` 断言 `text<turn<started<completed<last_text` 且 snapshot 精确 | **一致** |
| 5 | 续跑时在 assistant 尾巴追加 `[Continue working on your current task.]`（`agent_loop.py:4070`） | `loop_runner.rs:886-891`；`build_initial_message` | `conversation_resumes_from_store` 断言恢复历史后追加该提示并发起第 2 次请求 | **一致** |
| 6 | recoverable stream error 且无文本/无工具 → `raise ConnectionError("Stream failed with recoverable error: …")`（`agent_loop.py:4665-4672`）；纯空响应走 ghost-stream nudge / 失败（`:2498-2512`） | `loop_runner.rs:1052-1061` 仅累加计数后 `let _ = error;`，继续走 judge | **无测试**；外部探针实测 | **不一致（D1/D2）** |
| 7 | LLM 摘要压缩是唯一压缩；不可用时保留会话、不写 `[Conversation compacted…]`（`internals/compaction.py:481-500`） | `loop_runner.rs:1506-1538` 无 compactor 时 `deterministic_summary` + `conversation.compact(...)` 破坏性替换 | `compaction_fires_at_threshold_and_emits_event`、`injected_compactor_summary_replaces_deterministic_fallback` 断言该回退 | **不一致（D3）** |

## 缺陷与缺口

### D1（阻塞）recoverable stream error 被吞，节点返回“成功”

`loop_runner.rs:1052-1061`：遇到 `StreamEvent::Error { recoverable: true, .. }` 只把错误存进
`stream_error`，循环结束后 `let _ = error;` 丢弃；当该轮无文本、无工具调用时，内层循环 break，
`judge_turn` 在无 judge、无 output_keys 时返回 `Accept`，最终 `success=true, exit_reason="completed"`。
Python（`agent_loop.py:4665-4672`）此时抛 `ConnectionError` 交给外层重试；即使只是空响应，
Python 也走 ghost-stream 分支（`:2498-2512`）nudge 并在 `stall_detection_threshold` 次后失败，
绝不返回成功。违反 R-021（不伪造成功）。

复现（外部探针，不修改实现）：

```sh
mkdir -p /tmp/alprobe/src
cat > /tmp/alprobe/Cargo.toml <<'EOF'
[package]
name = "alprobe"
version = "0.1.0"
edition = "2021"
[dependencies]
hive-agentloop = { path = "/Users/mac/hive/hive_rust/rust/crates/hive-agentloop" }
hive-llm = { path = "/Users/mac/hive/hive_rust/rust/crates/hive-llm" }
tokio = { version = "1", features = ["full"] }
async-trait = "0.1"
serde_json = "1"
[workspace]
EOF
# main.rs：两个脚本化 provider —— ① 仅 recoverable Error；② 仅空 Finish
cd /tmp/alprobe && cargo run -q
# 实测输出：
# recoverable_error: success=true exit_reason=completed error=None
# empty_finish:      success=true exit_reason=completed error=None
```

### D2（阻塞）空响应被判完成（与 D1 同根）

即使没有 stream error，`StreamEvent::Finish` 后 `accumulated_text=""`、无工具、无 output_keys 时，
judge 隐式接受并返回 `completed`（同上探针 `empty_finish`）。Python 对“无 output_keys 的永久节点”
明确不因 ghost 空流终止（`agent_loop.py:2495-2545`）。需补“空响应守卫 + 连续空响应失败”逻辑与测试。

### D3（阻塞）compaction 破坏性回退与上游相反

`loop_runner.rs:1522-1538`：无 `Compactor` 时一律用 `deterministic_summary` 覆盖早段消息。
Python 已移除该“emergency deterministic summary”，理由是会删除/粗摘要用户数据，改为
“LLM 摘要不可用则保持会话不变并告警”（`internals/compaction.py:481-500`）。
现有测试 `compaction_fires_at_threshold_and_emits_event` 与
`injected_compactor_summary_replaces_deterministic_fallback` 把该相反行为固化为期望，违反 R-025（不得弱化对等）。

### D4（阻塞）cursor / parts 持久化失败被吞

`loop_runner.rs:741 let _ = write_cursor(...)`、`:821 let _ = store.delete_parts_before(...)`、
`:952/:1004 let _ = conversation.checkpoint_partial_assistant(...)` 忽略 `Err`。
Python `_write_cursor`（`agent_loop.py:7043-7073`）直接 `await write_cursor`，而
`cursor_persistence.py:183` 的 `conversation_store.write_cursor` 不捕获异常，失败会向上传播。
崩溃恢复游标写失败被静默吞掉，会导致 resume 状态与真实进度不一致。

### D5（非阻塞，文本差异）per-turn 工具预算 deferral 文案

`loop_runner.rs:1437-1455` 每个被推迟调用写 `Tool call deferred: <reason>.`；
Python 在批次所有 skipped 之后写一条合并说明（`agent_loop.py:5979-5993`），措辞与结构不同。
该内容是模型可见的工具结果，建议对齐或至少记录为已知差异。

## 复跑命令

```sh
cd /Users/mac/hive/hive_rust
bash scripts/verify-crate.sh hive-agentloop 300

cd rust
cargo fmt -p hive-agentloop -- --check
cargo clippy -p hive-agentloop --all-targets -- -D warnings
cargo test -p hive-agentloop
cargo test -p hive-agentloop -- --list | grep -c ': test$'   # 132

# 缺陷 D1/D2 复现：见上文 /tmp/alprobe
```
