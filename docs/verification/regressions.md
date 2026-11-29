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
