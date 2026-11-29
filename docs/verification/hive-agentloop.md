# Verification: hive-agentloop

- Date: 2026-11-30（第四轮复验，最终）
- Verifier: independent-verifier（ADR-013 / R-030–R-035；默认 FAIL）
- Verdict: **PASS**
- Commit: `0f2029b`（`fix(agentloop): propagate evict/restore partial errors (N2')`）
- Upstream: `core/framework/agent_loop/`（`agent_loop.py`、`conversation.py`、`reminders.py`、
  `memory_reminders.py`、`prompting.py`、`internals/`）
- Reference: `go_hive/go-hive/internal/agentloop`（结构 oracle，Python 为语义源，ADR-008）

## 判据结果

| 判据 | 结果 | 证据（命令/行号/输出摘要） |
| --- | --- | --- |
| V0 workspace | PASS | `scripts/verify-crate.sh hive-agentloop 300` → `PASS V0` |
| V1 构建与 lint | PASS | `PASS V1a cargo fmt --check`、`PASS V1b cargo clippy -D warnings`（rc=0） |
| V2 测试 | PASS | `PASS V2a cargo test（142 passed, 1s）`；`--list \| grep -c ': test$'` → 142；无 `#[ignore]` |
| V3 无桩 | PASS | `PASS V3 no todo!/unimplemented!` |
| V4 无 unsafe | PASS | `lib.rs #![forbid(unsafe_code)]`；`PASS V4` |
| V5 追踪标注 | PASS | `src/lib.rs:1-8` `Trace: RT-05/RT-06` + 上游/参考路径 |
| V6 行为抽检 | PASS | 5 个独立探针（下方）与 Python 语义一致 |
| V7 错误路径 | PASS | recoverable→`stream_error`；消息/curic/part 写失败→`persistence_error`；evict/restore partial 失败→`StoreResult::Err`；均有测试或独立探针 |
| V8 契约 | PASS | 空流停车 `empty_responses`（= Python ParkReason）、recoverable 文本、compaction 非破坏、deferral 文本对齐 |
| V9 无自证 | PASS | 外部探针 `/tmp/alprobe` 独立复算，不读录制；测试断言具体 `exit_reason`/`error`/落盘内容 |
| V10 清晰性 | PASS | `StoreResult` 贯穿持久化路径，命名对应 GLOSSARY |

## 抽检的行为（独立探针，未修改实现）

```text
1_recoverable:              success=false exit=stream_error      err=Some("Stream failed with recoverable error: connection reset")
2_empty_no_outputs:         success=true  exit=empty_responses   err=None
3_compaction:               success=true  msgs=2 full_kept=true  has_det_summary=false
4_empty_outputs_satisfied:  success=true  exit=completed          answer=Some("42")
5_write_part_fail:          success=false exit=persistence_error  err=Some("Message persistence failed: part write failed") parts=0
```

N2′ 专项探针（本轮修复点）：

```text
A_evict_write_part_fail:        is_err=true err=Some("part write failed")
B_restore_partials_read_fail:   is_err=true err=Some("partials read failed")
```

| # | 上游（Python） | Rust | 证据 | 结论 |
| --- | --- | --- | --- | --- |
| 1 | recoverable error 且无内容 → `ConnectionError`（`agent_loop.py:4665-4672`） | `loop_runner.rs` recoverable 分支返回 `stream_error` | 探针 1；`recoverable_stream_error_without_content_fails` | 一致 |
| 2 | 空响应：outputs 满足才接受，否则 nudge；无 output_keys 达阈值 → `_await_user_input(EMPTY_RESPONSES)`（`:2468-2564`） | 空响应守卫；无 output_keys 停车为 `empty_responses`（success=true） | 探针 2/4；`empty_finish_without_output_keys_parks_for_user`、`empty_finish_with_satisfied_outputs_completes` | 一致 |
| 3 | LLM 摘要是唯一压缩，不可用则保留会话（`compaction.py:481-500`） | `compact()` 无 compactor/`None` 提前返回 | 探针 3；`compaction_without_compactor_leaves_conversation_intact`、`compactor_returning_none_leaves_conversation_intact` | 一致 |
| 4 | 消息写穿 IO 失败从 `add_*_message` 传播（`conversation.py:1688-1700`） | `persist()`/`write_next_seq()`/`push_message`/`compact`/`clear` 全部 `?` | 探针 5；`message_part_write_failure_propagates` 等 4 条测试 | 一致 |
| 5 | `evict_old_images` 的 `write_part` 失败传播（`conversation.py:1501`） | `evict_old_images -> StoreResult<usize>`，`write_part(...).await?` | 探针 A | 一致 |
| 6 | restore 的 `read_all_partials`/`clear_partial` 仅忽略 `AttributeError`（`conversation.py:1841-1846`） | `read_all_partials().await?`、`clear_partial(...).await?` | 探针 B；`stale_parts_clear_failure_propagates` | 一致 |
| 7 | 初始消息 `str()`、`set_output` 撤回文本、doom-loop 文本、流式事件顺序、续跑提示 | 见各单元/集成测试 | 逐字节断言 | 一致 |

## 缺陷与缺口

无阻塞项。前几轮缺陷均已修复并复验：

- D1 recoverable 吞错 → 失败路径（探针 1）
- D2 空响应伪造成功 → 空响应守卫/停车（探针 2/4）
- D3 破坏性 deterministic compaction → 删除并保留会话（探针 3）
- D4 loop 层 cursor/parts/partial 吞错 → 传播（测试 4 条）
- D5 deferral 文案 → 中性结果 + 合并 advisory
- N1 无 output_keys 持久空流 → `empty_responses` 停车（= Python `ParkReason.EMPTY_RESPONSES`）
- N2 消息写穿吞错 → `persistence_error`（探针 5）
- N2′ `evict_old_images` / restore `read_all_partials` / `clear_partial` → `StoreResult` 传播（探针 A/B）

### 记录性观察（非阻塞，不影响判据）

- `output.rs:44`：`OutputAccumulator::set` 内 `let _ = store.write_cursor(...)` 仍忽略错误。该方法当前无
  loop/外部调用点（`set` 仅测试使用），且 Python `OutputAccumulator` 不直接持久化 cursor（由 loop 的
  `write_cursor` 负责，现已传播）。属内部镜像优化，不构成对等缺陷；若后续把 `set` 接入运行路径，
  建议改为返回 `StoreResult`。
- 背景工具、子代理、vision、sentinel/credential 合成工具、完整 LLM 摘要压缩仍为 crate 自述的“未移植”范围，
  不在本轮验收目标内（已在 `lib.rs` 顶部声明）。

## 复跑命令

```sh
cd /Users/mac/hive/hive_rust
bash scripts/verify-crate.sh hive-agentloop 300

cd rust
cargo fmt -p hive-agentloop -- --check
cargo clippy -p hive-agentloop --all-targets -- -D warnings
cargo test -p hive-agentloop
cargo test -p hive-agentloop -- --list | grep -c ': test$'   # 142

# 独立探针（/tmp/alprobe）：1 recoverable / 2 空流停车 / 3 compaction /
# 4 输出已满足 / 5 write_part 失败 / A evict 写失败 / B restore partial 读失败
cd /tmp/alprobe && cargo run -q
```
