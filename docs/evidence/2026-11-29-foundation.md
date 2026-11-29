# 证据：W0 基础设施检查点

- 日期：2026-11-29
- 提交：`78ff1a8`（初始 scaffold）+ 本检查点后续提交
- 参考快照：`530c47564a624af8c4731dc978a65b9820cbc6e5`，583 个文件

## 工具链

```
$ rust-anything --version
rust-anything 5.0.2

$ rust-anything doctor
ok   cargo / node / python3 / cc / go
ok   mcp server  `/Users/mac/.cargo/bin/rust-anything mcp` answered with 24 tools
ok   Claude Code mcp / skill
ok   Codex mcp / skill
ok   OpenCode mcp / skill
```

## 分析

```
$ rust-anything analyze core --lang python --whole-app
2 packages, 292 source files (93692 lines), 240 test files, 0 UI files, 47 units
Ready 17 | Caution 26 | Blocked 4 | Keep 0
Shape: server
Entry points: hive (framework.cli:main), hive-cred (framework.credentials.cli:main)
```

## Rust 门禁

```
$ cd rust && cargo fmt --all --check      # PASS
$ cargo clippy --workspace --all-targets -- -D warnings   # PASS
$ cargo test --workspace                  # PASS, 40 tests（基础 crate 阶段）
```

## 契约与可追溯性

```
$ bash scripts/check-contracts.sh
openapi: 181 paths, 226 operations
cli-surface: hive, hive-browser
traceability: 536 rows, 536 reference files, 0 incomplete
contracts: PASS

$ bash scripts/check-no-stubs.sh
no-stubs: PASS
```

## 二进制

```
$ hive --version
hive 1.0.15-rs.1

$ hive --help
Usage: hive [OPTIONS] <COMMAND>
Commands: serve open queen colony session chat skill mcp debugger janitor

$ hive serve
hive: 'serve' is not implemented in this build; see MAP.md for its task id
(exit 2)
```

## 备注

- `rust-toolchain.toml` 已移除：本机 stable 即 1.97.1；固定版本会触发 rustup 同步/下载并卡住。
  CI 通过 `dtolnay/rust-toolchain@stable` 安装；MSRV 记录在 `rust/Cargo.toml`。
- GitHub CI 因 OAuth token 缺 `workflow` scope 暂存为 `docs/ci/ci.yml.pending`；
  `gh auth refresh -s workflow && bash scripts/install-ci.sh` 可激活。
