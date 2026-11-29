# Verification: hive-loader

- Date: 2026-11-30
- Verifier: independent verifier (ADR-013 / R-030–R-035)
- Verdict: **PASS**
- Commit: `01392b6`（worktree dirty=57；本 crate 源文件无未提交改动）
- 机械证据: `.verify-logs/verify-scope-final-*.log`（`PASS V0–V6`, `104 passed`）

## 判据结果

| 判据 | 结果 | 证据（命令/行号/输出摘要） |
| --- | --- | --- |
| V0 workspace metadata | PASS | `PASS V0 workspace metadata loads` |
| V1 fmt + clippy | PASS | `PASS V1a cargo fmt --check`、`PASS V1b cargo clippy -D warnings` |
| V2 tests | PASS | `cargo test -p hive-loader` → `104 passed`（provider/agent_config/agent_loader/paths/tools/skills/model/definitions 单元测试） |
| V3 无桩 | PASS | 无 `todo!`/`unimplemented!`；ADR-006 动态导入改为 `hive-tools::registry::discover_from_module_path` 返回显式错误（`registry.rs:336-343`） |
| V4 无 unsafe | PASS | `src/lib.rs` `#![forbid(unsafe_code)]` |
| V5 追踪标注 | PASS | `src/lib.rs:4 //! Trace: RT-23`，逐个模块标注上游/Go 参考路径 |
| V6 Cargo 继承 | PASS | `Cargo.toml` 使用 `workspace = true` |
| V7 错误路径 | PASS | `LoaderError`（`error.rs`）；缺 worker 配置/损坏 JSON/非法 `loop_config.max_tokens`/无凭据告警均有 `Err` 与单测（`agent_loader.rs:893-943`、`1026-1074`）；`paths.rs` 空字节/越界符号链接报错（`embedded null byte`、越界 `ResolvePathError`） |
| V8 契约 | PASS | `config.py::get_api_key` 顺序、`_PROVIDER_CRED_MAP`、`_resolve_available_tools`、`load_agent_config`、`schemas/agent_config.py` 字段/默认值逐项对齐；已知裁剪在报告与本模块头注释记录（见“缺陷与缺口”） |
| V9 无自证 | PASS | 无 `assert!(true)`；断言具体值（模型串、工具名顺序、错误文案、`timeline` 字段） |
| V10 清晰性 | PASS | 模块划分 agent_loader/agent_config/model/paths/tools/provider/skills/definitions，命名对应上游 |

## 抽检的行为

| 上游（Python 语义源） | Rust | 测试 | 结论 |
| --- | --- | --- | --- |
| `config.py::get_api_key` 优先级：端点 key* → `llm.api_keys[0]` → `llm.api_key` → Claude Code → Codex → Kimi → Antigravity → 加密凭据库（需 `HIVE_CREDENTIAL_KEY`）→ `api_key_env_var` | `provider.rs::resolve_api_key` | `resolve_api_key_prefers_pool_then_literal_then_subscription`、`resolve_api_key_subscriptions_follow_their_flags`、`resolve_api_key_uses_store_before_env`、`resolve_api_key_returns_none_when_nothing_is_configured` | 顺序完全一致（端点 key 槽位划归 RT-02，见缺口 1） |
| `_PROVIDER_CRED_MAP`（provider→credential id，含 google→gemini、together_ai→together） | `provider.rs::credential_id_for_provider` | `credential_ids_match_upstream_maps` | 逐项相同 |
| `orchestrator/context.py::_resolve_available_tools`：always 集合 {list_directory,set_output,escalate} 先行，再按池顺序追加声明工具；`none`/空声明只给 always | `tools.rs::select_tool_names`/`selected_names` | `tool_selection_uses_registry_and_node_policy` | 一致（含“空声明回退 always”的上游怪癖） |
| `agent_loader.py::load_agent_config`：goal id `<name>-goal`、`sc-i`/`llm_judge`、`c-i`/hard/general；node name 缺省=id、`max_retries` 默认 3、`max_node_visits==1→0`、node 工具继承 agent 级、`entry_points` 缺省 `{"default": entry_node}`、`identity_prompt` 模板解析后缺省 `""` | `agent_config.rs::load_agent_config` | `agent_config.rs` 15 个单测 + `agent_loader.rs::declarative_definition_file_auto_detects` | 语义一致 |
| `_resolve_template_vars`：`{{var}}` 以 `variables` 替换，缺失保留原样 | `agent_config.rs::resolve_template_vars` | 模板用例 | 一致 |
| ADR-006：Python `importlib` 加载 agent 工具模块 → 显式注册 | `tools.rs` + `hive-tools::discover_from_module_path` | `discover_from_module_path_is_explicit`（真实路径报 “Cannot import Python tool module …; register a ToolModule instead”） | 无隐式 import，不伪造成功 |
| `Path.expanduser`/非严格规范化/允许根根检查 | `paths.rs::resolve_path`/`resolve_non_strict`/`AllowedRoots` | `clean_path`、越界符号链接、NUL、worker 配置发现排序（`alpha.json`,`zeta.json`） | 一致 |

手工核对：`load_agent_export` 从全局配置解析 `max_tokens`（对齐 `get_max_tokens()`）；本地模型（ollama/vllm/lm_studio/llamacpp）不需凭据（`provider.rs::is_local_model`）。

## 缺陷与缺口

1. **不阻断（范围裁剪，已文档化）**：`provider.rs:9` 明确 `get_api_key` 的“具名端点 key”槽位划归 RT-02（`hive-llm`），本 crate 不实现；端到端行为需在 RT-02 侧验证。
2. **不阻断（范围裁剪，已文档化）**：macOS Keychain 读取（`security find-generic-password`）、Antigravity IDE SQLite 状态、live OAuth 刷新（R-020）未移植；`provider.rs` 头注释与 `lib.rs` 明确记录，订阅读取只读本地文件并返回“刷新失败后仍返回旧 token”的上游可观察结果。MCP 发现/启动与 `AgentHost` 生命周期不在本 crate（RT-08/RT-11/RT-24），只暴露 seam。
3. 无发现吞错/伪造成功：凭据库读取异常折叠为 `None` 与上游 `_get_api_key_from_credential_store` 的 `except: return None` 一致（`provider.rs:641`）。

## 复跑命令

```sh
cd /Users/mac/hive/hive_rust
bash scripts/verify-crate.sh hive-loader 300
```
