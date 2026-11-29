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
| REG-018 | 2026-11-30 | `SessionState` 输入同时含 `data_buffer` 与 `memory` 时 Rust 报 `duplicate field`；pydantic 接受并择一（memory 进 extra），Go 接受 | serde `alias` 与 pydantic `AliasChoices` 重复键语义不同 | 已修（`da6332f`）：`data_buffer`/`memory` 双字段择一；`data_buffer_and_memory_together_do_not_duplicate` 回归测试（测试注释中的旧编号 REG-010 需改为 REG-018）；见 `docs/verification/hive-schemas.md` |
| REG-019 | 2026-11-30 | 迁移中间目录 `create_dir_all` 失败被吞，随后仍写 `.migrated-v2/v3`，导致永久跳过迁移 | `migrations.rs` 把 `Err` 转 `return/continue`，而 marker 写在函数尾部 | 已修：迁移 helper 返回 `StorageResult` 并 `?` 传播；`failed_mkdir_does_not_write_the_v2_marker` 测试；见 `docs/verification/hive-storage.md` |
| REG-020 | 2026-11-30 | `claim_task_with_busy_check` 把 `tasks.json` 写失败折叠为 `ClaimResult::NotFound`；上游抛 `PermissionError` | `store.rs:741-743` 丢弃 `write_doc` 错误 | 已修：`claim_task_with_busy_check -> Result<ClaimResult, TaskError>`；`claim_write_failure_is_an_error` 测试 |
| REG-021 | 2026-11-30 | `TrustedRepoStore::trust/revoke` 吞掉持久化失败，CLI 假报成功；上游 `_save` 抛 `OSError` | `trust.rs:100/121` `let _ = self.save()` + 错误注释 | 已修：`trust/revoke` 返回 `io::Result`；`trust_save_failure_is_reported` 测试 |
| REG-022 | 2026-11-30 | `metadata/index.json` Rust 多尾换行、未转义 UTF-8、键排序；Python 无尾换行/ensure_ascii/插入序 | `storage.rs:295-297` 手工追加 `\n` + `BTreeMap` | 记录性（`json.load` 语义等价）；若索引纳入冻结字节契约需修正；见 `docs/verification/hive-credentials.md` |
| REG-023 | 2026-11-30 | `SessionState` 含未知字段时序列化键序与 pydantic 不同（计算字段位置） | 手工 `Serialize` 在 extras 前写计算字段 | 记录性（JSON 语义等价）；`cmp` 仅无 extras 时字节一致；见 `docs/verification/hive-schemas.md` |
| REG-010 | 2026-11-30 | `hive-session::state` 的 `state.json` 形状与 `schemas/session_state.py` 不兼容；上游 state 反序列化报 `missing field current_step` | 照搬 Go `internal/session.State`，未采用权威的 `internal/schemas/session_state.go` | 已修：`hive-session::state` 按 `framework/schemas/session_state.py` 重建；`upstream_fixture_round_trips` 夹具测试 |
| REG-011 | 2026-11-30 | session 文件 `state.json`/`meta.json`/parts/summary 写 0644，上游 `atomic_write` 为 0600 | 照搬 Go `internal/session` 的 0644；`summary.json` 应 0600 | 已修：state/meta/parts/cursor/partials/summary 写 0600；`state_file_is_private`/`conversation_files_are_private` 测试 |
| REG-012 | 2026-11-30 | `memory_reflection.every_turns: 2.0` Rust 取 2；Python/Go 回退默认 6 | `memory.rs::positive_int` 误用 `json_int`（接受整值 float） | 已修：`positive_int` 只接受 i64；`reflection_uses_defaults...` 加 2.0 反例 |
| REG-013 | 2026-11-30 | 并发运行 `verify-crate.sh` 时测试计数串台（47→103、5→0） | 脚本固定写 `/tmp/verify-test.log`、`/tmp/verify-clippy.log` | 已修：`mktemp` 唯一日志路径 |
| REG-014 | 2026-11-30 | `max_tool_result_chars` 的字符串/浮点/布尔处理与 Python 原值返回不同（Go 有意强制） | Python `LoopConfig` 是 dataclass，不做 Pydantic 强转；Rust 沿用 Go | 已修：新增 `max_tool_result_chars_raw` 保留 Python 原值；整型 helper 只接受 JSON int/bool |
| REG-015 | 2026-11-30 | `verify-crate.sh hive-app` 误报 `V3-V6 src directory missing` | 脚本假设所有 crate 在 `rust/crates/<name>/src` | 已修：`verify-crate.sh` 支持 `rust/app` 布局 |
| REG-016 | 2026-11-30 | `partials` 以 call_id 为文件名；上游 `FileConversationStore` 以 seq 命名并按 seq 恢复 | Rust 照搬 Go `internal/session`，而非 agent loop 使用的 `internal/storage/conversation_store.go` | 已修：partials 改按 seq；`partials_are_keyed_by_seq...` 测试 |
| REG-017 | 2026-11-30 | `hive --version` 输出 `1.0.15-rs.1`，上游为 `1.0.15` | 未为 port 后缀立 ADR | 已修：ADR-014 明确后缀策略；`app/tests/cli_surface.rs::version_is_exact_and_exits_zero` 锁定 |
| REG-024 | 2026-11-30 | `hive skill fork --help` / `hive skill fork NAME` 在 debug 构建 panic（clap `Argument names must be unique: 'name'`），47 条契约路径中唯一不可用 | `build_flag` 用 long 名作为 clap arg id（`hive-cli/src/lib.rs:194-195`），与 positional `name` 冲突 | 已修：冲突 flag id 前缀 `flag-`；`app/tests/cli_surface.rs::every_contract_command_help_succeeds` 遍历 47 路径 |
| REG-025 | 2026-11-30 | 提交的 `app/tests/cli_surface.rs` 未通过 `cargo fmt -p hive-app -- --check`（3 处） | 提交前未跑 fmt | 已修：`cargo fmt -p hive-app`；verify/app 测试通过 |
| REG-026 | 2026-11-30 | commit da6332f 从干净检出无法构建：`cargo metadata` 失败 | `hive-cli/Cargo.toml` 依赖 `../hive-mcp`，但 `rust/crates/hive-mcp/` 未提交（`??`） | 已修：c486b21 跟踪 `hive-mcp`（及 colony/server），干净归档 `cargo metadata` rc=0；建议 CI 保留“干净 archive 后 metadata”门禁 |
| REG-027 | 2026-11-30 | `hive-pipeline` 声明式配置的顶层 `order` 被忽略：`{"type","order","config"}` 中 order 不生效（探针 `orders=[100,300]`，Python `[50,250]`） | `StageRegistry::build_stage` 只把 `config` 交给工厂，从未读取 `spec["order"]`（`rust/crates/hive-pipeline/src/lib.rs:140-160`） | 待补测试：`build_pipeline` 使用非默认 order（如 50/250）并断言阶段顺序；`docs/verification/hive-pipeline.md` #1。注：工作树已有未提交的 `OrderedStage` 修复（当前不编译），需新提交复跑 |
| REG-028 | 2026-11-30 | `hive-pipeline` 内置 stage 语义与上游不符：CostGuard 默认 0.50/文本 `cap`、非数值成本静默 pass、InputValidation 用 required_fields/字节预算、RateLimit 固定 key `llm` 且 0 视为禁用、拒绝错误 stage 名为 `stage[i]`、stage 故障折叠为拒绝 | 按简化设计实现，未对照 `framework/pipeline/stages/*.py`（Python 语义源）与 Go `internal/pipeline` | 待补逐项 parity 测试（成本 0.75/非数值、rate limit 0 与分桶、stage 名、Err 分类）；`docs/verification/hive-pipeline.md` #2–#6 |
| REG-029 | 2026-11-30 | `hive-orchestrator::OutputValidator::validate_schema` 忽略未实现关键字（`oneOf` 等）并返回 `success=true`（Python `jsonschema` 判 invalid）；schema 错误文本用 JSON repr（`"x"`/`true`）而 Python 用 `repr`（`'x'`/`True`） | 只实现 JSON Schema 子集，且直接沿用 Go 端口文本 | 待补测试：`oneOf`/`anyOf`/`patternProperties` 校验失败；错误串与 `jsonschema` 对齐或写 ADR 记录子集；`docs/verification/hive-orchestrator.md` #1/#2 |
| REG-030 | 2026-11-30 | `hive-queen` 阶段提示词常量与 Python 文本仅“空白归一化后”相等（4 个完整提示词 exact=False, normalized=True）；现有测试只断言顺序/片段，缺少 GOAL G2 要求的提示词黄金用例 | `phase.rs` 的 `QUEEN_*` 常量在转写时重排了反斜杠续行/空行 | 待补黄金 fixture 测试：按 `(has_vision, crm)` 生成上游提示词并逐字节比较；或新增 ADR 冻结归一化规则；`docs/verification/hive-queen.md` #1 |
| REG-031 | 2026-11-30 | `hive-queen::is_valid_queen_id("abc\n")` 为 false，Python `_QUEEN_ID_RE.match("abc\n")` 为 true（Python `$` 可匹配末尾换行，Rust `regex` 只匹配串尾） | 直接用 `regex` crate 的 `^...$` 复刻 Python `re` 的锚点语义 | 待补测试：固定 `"abc\n"`/`"abc\r\n"` 的接受行为并决定与上游一致或记录差异；`docs/verification/hive-queen.md` #2 |
