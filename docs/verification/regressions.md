# 回归检查清单（手工发现 → 自动化）

> ADR-013 / R-033：每个手工抓到的缺陷都必须变成一条可重复检查；同一缺陷第二次出现视为流程失败。

| ID | 发现日期 | 缺陷 | 根因 | 已加入的检查 |
| --- | --- | --- | --- | --- |
| REG-001 | 2026-11-29 | `cargo fmt` 卡在 rustup 同步 1.97.1 工具链 | `rust-toolchain.toml` 固定了未安装组件 | 删除 pin；CI 用 stable；`docs/evidence` 记录 |
| REG-002 | 2026-11-29 | netguard 测试把 `ConnectTimeout` 当作命中 `connect timeout` | 测试字符串与 marker 不一致 | `hive-foundation::netguard` 用实际 marker 文本；测试保留反例 |
| REG-003 | 2026-11-29 | attachments 期望把 `\` 当普通字符 | Windows 路径语义 | 测试锁定“反斜杠=分隔符”；Python 对照注释 |
| REG-004 | 2026-11-29 | session `state.json` 跳过空字段后无法反序列化 | `skip_serializing_if` 未配 `default` | `hive-session` round-trip 测试 |
| REG-005 | 2026-11-30 | tracker `pyjson` ensure_ascii 断言方向错误 | 测试期望与 Python 不一致 | `hive-tracker` 138 tests；pyjson 用例 |
| REG-006 | 2026-11-30 | tracker 串行测试在 `end_run_never_propagates_failures` 后挂起 | 全局锁/测试间状态 | `scripts/verify-crate.sh` 180s 超时 + 完整套件 |
| REG-007 | 2026-11-30 | tools clippy：多余 `Ok(...?)` 与索引循环 | lint | CI/verify 的 clippy 门禁 |
| REG-008 | 2026-11-30 | Rust 2024 下 `std::env::set_var/remove_var` 是 unsafe | 进程环境可变 | `hive-foundation::pyenv` 只提供纯解析 + 子进程 `env_remove` |
| REG-009 | 2026-11-30 | 并行 agent 创建目录但未建 `Cargo.toml`，workspace 加载失败 | `crates/*` glob 依赖完整清单 | placeholder manifest 策略 + `scripts/verify-crate.sh` 先跑 metadata |
| REG-010 | 2026-11-30 | `hive-session::state` 的 `state.json` 形状与 `schemas/session_state.py` 不兼容；上游 state 反序列化报 `missing field current_step` | 照搬 Go `internal/session.State`，未采用权威的 `internal/schemas/session_state.go` | 已修：`hive-session::state` 按 `framework/schemas/session_state.py` 重建；`upstream_fixture_round_trips` 夹具测试 |
| REG-011 | 2026-11-30 | session 文件 `state.json`/`meta.json`/parts/summary 写 0644，上游 `atomic_write` 为 0600 | 照搬 Go `internal/session` 的 0644；`summary.json` 应 0600 | 已修：state/meta/parts/cursor/partials/summary 写 0600；`state_file_is_private`/`conversation_files_are_private` 测试 |
| REG-012 | 2026-11-30 | `memory_reflection.every_turns: 2.0` Rust 取 2；Python/Go 回退默认 6 | `memory.rs::positive_int` 误用 `json_int`（接受整值 float） | 已修：`positive_int` 只接受 i64；`reflection_uses_defaults...` 加 2.0 反例 |
| REG-013 | 2026-11-30 | 并发运行 `verify-crate.sh` 时测试计数串台（47→103、5→0） | 脚本固定写 `/tmp/verify-test.log`、`/tmp/verify-clippy.log` | 已修：`mktemp` 唯一日志路径 |
| REG-014 | 2026-11-30 | `max_tool_result_chars` 的字符串/浮点/布尔处理与 Python 原值返回不同（Go 有意强制） | Python `LoopConfig` 是 dataclass，不做 Pydantic 强转；Rust 沿用 Go | 已修：新增 `max_tool_result_chars_raw` 保留 Python 原值；整型 helper 只接受 JSON int/bool |
| REG-015 | 2026-11-30 | `verify-crate.sh hive-app` 误报 `V3-V6 src directory missing` | 脚本假设所有 crate 在 `rust/crates/<name>/src` | 已修：`verify-crate.sh` 支持 `rust/app` 布局 |
| REG-016 | 2026-11-30 | `partials` 以 call_id 为文件名；上游 `FileConversationStore` 以 seq 命名并按 seq 恢复 | Rust 照搬 Go `internal/session`，而非 agent loop 使用的 `internal/storage/conversation_store.go` | 已修：partials 改按 seq；`partials_are_keyed_by_seq...` 测试 |
| REG-017 | 2026-11-30 | `hive --version` 输出 `1.0.15-rs.1`，上游为 `1.0.15` | 未为 port 后缀立 ADR | 待加：ADR-014 说明 `-rs.1` 后缀 + `hive --version` golden 测试 |
