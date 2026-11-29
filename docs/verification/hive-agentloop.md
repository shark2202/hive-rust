# Verification: hive-agentloop

- Date: 2026-11-30（第三轮复验）
- Verifier: independent-verifier（ADR-013 / R-030–R-035；默认 FAIL）
- Verdict: **FAIL**（N1 与 N2 主路径已修复并经独立探针验证；N2 仍有两处第二轮已点名的吞错点未修，见 N2′）
- Commit: `e0decd0`（`fix(agentloop): propagate persistence errors and park on empty streams`）
- Upstream: `core/framework/agent_loop/`（`agent_loop.py`、`conversation.py`、`internals/`）
- Reference: `go_hive/go-hive/internal/agentloop`（结构 oracle，Python 为语义源）

## 复验摘要

机械验证：`scripts/verify-crate.sh hive-agentloop 300` → 全 PASS，**142 passed**（0s），
fmt/clippy rc=0，无 `todo!`/`unsafe`。独立探针（`/tmp/alprobe`，不修改实现）5 个场景：

```text
1_recoverable:              success=false exit=stream_error      err=Some("Stream failed with recoverable error: connection reset")
2_empty_no_outputs:         success=true  exit=empty_responses   err=None
3_compaction:               success=true  msgs=2 full_kept=true  has_det_summary=false
4_empty_outputs_satisfied:  success=true  exit=completed          answer=Some("42")
5_write_part_fail:          success=false exit=persistence_error  err=Some("Message persistence failed: part write failed") parts=0
```

| 项 | 结果 | 证据 |
| --- | --- | --- |
| N1 持久空流（无 output_keys）改为停车 | **已修/对齐** | 探针 2：`success=true, exit_reason=empty_responses, error=None`；`empty_responses` 正是 Python `ParkReason.EMPTY_RESPONSES`（`reminders.py:134`），park 非失败（`agent_loop.py:2562`）；测试 `empty_finish_without_output_keys_parks_for_user` |
| N2 消息写穿失败被吞（主路径） | **已修** | 探针 5：`persistence_error`，不再 `success=true`；`persist()`/`write_next_seq()`/`push_message`/`compact`/`clear` 均 `?`；新增 `message_part_write_failure_propagates`、`message_meta_write_failure_propagates`、`message_clear_partial_failure_propagates`、`cursor_write_failure_propagates` |
| D1 recoverable 吞错 | 保持已修 | 探针 1 |
| D2 空响应伪造成功 | 保持已修 | 探针 2/4；输出已满足仍 `completed` |
| D3 破坏性 compaction | 保持已修 | 探针 3 |
| D5 deferral 文案 | 保持已修 | 中性结果 + 合并 advisory |
| **N2′ 残留吞错点** | **未修（阻塞）** | `evict_old_images` 与 `restore` 的 partial 读写仍 `let _ =`/`unwrap_or_default()` |

## 判据结果

| 判据 | 结果 | 证据 |
| --- | --- | --- |
| V0 workspace | PASS | `scripts/verify-crate.sh` → `PASS V0` |
| V1 构建与 lint | PASS | `PASS V1a fmt`、`PASS V1b clippy -D warnings` |
| V2 测试 | PASS | `142 passed`；`--list \| grep -c ': test$'` → 142；无 `#[ignore]` |
| V3 无桩 | PASS | `PASS V3 no todo!/unimplemented!` |
| V4 无 unsafe | PASS | `#![forbid(unsafe_code)]`；`PASS V4` |
| V5 追踪标注 | PASS | `src/lib.rs:1-8` `Trace: RT-05/RT-06` |
| V6 行为抽检 | PASS | 探针 1–5 与 Python 语义一致 |
| V7 错误路径 | **FAIL** | `conversation.rs:1325` `let _ = store.write_part(...)`、`:1491 read_all_partials().unwrap_or_default()`、`:1495` `let _ = store.clear_partial(...)`；上游 `conversation.py:1501`/`:1845` 对这些 IO 错误会传播（仅 `AttributeError` 被忽略） |
| V8 契约 | PASS | 空流停车 `empty_responses`、recoverable 文本、compaction 非破坏、deferral 文本对齐 |
| V9 无自证 | PASS | 5 个独立探针复算；测试断言具体 `exit_reason`/`error`/落盘 |
| V10 清晰性 | PASS | `StoreResult` 贯穿，命名对应 GLOSSARY |

## 缺陷与缺口

### N2′（阻塞，第二轮 N2 报告已点名的两处仍未修）恢复/淘汰路径仍吞持久化错误

第二轮 N2 报告明确列出 `evict_old_images` 与 restore 的另一处 `clear_partial`。当前仍未处理：

1. `conversation.rs:1325`：`evict_old_images` 对每条淘汰消息 `let _ = store.write_part(seq, ...)`。
   Python `conversation.py:1501` 为 `await self._store.write_part(...)`（无 try），底层 IO 错误会传播。
   后果：内存中已剔除图片、磁盘仍保留；冷恢复时图片“复活”，可能再次撑爆上下文，且调用方无法感知。
   该方法当前无 crate 内调用点，但为 `pub` 公共 API。
2. `conversation.rs:1491`：`store.read_all_partials().await.unwrap_or_default()` 把读失败当“无 partial”。
   Python `conversation.py:1841-1844` 仅忽略 `AttributeError`（旧 store 无该能力），其它异常传播。
3. `conversation.rs:1495`：`let _ = store.clear_partial(part_seq).await` 吞掉清理失败。
   Python `conversation.py:1843-1846` 仅忽略 `AttributeError`。
   后果：过期 partial 残留，后续恢复可能把被中断的 assistant 文本复活成重复消息。
4. （附带，API-only）`output.rs:44`：`OutputAccumulator::set` 的 `let _ = store.write_cursor(...)`；
   当前 loop 未调用 `set`，属公共 API 面的同类问题。

建议：`evict_old_images` 返回 `StoreResult<usize>`（或显式注释为 best-effort 并写 ADR）；
restore 的 `read_all_partials`/`clear_partial` 改为 `?` 传播；补“restore 时 partial 读/清理失败 → `restore_failure`”与
“evict 写盘失败 → 错误”测试。修完这 3 处即可判 PASS。

### 已修复项（留档，均已独立验证）

D1 recoverable 吞错、D2 空响应伪造成功、D3 破坏性确定性摘要、D4 loop 层 cursor/parts/partial 吞错、
D5 deferral 文案、N1 无 output_keys 持久空流停车、N2 消息写穿主路径：
见「复验摘要」的探针 1–5 与 crate 测试。建议为这些补 `regressions.md` 条目（当前修复提交未登记 agentloop REG）。

## 复跑命令

```sh
cd /Users/mac/hive/hive_rust
bash scripts/verify-crate.sh hive-agentloop 300

cd rust
cargo fmt -p hive-agentloop -- --check
cargo clippy -p hive-agentloop --all-targets -- -D warnings
cargo test -p hive-agentloop
cargo test -p hive-agentloop -- --list | grep -c ': test$'   # 142

# 独立探针（/tmp/alprobe，未改实现）：1 recoverable / 2 空流停车 /
# 3 compaction / 4 输出已满足 / 5 write_part 失败
cd /tmp/alprobe && cargo run -q
```
