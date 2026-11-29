# Verification: hive-channels（复验）

- Date: 2026-11-30
- Verifier: 独立 verifier（ADR-013 / R-030–R-035；默认 FAIL）
- Verdict: **PASS**
- Commit: `036cbbf`（干净快照验证；`0574c08` 未触及本 crate。修复提交 `fix(verify): align pipeline/config/channel edge semantics`）
- Upstream: `reference/framework/server/channels.py`、`queen_mail.py`、`queen_mail_mcp.py`、`claude_code_queens.py`；`framework/config.py`（`QueenMailConfig`）
- Reference: `go_hive/go-hive/internal/channels`、`internal/queenmail`、`internal/claudecode`；冻结线协议 `go_hive/contracts/channel-plugin-protocol.json`
- MAP: RT-17（`in_progress`）

> **验证环境说明**：验证时主工作树存在**其他 agent 未提交的 `hive-agentloop` 改动**（`loop_runner.rs` E0308），
> 导致 `cargo clippy -p hive-channels` 编译依赖失败。为隔离该并行干扰，V1/V2 在 `git archive HEAD`
> 的干净快照 `/tmp/hive-head`（HEAD=`036cbbf`）上执行；该 crate 自身提交内容与主树一致。主树上
> `cargo test -p hive-channels` 同样为 `84 passed`。

## 判据结果

| 判据 | 结果 | 证据（命令/行号/输出摘要） |
| --- | --- | --- |
| V1 构建与 lint | PASS | 干净快照 `bash scripts/verify-crate.sh hive-channels 300` → `V1a fmt` PASS、`V1b clippy -D warnings` PASS；直接 clippy `Finished dev profile in 12.39s` |
| V2 测试 | PASS | 同命令 → `84 passed, 14s`，退出 0（81 lib + 3 `tests/public_api.rs`） |
| V3 无桩 | PASS | 脚本 `V3 no todo!/unimplemented!` PASS |
| V4 无 unsafe | PASS | 脚本 `V4 no unsafe blocks` PASS；`lib.rs #![forbid(unsafe_code)]` |
| V5 追踪标注 | PASS | `src/lib.rs:1-11`：`Trace: RT-17/CLI-09/SRV-09` + Python/Go/契约路径 |
| V6 行为抽检 | PASS | 4 组边界（协议违规/顺序与 seq/QueenMail 深度与限额/Claude Code 参数与环境）断言具体值，见下表 |
| V7 错误路径 | PASS | 上轮 #1 已修：`json_truthy` + `body_text` 把 `0/false/[]/{}/null` 一律转 `""`（`src/queen_mail/mcp.rs:135-153`）；新增测试覆盖 5 种假值 |
| V8 契约 | PASS | 线协议字段/限额/错误码与 `channel-plugin-protocol.json` 一致；残余差异见「记录」且已注明 |
| V9 无自证 | PASS | 断言精确文本/seq/参数向量，无 `assert!(true)` |
| V10 清晰性 | PASS | 模块划分与 GLOSSARY 一致；委托 seam（transport/backend/delivery）注释完整 |

## 本轮修复复验（通过）

| 上轮缺陷 | 修复 | 独立证据 |
| --- | --- | --- |
| `parse_letter_request` 假值语义（`0`/`[]` 被转成 `"0"`/`"[]"`） | 新增 `json_truthy`；`body_text` 先做 Python 真值判断再 `str()`（`src/queen_mail/mcp.rs:135-153`） | 探针（`/tmp/channels-probe`）：`{"message":0}`→`""`、`{"message":[]}`→`""`、`{"message":null}`→`""`、`{"to":0}`→`""`；`queen_mail::mcp::tests::letter_request_parsing_maps_json_refusals` ok（逐项断言） |

## 抽检的行为（干净快照实测 ok）

