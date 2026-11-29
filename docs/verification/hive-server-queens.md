# Verification: hive-server-queens

- Date: 2026-11-30
- Verifier: independent verifier (ADR-013 / R-030–R-035)
- Verdict: **PASS**
- Commit: `f49cc36`（worktree dirty=35；本 crate 有未提交改动，经确认为 routes 方法注册拆分以满足 `scripts/check-route-coverage.py`，语义未变；并行 agent 仍在改动邻近 crate，见文末“验证快照”）
- 机械证据: 2026-11-30 01:45:01 复跑 `scripts/verify-crate.sh hive-server-queens 300` → `PASS V0–V6`, `31 passed`

## 判据结果

| 判据 | 结果 | 证据（命令/行号/输出摘要） |
| --- | --- | --- |
| V0 workspace metadata | PASS | `PASS V0 workspace metadata loads` |
| V1 fmt + clippy | PASS | `PASS V1a cargo fmt --check`、`PASS V1b cargo clippy -D warnings` |
| V2 tests | PASS | `cargo test -p hive-server-queens` → `31 passed`（`tests/routes.rs` 覆盖 prompts/tasks/memories/mcp/queens/colonies/workers/agents/skills/channels/claude-code） |
| V3 无桩 | PASS | 无 `todo!`/`unimplemented!`；需运行时的操作返回显式 `503`（`routes::UNIMPLEMENTED` 清单，`unimplemented_inventory_is_explicit` 断言非空且 reason 非空） |
| V4 无 unsafe | PASS | `src/lib.rs` `#![forbid(unsafe_code)]` |
| V5 追踪标注 | PASS | `src/lib.rs` `//! Trace: SRV-04/06/09`，逐路由文件标注上游与 Go 参考 |
| V6 Cargo 继承 | PASS | `Cargo.toml` 使用 `workspace = true` |
| V7 错误路径 | PASS | prompts 空标题 400/PATCH 未知字段；tasks 非法 `task_ids` 400；memories 路径非法 400；mcp transport/mode 非法 400、冲突 409、未安装 404、health `MCP_HEALTH_FAILED`；queen 未知 persona 字段 400、重复 id 409、未知 queen 404；colony 名称校验 400、默认 worker profile 删除 400；agents 越界 400/框架目录 403。全部有具体断言 |
| V8 契约 | PASS | OpenAPI `/api/queens* /colonies* /workers* /agents* /tasks* /mcp* /skills* /memories* /prompts* /channels* /claude-code*`；响应 JSON 字段与错误信封逐项对齐 Python |
| V9 无自证 | PASS | 无 `assert!(true)`；断言具体 JSON 字段、状态码、磁盘副作用（`metadata.deleted`、`tools.json` 迁移、profile 懒落盘） |
| V10 清晰性 | PASS | routes 按上游文件一文件一模组；`GroupState` seam；路径参数统一校验后再拼盘（R-016） |

## 抽检的行为

