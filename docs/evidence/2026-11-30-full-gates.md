# 证据：全工作区门禁（2026-11-30）

## 机械门禁

```sh
cd rust
cargo fmt --all --check                                  # exit 0
cargo clippy --workspace --all-targets -- -D warnings    # exit 0
cargo test --workspace                                   # exit 0
```

测试汇总：

```
100 test targets ok
2664 tests passed, 0 failed
```

## 契约与可追溯性

```sh
bash scripts/check-contracts.sh
openapi: 181 paths, 226 operations
cli-surface: hive, hive-browser
traceability: 536 rows, 536 reference files, 0 incomplete
contracts: PASS

bash scripts/check-no-stubs.sh
no-stubs: PASS
```

## 路由覆盖

```sh
uv run --no-project python scripts/check-route-coverage.py
operations: 197/226 covered
```

剩余 29 项集中在 browser（6）、crm（9）、global data（8）、discover、root；
清单见 `docs/ROUTE-GAPS.md`（由脚本生成）。

## 整机 replay（rust-anything）

```sh
rust-anything app record . --no-traps \
  --inputs rust/app-cases/inputs/cli.jsonl -- bash scripts/run-original-hive.sh
# 1 case (version) from the Python original

rust-anything app replay .                          # 1/1 cases passed (original)
rust-anything app replay . --build rust/target/debug/hive
# 1/1 cases passed (Rust)
```

`hive --version` 现与上游逐字节一致：`hive 1.0.15`（ADR-016）。

## 手工对等抽检

同一 `HIVE_HOME=/tmp/hive-fixture` 下，Python 与 Rust 的 JSON 输出逐字节一致：

- `hive queen list --json`
- `hive colony list --json`
- `hive session list --cold --json`
- `hive mcp list --json`

`hive skill list --json` 仍有差异（内置技能集合/路径），见缺口。

## 服务冒烟

```sh
./target/debug/hive serve --port 18789
curl /api/health              # 200 {"status":"ok",...}
curl /api/config/features     # 200
curl /api/sessions/history    # 200 {"sessions":[]}
curl /api/queen/profiles      # 200 {"queens":[...]}
curl /api/mcp/servers         # 200 {"servers":[...]}
```
