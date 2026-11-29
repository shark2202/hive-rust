# Verification: hive-channels

- Date: 2026-11-30
- Verifier: 独立 verifier（ADR-013 / R-030–R-035；默认 FAIL）
- Verdict: **FAIL**
- Commit: `241ab3c`（工作树含未提交改动：`src/lib.rs`、`src/queen_mail/engine.rs`、`src/queen_mail/mod.rs`、新增 `tests/public_api.rs`；本报告验证该工作树）
- Upstream: `reference/framework/server/channels.py`、`queen_mail.py`、`queen_mail_mcp.py`、`claude_code_queens.py`；`framework/config.py`（`QueenMailConfig`）
- Reference: `go_hive/go-hive/internal/channels`、`internal/queenmail`、`internal/claudecode`；冻结线协议 `go_hive/contracts/channel-plugin-protocol.json`
- MAP: RT-17（`in_progress`）

## 判据结果

| 判据 | 结果 | 证据（命令/行号/输出摘要） |
| --- | --- | --- |
| V1 构建与 lint | PASS | `bash scripts/verify-crate.sh hive-channels 300` → `V1a fmt` PASS、`V1b clippy -D warnings` PASS |
| V2 测试 | PASS | 同命令 → `84 passed, 6s`，退出 0（81 lib + 3 `tests/public_api.rs`） |
| V3 无桩 | PASS | 脚本 `V3 no todo!/unimplemented!` PASS |
| V4 无 unsafe | PASS | 脚本 `V4 no unsafe blocks` PASS；`lib.rs:57 #![forbid(unsafe_code)]` |
| V5 追踪标注 | PASS | `src/lib.rs:1-11`：`Trace: RT-17/CLI-09/SRV-09` + Python/Go/契约路径 |
| V6 行为抽检 | PASS | 抽检 4 组边界（协议违规/顺序与 seq/QueenMail 深度与限额/Claude Code 参数与环境）；测试断言具体值，见下表 |
| V7 错误路径 | **FAIL** | `POST /api/queen-mail/letters` 的 `from/to/message` 用 `or ""` 再做 `str()`；Rust 只把 `false` 当假值（`src/queen_mail/mcp.rs:135-141`），`0`/`[]` 被转成 `"0"`/`"[]"`，见缺陷 #1 |
| V8 契约 | **FAIL（部分）** | 线协议字段/限额/错误码与 `channel-plugin-protocol.json` 一致；但 #1 的差异未记录，OpenAPI 路由体语义不同 |
| V9 无自证 | PASS | 断言精确文本/seq/参数向量，无 `assert!(true)` |
| V10 清晰性 | PASS | 模块划分与 GLOSSARY 一致；委托 seam（transport/backend/delivery）注释完整 |

## 抽检的行为

| 上游/契约 | Rust | 测试（均实测 ok） | 结论 |
| --- | --- | --- | --- |
| 帧违规：空行、`jsonrpc!="2.0"`、bool id、非对象 params、非法 JSON、超长行 | `FrameError::{Empty,Violation,Malformed,TooLarge}`（`protocol.rs:230-283`） | `protocol::tests::rejects_protocol_violations` | 一致（契约 `transport.notes` / `errors`） |
| 每订阅严格 FIFO、seq 从 1、队列满丢弃最旧、unsubscribe 幂等 | `OutputSubscription` 有界队列 + drop-oldest；`seq` 投递时 +1（`host.rs:148-255`） | `host::tests::subscriptions_sequence_outputs_and_drop_oldest`：入队 一/二/三，容量 2 → 投递 `二(seq=1)`、`三(seq=2)`；退订后 `0` | 一致（契约 `ordering`/`backpressure`，queue=256 默认与 `output_queue_capacity` 同） |
| 链深 `max_depth=8` 封顶；`daily_limit` 只算 message、失败释放额度 | `src/queen_mail/engine.rs:471-483,742-760` | `depth_counts_hops_and_stops_at_max_depth`（depth 8 拒绝、7→8 通过）；`daily_limit_counts_messages_not_replies_and_survives_restart`（第 2 封拒绝，reply 不计数）；`failed_delivery_releases_the_daily_slot` | 一致（`queen_mail.py::_send/_reserve` 精确文本） |
| Claude Code 参数顺序：`-p --output-format json`、新会话 `--session-id`/续会话 `--resume`、MCP 工具除非 `bypassPermissions`、系统提示后缀 | `claude_code.rs:202-280` | `claude_code::tests::arguments_match_the_upstream_order`（完整向量逐项相等；resume/bypass 反例） | 一致 |
| 环境白名单：不含 Hive 密钥/云凭据；`CLAUDE_CONFIG_DIR`；api_key/base；`env` 覆盖 | `claude_code.rs:283-340` | `environment_allowlist_excludes_secrets_and_sorts`（`AWS_SECRET_ACCESS_KEY` 不在；`PATH` 覆盖；`GREETING=你好`）；`missing_api_key_is_a_reply_and_subscription_needs_none` | 一致 |
| 图片上限 8 张 / 单张 4 MiB / 总计 8 MiB | `protocol.rs:520-640` | `send_image_limits_are_invalid_params`（9 张拒绝；非法 base64；非图片跳过） | 一致（Go 冻结契约；Python 的 2 MiB/2048px 缩放是契约已记录的 `images.upstream_gap`） |

