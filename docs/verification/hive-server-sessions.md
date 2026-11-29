# Verification: hive-server-sessions

- Date: 2026-11-30
- Verifier: independent verifier (ADR-013 / R-030–R-035)
- Verdict: **PASS**
- Commit: `f49cc36`（worktree dirty=35；验证期间有并行 agent 持续改动本 crate，见文末“验证快照”）
- 机械证据: 2026-11-30 01:45:01 复跑 `scripts/verify-crate.sh hive-server-sessions 300` → `PASS V0–V6`, `70 passed`

## 判据结果

| 判据 | 结果 | 证据（命令/行号/输出摘要） |
| --- | --- | --- |
| V0 workspace metadata | PASS | `PASS V0 workspace metadata loads` |
| V1 fmt + clippy | PASS | `PASS V1a cargo fmt --check`、`PASS V1b cargo clippy -D warnings`（01:43 曾因并行改动未格式化短暂 FAIL，worker 已修复并提交；01:45 复跑通过） |
| V2 tests | PASS | `cargo test -p hive-server-sessions` → `70 passed`（`tests/routes.rs` + 各模块单测） |
| V3 无桩 | PASS | 无 `todo!`/`unimplemented!`；需运行时的路由返回显式 `501/503`（skill 审批 501、chat 503、live 流 501），`record-message` 等磁盘路由真写盘 |
| V4 无 unsafe | PASS | `src/lib.rs` `#![forbid(unsafe_code)]` |
| V5 追踪标注 | PASS | `src/lib.rs` `//! Trace: SRV-03/08/10`，逐路由文件标注上游/Go 参考 |
| V6 Cargo 继承 | PASS | `Cargo.toml` 使用 `workspace = true` |
| V7 错误路径 | PASS | 非法 JSON / 非对象 body / 非法 `initial_phase` / 未知 session / 未知 queen 会话 / 附件穿越 / 删除符号链接 / 路径参数穿越 全部有具体状态码与信封断言 |
| V8 契约 | PASS | OpenAPI `/api/sessions* /messages* /events*`；状态码/JSON 字段/错误信封/SSE 帧逐项对齐 Python；差异在报告记录 |
| V9 无自证 | PASS | 无 `assert!(true)`；断言具体字段、状态码、磁盘字节、SSE 帧前缀、解压后的归档内容 |
| V10 清晰性 | PASS | routes 按上游文件分模块（sessions/fork/events/attachments/report/messages/stubs/reminders/colony_tools/skills）；`GroupState` seam 明确 |

## 抽检的行为

