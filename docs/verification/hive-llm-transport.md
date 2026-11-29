# Verification: hive-llm-transport

- Date: 2026-11-30
- Verifier: independent verifier (ADR-013 / R-030–R-035)
- Verdict: PASS
- Commit: 300947c

## 判据结果

| 判据 | 结果 | 证据（命令/行号/输出摘要） |
| --- | --- | --- |
| V0 workspace metadata | PASS | `PASS V0 workspace metadata loads` |
| V1 fmt + clippy | PASS | `PASS V1a`、`PASS V1b` |
| V2 tests | PASS | `cargo test -p hive-llm-transport` → `83 passed, 1s`（含 `tests/fake_http.rs` 本地假服务） |
| V3 无桩 | PASS | 无 `todo!`/`unimplemented!` |
| V4 无 unsafe | PASS | `lib.rs:24 #![forbid(unsafe_code)]` |
| V5 追踪标注 | PASS | `src/lib.rs:3 //! Trace: RT-03/RT-04` |
| V6 Cargo 继承 | PASS | 继承 workspace |
| V7 错误路径 | PASS | 500→`TransportError::Http`+detail（`server_error_is_mapped_with_status_and_detail`）、401 不重试且 stream 发 `Error` 事件（`auth_error_is_not_retried`）、坏 JSON→`Decode`（`bad_json_response_is_a_decode_error`）、超时→`Request{timeout}`（`request_timeout_surfaces_as_request_error`） |
| V8 契约 | PASS | 请求体（OpenAI `max_tokens`、Anthropic system/tools/tool_choice/stop_sequences）、响应 finish_reason 映射、8 类 StreamEvent 序列 |
| V9 无自证 | PASS | 0 `assert!(true)`；断言请求体/头/事件类型序列/费用具体值；MD5 有已知向量 |
| V10 清晰性 | PASS | 模块对应 request/response/stream/retry/cost/json_repair/base_url/transport |

## 抽检的行为

| 上游 | Rust | 测试 | 结论 |
| --- | --- | --- | --- |
| `openAIRequestBody`/`anthropicRequestBody`（system 折叠、cache_control split、tool 转换、extra_body 最后合并） | `request.rs` | `anthropic_body_folds_system_and_converts_tools`、`openai_body_merges_extra_body`、`anthropic_converts_data_url_image_and_pdf_document` | 与 Go `transport.go:436` 一致 |
| `anthropicFinishReason` / `decodeMessageContent` / usage 折叠 | `response.rs` | `anthropic_finish_reason_vocabulary`、`anthropic_text_tools_and_thinking`（input=11=input+read+create） | 与 Go `transport.go:1160` 一致 |
| `_parse_retry_after`/`_compute_retry_delay`（retry-after-ms/sec/date、backpressure 下界、指数退避、jitter） | `retry.rs` | `retry_after_milliseconds_wins_and_clamps`、`exponential_backoff_matches_upstream`、`backpressure_floor_matches_upstream` | 与 Go `provider.go:364` 一致 |
| SSE 流（OpenAI 文本/工具片段累加、usage 尾块；Anthropic content_block/thinking/tool_use） | `stream.rs` | `openai_stream_emits_text_then_tail`、`openai_stream_assembles_tool_call_fragments`、`anthropic_stream_assembles_tool_use_and_thinking` | 一致 |
| `_cost_from_catalog_pricing`/`_extract_cost`（cache 子集扣除、rate 回退 input、priority usage>hidden>catalog） | `cost.rs` | `cost_subtracts_cache_subsets_and_uses_cache_rates`、`extract_cost_prefers_usage_then_hidden_then_catalog` | 一致 |
| `<tool_code>` 提取 + 合成 id `synth_<md5 前12>` | `json_repair.rs` | `text_tool_ids_are_deterministic`、`md5_known_vectors`（RFC 1321 三向量） | 一致 |

手工核对（对照 Go `go_hive/internal/llm`）：
- `wireModelName`/`usesAnthropicMessagesAPI`/`resolveCompletionAPIBase`/`openai_chat_endpoint` 路由规则逐条对齐（`base_url.rs` 对比 `transport.go:151..233`）。
- 本地假服务仅绑定 `127.0.0.1:0`（`fake_http.rs:103`），无公网；速率重试 `retry-after: 7` 命中（`rate_limit_retries_and_honors_retry_after` 断言 sleeper 等待 7s 与 2 次请求）。
- 空流重试后成功、503 瞬态重试（`empty_stream_is_retried_then_succeeds`、`transient_stream_status_is_retried`）。

## 缺陷与缺口

1. 无阻断缺陷。
2. 备注：`base_url.rs::resolve_completion_api_base` 的 ollama/anthropic 判断顺序与 Go 略异（Rust 先 ollama 后 anthropic；Go 先 anthropic 后 ollama）。两者互斥前缀，结果等价。
3. `json_repair.rs::extract_text_tool_calls` 的合成 id 依赖自实现 MD5（无新依赖），已知向量验证正确。

## 复跑命令

```sh
cd /Users/mac/hive/hive_rust
bash scripts/verify-crate.sh hive-llm-transport 300
```
