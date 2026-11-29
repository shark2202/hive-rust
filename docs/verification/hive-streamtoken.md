# Verification: hive-streamtoken

- Date: 2026-11-30
- Verifier: independent verifier (ADR-013 / R-030–R-035)
- Verdict: **PASS**
- Commit: `01392b6`（worktree dirty=57；本 crate 源文件无未提交改动）
- 机械证据: `.verify-logs/verify-scope-final-*.log`（`PASS V0–V6`, `67 passed`）

## 判据结果

| 判据 | 结果 | 证据（命令/行号/输出摘要） |
| --- | --- | --- |
| V0 workspace metadata | PASS | `PASS V0 workspace metadata loads` |
| V1 fmt + clippy | PASS | `PASS V1a cargo fmt --check`、`PASS V1b cargo clippy -D warnings` |
| V2 tests | PASS | `cargo test -p hive-streamtoken` → `67 passed`（token/client/refresher/vision/nativehttp 单元测试） |
| V3 无桩 | PASS | 无 `todo!`/`unimplemented!`；未移植能力（响应落盘/摘要）返回显式错误或文档化结果（`lib.rs` 头注释） |
| V4 无 unsafe | PASS | `src/lib.rs` `#![forbid(unsafe_code)]` |
| V5 追踪标注 | PASS | `src/lib.rs:1 //! Trace: RT-22`，逐模块标注 `streamtoken_refresh.py`/`vision_fallback.py` |
| V6 Cargo 继承 | PASS | `Cargo.toml` 使用 `workspace = true` |
| V7 错误路径 | PASS | 刷新失败保留旧凭据并重试（`keeps_the_credential_on_permanent_failure`、`transport_failures_keep_the_credential_and_back_off`）；199/非 JSON/缺 `streamToken` → `RefreshError`（`client.rs`）；`refresh_now` 未配置/无凭据 → `None` |
| V8 契约 | PASS | `decode_jwt_exp`/`compute_sleep_seconds`/`_refresh_loop`/`try_refresh_now`/`post_refresh`/crop remap/intent 逐项对齐；裁剪项在报告与 `lib.rs` 记录 |
| V9 无自证 | PASS | 断言具体请求数、存储 token、`save_count`、`sleeps()` 时长、remap 后的坐标串、intent JSON 字符串 |
| V10 清晰性 | PASS | 模块 token/client/refresher/vision/nativehttp 对应上游；`RefreshTransport`/`LlmProvider` seam 便于离线测试（R-020） |

## 抽检的行为

| 上游（Python 语义源） | Rust | 测试 | 结论 |
| --- | --- | --- | --- |
| `streamtoken_refresh.py` 常量 7200/60/3600；`compute_sleep_seconds`（None→min；`<=min`→min；`>max`→max；否则精确区间）；`decode_jwt_exp`（3 段、ASCII payload、`isinstance(int,float)` 含 bool、截断小数、`urlsafe_b64decode` 容错） | `token.rs` | `decodes_a_numeric_exp`（含 `true→1`、`1900000000.9→1900000000`）、`rejects_malformed_tokens`、`requires_a_numeric_exp`、`rejects_non_ascii_payloads`、`unreadable_token_sleeps_min`、`inside_the_window_sleeps_min`、`far_from_expiry_clamps_to_max`、`mid_range_returns_the_exact_gap` | 与 Python 逐式一致 |
| `_refresh_loop`：缺 token 睡 60s 重查；窗口内刷新；睡后重读、仍新且未 force 则跳过；刷新成功写回；失败不清凭据、下 tick 重试；force 唤醒 | `refresher.rs::tick` | `rotates_before_expiry`（sleep 60、1 次 POST、写回）、`refreshes_an_expired_token`、`retries_a_transient_failure_on_the_next_tick`（500→重试仍用旧 token）、`keeps_the_credential_on_permanent_failure`（401→save_count 0）、`transport_failures_keep_the_credential_and_back_off`、`skips_a_token_that_is_still_fresh`（sleep 3600、无请求）、`does_not_overwrite_on_a_missing_token`、`waits_when_the_credential_is_absent`、`stops_on_cancellation`、`force_refresh_wakes_the_sleep` | 一致 |
| `try_refresh_now`：锁序列化并发；已是新 token 则不发 POST 直接返回；失败返回 None | `refresher.rs::refresh_now` | `refresh_now_noops_when_not_configured`、`refresh_now_noops_without_a_credential`、`refresh_now_writes_the_token_back`、`refresh_now_keeps_the_token_on_failure`、`refresh_now_returns_an_already_fresh_token_without_posting`、`concurrent_refresh_now_callers_serialise`（3 并发→1 POST，全部返回新 token） | 一致（并发去重有硬证据） |
| `post_refresh`：`POST {base}/user/refresh-stream-token-from-stream`，body `{"streamToken": cur}`，15s，200 且非空 `streamToken` | `client.rs` | 通过本地 loopback 假服务与注入 transport 测试；`REFRESH_PATH`/`REFRESH_TIMEOUT` 常量 | 一致，无公网访问 |
| `vision_fallback.py::crop_box_from_tool_result`（4 元、非退化、全视口→None）/`remap_caption_for_crop`（`round(x0+fx*w,4)`，非坐标括号不动）/`extract_intent_for_tool`（显式 intent→command 内 `--intent`→assistant 文本+`Called:` 描述） | `vision.rs` | `reads_a_crop_box`、`rejects_degenerate_crop_boxes`、`remaps_crop_coordinates_into_viewport_space`（`(0.7,0.2)`/`(0.6,0.3)`）、`leaves_non_coordinate_parentheses_alone`、`full_viewport_and_missing_crop_are_noops`、`intent_json_matches_python_dumps`（Python `json.dumps` 的 ensure_ascii/空格/转义逐字节）、`caption_calls_the_vision_model`、`drops_non_fetchable_images`、`caption_degrades_silently` | 一致（intent 用例锁定 `中文` 等 Python 转义） |

## 缺陷与缺口

1. **不阻断（范围裁剪，已文档化）**：native HTTP 响应落盘（`mode=file/auto` 溢出）未移植，超大响应返回 `response_too_large` 错误而非落盘（`lib.rs` 头注释）。
2. **不阻断（已文档化）**：`nativehttp` 省略 SHA-256 摘要字段（`sha2` 非本 crate 允许依赖），改为输出字节数与编码（`lib.rs` 头注释）。
3. 无吞错/伪造成功：刷新失败一律保留旧凭据并返回错误/None，符合 R-021。

## 复跑命令

```sh
cd /Users/mac/hive/hive_rust
bash scripts/verify-crate.sh hive-streamtoken 300
```
