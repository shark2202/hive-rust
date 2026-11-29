# Verification: hive-server-global

- Date: 2026-11-30
- Verifier: 独立 verifier（ADR-013 / R-030–R-035；默认 FAIL，只认运行结果）
- Verdict: **PASS**
- Commit: `0bfacf5`（工作树另有与本次验收无关的未提交改动）
- Upstream（语义源）: `reference/framework/server/routes_colony_workers.py`（`handle_global_*`、`_crm_proxy`、`_derive_lead_id`、`_normalize_linkedin`）、`reference/framework/server/routes_events.py::handle_crm_changed`、`reference/framework/global_db/{client,grid_query}.py`
- Reference（结构参考）: `go_hive/go-hive/internal/server/routes_colony_workers_global.go`、`internal/server/global_data.go`、`routes_events.go`
- Contracts: `contracts/openapi.json`（10 个 `/api/global/*` + 11 个 `/api/crm/*` 操作）
- MAP: SRV-04 / SRV-07

## 判据结果

| 判据 | 结果 | 证据（命令/行号/输出摘要） |
| --- | --- | --- |
| V1 构建与 lint | PASS | `bash scripts/verify-crate.sh hive-server-global 300`（03:21:38，`0bfacf5`）→ `V1a fmt` PASS、`V1b clippy -D warnings` PASS |
| V2 测试 | PASS | 同命令 → `V2a cargo test (52 passed, 7s)`，退出 0；套件 < 300s |
| V3 无桩 | PASS | 脚本 `V3 no todo!/unimplemented!` PASS；`src/` 无 `todo!`/`unimplemented!` |
| V4 无 unsafe | PASS | 脚本 `V4 no unsafe blocks` PASS；`src/lib.rs:1 #![forbid(unsafe_code)]` |
| V5 追踪标注 | PASS | `src/lib.rs:2-11`：`Trace: SRV-04/SRV-07` + 上游/参考/契约路径 |
| V6 行为抽检 | PASS | `tests/routes.rs` 对 21 条路由逐条断言具体状态码/JSON/SQL/转发路径；独立实跑见下表 |
| V7 错误路径 | PASS | 401 `signed_out`、400（非法 JSON/分页/标识符/主键）、409 `conflict`、502 `global_db_proxy_error`、501 `crm_unavailable`、CRM exit 2/3/4→401/403/404 均有测试断言；其中 401/501 另经真实进程实跑一致 |
| V8 契约 | PASS | `src/lib.rs:60-82` 声明 21 条路由；`scripts/check-route-coverage.py` → `operations: 226/226 covered`；OpenAPI 形状（`signed_out` 文案、409 `{error,message,pk}`、grid 信封 `{table,columns,primary_key,rows,total,limit,offset}`）逐项对齐 |
| V9 无自证 | PASS | 测试断言具体值（`inserted:1`、`pk.lead_id`、SQL 文本、409 文案、转发 method/path/body），无 `assert!(true)`/空测试；假 backend 只记录请求，不读取录制实现 |
| V10 清晰性 | PASS | 模块按 state/errors/responses/py/global_data/crm 分层；`GroupState` 注入 seam 与 `go` 的 `ColonyWorkerDeps` 对应；未发现复制粘贴未完成分支 |

## 抽检的行为（对照 Python）

| 上游行为 | Rust | 测试/独立证据 | 结论 |
| --- | --- | --- | --- |
| `client.py::_cloud_config` 未配置 → `NotSignedInError("Sign in to use the shared global DB — …")`；路由 401 `{error,signed_out:true}`（`routes_colony_workers.py:1270-1279`） | `errors.rs:26,125-143`；空 `GroupState` | 真实进程 `GET /api/global/data/tables`、`/api/crm/grid/schema` → 401，文案逐字相同；`GET /api/crm/grid/people/p-1` 由 `tests/routes.rs::no_global_client_answers_the_signed_out_envelope` 断言同一信封 | 一致 |
| 无 CRM 包 → 501 `{error:"CRM is not available in this build", code:"crm_unavailable"}`（1288-1297） | `crm.rs:38-52` | 真实进程 `/api/global/crm/status` → 501，body 逐字相同 | 一致 |
| `handle_global_table_rows` 只转发 `limit/offset/order_by/order_dir` 首个值 | `global_data.rs:211-237`；`py::first_param` | 测试断言 4 参数顺序与值、`ignored=1` 被丢弃；`+`→空格、`%XX` 解码与 aiohttp/yarl 实测一致 | 一致 |
| `handle_global_changes`：`since = query.get("since") or None` | `global_data.rs:166-177` | 空/缺省不发送 `since`；带值原样转发（测试断言） | 一致 |
| `handle_global_update_row`：`{pk,updates}`，缺失→`{}`，非 dict→400 | `global_data.rs:240-281` | 测试覆盖缺失、`pk:["x"]`→400、非法 JSON→400 | 一致 |
| `handle_global_table_query`：limit `max(1,min(500,int(...)))`、offset `max(0,...)`、未知 order_by 丢弃、两条 SQL（select+count）、`total` 取首行首列 | `global_data.rs:339-435`；`hive-storage::grid_query` | 测试断言 `LIMIT 1 OFFSET 0`、`LIMIT 500 OFFSET 3`、无 `ORDER BY`、`row_cap=500`、count SQL、`total=7` | 一致 |
| `handle_global_table_group_counts`：`group_by` 必填、cap 200、`groups:[{value,count}]`、count 非法→0 | `global_data.rs:438-511` | 测试断言 `LIMIT 200`、`row_cap=200`、`"nope"`→0、null value 保留 | 一致 |
| `handle_global_insert_row`：true INSERT、leads 派生 lead_id、非 leads 文本 PK 生成 uuid4.hex、未知列 400、409 返回 attempted pk | `global_data.rs:514-591`；`derive_lead_id/normalize_linkedin` | 测试断言 `pk.lead_id=linkedin.com/in/jane`、32 位 hex、409 body、未调用 upsert；`_normalize_linkedin` 边界（scheme/www/query/hash/尾斜杠/大小写）单测一致 | 一致 |
| `handle_global_delete_row`：pk 非空对象、无 PK 400 `table 'logs' has no primary key`、缺列 400、`deleted=rowCount` | `global_data.rs:594-650` | 测试断言精确 SQL `DELETE FROM "leads" WHERE "lead_id" = 'x'` 与错误文案 | 一致 |
| `handle_global_foreign_keys`：`{foreign_keys:[{table,column,ref_table,ref_column}]}` | `global_data.rs:180-208`；`FOREIGN_KEY_SQL` 与上游逐字相同 | 测试断言投影结果；SQL 常量对照 | 一致 |
| `_crm_proxy`：POST/PATCH/PUT/DELETE 可读体才解析；DELETE 非法 JSON 容忍为 null；路径段 `quote(..., safe="")` | `crm.rs:172-205`；`quote_table` 与 Python `quote` 未保留字符集一致 | 测试断言 method/path/body 转发、DELETE 坏体→None、空格段 `%20` | 一致 |
| `handle_crm_changed`：坏体→`{}`、实体过滤/去重/排序、`schema=bool(...)`、`{ok:true}` | `crm.rs:143-170` | 测试断言 published `(["organizations","people"],true)` 与坏体空列表 | 一致 |
| `handle_global_crm_status`：CRM exit 2/3/4→401/403/404，其他 400；CRM 外异常走 global 信封 | `errors.rs:149-172`；`StorageCrmClient` 状态阶梯 | 测试断言 401/403/404/400 + `{error,code,signed_out}`；500 backend→502 | 一致 |

