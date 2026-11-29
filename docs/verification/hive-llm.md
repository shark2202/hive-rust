# Verification: hive-llm

- Date: 2026-11-30
- Verifier: independent verifier (ADR-013 / R-030–R-035)
- Verdict: PASS
- Commit: 300947c

## 判据结果

| 判据 | 结果 | 证据（命令/行号/输出摘要） |
| --- | --- | --- |
| V0 workspace metadata | PASS | `PASS V0 workspace metadata loads` |
| V1 fmt + clippy | PASS | `PASS V1a`、`PASS V1b` |
| V2 tests | PASS | `cargo test -p hive-llm` → `115 passed, 1s` |
| V3 无桩 | PASS | 无 `todo!`/`unimplemented!` |
| V4 无 unsafe | PASS | `lib.rs:38 #![forbid(unsafe_code)]` |
| V5 追踪标注 | PASS | `src/lib.rs:3 //! Trace: RT-02` |
| V6 Cargo 继承 | PASS | 继承 workspace |
| V7 错误路径 | PASS | `LlmError` 目录错误/键池空（`key_pool.rs:64`）；`parse_catalog` 逐项校验错误（`catalog.rs:1017` 12 反例）；端点 `401/403/非200/非JSON/非列表`（`endpoints.rs:717`） |
| V8 契约 | PASS | 内嵌 `model_catalog.json` 与 Python `reference/framework/llm/model_catalog.json` **字节一致**（`shasum` 均 `df8355b0…`）；StreamEvent `asdict` 形状 |
| V9 无自证 | PASS | 0 `assert!(true)`；目录/能力查询断言具体 label/max_tokens/pricing |
| V10 清晰性 | PASS | 模块对应 catalog/capabilities/key_pool/endpoints/stream_events/provider/mock/key_check |

## 抽检的行为

| 上游 | Rust | 测试 | 结论 |
| --- | --- | --- | --- |
| `model_catalog`（校验规则 + 每种 provider 具体 token 限制/pricing） | `catalog.rs` | `deepseek_catalog_*`、`groq_catalog_*`、`mistral_*`、`find_model_returns_curated_token_limits` 等（具体值） | 一致 |
| `capabilities`（supports_image_tool_results / filter_tools_for_model / supports_images_in_tool_results） | `capabilities.rs` | `supported_models`/`unsupported_models`/`hides_image_tool_from_text_only_model` | 一致 |
| `key_pool`（round-robin、cooldown、全限时取最早到期、`[-6:]` stats） | `key_pool.rs` | `get_key_rotates_round_robin`、`get_key_returns_soonest_expiry_when_all_limited`、`stats_keys_respect_utf8_char_boundaries` | 与 `key_pool.py` 一致 |
| `endpoints`（`_fetch` 状态码/标签/context 优先级/小写 id 排序/TTL 缓存/probe） | `endpoints.rs` | `list_models_parses_sorts_and_filters`、`list_models_cache_fresh_forget_and_ttl`、`list_models_error_messages` | 一致 |
| `stream_events`（8 类型 + asdict 键集） | `stream_events.rs` | `union_members_are_exactly_expected`、`finish_serializes_all_fields_including_nulls` | 与 `stream_events.py` 8 类一致 |
| `key_check`（各 provider 状态映射、OpenRouter 模型别名、错误抽取、Gemini 查询参数认证） | `key_check.rs` | `check_openrouter_model_200_matches_canonical_slug`、`gemini_uses_query_param_auth_and_percent_encoding`、`extract_error_message_variants` | 一致（transport 注入，无公网） |

手工核对（对照 Python 与 Go）：
- `/models` 解析：`label_of` 取 `magpie_label/display_name/name` 首个非空，`context_of` 取首个正整数，排序按 `id.to_lowercase()`（`endpoints.rs:440`）——与 `endpoints.py::_fetch` 一致。
- `model_supports_vision` 未知默认 `true`、剥离一段 provider 前缀（`catalog.rs:599`）。
- `py_repr` 单/双引号选择与转义（`lib.rs:67`）被 `py_repr_matches_python_quoting` 锁定。

## 缺陷与缺口

1. 无阻断缺陷。内嵌目录 SHA-256 与参考快照一致，杜绝「目录漂移」。
2. 备注：`KeyPool::get_stats` 返回 `Vec`（保留所有键），Python 返回 dict 会合并相同末 6 字符键——真实密钥唯一，无实际影响（已记录，非判据失分）。
3. `key_check` 只做请求塑形与状态分类，网络经注入 `KeyCheckTransport`；`unknown_provider_has_no_health_check` 断言零命中。

## 复跑命令

```sh
cd /Users/mac/hive/hive_rust
bash scripts/verify-crate.sh hive-llm 300
shasum reference/framework/llm/model_catalog.json rust/crates/hive-llm/src/model_catalog.json
```
