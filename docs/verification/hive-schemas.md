# Verification: hive-schemas

- Date: 2026-11-30
- Verifier: independent-verifier（ADR-013 / R-030–R-035；默认 FAIL）
- Verdict: **PASS**（首轮 `88491e2` 为 FAIL；修复已提交 `da6332f`，当前 57 passed）
- Commit: `da6332f`（`data_buffer`+`memory` 双键接受；新增 `data_buffer_and_memory_together_do_not_duplicate`）
- Upstream: `framework/schemas/`（agent_config / checkpoint / decision / goal / run / session_state）
- Reference: `go_hive/go-hive/internal/schemas/`

## 判据结果

| 判据 | 结果 | 证据（命令/行号/输出摘要） |
| --- | --- | --- |
| V1 构建与 lint | PASS | `cargo fmt -p hive-schemas -- --check` rc=0；`cargo clippy -p hive-schemas --all-targets -- -D warnings` rc=0（`/tmp/final-clippy-hive-schemas.log`） |
| V2 测试 | PASS | `cargo test -p hive-schemas` rc=0：`57 passed; 0 failed`（`/tmp/reverify-test-hive-schemas.log`，`da6332f`） |
| V3 无桩 | PASS | 非测试源码扫描无 `todo!()`/`unimplemented!()`（awk 扫描 `src/*.rs`，仅命中静态 regex `expect`，见 V7 说明） |
| V4 无 unsafe | PASS | `lib.rs:10` `#![forbid(unsafe_code)]`；`grep -nE '\bunsafe\s*(\{|fn|impl|extern)'` 无命中 |
| V5 追踪标注 | PASS | `src/lib.rs:1-8` 标注 `Trace: DATA-02`、上游文件与 go 参考 |
| V6 行为抽检 | PASS | 首轮 `88491e2` 发现双键差异（REG-018）；工作树修复后 `data_buffer_and_memory_together_do_not_duplicate` 通过：双键接受、`data_buffer` 生效、`memory` 留 extra，与 pydantic 一致 |
| V7 错误路径 | PASS（含 1 处缺陷） | 必填字段缺失 → `SessionState`/`SessionTimestamps` 反序列化 `Err`（`session_state.rs:1007-1020`）；`policy="all"` 在 `Deserialize` 内即返回 `SchemaError::PolicyAll`（`agent_config.rs:137-140`），与 pydantic `model_validator` 一致 |
| V8 契约 | PASS（差异记录） | 无 extras 的 `state.json` 与 pydantic `model_dump_json(indent=2)` **逐字节一致**（见下）；含 extras 时仅键序不同（REG-023） |
| V9 无自证 | PASS | 断言均为具体值（`assert_eq!(state.duration_ms(), 2_500)` 等）；独立用 pydantic 重算 duration/is_resumable 并比对字节 |
| V10 清晰性 | PASS | 命名符合 GLOSSARY（`SessionState`/`SessionStatus`/`Timestamp`）；无复制粘贴空分支 |

## 抽检的行为

| 上游（Python） | Rust | 测试 | 结论 |
| --- | --- | --- | --- |
| `SessionState.duration_ms`：`int((completed-started).total_seconds()*1000)`；无 `completed_at` 或非法时间 → 0 | `session_state.rs:281-297` `duration_ms()`，`parse_iso` 失败返回 0 | `session_state.rs:838-843` 断言 `2_500`；`defaults_applied` 断言 0；探针验证 `completed=00:00:02.5, started=00:00:00` → 2500 | 一致 |
| pydantic `AliasChoices("data_buffer","memory")`：两者同时存在时 **接受** 并取 `data_buffer`，`memory` 进入 `extra`（Go 接受并丢弃 memory） | 首轮 `session_state.rs:681` 用 serde `alias` → `duplicate field`；工作树改为 `Option` 双字段 + 手工择一（`data_buffer` 胜，`memory` 入 `extra`） | `memory_alias_on_input`（单别名）+ 新增 `data_buffer_and_memory_together_do_not_duplicate`（双键，断言具体值） | 修复后一致（REG-018 闭环） |
| `SessionStatus` 五个值、`extra=allow` 往返、计算字段不保留为 extra | `session_state.rs:1046-1080`；序列化手工按声明序 + 计算字段 | `session_status_values`、`json_round_trip_preserves_extras`、`computed_fields_not_extras` 均断言具体值 | 一致 |
| `from_execution_result` / `from_legacy_run` 状态映射（stuck→failed，schema_version 1.0） | `session_state.rs:390-560` | `from_execution_result_paused/completed...`、`from_legacy_run_maps_status_and_metrics`（断言 success/status/metrics） | 一致 |
| `Timestamp.isoformat()`：微秒 6 位、整秒无小数点、aware 保留 `+00:00` | `timestamp.rs:57-100` | `timestamp.rs:145-213`（含无关值 `2026-11-24T09:30:15.123456`、aware `+00:00`） | 一致 |

### 独立重算（V9）

```sh
# Python（pydantic 2.x）生成参考 state.json
cd reference && PYTHONPATH=. uv run --no-project --with 'pydantic==2.*' python -c \
 'from framework.schemas.session_state import SessionState; import sys; raw=open("/tmp/verify-interop/state_raw2.json").read(); open("/tmp/verify-interop/py_state2.json","w").write(SessionState.model_validate_json(raw).model_dump_json(indent=2))'
# Rust 读写同一输入后 cmp
/tmp/verify-interop/probe ... state /tmp/verify-interop/state_raw2.json /tmp/verify-interop/rust_state2.json
cmp /tmp/verify-interop/py_state2.json /tmp/verify-interop/rust_state2.json   # → IDENTICAL
```

含 `"custom": {"b":[1,"x"],"a":null}` 时：语义相同但键序不同（Rust 计算字段在 extras 前，Python 在 extras 后），见 REG-023。

## 缺陷与缺口

1. **REG-018（已修复并提交 `da6332f`）**：首轮双键输入报 `duplicate field`；现改为 `data_buffer`/`memory` 双字段择一，独立探针与 pydantic 输出语义相等（`data_buffer={"winner":1}`、extra `memory={"loser":2}`）。**遗留**：worker 测试注释仍写 “Verifier REG-010”，应改为 REG-018。
2. **REG-023（记录性，非语义）**：含未知字段的 `SessionState` 序列化键序与 pydantic 不同（计算字段位置）。JSON 语义等价，未发现消费者依赖键序。

## 复跑命令

```sh
cd /Users/mac/hive/hive_rust
CARGO_TARGET_DIR=target-verifier bash scripts/verify-crate.sh hive-schemas 180   # 脚本已用 mktemp 唯一日志；本报告另用私有 CARGO_TARGET_DIR 隔离并行 worker
cd rust && CARGO_TARGET_DIR=target-verifier cargo fmt -p hive-schemas -- --check
CARGO_TARGET_DIR=target-verifier cargo clippy -p hive-schemas --all-targets -- -D warnings
CARGO_TARGET_DIR=target-verifier cargo test -p hive-schemas
CARGO_TARGET_DIR=target-verifier cargo test -p hive-schemas data_buffer_and_memory_together_do_not_duplicate  # ok
```