## 缺陷与缺口（记录项，不改变本次判据结论）

1. **非对象 JSON 请求体的状态码不同**：上游 `handle_global_update_row`/`table_query`/`group_counts`/`insert_row`/`delete_row` 先 `await request.json()`，再 `body.get(...)`；当 body 是 `[]`/`null`/`"x"` 时抛 `AttributeError`，被 `error_middleware` 映射为 500 `{"error":"Internal server error"}`。Rust `responses::parse_object` 统一返回 400 `{"error":"invalid JSON body"}`。两者都是错误，但状态码不同（`rust/crates/hive-server-global/src/responses.rs:33-38`）。属边界输入，OpenAPI 未声明非对象请求体。
2. **未配置 + 非法 filter 项的优先级不同**：上游 `table_query`/`group_counts` 只先校验 `filter` 必须是 list 与 `limit/offset`，逐项校验发生在 `_global_introspect()` 之后的 `grid_query`；因此 signed-out 且 `filter:[1]` 时上游返回 401。Rust `parse_filters` 在客户端检查之前返回 400（`global_data.rs:283-318,347-354`）。`tests/routes.rs::local_validation_precedes_the_signed_out_check` 只覆盖了非法 JSON/limit/pk，未覆盖该组合。
3. **filter 字段错误文案的先后**：`{"filter":[{"column":null,"op":5}]}` 上游先 `quote_ident(None)` → `invalid identifier: None`；Rust 先校验 op → `unsupported filter op: 5`。op 为 list/dict 时上游 `TypeError`（unhashable）→ 500，Rust → 400。均为畸形输入。
4. **已配置 cloud 的路径未接线（组合层范围，非本 crate 实现）**：`hive-server-app` 用 `GroupState::new()` 组合（`rust/crates/hive-server-app/src/lib.rs:83`），从不注入 `StorageGlobalClient`；且工作区只有测试用 `RecordingTransport`，没有真实 `Transport` 实现。真实进程设置 `HIVE_CLOUD_JWT/HIVE_CLOUD_BASE` 后仍返回 401（实测），上游此时会发起 HTTP（不可达 base → 502）。该占位行为与 `docs/ROUTE_GAPS.md` 的“外部服务路由返回上游一致的 401/501/503”一致，但 G3 的“已配置代理”能力尚未交付。

## 无法判定

- 真实 cloud 后端返回体/错误体形状：缺少真实 `Transport`，无法端到端比对；本 crate 只承诺 pass-through。
- 桌面 CRM 包的真实 `setup_status` 返回：参考目录无 `framework/crm/` 源码，仅按路由错误阶梯与 Go 参考验证。

## 复跑命令

```sh
cd /Users/mac/hive/hive_rust
bash scripts/verify-crate.sh hive-server-global 300          # 52 passed, 7s；机械 PASS
cd rust
cargo fmt -p hive-server-global -- --check
cargo clippy -p hive-server-global --all-targets -- -D warnings
cargo test -p hive-server-global
cargo build -p hive-app
HIVE_HOME=$(mktemp -d) ./target/debug/hive serve --port 29087 &
curl -s -w '\n%{http_code}\n' http://127.0.0.1:29087/api/global/data/tables   # 401 signed_out
curl -s -w '\n%{http_code}\n' http://127.0.0.1:29087/api/global/crm/status    # 501 crm_unavailable
curl -s -w '\n%{http_code}\n' http://127.0.0.1:29087/api/crm/grid/schema      # 401
kill -TERM %1
```