Python 侧对照（`framework/server/queen_mail.py`、`config.py`）：默认 `daily_limit=100`、`max_depth=8`、`max_parallel_turns=2`、Claude queen `timeout_minutes=30` 与 Rust 常量一致；`_letter/_reply_letter/_said/_reply_text` 文本逐字对照一致。

## 缺陷与缺口

1. **[FAIL] `parse_letter_request` 的假值转换与 Python 不同。** Python `handle_letter` 用 `str(body.get(k) or "")`（`queen_mail.py:526-531`）：`0`、`false`、`[]`、`{}`、`null` 都变成 `""`。Rust `body_text` 只特判 `false`，其余走 `python_str`：
   ```text
   {"message":0}    Rust message="0"   Python ""
   {"message":[]}   Rust message="[]"  Python ""
   {"to":0}         Rust to="0"        Python ""
   ```
   后果：`{"message":0}` 在 Python 返回 400 `The message is empty`，Rust 会把 `"0"` 当正文投递；`{"to":0}` 的错误文本也不同。复现：`/tmp/channels-probe`（`cargo run -q`）与上方 Python `json.loads` 探针。
   建议：抽出 `py_truthy` + `str()` 组合（`""`/`0`/`false`/`[]`/`{}`/`null` → `""`），补 `letter_body_falsy_values_match_python` 测试。
2. **[记录] 转录条目省略 `"error": false`。** Python `_read_transcript` 的 `result` 条目总带 `"error"` 布尔；Rust `TranscriptEntry.error` 用 `skip_serializing_if = "is_false"`（`claude_code.rs:482-488`）。JSON 语义对 JS 消费方等价（缺省即假），但字节形状不同；若 `/api/claude-code/.../transcript` 纳入冻结契约需对齐。
3. **[记录] Python 的图片缩放未移植。** Python `channels.py:450-466` 把超过 2048px/2 MiB 的图片缩放为 JPEG；Rust 按 Go 冻结契约只做 4 MiB 解码上限。`channel-plugin-protocol.json::images.upstream_gap` 已明确记录该项，不按缺陷计。
4. **范围**：本 crate 不启动进程、不建 socket（`PluginTransport`/`SessionBackend`/`TurnRunner` 为 seam）；SRV-09 的 HTTP 挂载由 server 装配，未在本 crate 内验收。

## 复跑命令

```sh
cd /Users/mac/hive/hive_rust
bash scripts/verify-crate.sh hive-channels 300      # 84 passed；机械 PASS
cd rust
cargo test -p hive-channels rejects_protocol_violations
cargo test -p hive-channels subscriptions_sequence_outputs_and_drop_oldest
cargo test -p hive-channels depth_counts_hops_and_stops_at_max_depth
cargo test -p hive-channels daily_limit_counts_messages_not_replies_and_survives_restart
cargo test -p hive-channels arguments_match_the_upstream_order
cargo test -p hive-channels environment_allowlist_excludes_secrets_and_sorts

# 缺陷 #1 探针（/tmp/channels-probe）
cd /tmp/channels-probe && CARGO_TARGET_DIR=/Users/mac/hive/hive_rust/rust/target cargo run -q
# 实测：{"message":0} => message="0"；{"message":[]} => message="[]"；{"to":0} => to="0"
# Python：python3 -I -c 'import json;b=json.loads("{\"message\":0}");print(repr(str(b.get("message") or "")))'
# → ''
```