| 上游/契约 | Rust | 测试 | 结论 |
| --- | --- | --- | --- |
| 帧违规：空行、`jsonrpc!="2.0"`、bool id、非对象 params、非法 JSON、超长行 | `FrameError::{Empty,Violation,Malformed,TooLarge}`（`protocol.rs`） | `rejects_protocol_violations` | 一致 |
| 每订阅严格 FIFO、seq 从 1、队列满丢弃最旧、unsubscribe 幂等 | `OutputSubscription` 有界队列 + drop-oldest | `subscriptions_sequence_outputs_and_drop_oldest`：投递 `二(seq=1)`、`三(seq=2)`；退订后 `0` | 一致（契约 `ordering`/`backpressure`） |
| 链深 `max_depth=8` 封顶；`daily_limit` 只算 message、失败释放额度 | `src/queen_mail/engine.rs:471-483,742-760` | `depth_counts_hops_and_stops_at_max_depth`、`daily_limit_counts_messages_not_replies_and_survives_restart`、`failed_delivery_releases_the_daily_slot` | 一致（精确错误文本） |
| Claude Code 参数顺序：`-p --output-format json`、`--session-id`/`--resume`、MCP 工具除非 `bypassPermissions`、系统提示后缀 | `claude_code.rs:202-280` | `arguments_match_the_upstream_order`（完整向量逐项相等；resume/bypass 反例） | 一致 |
| 环境白名单：不含 Hive/云密钥；`CLAUDE_CONFIG_DIR`；api_key/base；`env` 覆盖 | `claude_code.rs:283-340` | `environment_allowlist_excludes_secrets_and_sorts`（`AWS_SECRET_ACCESS_KEY` 不在；`PATH` 覆盖；`GREETING=你好`） | 一致 |
| 图片上限 8 张 / 单张 4 MiB / 总计 8 MiB | `protocol.rs:520-640` | `send_image_limits_are_invalid_params` | 一致（Go 冻结契约） |

Python 对照（`queen_mail.py`、`config.py`）：默认 `daily_limit=100`、`max_depth=8`、`max_parallel_turns=2`、`timeout_minutes=30` 与 Rust 常量一致；`_letter/_reply_letter/_said/_reply_text` 文本逐字对照一致。

## 记录项（非阻断）

1. **转录条目省略 `"error": false`。** Python `_read_transcript` 的 `result` 条目总带 `"error"` 布尔；Rust 用 `skip_serializing_if = "is_false"`（`claude_code.rs`）。JS 消费方缺省即假，语义等价，但字节形状不同；若 transcript 路由纳入冻结契约需对齐。
2. **Python 图片缩放未移植。** Python `channels.py` 对超过 2048px/2 MiB 的图片做 JPEG 缩放；Rust 按 Go 冻结契约只做 4 MiB 解码上限。`channel-plugin-protocol.json::images.upstream_gap` 已明确记录。
3. **范围**：本 crate 不启动进程、不建 socket（`PluginTransport`/`SessionBackend`/`TurnRunner` 为 seam）；SRV-09 的 HTTP 挂载由 server 装配。

## 复跑命令

```sh
cd /Users/mac/hive/hive_rust
# 主工作树若有并行 agentloop 改动，先隔离：
git archive HEAD | tar -x -C /tmp/hive-head
cd /tmp/hive-head && bash scripts/verify-crate.sh hive-channels 300   # 84 passed

cd /Users/mac/hive/hive_rust/rust
cargo test -p hive-channels rejects_protocol_violations
cargo test -p hive-channels subscriptions_sequence_outputs_and_drop_oldest
cargo test -p hive-channels depth_counts_hops_and_stops_at_max_depth
cargo test -p hive-channels daily_limit_counts_messages_not_replies_and_survives_restart
cargo test -p hive-channels arguments_match_the_upstream_order
cargo test -p hive-channels letter_request_parsing_maps_json_refusals

# 假值探针（/tmp/channels-probe，指向干净快照）
cd /tmp/channels-probe && CARGO_TARGET_DIR=/tmp/hive-head/rust/target cargo run -q
# 实测：message 0/false/[]/null → ""；to 0 → ""
```