| 上游（Python 语义源） | Rust | 测试 | 结论 |
| --- | --- | --- | --- |
| `session_titles.py::clean_title/write_title`：去引号/标记/尾标点、`<think>`/`<system-reminder>` 去除、`title:` 前缀、60 字符截断加 `…`、空标题清除 `title`/`title_source`、`title_source="user"`、合并保留其它字段、缺失会话 404 “No such queen conversation” | `title.rs` + `routes/fork.rs::set_title` | `title_round_trips_and_clears`（`「你好世界」`→`你好世界`、清空、404、`title must be a string`、`Invalid JSON body`）；`title.rs` 单测（非 ASCII 按字符截断、损坏 meta、隐藏块） | 与 Python 逐式一致 |
| `routes_sessions.py::handle_session_events_history`：默认 500/上限 10000、`limit=0/abc` 回退默认、cursor 页 `total=-1`、`start_index` 公式（首/尾页 `max(1,total-returned+1)`，cursor `max(1,before_index-returned)`）、`seq` 重写为绝对 1-based、`has_more_older`、缺文件空投影 | `routes/events.rs::history` | `events_history_pages_backward_with_absolute_seq`（3 条→total 3/start_index 1；limit=2→start_index 2/has_more_older true；cursor→total -1/start_index 1；limit=0/abc→500；缺文件→空） | 与 Python 一致 |
| `routes_sessions.py::handle_session_attachment` / `handle_upload_attachment`：`/ \ ..` 拒绝 400 “Invalid filename”、候选目录顺序（data/attachments→attachments→root→colony root）、`mime_map`、`ext_map` 回退、`os.path.splitext`、重复上传 `(2)` 去歧义、文本/CSV 预览、未知会话 404 纯文本 “Attachment not found” | `attachments.rs` + `routes/attachments.rs` | `upload_then_download_round_trips_non_ascii`（`../../etc/note.txt`→`note.txt`、扩展名/内容/0600、重复→`note (2).txt`）、`attachment_paths_are_validated`、`upload_without_a_file_field_is_400`；`attachments.rs` 单测（mime/ext/preview/CSV/候选目录/符号链接拒绝） | 一致（0600 为文档化加固，见缺口） |
| `session_fork.py::fork_session_dir`：按 `client_input_received.timestamp` 定位、按 correlation 匹配 `client_input_committed.data.seq`、保留 `seq<cut` 的 parts、事件 `[:event_index]`、`cursor.next_seq=cut.seq`、`pending_input` 置 `reason=turn_done`、清 `recent_responses`/`recent_tool_fingerprints`/`user_stopped`、`meta.forked_from`、移除 `colony_spawned` 等源专属键、写 `timeline_meta.json`、未提交消息报错、压缩点报错、失败回滚 | `fork.rs` + `routes/fork.rs` | `fork_copies_history_and_cuts_on_a_message`（parts 只留 `0000000000.json`、cursor `next_seq=1`/`pending_input.reason=turn_done`、meta 保留 title/写 forked_from）、`fork.rs` 单测（整会话/切点/未知/压缩/未提交/非 ASCII） | 一致 |
| `routes_sessions.py` 列表/详情/快照/统计/删除：live 列表形状、history 冷+live 覆盖（排除 colony_fork）、detail live→cold→404、snapshot/stats、删除符号链接 500 “Cannot call rmtree on a symbolic link”、删除不存在返回 deleted | `routes/sessions.rs` | `live_sessions_list_matches_upstream_shape`、`history_merges_cold_rows_and_live_overlay`、`detail_prefers_live_then_cold_then_404`、`snapshot_and_stats_use_the_runtime`、`delete_history_removes_the_directory` | 一致 |
| SSE：`sse.py` 头 `text/event-stream`/`Cache-Control: no-cache`/`X-Accel-Buffering: no`、`data: {json}\n\n`、`: keepalive\n\n`；会话流先注入 `session_snapshot`；live 流 `event: snapshot\ndata:` 且按 `session_id` 排序；global 流无 `event:` | `sse.rs` + `routes/events.rs`/`sessions.rs` | `session_sse_sends_snapshot_then_events`、`session_sse_emits_heartbeats_and_requires_the_bus`、`global_sse_forwards_matching_events`、`live_session_feed_emits_snapshot_rows` | 与 Python 帧格式一致 |
| `routes_skills.py` 技能安装请求：仅 `pending` 列出、`replaces=库中已存在`、非法 JSON/非法 decision/未知请求/已决策 的 400/404/409 文案；**审批需 skill writer → 501 且请求保持 pending**、拒绝落盘 `status=denied`+`decided_at+00:00` | `routes/skills.rs` | `skill_install_requests_list_and_decision`（1 条 pending、中文描述、`replaces=true`、错误文案、approve 501、deny 成功落盘、请求列空） | 一致（不伪造安装成功，R-021） |
| `routes_colony_workers.py` colony skills/tools：无绑定 colony 返回 `{"skills":[]}`/`{"tools":[]}`、按 `name` 排序、未知会话 404 | `routes/colony_tools.rs` | `colony_skill_and_tool_views_are_sorted_or_empty`（alpha/zeta、read/write 排序、空列表、404） | 一致 |
| Go-only 路由 `routes_reminders.go`（上游无 REST）：空投影 `{reminders:[],pending:0,active:false}` / `{cleared:0}`、空 session_id 400 | `routes/reminders.rs` | `reminders_return_the_empty_go_projection` | 有据可查（Parity-exempt 注释） |

## 缺陷与缺口

1. **记录性差异（建议对齐，低风险）**：`POST /api/sessions/{id}/chat` 对**纯空白** message 在 Rust 用 `message.trim().is_empty()` 判空并返回 400；Python `routes_execution.py:186` 用 `if not message`，空白串为真值会继续投递。建议改为 `message.is_empty()` 以保持同一输入同一状态码。正常客户端不发送纯空白消息，不影响主流程。
2. **非契约扩展未移植（非失分）**：Python `GET /api/sessions/{id}/events` 支持 `?types=`/`?watch=` 过滤与 worker 噪声抑制；OpenAPI（`contracts/openapi.json`）仅声明 `session_id`，Rust 路由无 `Uri` 参数、返回未过滤流。属上游未写入契约的扩展，作为已知差异记录。
3. **已文档化裁剪**：`GET /api/sessions/live` 的 `active_worker_count` 恒为 0（`routes/sessions.rs:297` 注释：运行时 seam 未暴露 colony worker 状态）；附件上传 0600（Python 随 umask 通常 0644，`routes/attachments.rs:99-105` 标注 Parity-exempt）；下载/删除的符号链接加固（Python 直接服务 joined 路径，`attachments.rs:230` 注释）。
4. **更严格的安全校验（记录）**：`DELETE /api/sessions/history/..%5Cevil`、`POST .../reveal/..%5Cevil` Rust 返回 400 “Invalid session id”；Python 对同一输入不校验、因目录不存在返回 200。属路径穿越加固（R-016），非回归。
5. 无吞错/伪造成功：`delete_history` 对 `runtime.stop` 为 best-effort（与 Python `await manager.stop_session` 不检查一致）；其余磁盘写失败均传播为错误（如 `record_message` 的 cursor 写失败→500）。

## 验证快照

- 本报告绑定 `f49cc36`（worktree dirty=35）01:45:01 的复跑结果（70 tests）。
- 验证期间本 crate 正被并行 agent 扩展（新增 `reminders`/`colony_tools`/`skills` 路由与 `delete_alias`；01:43 曾出现 fmt 未格式化的瞬时 FAIL，01:44 提交 `e3d286b` 后恢复）。若本 crate 再次变动，需重跑下方命令；语义抽检针对上述快照的源文件。

## 复跑命令

```sh
cd /Users/mac/hive/hive_rust
bash scripts/verify-crate.sh hive-server-sessions 300
```