| 上游（Python 语义源） | Rust | 测试 | 结论 |
| --- | --- | --- | --- |
| `routes_prompts.py`：title/content `.strip()`、tags/skills `_normalize_str_list`（小写/去重/保序/上限 10×64）、category 缺省 `custom`、id `custom_<ms>`、`custom=true`；PATCH 空标题 400 “Title cannot be empty”、未知 id 404 | `routes/prompts.rs` | `prompts_crud_matches_upstream_envelope`（`["A","a","B"]→["a","b"]`、`custom_` 前缀）、`prompts_reject_bad_json_and_missing_fields`、`prompts_preserve_non_ascii` | 与 Python 一致 |
| `routes_queens.py` profile 变换：`summary = core_traits + "\n\n" + anti_stereotype`；experience details `Background:/Drive:/Approach:`；`signature_achievement = "<habitat>. <lexicon>"`；`summary`/`signature_achievement` PATCH 映射到 yaml 字段 | `routes/queens.rs` | `queen_catalog_and_profile_transform`（精确断言 `"Grows things\n\nanti"`、`["Background: wound","Drive: motive","Approach: mapping"]`、`"habitat. lexicon"`、PATCH 后 `"new habitat. lexicon"`） | 一致 |
| `host/worker_profiles.py`：默认 profile `default`；名称校验文案；删除 default 抛 “cannot delete the default worker profile” | `routes/colonies.rs`（worker_profiles） | `colony_tools_index_and_worker_profiles`（`default` 存在、非法名、删除 default 400、404 “colony 'nope' not found”、名称 `[a-z0-9_]+`） | 一致 |
| `routes_colonies.py`：`[a-z0-9_]+` 校验文案；legacy `enabled_mcp_tools`→`tools.json` 迁移；软删除写 `metadata.deleted=true`；`?purge=true` 真删；scaffold 写 `metadata.json`/`worker.json` | `routes/colonies.rs` | `colony_rename_delete_and_scaffold`、`colony_tools_index_and_worker_profiles` | 一致 |
| `routes_mcp.py`：transport 集合 `['http','sse','stdio','unix']` / mode `['cli','tools']`（排序后文案）；安装 hint “Start a new queen session to use this server's tools.”；未安装 404 “Server 'x' not installed”；health 404 `{code:"MCP_HEALTH_FAILED", what:"Cannot health-check server 'nope'"}` | `routes/mcp.rs` | `mcp_registry_crud_and_summary_shape`、`mcp_validation_and_health_errors` | 一致 |
| `routes_memories.py`：非法 path 400 “Invalid path”（含 `..`/绝对/非 `.md`/`.`）；create 幂等 `created:false`；history `changes[].n`；retired/restore | `routes/memories.rs` | `memories_list_read_update_delete_history_restore`、`memories_create_is_idempotent_and_validates`、`memories_reject_traversal_and_non_markdown`、`memories_accept_non_ascii_paths` | 一致 |
| 路径参数（queen_id/colony_id/session_id/worker_id）穿越校验（含百分号解码后） | `routes/*` 校验 + `util` | `queen_create_remove_restore_and_traversal`、`tasks_not_found_shape_and_validation`（`..%2Fetc` → 400 “Invalid session_id”）、`worker_task_falls_back_to_conversation_and_rejects_traversal` | 一致（R-016） |

## 缺陷与缺口

1. **不阻断（范围裁剪，已文档化，R-021）**：需运行时的操作返回 `503`（session/colony 运行时、channel host、skill 热重载、**provider-key 网络校验**、browser/desktop、colony SQLite 快照）。`lib.rs` 明确列明，且 `routes::UNIMPLEMENTED` 为机器可读清单。注意 `PUT /api/queen/{id}/llm` 带 `api_key+api_base` 时上游会做真实网络校验（可能 400 或 200），本 crate 一律 503——这是**唯一无法在离线验证的语义点**，需 RT-02/RT-24 接线后复验。
2. **记录性差异**：`POST /api/prompts` 传 `null` 等非对象 JSON 时 Rust 返回 400 “Invalid JSON body”；Python `body.get` 会抛 `AttributeError` 落到 aiohttp 500。Rust 更严格，不影响正常客户端。
3. 未发现吞错/伪造成功：MCP 内置 harness 行不可删、delete default worker profile 拒绝、rename 后 `agents/` 目录同步移动等均有断言。

## 验证快照

- 本报告绑定 `f49cc36`（worktree dirty=35）01:45:01 的复跑结果。
- 验证期间有并行 agent 持续提交/改动 `hive-server-*` 等 crate（HEAD 在 01:41–01:45 间由 `01392b6` 前进到 `f49cc36`）。若本 crate 再次变动，需重跑下方命令复验；语义抽检针对 `tests/routes.rs` 与对应 `routes/*.rs` 的当前内容。

## 复跑命令

```sh
cd /Users/mac/hive/hive_rust
bash scripts/verify-crate.sh hive-server-queens 300
```
