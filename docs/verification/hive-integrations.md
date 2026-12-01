# Verification: hive-integrations

- Date: 2026-11-30（第一轮）… 第四十一轮
- Verifier: independent verifier (ADR-013 / R-030–R-035)
- Final Verdict: **PASS**（第四十一轮：R40 的 MIG-09/06 标记已同步——GOAL ✅、STATUS ✅、MAP ✅ 三处一致；asana/brevo/calcom/gitlab/greenhouse/pinecone（6×9=54 action、82 behaviour tests）契约与请求形状抽查一致，REG-148；workspace **3729 passed**、integrations **795**、coverage **538/910 (55/110)**（清洁 R41 态）、gen/credential-specs/contracts 静态检查、migration-check **7/7**、tracker/colony/credential/memory roundtrip 全绿。附注：收尾时下一批未提交改动（http.rs + aws_s3/shopify/vision/zoom）污染工作树，导致合并的 `check-contracts.sh`/`check-doc-counts.py` 在污染树无法编译；清洁 R41 的 795/538 与 STATUS 逐项核对一致。历史：R1 FAIL、R2 PASS、R3–R6 FAIL、R7 PASS、R8 FAIL、R9 FAIL、R10 PASS、R11 FAIL、R12 FAIL、R13 PASS、R14 PASS、R15–R17 FAIL、R18 PASS、R19 FAIL、R20 PASS、R21 FAIL、R22 PASS、R23 FAIL、R24 FAIL、R25 PASS、R26 FAIL、R27 PASS、R28 PASS、R29 PASS、R30 FAIL、R31 PASS、R32 PASS、R33 FAIL、R34 PASS、R35 FAIL、R36 PASS、R37 PASS、R38 FAIL、R39 PASS、R40 FAIL、R41 PASS。）
- Commit: `3f18690`（本轮 6 模块；收尾时工作树含下一批未提交改动）

---

# 第一轮（Verdict: FAIL）

> 快照约 2026-11-30 21:00。第一轮结论与证据保留如下，便于对照第二轮修复。

## 第一轮判据结果

| 判据 | 结果 | 证据摘要 |
| --- | --- | --- |
| V1 构建与 lint | PASS | `cargo fmt --all --check` exit 0；`cargo clippy -p hive-integrations --all-targets -- -D warnings` exit 0 |
| V2 测试 | PASS（带缺口） | 18 passed（6 单元 + 8 行为 + 4 契约）；`risk_scorer.rs`/`subdomain.rs` 内 8 个 `#[test]` 因未接线未运行 |
| V3 无桩 | PASS | 无 `todo!`/`unimplemented!` |
| V4 无 unsafe | PASS | 仅 `lib.rs:20 #![forbid(unsafe_code)]` |
| V5 追踪标注 | FAIL | `src/catalog.rs` 顶部缺上游路径 |
| V6 行为对等 | FAIL | Open-Meteo 超时错误文本 Rust `""` vs 上游实测 `"timed out"`；JSON 解析错误文本、畸形时区、浮点 query 编码差异；超时分支无测试 |
| V7 契约门禁 | PASS（带缺口） | 两脚本最终 exit 0；首次 `gen --check` 因内嵌 commit 过期 exit 1；契约含 4 个重名 action（914 条 vs 910 唯一名） |
| V8 治理文档 | FAIL | `STATUS.md` §7 写 910 action（实际 914）、12 passed/2 ignored（实际 18/0） |
| V9 测试质量 | PASS（带缺口） | 无 `assert!(true)`/`#[ignore]`/仅 `is_ok()`；超时分支与孤儿测试未覆盖 |

## 第一轮缺陷

1. `risk_scorer.rs`、`subdomain.rs` 未接线（不编译/不测试）。
2. Open-Meteo 超时错误文本 `""` ≠ 上游 `"timed out"`，且分支无测试。
3. `catalog.rs` 缺上游路径。
4. `STATUS.md` §7 数字失实。
5. 契约 4 个重名 action，914 条 vs 910 唯一名，覆盖率分母与统计不一致。
6. 次要：JSON 解析错误后缀、畸形时区 `ValueError`、浮点 query 编码 `52.0` vs `52`、重定向语义。

---

# 第二轮（Verdict: PASS，限定范围）

## 触发与快照

协调者称第一轮 5 项阻断已修复，要求重新独立验收。本轮快照 **2026-11-30 21:08:58**，`HEAD = dc9181b`（working tree）。关键文件：

| 文件 | mtime | sha256（前 12） |
| --- | --- | --- |
| `src/tools/mod.rs` | 21:05:11 | `7ba427c6372c` |
| `src/tools/openmeteo.rs` | 21:05:02 | `3a9f5cb0cbb4` |
| `src/http.rs` | 21:05:53 | `cc8c843caa58` |
| `src/catalog.rs` | 21:05:03 | `b9e3164f3ce1` |
| `src/tools/risk_scorer.rs` | 21:06:27 | `c0d20ed673b1` |
| `src/tools/subdomain.rs` | 21:05:53 | `4e1b60b1eb1a` |
| `tests/behaviour_scanners.rs` | 21:06:17 | `37064d763ca9` |
| `scripts/gen-integration-tools.py` | 21:05:25 | `e9b58fe62f5d` |
| `contracts/integration-tools.json` | 21:06:38 | `f12a0fa34532` |

> 边界：验证末尾 21:08:46/47 新增 `src/security.rs`（TOOL-06，含 4 个 `#[test]`）与 `src/tools/csv.rs`（TOOL-06）。二者**未在 `lib.rs`/`tools/mod.rs` 声明**，不参与编译/测试，属后续批次（见「边界与观察」）。本轮 PASS 针对协调者声明的 5 项修复 + 5 模块批次。

## 逐项修复复核（均为本人运行结果，非采信描述）

| # | 修复声明 | 我的验证 | 结论 |
| --- | --- | --- | --- |
| 1 | `mod.rs` 声明 `risk_scorer`/`subdomain` 并加入 registry/PORTED_MODULES；新增 `tests/behaviour_scanners.rs`（7 测试） | 读取 `tools/mod.rs:8-37` 见 5 个 `pub mod`、`registry()` 追加 risk_scorer/subdomain、`PORTED_MODULES` 5 项；`cargo run --example dump-catalog` 输出 5 模块 + 6 工具；测试实跑 7 个 scanner 用例全绿 | 已修复 |
| 2 | Open-Meteo 超时 → `"timed out"`；`MockHttpClient::with_timeout`；浮点编码 `python_float_text`；days 边界测试 | 读取 `openmeteo.rs:62-81`；`http.rs:169-171,212` 新增 Timeout；测试 `openmeteo_timeout_returns_upstream_text`、`openmeteo_encodes_integral_floats_like_python`、`openmeteo_forecast_day_boundaries` 均在 33 passed 中通过 | 已修复（与上游实测 `"timed out"` 一致） |
| 3 | `catalog.rs` 补上游路径 | 顶部现为 `Upstream: tools/src/aden_tools/tools/**` + `go_hive/.../gen_catalog.py`（`catalog.rs:3-5`） | 已修复 |
| 4 | 契约按名字去重，重复入 `excluded`；统计 910/915/5 | 实测 `statistics={modules:110, actions:910, files:120, entries:915, excluded:5}`；`tools` 数组 910 条、0 重名；`excluded` = `csv_sql` + `terminal_pty_{open,run,close}` + `browser_select`；pty 保留的是有参数的**真实定义**而非工厂桩 | 已修复 |
| 5 | STATUS §7 数字更新 | 实测与其一致：110 模块 / 910 唯一 action（915 定义）/ 120 文件 / 5 排除；`6/910 (5/110)`；33 passed（14+8+7+4）、0 ignored | 已修复 |
| 6 | Reqwest 不跟随重定向；回归 REG-051–056 | 读取 `http.rs:67-69` `redirect(Policy::none())`；`regressions.md` 存在 REG-051–056 | 已记录 |
| — | 请求 `check-contracts.sh` | 实跑 `bash scripts/check-contracts.sh` → exit 0，`contracts: PASS`（openapi 181/226、cli-surface、traceability 536/536、integration-tools PASS） | 通过 |

## 第二轮判据结果

| 判据 | 结果 | 证据（命令 / 输出摘要） |
| --- | --- | --- |
| V1 构建与 lint | PASS | `cd rust && cargo fmt --all --check` → exit 0；`cargo clippy -p hive-integrations --all-targets -- -D warnings` → exit 0（`Finished dev profile`） |
| V2 测试 | PASS | `cargo test -p hive-integrations` → exit 0：**14**（lib，time 5 + wikipedia 1 + risk_scorer 6 + subdomain 2）+ **8**（behaviour）+ **7**（behaviour_scanners）+ **4**（contract）= **33 passed，0 failed，0 ignored**，<1s |
| V3 无桩 | PASS | `grep -rn "todo!\|unimplemented!" src` → 无匹配（exit 1） |
| V4 无 unsafe | PASS | `grep -rn "unsafe" src` → 仅 `lib.rs:20 #![forbid(unsafe_code)]` |
| V5 追踪标注 | PASS | 逐个检查 12 个 src `.rs`：均有 `Trace: TOOL-*` 且含 `tools/src/aden_tools/...` 上游路径（含 `catalog.rs`、`security.rs`、`tools/csv.rs`） |
| V6 行为对等 | PASS（含 REG-056 记录性差异） | 5 个已接入模块对上游逐值比对通过；Open-Meteo 超时现为 `"timed out"` 并有测试；浮点编码 `52.0` 有测试；days 1/16 通过、0/17 拒绝有测试；详见下节。JSON 解码错误后缀与畸形时区 `ValueError` 为已登记差异（REG-056，ADR-003 不把库消息当字节契约） |
| V7 契约门禁 | PASS | `gen-integration-tools.py --check` → exit 0（`up to date`）；`check-tool-coverage.py` → exit 0（`6/910 actions (5/110 modules ported)` + `PASS`）；`bash scripts/check-contracts.sh` → exit 0（`contracts: PASS`）。双向性仍由 `tests/contract.rs:43-50`（Rust 多出即 panic）与 `:108-120`（已移植模块缺失即失败）保证，4 个 contract 用例通过 |
| V8 治理文档 | PASS（一处措辞） | `STATUS.md` §7 数字与实测一致（910/915/5、6/910、5 模块、33 passed）；ADR-018（`chrono-tz = "0.10"`）与 ADR-019（契约生成 + 显式注册表 + 注入传输）存在且与实现相符；`TIME_POLICY.json` G5 `in_progress` 一致。小瑕疵：`MAP.md` P2 TOOL-03 仍标 `todo`，而该批已移植其中 5 个模块（状态粒度问题，不影响数字判据） |
| V9 测试质量 | PASS | 无 `assert!(true)`、无 `#[ignore]`；断言具体 `Value`。`grep is_ok()` 仅命中 `tools/csv.rs:398` 实现中的 `Result::is_ok()`（非测试断言，且该文件未接线）。新增 scanner 测试均断言完整字典/关键值 |

## 第二轮抽检的行为对照（上游 Python 实测 vs Rust）

用桩 `fastmcp` + 猴子补丁 `httpx` 直接执行上游函数（进程内、不联网），与 Rust 测试断言逐值比对：

| 上游实测输出 | Rust | 测试 | 结论 |
| --- | --- | --- | --- |
| `get_current_time("Mars/Olympus_Mons")` → `{"error":"Invalid timezone: Mars/Olympus_Mons"}`；UTC `isoformat` `+00:00`、微秒保留 | `time.rs` | `invalid_timezone_returns_upstream_error` 等 5 例 | 一致 |
| Wikipedia 成功投影 + HTML 剥离；503/网络/空 query 错误字典；`limit` 上限 10、UA、10s | `wikipedia.rs` | 4 例（整字典 `assert_eq`） | 一致 |
| Open-Meteo current 成功/缺失/500/网络；forecast 投影 + `[]`；`days=17` 拒绝 | `openmeteo.rs` | 4 例 | 一致 |
| Open-Meteo 超时（本地回环实测 `str(ReadTimeout)="timed out"`）→ `{"error":"timed out"}` | `openmeteo.rs:69` | `openmeteo_timeout_returns_upstream_text` | **已修复一致** |
| `latitude=52.0` → httpx `"52.0"`；`current_weather=True → "true"` | `python_float_text` + 固定 `"true"` | `openmeteo_encodes_integral_floats_like_python` | 一致 |
| `subdomain_enumerate("https://example.com/")` → `total_found=4`、`["api.example.com","dev.example.com","example.com","www.example.com"]`、interesting=[api,dev]、`grade_input.no_dev_staging_exposed=false` | `subdomain.rs` | `subdomain_enumerate_filters_sorts_and_flags_interesting`（整字典） | 一致（本人执行上游逐值吻合） |
| subdomain 500/超时/网络 → `crt.sh returned HTTP 500` / `crt.sh request timed out (try again later)` / `CT log query failed: dns failure` | `subdomain.rs:165-181` | `subdomain_enumerate_error_paths_match_upstream` | 一致 |
| subdomain `max_results=2` → 截断 `[a,b]` | `subdomain.rs:211-216` | `subdomain_enumerate_truncates_to_max_results` | 一致 |
| `risk_score(ssl,headers,subdomains)` → `overall_score=85`、`overall_grade=B`、ssl=100、headers=60、dns skipped、`top_risks` 两条（HSTS/CSP） | `risk_scorer.rs` | `risk_score_pipeline_from_scan_outputs` | 一致（本人执行上游逐值吻合） |

记录性差异（REG-056，非本轮阻断）：响应非法 JSON 时 `Search failed:`/`CT log query failed:` 后缀为 serde 消息而非 Python `json.JSONDecodeError` 消息；`ZoneInfo("")`/相对/绝对路径上游抛 `ValueError` 未被捕获，Rust 返回 `{"error":"Invalid timezone: …"}`。均按 ADR-003「日志/异常文本非字节契约，错误信封字段是契约」登记。

## 边界与观察

- **TOOL-06 后续批次（未接线）**：`src/security.rs`（4 个 `#[test]`）与 `src/tools/csv.rs` 在验证末尾 21:08:46/47 新增，`lib.rs`/`tools/mod.rs` 均未声明，未编译/未测试，且 `Cargo.toml` 尚无 `csv` 依赖。它们不属于协调者本轮声明的 5 项修复/5 模块批次，故不计入本轮 PASS；若将其纳入本次交付，则须先接线（含依赖）后再验收，否则按第一轮 REG-052 同类问题判 FAIL。
- **`browser_select` 去重歧义**：上游 `interact.py`（`values: str`）与 `interactions.py`（`values: array`）均定义同名工具；生成器按排序保留 `interact.py` 版本并记录另一条为 excluded。该工具不在本批 5 模块内，属记录性歧义。
- **MAP P2 TOOL-03 状态**：仍为 `todo`，与「已移植其中 5 个模块」的 STATUS 描述存在粒度不一致；建议改为 `in_progress`。

## 剩余问题

1. 无阻断本轮 5 模块批次的问题。
2. 记录性：REG-056（JSON 解码文本、畸形时区异常语义）；`browser_select` 去重歧义；MAP P2 TOOL-03 状态粒度；TOOL-06 的 `security.rs`/`csv.rs` 未接线（后续批次）。

## 复跑命令

```sh
cd /Users/mac/hive/hive_rust

# V1 / V2
cd rust && cargo fmt --all --check \
  && cargo clippy -p hive-integrations --all-targets -- -D warnings \
  && cargo test -p hive-integrations && cd ..

# V3 / V4 / V5
grep -rn "todo!\|unimplemented!" rust/crates/hive-integrations/src
grep -rn "unsafe" rust/crates/hive-integrations/src
for f in $(find rust/crates/hive-integrations/src -name '*.rs'); do
  head -8 "$f" | grep -q "Trace:" && head -8 "$f" | grep -q "tools/src/" || echo "missing trace/upstream: $f"
done

# V7 全套门禁
uv run --no-project python scripts/gen-integration-tools.py --check
uv run --no-project python scripts/check-tool-coverage.py
bash scripts/check-contracts.sh

# 契约去重/统计核对
python3 - <<'PY'
import json, collections
c=json.load(open('contracts/integration-tools.json'))
names=collections.Counter(t['name'] for t in c['tools'])
print('stats', c['statistics'], 'unique', len(names), 'dups', {k:v for k,v in names.items() if v>1})
print('excluded', [(e['module'], e['name']) for e in c['excluded']])
PY

# 接线检查（当前 5 模块；security/csv 未接线为该批次后续项）
cd rust && cargo run -q -p hive-integrations --example dump-catalog \
  | python3 -c "import sys,json; d=json.load(sys.stdin); print(d['ported_modules']); print([t['name'] for t in d['tools']])"
```

---

# 第三轮（Verdict: FAIL）— CSV 批次（TOOL-06）

## 快照

**2026-11-30 21:15:44**，`HEAD = dc9181b`（working tree），单独复验 CSV 批次（`security.rs` + `tools/csv.rs` + `tests/behaviour_csv.rs`）。关键文件：

| 文件 | mtime | sha256（前 12） |
| --- | --- | --- |
| `src/security.rs` | 21:11:41 | `1d51eef0f6dd` |
| `src/tools/csv.rs` | 21:11:58 | `bec3d600c840` |
| `src/tools/mod.rs` | 21:10:30 | `0a69d3d9b426` |
| `src/lib.rs` | 21:10:27 | `7c07dd91fcf8` |
| `Cargo.toml` | 21:10:27 | `444c9936dff1` |
| `tests/behaviour_csv.rs` | 21:11:41 | `1b9a576ecfd6` |

> 边界：验证期间 21:14:00/15 又新增 `src/tools/docker_hub.rs`、`src/tools/http_headers.rs`，`tools/mod.rs`（21:10:30）未声明，属后续批次，不计入本轮 CSV 判定（见「缺陷与缺口」第 5 条）。

## 预期 vs 实测

| 项 | 预期 | 实测 |
| --- | --- | --- |
| `cargo test -p hive-integrations` | 42 passed | **42 passed**（18 单元 + 8 行为 + 7 扫描 + 5 CSV + 4 契约），0 failed、0 ignored |
| `check-tool-coverage.py` | `10/910 actions (6/110 modules)` | `10/910 actions (6/110 modules ported)`，PASS |
| 覆盖率模块 | 6 | time/wikipedia/openmeteo/risk_scorer/subdomain/csv |

## 逐项检查（协调者指定项）

| 检查项 | 结果 | 证据 |
| --- | --- | --- |
| 字段名/类型/默认值/顺序 | PASS | 契约实测：`csv_read(path:string req, limit:integer opt=null, offset:integer opt=0)`、`csv_write(path,columns[],rows[])`、`csv_append(path,rows[])`、`csv_info(path)`；`csv_sql` 在 `excluded`（DuckDB）。`tests/contract.rs` 4 例通过 |
| 存在性先于扩展名 | PASS | 上游实测 `missing.txt` → `File not found: …missing.txt`；存在但非 csv → `File must have .csv extension`；Rust `csv.rs:157-161` 顺序一致，`path_policy_and_validation_errors` 断言 |
| DictReader 缺失列（`Bob,` → `""`） | PASS | 上游执行 READ 得到 `{"name":"Bob","age":""}`；Rust `behaviour_csv::write_read_info_round_trip` 断言 `"age": ""` |
| DictWriter 缺失列（`""`）/ 多余列过滤 | PASS | 上游 `csv_write({"name":"Bob"})` 写 `Bob,`；`csv_append({"name":"Cy","age":25,"extra":"ignored"})` 后上游 READ_ALL 为 `{"age":"25","name":"Cy"}`（extra 丢弃）。Rust 探针（直接调用 crate）READ_ALL 同为 `{"age":"25","name":"Cy"}` |
| allowed roots / `~` / `.`/`..` / 拒绝文本 | PASS | `security.rs` allowed roots=`~/.hive`、`~/aden/hive/exports`；`expands_home_prefixes`、`normalises_dot_segments`、`rejects_empty_and_outside_paths` 通过；拒绝文本与上游逐字一致（`Access denied: '…' is outside allowed directories. Use absolute paths under ~/.hive/ or exports/.`、`Path cannot be empty.`） |
| 符号链接 | **FAIL** | 基本逃逸：`~/.hive/<dir>/link -> /etc`，`resolve_safe_path(link/passwd)` → Err（与上游一致）。**symlink + `..`**：`link/../x.csv`，Rust 先做词法 `..` 归一后返回 `Ok(~/.hive/<dir>/x.csv)`；上游 `os.path.realpath` → `/private/x.csv` 并抛 `ValueError: Access denied`。两者不一致（Rust 结果仍在允许根内，非越权逃逸，但路径语义不同），且无测试覆盖 symlink |
| append 非截断（REG-057） | PASS | `behaviour_csv::append_and_paging` 断言追加后 `total_rows=3` 且原行仍在；Rust 探针 READ_ALL 为 Ada/Bob/Cy 三行；`write_rows(append=true)` 用 `OpenOptions::append(true)` |

## 第三轮判据结果

| 判据 | 结果 | 证据 |
| --- | --- | --- |
| V1 构建与 lint | PASS | `cargo fmt --all --check` exit 0；`cargo clippy -p hive-integrations --all-targets -- -D warnings` exit 0 |
| V2 测试 | PASS | 42 passed（见上），<1s |
| V3 无桩 | PASS | `grep -rn "todo!\|unimplemented!" src` → 无匹配（exit 1） |
| V4 无 unsafe | PASS | 仅 `lib.rs:20 #![forbid(unsafe_code)]` |
| V5 追踪标注 | PASS | 全部 src `.rs`（含 security/csv）均有 `Trace: TOOL-*` + `tools/src/aden_tools/...` 上游路径 |
| V6 行为对等 | **FAIL** | 明确列出的字段/默认值/错误文本/顺序/DictReader/DictWriter/多余列/append 全部一致；但**写文件行终止符**与**symlink + `..` 路径解析**与上游不一致（见缺陷 1、2），且 symlink 无测试 |
| V7 契约门禁 | PASS | `gen --check` exit 0（up to date）；`check-tool-coverage.py` exit 0（`10/910 (6/110)` PASS）；`bash scripts/check-contracts.sh` exit 0（`contracts: PASS`，openapi 181/226、traceability 536/536）；csv 4 action 参数与契约一致、`csv_sql` excluded |
| V8 治理文档 | PASS（含 1 处措辞） | `STATUS.md` §7 与实测一致：42 passed、`10/910 (6/110)`、csv_tool 4（csv_sql 排除）；`MAP.md` TOOL-06 已改 `in_progress`；ADR-020 存在。措辞瑕疵：ADR-020/Cargo 写“固定 `csv = "1.3"`”，实际 `Cargo.lock` 解析为 **csv 1.4.0**（`"1.3"` 是 caret 范围） |
| V9 测试质量 | PASS（带缺口） | CSV 5 个测试断言完整字典/具体值；无 `assert!(true)`/`#[ignore]`；无仅 `is_ok()`。缺口：symlink 路径策略未测 |

## 第三轮行为对照（本人执行上游 Python + 直接调用 crate 探针）

| 行为 | 上游实测 | Rust 实测 | 结论 |
| --- | --- | --- | --- |
| `csv_write` 返回/文件内容 | `{success,path,columns,column_count,rows_written}`；文件字节 `b'name,age\r\nAda,36\r\nBob,\r\n'` | 返回字典一致；文件字节 `…10…`（仅 `\n`，无 `\r`） | 返回一致，**文件字节不一致（CRLF vs LF）** |
| `csv_read` 缺失列 | `{"name":"Bob","age":""}` | 相同 | 一致 |
| `csv_append` + 多余列 | `total_rows=3`，Cy 行无 extra | `total_rows=3`，Cy 行无 extra | 一致 |
| `csv_info` | columns/column_count/total_rows/file_size | 相同字段；file_size 随 LF 文件略小 | 字段一致，**size 受行终止符影响** |
| 错误顺序（存在性先于扩展名） | 缺失+非 csv → `File not found`；存在+非 csv → `File must have .csv extension` | 相同 | 一致 |
| 路径拒绝文本 / 空串 | `Access denied: …` / `Path cannot be empty.` | 逐字一致 | 一致 |
| 基本 symlink 逃逸 | 抛 `ValueError` | `Err(Access denied…)` | 一致 |
| symlink + `..` | `realpath=/private/x.csv` → 抛 `ValueError` | `Ok(~/.hive/<dir>/x.csv)` | **不一致** |
| 未闭合引号 CSV | 解析为 `{"a":"unclosed\n","b":null}`（不报错） | 相同 | 一致 |
| append 非截断 | 追加后三行 | 追加后三行 | 一致 |

## 缺陷与缺口

1. **阻断（V6）：写/追加的 CSV 行终止符不一致。** 上游 `csv.writer` 默认 `lineterminator="\r\n"`（实测 `b'…\r\n…'`）；Rust `csv::WriterBuilder::new()` 默认 `\n`（探针实测字节仅 `10`，无 `13`）。影响落盘字节与 `csv_info.file_size_bytes`。建议 `WriterBuilder::new().terminator(csv::Terminator::CRLF)`（或在 ADR/REG 中显式登记为例外）。
2. **阻断（V6）：symlink + `..` 的路径解析与上游不同。** Rust 在 `security::realpath` 中先词法消解 `..` 再 `canonicalize`，上游 `os.path.realpath` 先解析符号链接再处理 `..`。实测 `~/.hive/<dir>/link/../x.csv`（`link -> /etc`）：上游拒绝（解析到 `/private/x.csv`），Rust 接受（解析到 `~/.hive/<dir>/x.csv`）。Rust 结果仍在允许根内（非越权），但与原策略语义不一致；需按 `os.path.realpath` 语义解析符号链接后再消解 `..`，并补测试。
3. **覆盖缺口：** 指定检查项“符号链接”没有任何测试；现有安全单测只覆盖 `/etc/passwd`、`/tmp/outside.csv` 等直路径。
4. **文档（轻微）：** ADR-020 与 Cargo 申报“固定 `csv = "1.3"`”，但 `Cargo.lock` 解析为 `csv 1.4.0`（`"1.3"` 为 caret 范围）。若需“固定”，应写 `~1.3`/`=1.3` 或修正 ADR 措辞。
5. **边界（后续批次）：** 21:14 新增 `docker_hub.rs`、`http_headers.rs`，`tools/mod.rs` 未声明（不参与编译/测试），不在本轮 CSV 范围；接线后需另轮验收。

其余本轮指定项（返回字段/类型/默认值、错误文本与顺序、DictReader `Bob,→""`、DictWriter 缺失列 `""`、多余列过滤、allowed roots/`~`/`.`/`..`、append 非截断 REG-057）均以运行证据确认与上游一致。

## 复跑命令

```sh
cd /Users/mac/hive/hive_rust

# V1 / V2
cd rust && cargo fmt --all --check \
  && cargo clippy -p hive-integrations --all-targets -- -D warnings \
  && cargo test -p hive-integrations && cd ..

# V3 / V4 / V5
grep -rn "todo!\|unimplemented!" rust/crates/hive-integrations/src
grep -rn "unsafe" rust/crates/hive-integrations/src
for f in $(find rust/crates/hive-integrations/src -name '*.rs'); do
  head -8 "$f" | grep -q "Trace:" && head -8 "$f" | grep -q "tools/src/" || echo "missing: $f"
done

# V7
uv run --no-project python scripts/gen-integration-tools.py --check
uv run --no-project python scripts/check-tool-coverage.py
bash scripts/check-contracts.sh

# 行终止符对照：上游 CRLF vs Rust LF（探针，仓库外）
# 上游：csv.writer 默认 \r\n；Rust：csv::WriterBuilder::new() 默认 \n（见 csv-1.4.0 writer.rs:295）
# symlink+.. 对照：
#   上游 os.path.realpath("~/.hive/<dir>/link/../x.csv") -> 根外 -> ValueError
#   Rust security::resolve_safe_path 同路径 -> Ok(~/.hive/<dir>/x.csv)
```

---

# 第四轮（Verdict: FAIL）— R3 修复复核 + Docker Hub / HTTP Headers 批次

## 快照

**2026-11-30 21:20:31**，`HEAD = dc9181b`（working tree）。关键文件：

| 文件 | mtime | sha256（前 12） |
| --- | --- | --- |
| `src/http.rs` | 21:18:43 | `08a2fda472b3` |
| `src/security.rs` | 21:19:42 | `cdc2f16da175` |
| `src/tools/csv.rs` | 21:17:24 | `57b0514bb858` |
| `src/tools/docker_hub.rs` | 21:19:10 | `606113e2e24f` |
| `src/tools/http_headers.rs` | 21:14:15 | `8a1af1f8ca4f` |
| `src/tools/mod.rs` | 21:18:14 | `3a1c2d2a0b2c` |
| `tests/behaviour_http.rs` | 21:19:19 | `53087dd4c5aa` |
| `tests/behaviour_csv.rs` | 21:17:35 | `55b7125088eb` |
| `Cargo.toml` | 21:17:24 | `35f025578565` |

## 预期 vs 实测

| 项 | 预期 | 实测 |
| --- | --- | --- |
| `cargo test -p hive-integrations` | 57 passed | **57 passed**（19 单元 + 8 行为 + 7 扫描 + 5 CSV + 14 HTTP + 4 契约），0 failed、0 ignored |
| `check-tool-coverage.py` | `18/910 actions (8/110 modules)` | `18/910 actions (8/110 modules ported)`，PASS |
| 接线 | docker/http 已接入 | `tools/mod.rs:8-32` + `PORTED_MODULES` 8 项；21:14 的孤儿文件已接线，无孤儿 |

## R3 两项修复复核（运行验证，非采信描述）

| 修复 | 验证 | 结论 |
| --- | --- | --- |
| CSV CRLF | `csv.rs:258` `.terminator(csv::Terminator::CRLF)`；定向运行 `cargo test -p hive-integrations --test behaviour_csv write_read_info_round_trip -- --exact` → `1 passed`；该测试断言 `bytes == b"name,age\r\nAda,36\r\nBob,\r\n"` | **已生效** |
| symlink + `..` | `security.rs::realpath` 改为逐组件 `canonicalize` 后再处理 `..`；定向运行 `cargo test -p hive-integrations --lib symlink` → `security::tests::symlink_then_parent_uses_realpath_semantics ... ok`（1 passed）；5 个 security 测试全过 | **已生效** |
| `csv` 精确固定 | `Cargo.toml` `csv = "=1.4.0"`；`Cargo.lock` csv 1.4.0；REG-061 | 已生效（ADR 标题仍写“固定 1.3”，见缺陷 4） |

## 逐项检查（协调者指定项）

| 检查项 | 结果 | 证据 |
| --- | --- | --- |
| Docker Hub 7 action 的字段/默认值 | PASS | 契约实测 7 条 action，参数名/类型/必填/默认值与上游签名一致；`tests/contract.rs` 通过。逐一执行上游：search/list_repos/list_tags/get_repo/get_tag_detail/delete_tag/list_webhooks 的投影字段与 Rust 断言一致 |
| 凭据 `docker_hub`→`DOCKER_HUB_TOKEN` | PASS | `docker_hub.rs:31-35`：credential adapter `docker_hub`，回退 env `DOCKER_HUB_TOKEN`；无 token → 上游 `{"error":"DOCKER_HUB_TOKEN not set","help":…}`（测试 `docker_hub_requires_a_token`） |
| 30 s 超时 / max_results 1..=100 | PASS | `docker_hub.rs:29,132` `Duration::from_secs(30)`、`clamp(1,100)`；测试断言 `page_size=100`、`Duration::from_secs(30)` |
| 401/404/其它/超时错误字典 | **部分 FAIL** | 401/404/其它（有体）/超时 均与上游逐字一致（本人执行上游确认）；**4xx/5xx 且空响应体**的 DELETE 与上游不一致（缺陷 1） |
| webhooks `created_date→created_at`、`hook_urls` | PASS | 上游执行与 Rust 测试一致：`created_at` 取 `created_date`，`hook_urls` 为 hook_url 列表 |
| `full_description` 2000 截断 | PASS | 上游 2500 字 → 2003（2000+`...`）；Rust 测试断言 `chars().count()==2003` |
| `delete_tag` 成功返回 | PASS（204/空体） | 上游 204 → `{"repository","tag","status":"deleted"}`；Rust 测试 `docker_hub_delete_tag_maps_204_and_404` 与探针一致 |
| HTTP Headers 表/present/missing/leaky/deprecated | PASS | 上游执行输出与 Rust `http_headers_scan_reports_present_missing_and_leaky` 逐值一致：present `[CSP, X-Frame-Options, X-XSS-Protection (deprecated)]`、missing 4 条（HSTS/XCTO/Referrer/Permissions，顺序一致）、leaky `[Server]`、`grade_input` 一致 |
| 大小写不敏感 | PASS | 上游 lowercase 头名执行 `CSP present/Server leaky`；Rust `eq_ignore_ascii_case` |
| HTTP 错误文本 | 部分 PASS | ConnectError → `Connection failed: …`、超时 → `Request to {url} timed out` 均一致；上游的通用 `Request failed: …` 分支在 Rust 中无对应（缺陷 2） |
| `follow_redirects` 默认 true / 15 s | PASS | 契约 default=true；测试断言请求记录 `follow_redirects=true`、`Duration::from_secs(15)` |

## 第四轮判据结果

| 判据 | 结果 | 证据 |
| --- | --- | --- |
| V1 构建与 lint | PASS | `cargo fmt --all --check` exit 0；`cargo clippy -p hive-integrations --all-targets -- -D warnings` exit 0 |
| V2 测试 | PASS | 57 passed（见上），<1s；测试函数总数 57，全部执行 |
| V3 无桩 | PASS | 无 `todo!`/`unimplemented!`（grep exit 1） |
| V4 无 unsafe | PASS | 仅 `lib.rs:20 #![forbid(unsafe_code)]` |
| V5 追踪标注 | PASS | 14 个 src `.rs` 均有 `Trace: TOOL-*` + `tools/src/aden_tools/...` 路径 |
| V6 行为对等 | **FAIL** | Docker/HTTP 主路径逐值一致；但 `delete_tag` 空体 4xx/5xx 语义与上游不同（缺陷 1），HTTP 通用传输错误文本分支缺失（缺陷 2） |
| V7 契约门禁 | PASS | `gen --check` exit 0；`check-tool-coverage.py` → `18/910 (8/110)` PASS；`check-contracts.sh` → `contracts: PASS`；契约 18 条 action 参数与 Rust 一致 |
| V8 治理文档 | PASS（含 2 处轻微） | `STATUS.md` §7 与实测完全一致（57 passed、`18/910 (8/110)`、8 模块、逐工具计数）；MAP TOOL-03/TOOL-06 已更新；ADR-020 正文已改 `=1.4.0`。轻微：ADR-020 标题仍写“固定 1.3”；`docker_hub.rs` 头注释写“6 actions”实为 7 |
| V9 测试质量 | PASS | 57 个测试断言具体字典/值；无 `assert!(true)`/`#[ignore]`；Docker/HTTP 测试断言请求方法、query、headers、timeout、完整返回字典 |

## 第四轮行为对照（本人执行上游 + 直接调用 crate）

| 行为 | 上游实测 | Rust 实测/断言 | 结论 |
| --- | --- | --- | --- |
| docker_hub_search 投影 + 401/404/500(有体)/超时/网络 | 与 Rust 测试一致 | 一致；`page_size` 上限 100 | 一致 |
| list_repos / list_tags / get_tag_detail | 投影字段一致 | 一致 | 一致 |
| get_repo 长描述 | 2003 字符（2000+`...`） | 2003 | 一致 |
| list_webhooks | `created_at`←`created_date`，`hook_urls` 列表 | 一致 | 一致 |
| **delete_tag 500 空体** | `{"repository","tag","status":"deleted"}`（`not resp.content` 先于 `>=400`） | `{"error":"Docker Hub API error 500: "}`（探针实测） | **不一致** |
| delete_tag 204 / 404 / 500 有体 | deleted / Not found / error | 一致 | 一致 |
| http_headers_scan 正常扫描 | present/missing/leaky/deprecated/grade_input | 一致 | 一致 |
| http_headers_scan ConnectError / 超时 | `Connection failed: …` / `Request to {url} timed out` | 一致 | 一致 |
| http_headers_scan 其它异常 | `Request failed: {e}` | 非超时统一 `Connection failed: {e}` | **不一致（边角）** |

## 缺陷与缺口

1. **阻断（V6）：Docker Hub `delete_tag` 在 4xx/5xx 且响应体为空时与上游相反。** 上游 `_delete` 的判断顺序是 `204 or not resp.content → {"status":"deleted"}` 先于 `status>=400 → error`，故 500 空体返回 deleted；Rust `delete_json`（`docker_hub.rs:92-101`）先判 `status>=400` 返回 error。本人探针实测 Rust：`{"error":"Docker Hub API error 500: "}`，上游 harness：`{"repository","tag","status":"deleted"}`。建议按上游顺序调整（空体先于状态码）或在 REG 中登记为有意偏离。
2. **边角（V6）：HTTP Headers 通用传输错误文本分支缺失。** 上游 `except Exception` → `Request failed: {e}`；Rust `HttpError` 只有 `Timeout`/`Network`，所有非超时传输错误经工具映射为 `Connection failed: {e}`。上游 harness 实测 `Request failed: weird`。仅在 `httpx.ConnectError` 之外的非超时异常（如重定向过多、无效 URL）时触发；建议区分 `is_connect()` 并补分支，或登记为已知差异。
3. **轻微文档：** `docker_hub.rs:5` 头注释写“(6 actions…)”，实际上游/Rust 均为 **7** 个 action。
4. **轻微文档：** ADR-020 标题仍为“新依赖 `csv`（固定 1.3）”，正文/Cargo 已为 `=1.4.0`；REG-061 称“ADR 同步”，标题未同步。
5. **边角（未测）：** `follow_redirects=true` 时 Rust `limited(10)`，httpx `Client` 默认 `max_redirects=20`；11–20 跳的链会不同。未纳入本轮测试。
6. **记录性（REG-056 类）：** Docker 200 响应 JSON 解析失败时 Rust 用 serde 文本、Python 用 json 文本（错误信封结构一致）。

其余本轮指定项（7 个 Docker action 的投影/默认值/错误字典（有体）/超时、webhooks 字段映射、2000 截断、delete_tag 204 成功、HTTP 头表/present/missing/leaky/deprecated/grade_input/大小写/超时/ConnectError）均以运行证据确认与上游一致；R3 的 CRLF 与 symlink+`..` 两项已由定向测试确认修复。

## 复跑命令

```sh
cd /Users/mac/hive/hive_rust

cd rust && cargo fmt --all --check \
  && cargo clippy -p hive-integrations --all-targets -- -D warnings \
  && cargo test -p hive-integrations && cd ..

# R3 定向
cd rust && cargo test -p hive-integrations --test behaviour_csv write_read_info_round_trip -- --exact \
  && cargo test -p hive-integrations --lib symlink && cd ..

# V7
uv run --no-project python scripts/gen-integration-tools.py --check
uv run --no-project python scripts/check-tool-coverage.py
bash scripts/check-contracts.sh

# 缺陷 1 对照：上游 delete 空体先于状态码判断（见 docker_hub_tool.py:59-62）
#   上游 500 空体 -> {"status":"deleted"}；Rust 探针 -> {"error":"Docker Hub API error 500: "}
```

---

# 第五轮（Verdict: FAIL）— R4 六项复核

## 快照

**2026-11-30 21:25:41**，`HEAD = dc9181b`（working tree）。来源文件 sha256（前 12）：

| 文件 | mtime | sha256（前 12） |
| --- | --- | --- |
| `src/http.rs` | 21:24:55 | `cc8736160066` |
| `src/tools/docker_hub.rs` | 21:24:55 | `1e82b8b0e9cd` |
| `src/tools/http_headers.rs` | 21:24:55 | `4a923332d1be` |
| `src/tools/wikipedia.rs` | 21:24:55 | `67a2d246540c` |
| `src/tools/openmeteo.rs` | 21:24:55 | `78d7985c311b` |
| `src/tools/subdomain.rs` | 21:24:55 | `13bc8530770c` |
| `tests/behaviour_http.rs` | 21:25:10 | `8919b352aacb` |
| `DECISIONS.md`（ADR-020 标题） | — | 已改为“精确固定 =1.4.0” |

## 预期 vs 实测

| 项 | 预期 | 实测 |
| --- | --- | --- |
| `cargo test -p hive-integrations` | 57 passed | **57 passed**（19 + 8 + 7 + 5 + 14 + 4），0 failed、0 ignored |
| `check-tool-coverage.py` | `18/910 (8/110)` | `18/910 actions (8/110 modules ported)`，PASS |
| 门禁 | 全绿 | fmt exit 0、clippy exit 0、gen `--check` exit 0、`check-contracts.sh` `contracts: PASS` |

## R4 六项复核（运行实证）

| # | 修复声明 | 我的验证 | 结论 |
| --- | --- | --- | --- |
| 1 | delete_tag 判定顺序按上游（204/空体先于 >=400） | 代码 `docker_hub.rs:92-104` 顺序为 `401→404→204→body empty→>=400→parse`；**本人探针五种状态**与**上游 harness 五种状态**逐值一致：204 空→deleted、500 空→deleted、500 有体→error、404→Not found、403 空→deleted | 行为**已修复**；但**声称的 500 空体/有体测试不存在**（见缺陷 1） |
| 2 | `HttpError::Other` + 各工具映射 | `http.rs:88-98,250-256`：`is_timeout→Timeout`、`is_connect→Network`、其它→`Other`；`http_headers` Other→`Request failed`，`wikipedia` Network\|Other→`Network error`，`openmeteo` Network\|Other→`str(e)`，`subdomain`→`CT log query failed`，`docker_hub`→`Docker Hub request failed`；`with_other_error_for` 存在；`http_headers_scan_error_paths_match_upstream` 覆盖 Connect/Timeout/Other 三类（`Request failed: weird` 断言通过） | 已修复（wikipedia 的 Other 为近似映射，见缺陷 2） |
| 3 | `docker_hub.rs` 头注释 7 actions | `docker_hub.rs:5` 现为 “(7 actions…)” | 已修复 |
| 4 | ADR-020 标题同步 | 标题现为“新依赖 `csv`（精确固定 =1.4.0）”，正文与 `Cargo.toml` `=1.4.0`、`Cargo.lock` 1.4.0 一致 | 已修复 |
| 5 | 重定向上限 20 | `http.rs:229` `Policy::limited(20)`；`inspect.signature(httpx.Client)` 实测 `max_redirects` 默认 **20** | 已修复 |
| 6 | Docker 200 JSON 解析失败归入 REG-056 | REG-056 为通用条款（“畸形 JSON 响应的错误文本 serde 与 Python json 不同”），未点名 docker；可覆盖，但未显式补记 | 记录性（可接受，建议补注） |

## 第五轮判据结果

| 判据 | 结果 | 证据 |
| --- | --- | --- |
| V1 构建与 lint | PASS | fmt exit 0；clippy exit 0 |
| V2 测试 | PASS | 57 passed（19+8+7+5+14+4），0 ignored |
| V3 无桩 | PASS | 无 `todo!`/`unimplemented!` |
| V4 无 unsafe | PASS | 仅 `#![forbid(unsafe_code)]` |
| V5 追踪标注 | PASS | 14 个 src `.rs` 全部有 `Trace` + `tools/src/...` 上游路径 |
| V6 行为对等 | PASS | delete_tag 五状态、http_headers 三类错误、redirect 上限均运行验证与上游一致；各模块 Other 映射结构正确 |
| V7 契约门禁 | PASS | `gen --check`/`check-tool-coverage.py`/`check-contracts.sh` 均 exit 0；`18/910 (8/110)` |
| V8 治理文档 | **FAIL** | `STATUS.md` §7 数字与实测一致；ADR-020 已同步；但 **REG-063 写“测试覆盖 500 空体（deleted）与 500 有体（error）”，实际测试不存在**（见缺陷 1） |
| V9 测试质量 | **FAIL** | 声称新增的 `delete_tag` 500 空体/有体回归测试缺失；测试总数仍为 57（若已加应为 58/59），delete 测试仅覆盖 204/404 |

## 第五轮行为对照（delete_tag，本人探针 + 上游 harness）

| 状态 | 上游实测 | Rust 探针实测 | 结论 |
| --- | --- | --- | --- |
| 204 空体 | `{"repository","tag","status":"deleted"}` | 相同 | 一致 |
| 500 空体 | `{"repository","tag","status":"deleted"}` | 相同 | 一致（本轮修复点） |
| 500 有体 `boom` | `{"error":"Docker Hub API error 500: boom"}` | 相同 | 一致 |
| 404 空体 | `{"error":"Not found"}` | 相同 | 一致 |
| 403 空体 | `{"repository","tag","status":"deleted"}` | 相同 | 一致 |

http_headers 三类错误：Network(ConnectError)→`Connection failed: boom`、Timeout→`Request to https://example.com timed out`、Other→`Request failed: weird`，均与上游分支一致（测试断言通过）。

## 缺陷与缺口

1. **阻断（V8/V9）：声称的 `delete_tag` 500 空体/有体回归测试并不存在。** `tests/behaviour_http.rs:290` 的 `docker_hub_delete_tag_maps_204_and_404` 只注册了 `Delete` 的 **204** 与 **404** 两个响应；全仓库 `HttpMethod::Delete` 的 mock 注册仅有这两处，`behaviour_http.rs` 内没有 delete 的 500 用例。测试总数仍为 57（新增两项应为 58/59），与消息中“测试覆盖 500 空体（返回 deleted）与 500 有体（error）”及 REG-063 的记述矛盾。行为本身经本人探针确认正确，但缺少回归保护且 REG-063 记述失实。需补：`DELETE 500 "" → {"status":"deleted"…}`、`DELETE 500 "boom" → {"error":"Docker Hub API error 500: boom"}` 两个断言（并更正 REG-063）。
2. **记录性（轻微）：wikipedia 的 `Other` 映射为 `Network error`。** 上游为 `TimeoutException → Request timed out`、`RequestError → Network error`、`Exception → Search failed`。Rust `Other`（非 connect、非 timeout）统一映射 `Network error`；对 read 类 RequestError 正确，对非 RequestError 的通用异常应落到 `Search failed`。当前无测试覆盖，属边角近似。
3. **记录性（轻微）：REG-056 未点名 docker_hub 的 200 JSON 解析失败文本。** 通用条款可覆盖，建议在 REG-056 补一句 docker_hub 以保持可追溯。

除上述外，R4 的六项行为修复均已消除（delete 顺序、Other 分类与各模块映射、7 actions 注释、ADR 标题、limited(20)），delete_tag 五状态与上游逐值一致；http_headers 三类错误文本与上游一致；57 passed、`18/910 (8/110)`、全套门禁通过。

## 复跑命令

```sh
cd /Users/mac/hive/hive_rust

cd rust && cargo fmt --all --check \
  && cargo clippy -p hive-integrations --all-targets -- -D warnings \
  && cargo test -p hive-integrations && cd ..

uv run --no-project python scripts/gen-integration-tools.py --check
uv run --no-project python scripts/check-tool-coverage.py
bash scripts/check-contracts.sh

# 缺失测试核查（当前仅 204/404）：
grep -n "with_response_for(HttpMethod::Delete" rust/crates/hive-integrations/tests/behaviour_http.rs
```

---

# 第六轮（Verdict: FAIL）— R5 阻断修复复核

## 快照

**2026-11-30 21:29:25**，`HEAD = dc9181b`（working tree）。`tests/behaviour_http.rs` mtime 21:28:43、sha256 `5cd632355da1`；`src/tools/docker_hub.rs` 仍为 `1e82b8b0e9cd`（R5 已验代码未改）；`STATUS.md`/`regressions.md` mtime 21:28:57。

## 预期 vs 实测

| 项 | 预期 | 实测 |
| --- | --- | --- |
| `cargo test -p hive-integrations` | 58 passed（19+8+5+15+7+4） | **58 passed**（19 单元 + 8 行为 + 7 扫描 + 5 CSV + **15 HTTP** + 4 契约），0 failed、0 ignored |
| `check-tool-coverage.py` | `18/910 (8/110)` | `18/910 actions (8/110 modules ported)`，PASS |
| 门禁 | 全绿 | fmt exit 0、clippy exit 0、gen `--check` exit 0、`check-contracts.sh` `contracts: PASS` |

## R5 阻断复核

| 项 | 验证 | 结论 |
| --- | --- | --- |
| 新增 `docker_hub_delete_tag_error_status_with_empty_body_reports_deletion` | `behaviour_http.rs:326` 存在；`with_response_for(Delete, HUB_TAG, 500, "")` → 断言 `{"repository","tag","status":"deleted"}`；`500, "boom"` → 断言 `{"error":"Docker Hub API error 500: boom"}`。定向 `cargo test -p hive-integrations --test behaviour_http docker_hub_delete_tag_error_status_with_empty_body_reports_deletion -- --exact` → **1 passed** | 已落盘且断言正确 |
| 测试计数 57→58 | HTTP 测试文件由 14 → **15**；全 crate 57 → **58** | 与 STATUS §7 一致 |
| REG-063 更正 | 已改为指向 `docker_hub_delete_tag_error_status_with_empty_body_reports_deletion` | 文本真实 |
| REG-066 新增 | 存在，记录“声称补测未落盘”流程缺陷并规定以计数 + `--exact` 为准 | 存在；但计数写成“57→59”（见缺陷） |
| REG-056 补注 | 已补 docker_hub 200 JSON 文本与 wikipedia 非 RequestError 说明 | 文本真实 |
| delete_tag 五状态 | 代码哈希未变（R5 探针：204 空→deleted、500 空→deleted、500 有体→error、404→Not found、403 空→deleted，均与上游一致）；本轮新增测试覆盖 500 空/有体，204/404 定向测试通过 | 与上游一致 |

## 第六轮判据结果

| 判据 | 结果 | 证据 |
| --- | --- | --- |
| V1 构建与 lint | PASS | fmt exit 0；clippy exit 0 |
| V2 测试 | PASS | 58 passed（19+8+7+5+15+4），0 ignored；新增测试定向 `--exact` 通过 |
| V3 无桩 | PASS | 无 `todo!`/`unimplemented!`（grep exit 1） |
| V4 无 unsafe | PASS | 仅 `#![forbid(unsafe_code)]` |
| V5 追踪标注 | PASS | src 文件均有 `Trace` + `tools/src/...` 上游路径 |
| V6 行为对等 | PASS | delete_tag 五状态与上游逐值一致；http_headers 三类错误此前已验证；本轮代码未变 |
| V7 契约门禁 | PASS | `gen --check`/`check-tool-coverage.py`/`check-contracts.sh` exit 0；`18/910 (8/110)` |
| V8 治理文档 | **FAIL** | STATUS §7 为 58 passed、REG-063/056 正确；但 **REG-066 写“测试计数（57→59）”**，实测为 **57→58**，与 STATUS 的 58 及 cargo 实测矛盾 |
| V9 测试质量 | PASS | 新增测试断言两个具体字典值；无 `assert!(true)`/`#[ignore]`；删除 mock 注册现为 4 处（204/404/500 空/500 有体） |

## 缺陷与缺口

1. **阻断（V8）：REG-066 的测试计数错误。** `docs/verification/regressions.md:72` 写“此后每批以测试计数（57→59）与定向 `--exact` 运行为准”；实际新增 1 个 `#[tokio::test]`（HTTP 14→15），全 crate 为 **57→58**，`STATUS.md` 与协调者消息也均为 58。该 REG 条目的目的正是以计数防漂移，写错计数会误导后续验收。应改为“57→58”。
2. 无其他缺陷：R5 阻断（delete 500 回归测试未落盘）已修复并定向验证；delete_tag 五状态、http_headers 三类错误、重定向上限、文档头/ADR 标题均正确；58 passed、`18/910 (8/110)`、全套门禁通过。

## 复跑命令

```sh
cd /Users/mac/hive/hive_rust

cd rust && cargo fmt --all --check \
  && cargo clippy -p hive-integrations --all-targets -- -D warnings \
  && cargo test -p hive-integrations && cd ..

# 新增测试定向运行
cd rust && cargo test -p hive-integrations --test behaviour_http \
  docker_hub_delete_tag_error_status_with_empty_body_reports_deletion -- --exact && cd ..

uv run --no-project python scripts/gen-integration-tools.py --check
uv run --no-project python scripts/check-tool-coverage.py
bash scripts/check-contracts.sh

# 计数一致性
grep -n "58 passed" STATUS.md
grep -n "REG-066" docs/verification/regressions.md
```

---

# 第七轮（Verdict: PASS）— 收口

## 快照

**2026-11-30 21:31:23**，`HEAD = dc9181b`（working tree）。`docs/verification/regressions.md` mtime 21:31:06（REG-066 已改）；`STATUS.md` mtime 21:28:57；crate 源码与测试哈希与第六轮一致（`http.rs cc873616`、`docker_hub.rs 1e82b8b0`、`http_headers.rs 4a923332`、`security.rs cdc2f16d`、`csv.rs 57b0514b`、`behaviour_http.rs 5cd63235`），无新增/未接线文件。

## R6 遗留项复核

| 项 | 验证 | 结论 |
| --- | --- | --- |
| REG-066 计数 | `regressions.md:72` 现为“此后每批以测试计数（**本次 57→58**）与定向 `--exact` 运行为准” | 与实测一致 |
| STATUS §7 | “`cargo test -p hive-integrations` → **58 passed**（19 单元 + 8 行为 + 7 扫描 + 5 CSV + **15 HTTP** + 4 契约），0 ignored” | 与实测一致 |
| 测试函数总数 | `grep` 统计 crate 内 `#[test]`/`#[tokio::test]` = **58** | 与 58 passed 一致 |

## 预期 vs 实测

| 项 | 预期 | 实测 |
| --- | --- | --- |
| `cargo test -p hive-integrations` | 58 passed | **58 passed**（19+8+7+5+15+4），0 failed、0 ignored |
| `check-tool-coverage.py` | `18/910 (8/110)` | `18/910 actions (8/110 modules ported)`，PASS |
| fmt / clippy / gen / check-contracts | 全绿 | fmt exit 0、clippy exit 0、gen `--check` exit 0、`check-contracts.sh` `contracts: PASS` |

## 第七轮判据结果

| 判据 | 结果 | 证据 |
| --- | --- | --- |
| V1 构建与 lint | PASS | `cargo fmt --all --check` exit 0；`cargo clippy -p hive-integrations --all-targets -- -D warnings` exit 0 |
| V2 测试 | PASS | 58 passed（19+8+7+5+15+4），0 ignored；前轮新增 `docker_hub_delete_tag_error_status_with_empty_body_reports_deletion` 仍通过 |
| V3 无桩 | PASS | `grep todo!|unimplemented!` 无匹配（exit 1） |
| V4 无 unsafe | PASS | 仅 `lib.rs:20 #![forbid(unsafe_code)]` |
| V5 追踪标注 | PASS | 14 个 src `.rs` 全部有 `Trace` + `tools/src/...` 上游路径（bad=0） |
| V6 行为对等 | PASS | delete_tag 五状态、http_headers 三类错误、CSV CRLF、symlink+`..`、各模块错误字典均已在前轮以运行证据确认，源码哈希未变 |
| V7 契约门禁 | PASS | `gen --check`/`check-tool-coverage.py`/`check-contracts.sh` 全部 exit 0；`18/910 (8/110)` |
| V8 治理文档 | PASS | STATUS §7 与实测一致（58 passed、`18/910 (8/110)`、8 模块）；REG-066 已更正；REG-056/063 文本真实；ADR-018/019/020 与实现相符 |
| V9 测试质量 | PASS | 58 个测试断言具体字典/值；无 `assert!(true)`/`#[ignore]`；删除 mock 覆盖 204/404/500 空体/500 有体 |

## 最终结论

- 第一轮 FAIL、第二轮 PASS（5 模块）、第三轮 FAIL（CRLF、symlink+`..`）、第四轮 FAIL（delete 顺序、非 connect 错误分支、重定向上限）、第五轮 FAIL（delete 500 测试未落盘）、第六轮 FAIL（REG-066 计数笔误）、**第七轮 PASS**。
- 本轮无新增缺陷。已登记的记录性差异（REG-056：serde vs Python JSON 解码文本、畸形时区 `ValueError` 语义、wikipedia 非 RequestError 通用异常）按 ADR-003「日志/库消息文本非字节契约」保留，不影响 PASS。

## 剩余问题

无阻断问题。记录性差异见 REG-056（非字节契约）。

## 复跑命令

```sh
cd /Users/mac/hive/hive_rust

cd rust && cargo fmt --all --check \
  && cargo clippy -p hive-integrations --all-targets -- -D warnings \
  && cargo test -p hive-integrations && cd ..

uv run --no-project python scripts/gen-integration-tools.py --check
uv run --no-project python scripts/check-tool-coverage.py
bash scripts/check-contracts.sh

grep -n "本次 57→58" docs/verification/regressions.md
grep -n "58 passed" STATUS.md
```

---

# 第八轮（Verdict: FAIL）— B3 批次（tech_stack_detector + huggingface_tool）

## 快照

**2026-11-30 21:49:57**，`HEAD = 1c780a9`（working tree；`http.rs`/`mod.rs` 已修改，新增文件未提交）。来源 sha256（前 12）：`tech_stack.rs 45b55c7da600`、`huggingface.rs ceb96eb47e9e`、`http.rs a14c496b7c1c`、`behaviour_tech_stack.rs 215c856f6b43`、`behaviour_huggingface.rs b2dd1546bffa`。`tools/mod.rs` 已接入 10 模块；`http.rs` 新增 `HttpMethod::Post` + `HttpRequest::post`（纯增量，GET/DELETE 未变）。

## 预期 vs 实测

| 项 | 预期 | 实测 |
| --- | --- | --- |
| `cargo test -p hive-integrations` | 91 passed | **91 passed**（19 单元 + 8 行为 + 7 扫描 + 5 CSV + 15 HTTP + **30 HuggingFace** + **3 Tech Stack** + 4 契约），0 failed、0 ignored |
| `check-tool-coverage.py` | `28/910 (10/110)` | `28/910 actions (10/110 modules ported)`，PASS |
| 门禁 | 全绿 | fmt exit 0、clippy exit 0、gen `--check` exit 0、`check-contracts.sh` `contracts: PASS` |
| 契约 | 1 + 9 action 参数 | tech 1 + HF 9 的 name/description/参数名/类型/必填/默认值与上游一致（契约测试通过） |

## 逐项核验

| 项 | 结果 | 证据 |
| --- | --- | --- |
| tech_stack 15 类指纹/10 路径探测/server·cdn·js·analytics·cms·cookies·grade_input | PASS | 上游 harness 与 Rust 测试一致：`server nginx/1.18.0`、`framework PHP/8.1.2`、`cms WordPress`、`jQuery 3.6.0`、`cdn Cloudflare`、`analytics Google Analytics`、`security_txt/robots_txt`、`interesting_paths [/api/]`、cookie flags、`grade_input` |
| tech_stack generator meta / framework_version_hidden（REG-067） | PASS | `hidden_versions_and_generator_cms` 断言 `cms="Hugo 0.120.4"`、`server_version_hidden=true`、`framework_version_hidden=true`；与上游语义一致（generator 填充 cms，不填充 framework） |
| tech_stack **cookie → language 第二段映射** | **FAIL** | 上游在 `_detect_language` 之后还有一段：`for cookie_name in response.cookies: if cookie_name in COOKIE_TECH_MAP and not language: language = COOKIE_TECH_MAP[cookie_name]`（`tech_stack_detector.py:170-173`）。Rust `tech_stack.rs:379` 只取 `detect_language`（仅 PHP/Java/ASP.NET/Node.js/Express），无第二段。本人执行上游：`laravel_session→Laravel`、`csrftoken→Django`、`rack.session→Ruby/Rails`、`_rails_session→Ruby on Rails`；Rust 探针同场景全部 `null`（仅 `PHPSESSID→PHP` 一致）。测试仅断言 `PHP`，无覆盖 |
| tech_stack 错误字典 | PASS | 上游 harness：超时 `Request to {url} timed out`、连接 `Connection failed: …`、其它 `Detection failed: …`；Rust 测试三者均断言 |
| HF credentials env var | PASS | `credentials/huggingface.py` `env_var="HUGGINGFACE_TOKEN"`；Rust `token()` 先 `credentials.get("huggingface")` 再 env `HUGGINGFACE_TOKEN`，空值视为缺失；无 token → `{"error":"HUGGINGFACE_TOKEN not set","help":…}` |
| HF 9 action 字段投影 / null 语义 | PASS | 上游 harness 与 Rust 一致：search id/author/downloads/likes/pipeline_tag/tags[:10]/last_modified；get_model 追加 library_name/model_index/card_data/private/created_at；datasets/spaces/whoami/endpoints 嵌套字段一致；`field()` 保留 present-null |
| HF 分页/排序参数顺序 | PASS | 上游 harness 捕获 params 顺序 `[sort, direction=-1, limit, search?, author?]`，limit clamp 1..=100；Rust `search_params` 同序同值；spaces 默认 `likes` |
| HF 截断 500 / tags[:10] | PASS | 上游 500 错误体 → 527 字符（27 前缀 + 500）；Rust `truncate(…,500)`；search tags 12→10 |
| HF 超时值 / header 顺序 | PASS | Hub/Endpoints 30 s、推理 120 s；GET 头 `[Authorization]`；POST 头 `[Content-Type, Authorization]`，body `{"inputs", "parameters"}`；上游 harness 与 Rust 测试一致 |
| HF 503 / 401 / 404 / 端点错误 | PASS | 503 → `{"error":"Model is loading","estimated_time":…,"help":…}`；401 Unauthorized；404 `Not found: /path`（Hub）/`Model not found: url`（推理）；endpoints 404 → `Failed to list endpoints (HTTP …)`；Rust 一致 |
| `HttpMethod::Post` 增量 | PASS | `http.rs:144-160` 新增 `post`（method POST、body Some），GET/DELETE 分支未改；现有 57 项测试保持通过 |

## 第八轮判据结果

| 判据 | 结果 | 证据 |
| --- | --- | --- |
| V1 构建与 lint | PASS | fmt exit 0；clippy exit 0 |
| V2 测试 | PASS | 91 passed（19+8+7+5+15+30+3+4），0 ignored |
| V3 无桩 | PASS | 无 `todo!`/`unimplemented!` |
| V4 无 unsafe | PASS | 仅 `#![forbid(unsafe_code)]` |
| V5 追踪标注 | PASS | 全部 src `.rs` 有 `Trace` + `tools/src/...` 上游路径（bad=0） |
| V6 行为对等 | **FAIL** | tech_stack 的 `language` 在 Laravel/Django/Ruby/Rails cookie 场景与上游不同（见缺陷 1）；HF 与 tech_stack 其余项一致 |
| V7 契约门禁 | PASS | `gen --check`/`check-tool-coverage.py`/`check-contracts.sh` exit 0；`28/910 (10/110)`；契约参数一致 |
| V8 治理文档 | PASS | STATUS §7 与实测一致（91 passed、`28/910 (10/110)`、10 模块逐工具计数）；REG-067 文本真实；ADR/REG-056 未变 |
| V9 测试质量 | PASS（带覆盖缺口） | 30 HF + 3 tech + 其余均断言具体值，无 `assert!(true)`/`#[ignore]`；但 tech_stack 的 cookie→language 路径无测试 |

## 缺陷与缺口

1. **阻断（V6）：`tech_stack_detect` 缺少上游第二段 cookie→language 映射。** 上游 `tech_stack_detector.py:170-173` 在 `_detect_language` 之后，对 `response.cookies` 中任意命中 `COOKIE_TECH_MAP` 的名称，在 `language` 仍为空时赋值为映射技术。Rust `tech_stack.rs:379` 只有 `detect_language`（PHP/Java/ASP.NET/Node.js/Express）。实测差异：
   | Set-Cookie | 上游 language | Rust language |
   | --- | --- | --- |
   | `laravel_session` | `Laravel` | `null` |
   | `csrftoken` | `Django` | `null` |
   | `rack.session` | `Ruby/Rails` | `null` |
   | `_rails_session` | `Ruby on Rails` | `null` |
   | `PHPSESSID` | `PHP` | `PHP` |
   修复：在 `detect()` 中得到 `language` 后，若为 null，按 Set-Cookie 名称遍历 `COOKIE_TECH_MAP` 并赋值；补对应测试（如 `laravel_session → Laravel`）。
2. **边角（记录性，未测）：** `detect_cdn` 对“存在但空值”的映射头（如空 `cf-ray`）会返回 CDN，而上游 `if value:` 跳过空值；`detect_framework_from_headers` 对空 `x-powered-by` 返回 `""` 而非 `null`。
3. **边角（记录性）：** HF `tags` 为 present-null 时 Rust 归 `[]`、上游 `None[:10]` 会抛错；503 且 body 为 JSON 数组时 Rust 返回 `Model is loading`、上游抛错；adapter 返回 None 时 Rust 回退 env（上游在 adapter 存在时不回退）。均属罕见输入。

HF 9 个 action 的字段投影、默认值、错误字典、截断、分页排序参数、null 语义、超时与 header 顺序均以上游 harness 逐项确认与 Rust 一致；REG-067 已核实正确；91 passed、`28/910 (10/110)` 与全套门禁通过。唯一阻断为缺陷 1。

## 复跑命令

```sh
cd /Users/mac/hive/hive_rust

cd rust && cargo fmt --all --check \
  && cargo clippy -p hive-integrations --all-targets -- -D warnings \
  && cargo test -p hive-integrations && cd ..

uv run --no-project python scripts/gen-integration-tools.py --check
uv run --no-project python scripts/check-tool-coverage.py
bash scripts/check-contracts.sh

# tech_stack cookie→language 对照（仓库外探针 + 上游 harness）：
#   上游 laravel_session/csrftoken/rack.session/_rails_session -> Laravel/Django/Ruby/Rails/Ruby on Rails
#   Rust  tech_stack::detect 同场景 language -> null（PHPSESSID -> PHP 一致）
```

---

# 第九轮（Verdict: FAIL）— R8 修复复核

## 快照

**2026-11-30 21:54:45**，`HEAD = 1c780a9`（working tree）。`tech_stack.rs` sha256 `3151d2cfaf0b`、`behaviour_tech_stack.rs` `f365392aa856`、`STATUS.md` `f0855ebae7fe`（mtime 21:54:27）、`regressions.md` `951f4122ce85`。

## 预期 vs 实测

| 项 | 预期 | 实测 |
| --- | --- | --- |
| `cargo test -p hive-integrations` | 93 passed | **93 passed**（19 单元 + 8 行为 + 7 扫描 + 5 CSV + 15 HTTP + 30 HuggingFace + **5 Tech Stack** + 4 契约），0 failed、0 ignored |
| `check-tool-coverage.py` | `28/910 (10/110)` | `28/910 actions (10/110 modules ported)`，PASS |
| 门禁 | 全绿 | fmt exit 0、clippy exit 0、gen `--check` exit 0、`check-contracts.sh` `contracts: PASS` |

## R8 修复复核（运行实证）

| 修复 | 验证 | 结论 |
| --- | --- | --- |
| tech_stack 第二段 cookie→language | 代码 `tech_stack.rs:389-397`：language 为 null 时按 Set-Cookie 名称遍历 `COOKIE_TECH_MAP`，首个命中赋值；本人 Rust 探针与上游 harness 对 6 种 cookie 逐值一致：`laravel_session→Laravel`、`csrftoken→Django`、`rack.session→Ruby/Rails`、`_rails_session→Ruby on Rails`、`ASP.NET_SessionId→ASP.NET`、`PHPSESSID→PHP` | **已修复一致** |
| 空映射头跳过 | `detect_cdn` `if value.is_empty() { continue; }`；`detect_framework_from_headers` 空值 → `Null`。Rust 探针与上游 harness：`cf-ray:""`+`x-powered-by:""` → `cdn=null, framework=null, language=null` | **已修复一致** |
| 测试 | `cookie_only_language_uses_second_pass`（5 种 cookie）、`empty_mapped_headers_are_ignored` 存在并通过 | 已落盘 |
| REG-068/069 | 均存在且描述与修复相符 | 文本真实 |

## HF 三项记录性差异评估

| 项 | 上游 | Rust | 评估 |
| --- | --- | --- | --- |
| `tags` 为 present-null（搜索投影） | `None[:10]` 抛 TypeError（未捕获 → 工具错误） | `[]` | 可接受：真实 API 返回列表，属畸形响应的防御处理 |
| 503 且 body 为 JSON 数组 | `list.get(...)` AttributeError → 推理错误字典 | 返回 `Model is loading`（estimated unknown） | 可接受：畸形 503 body 的边界 |
| credential adapter 返回 None 时 | 不回落 env（adapter 存在时） | 回落 `HUGGINGFACE_TOKEN` | 可接受：生产 `EnvCredentials` 即 env 源，行为等价 |

> 上述三项在行为上可接受，但 `regressions.md` 目前**没有**对应条目（REG-056 仅涵盖 JSON 解码文本/ZoneInfo/wikipedia）；建议补一条记录性 REG。

## 第九轮判据结果

| 判据 | 结果 | 证据 |
| --- | --- | --- |
| V1 构建与 lint | PASS | fmt exit 0；clippy exit 0 |
| V2 测试 | PASS | 93 passed（19+8+7+5+15+30+5+4），0 ignored |
| V3 无桩 | PASS | 无 `todo!`/`unimplemented!` |
| V4 无 unsafe | PASS | 仅 `#![forbid(unsafe_code)]` |
| V5 追踪标注 | PASS | src `.rs` 均有 `Trace` + `tools/src/...` 路径（bad=0） |
| V6 行为对等 | PASS | 6 种 cookie + 空头与上游逐值一致；HF 三项边角可接受 |
| V7 契约门禁 | PASS | `gen --check`/`check-tool-coverage.py`/`check-contracts.sh` exit 0；`28/910 (10/110)` |
| V8 治理文档 | **FAIL** | `STATUS.md:156` 写“**91 passed**（19 单元 + 8 行为 + 7 扫描 + 5 CSV + 15 HTTP + 30 HuggingFace + 5 Tech Stack + 4 契约）”，分项合计 **93**、cargo 实测 **93**；与协调者“STATUS §7 更新为 93 passed”的声明不符。另 `STATUS.md:159` 独立验收行仍写“待 R8” |
| V9 测试质量 | PASS | 新增两项测试断言具体值；无 `assert!(true)`/`#[ignore]` |

## 缺陷与缺口

1. **阻断（V8）：STATUS §7 测试总数错误。** `STATUS.md:156` 为“**91 passed**”，但同行分项 `19+8+7+5+15+30+5+4 = 93`，`cargo test` 实测也是 93。应改为 93。次要：`STATUS.md:159` “待 R8”应更新为 R8 FAIL → R9 待验/当前结果。
2. **轻微（记录性）：** HF 的 present-null tags、503 JSON 数组、adapter 回退三项行为可接受，但未登记到 `regressions.md`；建议补一条，避免与 REG-056 混淆。

除缺陷 1 外，R8 的两项阻断/边角修复均已通过本人探针与上游 harness 逐值验证；93 passed、`28/910 (10/110)` 与全套门禁通过；HF 9 action 在上一轮已逐项确认一致。

## 复跑命令

```sh
cd /Users/mac/hive/hive_rust

cd rust && cargo fmt --all --check \
  && cargo clippy -p hive-integrations --all-targets -- -D warnings \
  && cargo test -p hive-integrations && cd ..

uv run --no-project python scripts/gen-integration-tools.py --check
uv run --no-project python scripts/check-tool-coverage.py
bash scripts/check-contracts.sh

# 计数一致性
sed -n '156p' STATUS.md   # 期望 93 passed，且分项合计 93
grep -n "REG-068\|REG-069" docs/verification/regressions.md
```

---

# 第十轮（Verdict: PASS）— 收口

## 快照

**2026-11-30 21:57:30**，`HEAD = 1c780a9`（working tree）。`STATUS.md` sha256 `547b94264159`（mtime 21:56:57）、`regressions.md` `93b1e6045638`（mtime 21:56:57）；`tech_stack.rs` `3151d2cfaf0b`、`behaviour_tech_stack.rs` `f365392aa856`（与 R9 一致，行为修复未变）。

## R9 遗留项复核

| 项 | 验证 | 结论 |
| --- | --- | --- |
| STATUS §7 计数 | `STATUS.md:156` → “**93 passed**（19 单元 + 8 行为 + 7 扫描 + 5 CSV + 15 HTTP + 30 HuggingFace + 5 Tech Stack + 4 契约）” | 分项合计 93、实测 93，一致 |
| STATUS 独立验收行 | `STATUS.md:159` → “R8 FAIL → 已修（REG-068/069）→ R9 FAIL（计数笔误）→ R10 待验” | 已更新 |
| REG-070 | `regressions.md:76` 存在，记录 HuggingFace present-null tags / 503 JSON 数组 / adapter 回退 env 的防御性差异 | 已登记 |

## 预期 vs 实测

| 项 | 预期 | 实测 |
| --- | --- | --- |
| `cargo test -p hive-integrations` | 93 passed | **93 passed**（19+8+7+5+15+30+5+4），0 failed、0 ignored；测试函数总数 grep = 93 |
| `check-tool-coverage.py` | `28/910 (10/110)` | `28/910 actions (10/110 modules ported)`，PASS |
| 门禁 | 全绿 | fmt exit 0、clippy exit 0、gen `--check` exit 0、`check-contracts.sh` `contracts: PASS` |

## 第十轮判据结果

| 判据 | 结果 | 证据 |
| --- | --- | --- |
| V1 构建与 lint | PASS | fmt exit 0；clippy exit 0 |
| V2 测试 | PASS | 93 passed（19+8+7+5+15+30+5+4），0 ignored |
| V3 无桩 | PASS | 无 `todo!`/`unimplemented!`（grep exit 1） |
| V4 无 unsafe | PASS | 仅 `lib.rs:20 #![forbid(unsafe_code)]` |
| V5 追踪标注 | PASS | 全部 src `.rs` 有 `Trace` + `tools/src/...` 上游路径（bad=0） |
| V6 行为对等 | PASS | R9 已用上游 harness 验证 6 种 cookie 与空头逐值一致；tech_stack.rs 哈希未变；HF 9 action 在 R8 已逐项确认 |
| V7 契约门禁 | PASS | `gen --check`/`check-tool-coverage.py`/`check-contracts.sh` exit 0；`28/910 (10/110)` |
| V8 治理文档 | PASS | STATUS §7 为 93 passed 且分项合计 93；独立验收行更新；REG-070 存在；REG-056/068/069 一致 |
| V9 测试质量 | PASS | 93 个测试断言具体值；无 `assert!(true)`/`#[ignore]`；tech_stack 5 例含 cookie 第二段与空头 |

## 最终结论

- 历史：R1 FAIL → R2 PASS → R3 FAIL → R4 FAIL → R5 FAIL → R6 FAIL → R7 PASS → R8 FAIL → R9 FAIL → **R10 PASS**。
- 本轮无新增缺陷；所有判据均有本人运行证据。

## 剩余问题

无阻断问题。已登记记录性差异：REG-056（serde vs Python JSON 解码文本、畸形时区 `ValueError`、wikipedia 非 `RequestError`）、REG-070（HuggingFace 畸形响应防御），按 ADR-003「日志/库消息非字节契约」保留，不影响 PASS。

## 复跑命令

```sh
cd /Users/mac/hive/hive_rust

cd rust && cargo fmt --all --check \
  && cargo clippy -p hive-integrations --all-targets -- -D warnings \
  && cargo test -p hive-integrations && cd ..

uv run --no-project python scripts/gen-integration-tools.py --check
uv run --no-project python scripts/check-tool-coverage.py
bash scripts/check-contracts.sh

sed -n '156p' STATUS.md          # 93 passed（分项合计 93）
grep -n "REG-070" docs/verification/regressions.md
```

---

# 第十一轮（Verdict: FAIL）— B3b 批次（web_search_tool + arxiv_tool）

## 快照

**2026-11-30 22:13:52**，`HEAD = c4f5178`（working tree）。关键文件 sha256（前 12）：`web_search.rs 7d1f31ef3e69`、`arxiv.rs e4c46ba99434`、`http.rs af02a5e1c4ba`、`behaviour_web_search.rs 80d873572d0e`、`behaviour_arxiv.rs c40a8cd18c9b`；`tools/mod.rs` 已接入 12 模块 31 action；`http.rs` 新增 `HttpBytesResponse`/`get_bytes`/`with_bytes_response`（纯增量）；REG-071（check-doc-counts）、REG-072（arxiv 固定临时目录）已登记。

## 预期 vs 实测

| 项 | 预期 | 实测 |
| --- | --- | --- |
| `cargo test -p hive-integrations` | 117 passed | **117 passed**（19 + 8 + 12 arXiv + 5 + 15 + 30 + 7 + 5 + 12 Web Search + 4），0 failed、0 ignored |
| `check-tool-coverage.py` | `31/910 (12/110)` | `31/910 actions (12/110 modules ported)`，PASS |
| 门禁 | 全绿 | fmt exit 0、clippy exit 0、gen `--check` exit 0、`check-contracts.sh` PASS、`check-doc-counts.py` → `doc-counts: PASS (117 passed; 31/910 …)` |

## 逐项核验

| 项 | 结果 | 证据 |
| --- | --- | --- |
| web_search provider=auto（Brave→Google） | PASS | 代码与测试 `auto_prefers_brave_when_both…`、`auto_falls_back_to_google`、`auto_without_credentials…` 一致；无凭据不发请求 |
| web_search 参数顺序/编码 | PASS | Google `key,cx,q,num,lr,gl`；Brave `q,count,country` + 头 `X-Subscription-Token,Accept`；与上游 `web_search_tool.py` 一致（测试断言请求记录） |
| web_search 切片语义 | PASS | `python_take` 复刻 Python `items[:n]`（负值 `len+n`）；`google_search_defaults_and_truncation_follow_python_slices` |
| web_search 429 重试/耗时 | PASS | 上游 `max_retries=3`、`sleep(2**attempt)=1/2/4s`、4 次请求；Rust 同；测试 `google_rate_limit_retries_three_times...` 断言 4 次请求，套件实际耗时 7.01s |
| web_search 错误文本 | PASS | 401/403/429/other、超时/网络/解码；与上游一致（解码后缀为库文本，已文档化） |
| web_search query 长度 1–500 | PASS | `chars().count()`；501 个多字节字符拒绝、500 接受 |
| arxiv 参数顺序/编码 | PASS | 上游 URL 实测 `search_query=…&id_list=…&sortBy=…&sortOrder=…&start=0&max_results=100`；Rust `query_params` 同序同值；`_url_args` + `start`/`max_results` 顺序一致 |
| arxiv UA | PASS | arxiv 2.4.0 硬编码 `arxiv.py/2.3.2`（`__init__.py:729`）；Rust 一致 |
| arxiv Atom 解析/字段投影 | PASS | feedparser 实测与 Rust 一致：title 经 `re.sub(r"\s+"," ")`、summary 换行→空格、id 去 `arxiv.org/abs/`、published 取日期、authors、categories、pdf_url（首个 `title="pdf"` 链接） |
| arxiv XML 实体 | PASS | `&amp;`/`&#x26;`/`&lt;` 等解码与 feedparser 一致（`search_decodes_xml_entities`）；奇异实体/单引号属性为已文档化近似 |
| arxiv max_results 边界 | PASS（近似） | 0 → 上游无上限、负值 → 空；测试 feed（totalResults=2）下 0→2、-1→{}；Rust 只取首页（>100 时上游会分页，模块头已注明近似） |
| arxiv 下载 host 改写 / 文件名 / Content-Type / UA / 60s | PASS | 上游实测 URL `http://export.arxiv.org/pdf/2207.13219v4`、UA `Hive-Agent/1.0 (…)`、timeout 60、文件名 `A_Great_Paper_2207_13219v4_.pdf`；Rust `rewrite_host`/`filename_for`/内容类型/UA/timeout 一致 |
| arxiv 临时目录 | 记录性 | 固定 `temp_dir()/arxiv_papers` vs 上游随机后缀 `TemporaryDirectory`；REG-072 已登记 |
| **arxiv 元数据重试次数/耗时** | **FAIL** | 上游 `_SHARED_ARXIV_CLIENT = arxiv.Client(page_size=100, delay_seconds=3, num_retries=3)`；`_parse_feed` 对 `HTTPError/UnexpectedEmptyPageError/ConnectionError` 重试至 3 次。实测：会话返回 500,500,200 → 上游 **3 次调用后成功**；持续 500 → **4 次调用后**报错；连接错误 → **4 次调用**后 `arXiv search failed: conn refused`。Rust `arxiv.rs::search`/`download` 单次 `ctx.http.get`：500 → **1 次请求** `arXiv specific error: HTTP error 500`，网络 → **1 次** `Network unreachable.`。模块头只注明“不复现 3s 请求间隔”，未说明重试次数；REG 未登记 |

## 第十一轮判据结果

| 判据 | 结果 | 证据 |
| --- | --- | --- |
| V1 构建与 lint | PASS | fmt exit 0；clippy exit 0 |
| V2 测试 | PASS | 117 passed（19+8+12+5+15+30+7+5+12+4），0 ignored |
| V3 无桩 | PASS | 无 `todo!`/`unimplemented!` |
| V4 无 unsafe | PASS | 仅 `#![forbid(unsafe_code)]` |
| V5 追踪标注 | PASS | 全部 src `.rs` 有 `Trace` + `tools/src/...` 路径 |
| V6 行为对等 | **FAIL** | arxiv 元数据请求缺少上游 `num_retries=3` 重试，瞬时错误行为不同；连接错误分支/文本亦不同 |
| V7 契约门禁 | PASS | `gen --check`/`check-tool-coverage.py`/`check-contracts.sh`/`check-doc-counts.py` 均 exit 0；`31/910 (12/110)` |
| V8 治理文档 | PASS | STATUS §7 为 117 passed（分项合计 117）、`31/910 (12/110)`、12 模块；REG-071/072 存在 |
| V9 测试质量 | PASS（带缺口） | 12+12 测试断言完整对象/请求；无 `assert!(true)`/`#[ignore]`；但无测试覆盖 arxiv 重试次数 |

## 缺陷与缺口

1. **阻断（V6）：arxiv 元数据请求未实现上游重试。** 上游共享客户端 `num_retries=3`（外加 `delay_seconds=3`），对 HTTP 非 200、连接错误、非首页空结果重试至多 3 次（共 4 次请求）。Rust `search`/`download` 只发 1 次请求，瞬时故障在上游可恢复、Rust 直接失败：
   | 场景 | 上游 | Rust |
   | --- | --- | --- |
   | 500,500,200 | 3 次调用 → 成功 | 1 次 → `arXiv specific error: HTTP error 500` |
   | 持续 500 | 4 次 → error | 1 次 → error |
   | 连接错误 | 4 次 → `arXiv search failed: conn refused` | 1 次 → `Network unreachable.` |
   建议：在 metadata 请求上实现最多 3 次重试（并按上游 `delay_seconds` 节奏），或明确记录为近似并调整模块头/REG；补重试次数测试。
2. **轻微（V6）：连接错误的分支/文本不同。** 上游 `except ConnectionError` 是内建 `ConnectionError`，而 `requests.exceptions.ConnectionError` 并非其子类（实测 `issubclass(...)=False`），故真实连接错误落入 `except Exception` → `arXiv search failed: {e}`；Rust 映射到 `Network unreachable.`（上游该分支对 requests 错误不可达）。属错误文本/分支近似（ADR-003）。
3. **轻微（近似）：** `max_results=0` 时上游无上限并会分页（>100 结果），Rust 只取首页；模块头“max_results<=100 一页足够”对 0 不成立。已在模块头注明单页近似。
4. **轻微（近似）：** Atom 用正则解析，仅支持双引号属性；奇异 XML/实体为已文档化近似。

除缺陷 1 外，web_search 的 provider/参数/切片/429 重试（4 次、1/2/4s、实测 7.01s）/错误文本均与上游一致；arxiv 的参数顺序、UA（2.4.0 硬编码 2.3.2）、Atom 字段、XML 实体、下载 host/文件名/Content-Type/timeout 均以上游 harness 逐项确认；117 passed、`31/910 (12/110)` 与全套门禁通过。

## 复跑命令

```sh
cd /Users/mac/hive/hive_rust

cd rust && cargo fmt --all --check \
  && cargo clippy -p hive-integrations --all-targets -- -D warnings \
  && cargo test -p hive-integrations && cd ..

uv run --no-project python scripts/gen-integration-tools.py --check
uv run --no-project python scripts/check-tool-coverage.py
bash scripts/check-contracts.sh
uv run --no-project python scripts/check-doc-counts.py

grep -n "REG-072" docs/verification/regressions.md
sed -n '729p' /Users/mac/hive/.venv/lib/python3.11/site-packages/arxiv/__init__.py  # UA
```

---

# 第十二轮（Verdict: FAIL）— arxiv 重试修复 + port_scanner

## 快照

**2026-11-30 22:27:05**，`HEAD = c4f5178`（working tree）。关键 sha256（前 12）：`arxiv.rs e64a2dbcf542`、`port_scanner.rs 0aa0b84902a8`、`behaviour_arxiv.rs e8dea5832ad8`、`behaviour_port_scanner.rs c513cdc2df7b`、`tools/mod.rs 85c10b6af944`；`Cargo.toml` 新增 `futures.workspace = true`；REG-073（arxiv 重试）、REG-074（越界端口）已登记。

## 预期 vs 实测

| 项 | 预期 | 实测 |
| --- | --- | --- |
| `cargo test -p hive-integrations` | 123 passed | **123 passed**（21 + 8 + 13 arXiv + 5 + 15 + 30 + 3 Port Scanner + 7 + 5 + 12 + 4），0 failed、0 ignored |
| `check-tool-coverage.py` | `32/910 (13/110)` | `32/910 actions (13/110 modules ported)`，PASS |
| 门禁 | 全绿 | fmt 0、clippy 0、gen `--check` 0、`check-contracts.sh` PASS、`check-doc-counts.py` → `PASS (123 passed; 32/910 …)` |

## 逐项核验

| 项 | 结果 | 证据 |
| --- | --- | --- |
| arxiv HTTP 非 200 重试 | PASS | Rust `search_with` 循环 `0..=MAX_RETRIES`（4 次）；持续 500 → 4 次后 `arXiv specific error: HTTP error 500`（上游 4 次后 `arXiv specific error: Page request resulted in HTTP 500 (…)`，前缀一致） |
| arxiv 连接错误重试 | PASS | 同一循环最多 4 次；错误文本 `arXiv search failed: {msg}`（上游实测 4 次后 `arXiv search failed: conn refused`） |
| arxiv 重试节奏 | PASS（近似） | `retry_delay=3s` 于重试前 sleep，对应上游 `delay_seconds=3`；超时为 Rust 自有 30s（上游无 timeout），属已文档化近似 |
| **arxiv 空首页** | **FAIL** | 上游 `_results`：首页空 → `if not feed.entries: return`，**1 次请求**即空成功（`UnexpectedEmptyPageError` 只用于非首页）；实测上游 `calls=1, success=true, total=0`。Rust `search_with` 对空首页重试至 4 次，测试 `search_retries_transient_failures_and_empty_pages` 断言 `calls()==4`——与上游不符（生产会多 3×3s=9s） |
| **arxiv `download_paper` 元数据重试** | **FAIL** | 上游 download 使用同一 `_SHARED_ARXIV_CLIENT(num_retries=3)`；实测 500,500,200 → **3 次调用后成功**。Rust `download` 仅单次 `ctx.http.get`；探针 500 → **1 次请求** `arXiv library error: HTTP error 500`。R11 修复只覆盖了 `search_papers` |
| port_scanner hostname 规范化 | PASS | `https://Example.com:8443/x` → `Example.com`；与上游一致（不改大小写） |
| port_scanner top20/top100/逗号列表 | PASS | 与上游 Python 集合逐项相等（TOP20=20、TOP100=95）；逗号去重排序、非法文本错误文本一致 |
| port_scanner timeout 上限/banner | PASS | `min(timeout,10)`；256B/2s banner（`trim`/`strip` 一致）；负值/越界见 REG-074 |
| port_scanner 服务/风险/grade | PASS | 20 项 service map、DATABASE/ADMIN/LEGACY 集合、finding 文案与 remediation、`open_ports` 按端口排序、`closed_ports` 排序、`grade_input` 四项均与上游一致 |
| **port_scanner 并发上限** | **FAIL（次要）** | 上游 `asyncio.Semaphore(20)`；Rust `futures::future::join_all` 无上限（top100 会同时发起 100 个连接）。模块头声称“20-way concurrency”，未实现；无测试 |
| 临时目录 | 记录性 | REG-072；越界端口 REG-074 |

## 第十二轮判据结果

| 判据 | 结果 | 证据 |
| --- | --- | --- |
| V1 构建与 lint | PASS | fmt exit 0；clippy exit 0 |
| V2 测试 | PASS | 123 passed（21+8+13+5+15+30+3+7+5+12+4），0 ignored |
| V3 无桩 | PASS | 无 `todo!`/`unimplemented!` |
| V4 无 unsafe | PASS | 仅 `#![forbid(unsafe_code)]` |
| V5 追踪标注 | PASS | 全部 src `.rs` 有 `Trace` + `tools/src/...` 路径 |
| V6 行为对等 | **FAIL** | arxiv 空首页过度重试、download 元数据缺重试；port_scanner 并发无 20 上限 |
| V7 契约门禁 | PASS | 四门禁 exit 0；`32/910 (13/110)`；port_scan 参数 hostname/ports=top20/timeout=3.0 与上游一致 |
| V8 治理文档 | PASS | STATUS §7 为 123 passed（分项合计 123）、`32/910 (13/110)`、13 模块；REG-073/074 存在 |
| V9 测试质量 | 关注项 | 新增 arxiv 重试测试把“空首页 4 次”写成期望——与上游不符；`download` 重试与 port_scanner 并发无测试 |

## 缺陷与缺口

1. **阻断（V6）：`download_paper` 元数据请求未重试。** 上游 `download_paper` 复用 `_SHARED_ARXIV_CLIENT(num_retries=3)`；实测 500,500,200 → 3 次调用后成功。Rust `download` 单次请求：探针 500 → 1 次、`arXiv library error: HTTP error 500`。R11 的重试修复只应用在 `search_papers`。
2. **阻断（V6）：空首页被过度重试。** 上游 `_results` 对首页空结果直接返回空成功（1 次请求；`UnexpectedEmptyPageError` 仅用于非首页）。Rust 重试 4 次，且测试 `search_retries_transient_failures_and_empty_pages` 断言 `calls()==4`，固化了错误期望；生产会多 9s。
3. **次要（V6）：port_scanner 并发未限 20。** 上游 `asyncio.Semaphore(20)`；Rust `join_all` 无上限，top100 同时发起 100 个探测；模块头“20-way concurrency”声明未实现，无测试。
4. **轻微/记录性：** arxiv 超时为 Rust 自有 30s（上游无 timeout），超时重试为额外健壮性；REG-074 越界端口视为 closed；Python `int("1_000")` 等边角。

除上述外，port_scanner 的 hostname/top 集合/逗号列表/超时/banner/服务/风险文案/grade_input、arxiv 的 HTTP/连接重试与错误前缀均与上游一致；123 passed、`32/910 (13/110)` 与全套门禁通过。

## 复跑命令

```sh
cd /Users/mac/hive/hive_rust

cd rust && cargo fmt --all --check \
  && cargo clippy -p hive-integrations --all-targets -- -D warnings \
  && cargo test -p hive-integrations && cd ..

uv run --no-project python scripts/gen-integration-tools.py --check
uv run --no-project python scripts/check-tool-coverage.py
bash scripts/check-contracts.sh
uv run --no-project python scripts/check-doc-counts.py

grep -n "REG-073\|REG-074" docs/verification/regressions.md
```

---

# 第十三轮（Verdict: PASS）— R12 三项修复复核

## 快照

**2026-11-30 22:35:57**，`HEAD = c4f5178`（working tree）。关键 sha256（前 12）：`arxiv.rs c94b46f34d68`、`port_scanner.rs 4f54e3082247`、`behaviour_arxiv.rs 8d97eb4ad138`、`behaviour_port_scanner.rs d46a9f654b52`、`STATUS.md dcc44aece146`、`regressions.md 26c8694316ec`。

## 预期 vs 实测

| 项 | 预期 | 实测 |
| --- | --- | --- |
| `cargo test -p hive-integrations` | 125 passed | **125 passed**（21 + 8 + 14 arXiv + 5 + 15 + 30 + 4 Port Scanner + 7 + 5 + 12 + 4），0 failed、0 ignored；测试函数总数 grep = 125 |
| `check-tool-coverage.py` | `32/910 (13/110)` | `32/910 actions (13/110 modules ported)`，PASS |
| 门禁 | 全绿 | fmt 0、clippy 0、gen `--check` 0、`check-contracts.sh` PASS、`check-doc-counts.py` → `PASS (125 passed; 32/910 …)` |

## R12 三项修复复核（本人运行证据）

| 修复 | 验证 | 结论 |
| --- | --- | --- |
| download 元数据重试 | 代码 `arxiv.rs:454-516` `download_with(..., retry_delay)` 循环 `0..=MAX_RETRIES`（4 次），HTTP/连接/超时均重试；`download` 生产 `RETRY_DELAY=3s`。测试 `download_retries_transient_metadata_failures`：SequenceClient 500,500,200(FEED_DOWNLOAD),pdf → `success=true`、`calls()==4`（3 元数据 + 1 PDF）。上游 harness 同场景：500,500,200 → 3 次元数据调用后成功 | **已修复一致** |
| 空首页不重试 | 代码 `search_with`：200 分支直接投影返回，不再对空结果重试。测试 `search_retries_transient_failures_and_empty_pages` 第二段断言 `calls()==1`、`success=true`、`total=0`。上游 harness：空首页 **1 次调用**、空成功 | **已修复一致** |
| port_scanner 并发上限 | 代码 `port_scanner.rs:229` `stream::iter(probes).buffer_unordered(20)`。测试 `concurrency_is_capped_at_twenty`：top100（95 端口）峰值 `<=20` 且 `>1`；本人 Rust 探针实测 **PEAK=20、ports_scanned=95** | **已修复一致** |

REG-075/076/077 均存在且描述与修复相符。

## 第十三轮判据结果

| 判据 | 结果 | 证据 |
| --- | --- | --- |
| V1 构建与 lint | PASS | fmt exit 0；clippy exit 0 |
| V2 测试 | PASS | 125 passed（21+8+14+5+15+30+4+7+5+12+4），0 ignored |
| V3 无桩 | PASS | 无 `todo!`/`unimplemented!` |
| V4 无 unsafe | PASS | 仅 `#![forbid(unsafe_code)]` |
| V5 追踪标注 | PASS | 全部 src `.rs` 有 `Trace` + `tools/src/...` 路径（bad=0） |
| V6 行为对等 | PASS | 三项修复与上游逐项一致；arxiv 其余项（参数/UA/XML/下载/错误前缀）在 R11/R12 已确认 |
| V7 契约门禁 | PASS | 四门禁 exit 0；`32/910 (13/110)` |
| V8 治理文档 | PASS（1 处轻微） | STATUS §7 为 125 passed（分项合计 125）、`32/910 (13/110)`、13 模块；REG-075/076/077 存在 |
| V9 测试质量 | PASS | 新测试断言具体调用次数（1/4）与峰值并发（≤20、>1）；无 `assert!(true)`/`#[ignore]` |

## 最终结论

- 历史：R1 FAIL → R2 PASS → R3 FAIL → R4 FAIL → R5 FAIL → R6 FAIL → R7 PASS → R8 FAIL → R9 FAIL → R10 PASS → R11 FAIL → R12 FAIL → **R13 PASS**。
- 本轮三项修复均已用运行证据确认；125 passed、`32/910 (13/110)` 与全套门禁通过，无孤儿/未接线模块。

## 剩余问题

无阻断问题。轻微/记录性：
1. `download_paper` 网络错误文本为 `Network error: {msg}`；上游真实 `requests.ConnectionError` 会落入通用分支 `Unexpected error: {msg}`（模块头已将传输/HTTP 文本声明为近似，ADR-003）。建议对齐前缀或在 REG 注明。
2. `STATUS.md:159` 独立验收历史行仍写“R9 FAIL → R10 待验”，未反映 R10 PASS / R11–R13；建议更新（不影响数字与判据）。
3. 已登记记录性差异：REG-056/070/072/074；arxiv 固定 30s 超时为上游无 timeout 的近似。

## 复跑命令

```sh
cd /Users/mac/hive/hive_rust

cd rust && cargo fmt --all --check \
  && cargo clippy -p hive-integrations --all-targets -- -D warnings \
  && cargo test -p hive-integrations && cd ..

uv run --no-project python scripts/gen-integration-tools.py --check
uv run --no-project python scripts/check-tool-coverage.py
bash scripts/check-contracts.sh
uv run --no-project python scripts/check-doc-counts.py

grep -n "REG-075\|REG-076\|REG-077" docs/verification/regressions.md
```

---

# 第十四轮（A：similarweb_tool，Verdict: PASS）

## 快照

**2026-11-30 22:54:49**，`HEAD = d5b21f7`（working tree）。`src/tools/similarweb.rs` sha256 `eb27b873c8fa…`、`tests/behaviour_similarweb.rs` mtime 22:43:26；`tools/mod.rs` 已接入 14 模块；REG-079（错误文本）已登记。

## 预期 vs 实测

| 项 | 预期 | 实测 |
| --- | --- | --- |
| `cargo test -p hive-integrations` | 132 passed | **132 passed**（21 + 8 + 14 arXiv + 5 + 15 + 30 + 4 Port Scanner + 7 scanners + 7 SimilarWeb + 5 Tech Stack + 12 Web Search + 4 contract），0 ignored |
| `check-tool-coverage.py` | `61/910 (14/110)` | `61/910 actions (14/110 modules ported)`，PASS |
| `check-doc-counts.py` | PASS | `doc-counts: PASS (132 passed; 61/910 …)` |
| 全工作区 | 2964 passed | `cargo test --workspace` → **2964 passed**，exit 0 |

## 逐项核验

| 项 | 结果 | 证据 |
| --- | --- | --- |
| 29 actions 注册 | PASS | `module_registers_all_29_actions` 断言 29；契约 `similarweb_tool` 29 action；`cases()` len 29 并与上游注册顺序一致 |
| 凭据 `similarweb → SIMILARWEB_API_KEY` | PASS | `credentials/similarweb.py` `env_var="SIMILARWEB_API_KEY"`；空/无凭据返回上游 `{"error","help"}`；测试 `every_action_reports_missing_credentials_before_validating_arguments` 对 29 action 逐个断言且不发请求 |
| 30s / 不跟随重定向 | PASS | 测试断言 `timeout=30s`、`!requests[0].follow_redirects`；上游 `httpx.get(timeout=30.0)` 默认不跟随 |
| query 顺序逐字保留 | PASS | 上游 harness 实测：traffic = `metrics,country,granularity,start_date,end_date,domain,web_source`；dedup = `domains,country,start_date`；Rust `cases()` 逐 action 断言同序；`every_action_returns_…` 覆盖全部 29 |
| header 顺序 | PASS | 上游 harness：`[api-key, Accept]`；Rust `expected_headers` 同序 |
| 错误字典 `HTTP error {status}: {body}` | PASS | 上游 harness 401/404/500 均返回 `HTTP error {status}: boom`（`raise_for_status` 统一分支，REG-079）；Rust `every_action_maps_401_404_and_5xx…` 对 29 action × 3 状态断言 |
| 超时/网络/非法 JSON | PASS | 上游 `except Exception` → `Request failed: {e}`；Rust timeout → `Request failed: timed out`（httpx `str(ReadTimeout)` 实测 `timed out`），网络/解码保持前缀 |
| 响应体原样返回 | PASS | 上游 `return response.json()`；Rust `<400` 时返回解析后的 JSON 原值；测试按 action 校验完整返回体 |

## 第十四轮判据结果（hive-integrations）

| 判据 | 结果 | 证据 |
| --- | --- | --- |
| V1 | PASS | fmt exit 0；`clippy -p hive-integrations --all-targets -- -D warnings` exit 0 |
| V2 | PASS | 132 passed；全工作区 2964 passed |
| V3 | PASS | 无 `todo!`/`unimplemented!` |
| V4 | PASS | 仅 `#![forbid(unsafe_code)]` |
| V5 | PASS | `similarweb.rs:3-6` Trace TOOL-03 + 上游/凭据路径 |
| V6 | PASS | 参数顺序/header/timeout/重定向/错误字典/凭据与上游一致 |
| V7 错误路径 | PASS | 无凭据、401/404/5xx、超时、网络、非法 JSON、缺参均返回上游形状 |
| V8 契约/文档 | PASS | 契约 29 action 对齐；REG-079 文本真实；STATUS §7 为 132 passed、`61/910 (14/110)`、14 模块 |
| V9 | PASS | 29-action 表驱动断言完整请求/返回；无 `assert!(true)`/`#[ignore]` |

## 缺陷与缺口

1. **记录性/轻微：** `api_key` 在 adapter 返回空字符串时不再回退 env（上游 `if credentials.get(...)` 为空会回退）；模块头已注明，属凭据 adapter 的既有约定。传输/JSON 解码文本为 Rust 库消息（ADR-003）。
2. B 部分（GAP-01 任务提醒）另见 `docs/verification/hive-tasks-reminders.md`（PASS）。

## 复跑命令

```sh
cd /Users/mac/hive/hive_rust

cd rust && cargo fmt --all --check \
  && cargo clippy -p hive-integrations --all-targets -- -D warnings \
  && cargo test -p hive-integrations && cd ..

uv run --no-project python scripts/gen-integration-tools.py --check
uv run --no-project python scripts/check-tool-coverage.py
bash scripts/check-contracts.sh
uv run --no-project python scripts/check-doc-counts.py

cd rust && cargo test --workspace && cd ..

grep -n "REG-079\|REG-080" docs/verification/regressions.md
```

---

# 第十五轮（A：news_tool + web_scrape_tool，Verdict: FAIL）

## 快照

**2026-11-30 23:37:56**，`HEAD = e388a7e`（working tree）。`news.rs` sha256 `ee883eab1cca…`、`web_scrape.rs` `8ff6d9049e05…`；`tools/mod.rs` 已接入 16 模块；REG-081/082/083 已登记。

## 预期 vs 实测

| 项 | 预期 | 实测 |
| --- | --- | --- |
| `cargo test -p hive-integrations` | 160 passed | **160 passed**（21 + 8 + 7 + 5 + 15 + 30 + 17 News + 4 Port Scanner + 7 SimilarWeb + 5 Tech Stack + 11 Web Scrape + 12 Web Search + 14 arXiv + 4 contract），0 ignored |
| `check-tool-coverage.py` | `69/910 (16/110)` | `69/910 actions (16/110 modules ported)`，PASS |
| `check-doc-counts.py` / 契约 | PASS | `doc-counts: PASS (160 passed; 69/910 …)`；`check-contracts.sh` PASS |
| 全工作区 | 3048 passed | **3048 passed**，exit 0 |

## 逐项核验

| 项 | 结果 | 证据 |
| --- | --- | --- |
| news 7 actions | PASS | `module_registers_all_seven_actions`；契约 `news_tool` 7 action；参数/默认值与上游一致 |
| NewsData archive 端点 | PASS | 提供 `from_date`/`to_date` 时用 `…/archive`；测试 `news_search_uses_the_archive_endpoint_for_dates` 断言 URL 与参数顺序 |
| NewsData/Finlight 429 重试（search/finlight） | PASS | `get_with_retry`/`post_with_retry` 1/2/4s、4 次；`status_errors_match_the_provider_dictionaries` 断言 429 时 4 次请求 |
| **`news_latest` 最新端点 429** | **FAIL** | 上游 `_fetch_latest` 是**单次** `httpx.get`（无重试循环），429 时直接返回 rate-limit 错误并转入 `_search_with_fallback`；Rust `fetch_latest` 调用 `get_with_retry`，对最新端点重试 4 次。瞬时 429→200 时上游改走搜索兜底、Rust 在 latest 成功；持续 429 时请求数 5 vs 8。测试 `news_latest_uses_the_news_endpoint_without_dates` 只覆盖 200，未覆盖 429 |
| sentiment 归一化 | PASS | 数值 clamp [-1,1]；`positive/negative/neutral`→1/-1/0；bool 视为 int；`sentiment or sentiment_score` 的 truthiness；测试 `news_sentiment_posts_to_finlight_and_normalises_scores` |
| Finlight 兜底/全失败 | PASS | primary NewsData 错误→Finlight；两者失败→`{"error":"All providers failed","providers":{...}}`；测试 `news_search_falls_back_to_finlight_after_a_newsdata_failure`、`all_providers_failed_keeps_both_error_dictionaries` |
| news 错误字典 | PASS | 401/429/422/其它；422 嵌套 `results.message`（NewsData）与顶层 `message`（Finlight）；测试 `newsdata_422_extracts_the_nested_message`、`status_errors_*` |
| web_scrape HTML→文本 | PASS（近似） | block/br→换行、按行压缩空白/空行、trim；测试 `scrapes_metadata_and_writes_the_cleaned_body`（REG-083 正则近似） |
| web_scrape 链接重写 | PASS | `[text](absolute)` + 前 50 条 `links`；`join_url` 解析根/相对/绝对；测试 `include_links_inlines_absolute_urls_and_returns_the_link_list` |
| web_scrape 落盘路径 | PASS | `HIVE_STORAGE_PATH/data` 否则 `HIVE_HOME/tool-artifacts` 否则 `~/.hive/tool-artifacts`；`web_scrape_<ms>_<safe_host>.txt`（host 净化 60 字）；测试断言路径与 0600 写入行为 |
| web_scrape robots.txt | PASS（边角近似） | `User-agent` 匹配/`Disallow`/`Allow`/空规则/`path=="*"` 与 Python `RobotFileParser` 前缀语义一致（已核对 CPython 源码：`applies_to: path=="*" or startswith`、首条命中胜出）；测试 allow/disallow。**边角**：Rust 在“`*` 组先于具体 UA 组”时优先具体组，Python 按首条命中；规则路径百分号处理亦略异，未测 |
| web_scrape SSRF 字面量 | PASS（记录性弱化） | 字面 IP（v4/v6 私有/回环/链路本地/文档/保留/组播/`100.64/10` 等）与 `localhost/.local/.internal` 拦截；**不做 DNS 解析、跟随重定向后不逐跳校验**——REG-082 如实登记；测试 `blocks_internal_targets_before_any_request` |
| web_scrape 状态/内容类型/传输错误 | PASS | 401/403/429 hint、非 HTML skip、`HTTP n: Failed to fetch URL`、`Request timed out`/`Browser error`；测试 `status_and_content_type_errors_match_upstream`、`transport_errors_and_missing_url_match_upstream` |

## 第十五轮判据结果（hive-integrations）

| 判据 | 结果 | 证据 |
| --- | --- | --- |
| V1 | PASS | fmt exit 0；`clippy -p hive-integrations` exit 0 |
| V2 | PASS | 160 passed；工作区 3048 passed |
| V3 | PASS | 无 `todo!`/`unimplemented!` |
| V4 | PASS | 仅 `#![forbid(unsafe_code)]` |
| V5 | PASS | news.rs/web_scrape.rs 顶部 Trace TOOL-03 + 上游路径 |
| V6 行为对等 | **FAIL** | `news_latest` 最新端点重试语义与上游不同（见缺陷 1）；其余项一致 |
| V7 错误路径 | PASS | 无凭据、422 嵌套消息、429、超时/网络、SSRF、robots、非 HTML、404 均返回上游形状 |
| V8 契约/文档 | PASS | 契约 69 action；STATUS §7 为 160 passed、`69/910 (16/110)`、16 模块；REG-081/082/083 文本真实 |
| V9 | PASS（带缺口） | 17+11 测试断言具体 JSON/请求；无 `assert!(true)`/`#[ignore]`；latest 429 未测 |

## 缺陷与缺口

1. **阻断（V6）：`news_latest` 最新端点被过度重试。** 上游 `news_tool.py::_fetch_latest` 单次 `httpx.get`，429 时返回 rate-limit 字典并转 `_search_with_fallback`；Rust `news.rs::fetch_latest` 使用 `get_with_retry`（最多 4 次）。后果：瞬时 429 时上游走搜索兜底、Rust 在 latest 重试后成功（结果/参数不同）；持续 429 时请求数 5 vs 8、时序不同。测试只覆盖 200，未见记录。建议 latest 端点改为单次请求（失败再兜底），或在模块头/REG 明确登记该偏离并补测试。
2. **轻微（未记录）：** web_scrape robots 在“`*` 组先于具体 UA 组”时 Rust 优先具体组（Python 首条命中）；规则路径百分号编码处理略有差异。均无测试。
3. **记录性：** REG-081（news 传输/JSON 文本）、REG-082（SSRF 无 DNS/逐跳校验）、REG-083（regex HTML、无 JS 渲染/SPA）如实登记，属已声明近似。
4. B 部分（GAP-05 `hive-senders`）另见 `docs/verification/hive-senders.md`（PASS）。

## 复跑命令

```sh
cd /Users/mac/hive/hive_rust

cd rust && cargo fmt --all --check \
  && cargo clippy -p hive-integrations --all-targets -- -D warnings \
  && cargo test -p hive-integrations && cd ..

uv run --no-project python scripts/gen-integration-tools.py --check
uv run --no-project python scripts/check-tool-coverage.py
bash scripts/check-contracts.sh
uv run --no-project python scripts/check-doc-counts.py

cd rust && cargo test --workspace && cd ..

grep -n "REG-081\|REG-082\|REG-083" docs/verification/regressions.md
```

---

# 第十六轮（A 修复复核，Verdict: FAIL）

## 快照

**2026-11-30 23:50:48**，`HEAD = e388a7e`（working tree）。`news.rs` sha256 `f9ef00727a4a…`、`web_scrape.rs` `90bf55da0be2…`、`behaviour_news.rs` `7c144edf02ec…`、`behaviour_web_scrape.rs` `817c2d7a2a4e…`；REG-087/088 已登记。

## 预期 vs 实测

| 项 | 预期 | 实测 |
| --- | --- | --- |
| `cargo test -p hive-integrations` | 162 passed | **162 passed**（22 单元 + 8 行为 + 7 扫描 + 5 CSV + 15 HTTP + 30 HuggingFace + 18 News + 4 Port Scanner + 7 SimilarWeb + 5 Tech Stack + 11 Web Scrape + 12 Web Search + 14 arXiv + 4 契约），0 ignored |
| `cargo test -p hive-senders` | 56 passed | 56 passed |
| `cargo test --workspace` | 3050 passed | **3050 passed**，exit 0 |
| 门禁 | 全绿 | fmt/clippy exit 0；gen `--check` 0；coverage `69/910 (16/110)` PASS；contracts PASS；doc-counts PASS |

## 两项修复复核

### 1. `news_latest` 单次请求 — 已正确修复

- 代码 `news.rs:666-688` `fetch_latest` 现为单次 `ctx.http.get(NEWSDATA_URL, …)`，非 200 返回 `newsdata_error`，由 handler 走搜索兜底。
- 测试 `news_latest_rate_limit_falls_back_after_a_single_request`：SequenceClient `429 → 200`，断言无 error、结果来自搜索、`client.calls()==2`。
- 本人上游 harness：`httpx.get` 第一次 429、第二次 200（搜索结果）时，上游 `news_latest` **共 2 次请求**（latest + search），返回搜索文章。与 Rust 一致。REG-087 文本真实。

### 2. robots 组优先级 — **修复方向错误（回归）**

CPython `RobotFileParser` 的真实语义（已读完整源码）：

```python
def _add_entry(self, entry):
    if "*" in entry.useragents:
        if self.default_entry is None:   # 第一个默认组生效
            self.default_entry = entry   # 含 * 的组 -> 默认组，最后才用
    else:
        self.entries.append(entry)       # 具体 UA 组 -> 文件顺序

def can_fetch(self, useragent, url):
    for entry in self.entries:           # 先具体组（文件顺序首个适用）
        if entry.applies_to(useragent):
            return entry.allowance(url)
    if self.default_entry:               # 最后才用 *
        return self.default_entry.allowance(url)
    return True
```

即 **含 `*` 的组永远最后考虑**，具体 UA 组优先（彼此按文件顺序取首个适用）。R16 改为“文件顺序首个适用组（含 `*`）”与此相反。

实测（CPython，精确输入）：
| 场景 | UA | CPython | Rust（R16） |
| --- | --- | --- | --- |
| A：`*` 组在前 `Disallow: /private`，HiveScaper 组在后 `Allow: /private` | `HiveScaper/1.0` | **True**（具体组 allow） | **False**（`*` 先命中 disallow） |
| B：HiveScaper 组在前 `Allow`，`*` 组在后 `Disallow` | `HiveScaper/1.0` | True | True |
| A | 泛 UA（非 HiveScaper） | False（只能用 `*`） | False |

Rust 内联测试 `robots_first_matching_group_wins`（`web_scrape.rs:1102`）断言 A → `!robots_allows(...)`（False），与其新实现一致、但**与 CPython 相反**；REG-088 的“CPython 取文件顺序第一个适用组（`*` 在前则 `*` 生效）”是**事实错误**。

**更正 R15 记录：** R15 的 minor #2（“Rust 优先具体组，Python 首条命中”）是我对 `can_fetch` 的误读——漏看了 `_add_entry` 把 `*` 归入 `default_entry` 并最后使用。R15 时 Rust 的“具体组优先、`*` 默认组最后”其实与 CPython 一致；R16 的改动引入了回归。

正确修复：解析时把含 `*` 的组归入默认组（第一个生效，后续 `*` 组丢弃），其余组按文件顺序；`can_fetch` 先遍历具体组（首个适用者返回其 allowance），再默认组，最后允许；同步修正测试与 REG-088。

## 第十六轮判据结果（hive-integrations）

| 判据 | 结果 | 证据 |
| --- | --- | --- |
| V1 | PASS | fmt exit 0；clippy exit 0 |
| V2 | PASS | 162 passed；senders 56；workspace 3050 |
| V3 | PASS | 无 `todo!`/`unimplemented!` |
| V4 | PASS | 仅 `#![forbid(unsafe_code)]` |
| V5 | PASS | news.rs/web_scrape.rs 顶部 Trace + 上游路径 |
| V6 行为对等 | **FAIL** | robots 组优先级与 CPython 相反（`*` 默认组应最后）；news_latest 已一致 |
| V7 错误路径 | PASS | latest 429 兜底、robots/SSRF/状态错误路径均返回上游形状 |
| V8 契约/文档 | **FAIL（文本）** | STATUS §7 的 crate 测试/覆盖率一致（162/69/16），但 `STATUS.md:157` 仍写“全工作区 **3048 passed**”，实测 **3050**；REG-088 对 CPython 语义的描述错误 |
| V9 | **FAIL** | 新增 `robots_first_matching_group_wins` 断言了与上游相反的期望 |

## 缺陷与缺口

1. **阻断（V6/V8/V9）：robots 组优先级修复方向错误。** CPython `_add_entry` 将含 `*` 的组作为 `default_entry` 最后使用；R16 改为文件顺序首个适用组，导致“`*` 组在具体 UA 组之前”时错误地禁用/放行。实测 A 场景 CPython=True、Rust=False；新测试与 REG-088 固化了错误期望。应恢复“具体组优先（文件顺序）、`*` 默认组最后”的语义（即 R15 的实现），并修正测试与 REG-088。
2. **轻微（V8 文本）：** `STATUS.md:157`（GAP-05 senders 行）仍写“全工作区 3048 passed”，实测 **3050**（R16 新增 2 个测试）；协调者称 STATUS 已更新为 3050，但文件未更新。建议改为 3050。
3. **记录性更正：** R15 minor #2 为 verifier 误读，特此更正；不计为实现方缺陷。
4. `news_latest` 单次请求修复已用上游 harness 确认（2 次请求、结果来自搜索），REG-087 正确。
5. B（GAP-05 `hive-senders`）上一轮已 PASS，无需重验。

## 复跑命令

```sh
cd /Users/mac/hive/hive_rust

cd rust && cargo fmt --all --check \
  && cargo clippy -p hive-integrations -p hive-senders --all-targets -- -D warnings \
  && cargo test -p hive-integrations \
  && cargo test -p hive-senders \
  && cargo test --workspace && cd ..

uv run --no-project python scripts/gen-integration-tools.py --check
uv run --no-project python scripts/check-tool-coverage.py
bash scripts/check-contracts.sh
uv run --no-project python scripts/check-doc-counts.py

# robotparser 语义对照
python3 - <<'PY'
import urllib.robotparser as rp
p=rp.RobotFileParser()
p.parse("User-agent: *\nDisallow: /private\n\nUser-agent: HiveScaper\nAllow: /private\n".splitlines())
print(p.can_fetch("HiveScaper/1.0", "/private/x"))  # True in CPython
PY
```

---

# 第十七轮（robots 修复复核，Verdict: FAIL）

## 快照

**2026-12-01 00:00 前后**（工作区 mtime 2026-11-30 23:55:49），`HEAD = e388a7e`（working tree）。`web_scrape.rs` sha256 `d82610d24678…`；`STATUS.md`、`regressions.md` mtime 23:55:49。

## 预期 vs 实测

| 项 | 预期 | 实测 |
| --- | --- | --- |
| `cargo test -p hive-integrations` | 162 passed | **162 passed**，0 failed、0 ignored |
| `cargo test -p hive-senders` | 56 passed | 56 passed |
| `cargo test --workspace` | 3050 passed | **3050 passed**，exit 0 |
| 门禁 | 全绿 | fmt 0、clippy 0、gen `--check` 0、`check-contracts.sh` PASS、`check-doc-counts.py` PASS、覆盖率 `69/910 (16/110)` |
| STATUS §7 | 3050 passed | `STATUS.md:157` 现为“全工作区 **3050 passed**” ✓ |

## robots 组优先级复核

实现 `web_scrape.rs::robots_allows` 现按 CPython `_add_entry`/`can_fetch`：
- 具体 UA 组按文件顺序优先，首个适用者返回其 allowance；
- 含 `*` 的组作为 `default_entry`（首个生效，后续 `*` 组忽略），仅当无具体组适用时使用；
- 都不适用 → 允许。

本人用 CPython `RobotFileParser` 实测（与 Rust 内联测试 `robots_specific_agent_wins_over_the_default_group` 对照）：

| 场景 | UA | CPython 实测 | Rust 测试期望 | 结论 |
| --- | --- | --- | --- | --- |
| A：`*` 在前 Disallow /private，HiveScaper 在后 Allow /private | HiveScaper/1.0 | **True** | True | 一致 |
| B：HiveScaper 在前 Disallow /private，`*` 在后 Allow | HiveScaper/1.0 | **False** | False | 一致 |
| C：仅 `*` Disallow /private | HiveScaper/1.0 | **False** | False | 一致 |
| D：仅 HiveScaper Allow /public，请求 /private/x | HiveScaper/1.0 | **True** | True | 一致 |
| A（泛 UA） | Mozilla/5.0 | False | （默认组） | 一致 |
| 混合组 `*`+具体 Disallow | HiveScaper/1.0 | False | （默认组） | 一致 |
| 两个 `*` 组（首个 Disallow /a） | HiveScaper/1.0 | False | （首个默认） | 一致 |

行为层面 **PASS**，R16 引入的回归已消除；R16 的 R15 误判更正保留在本报告记录中。

## 第十七轮判据结果（hive-integrations）

| 判据 | 结果 | 证据 |
| --- | --- | --- |
| V1 | PASS | fmt exit 0；clippy exit 0 |
| V2 | PASS | 162 passed；senders 56；workspace 3050 |
| V3 | PASS | 无 `todo!`/`unimplemented!` |
| V4 | PASS | 仅 `#![forbid(unsafe_code)]` |
| V5 | PASS | web_scrape.rs 顶部 Trace + 上游路径 |
| V6 行为对等 | PASS | robots 四种组合 + 3 项边角与 CPython 实测一致；news_latest 已一致 |
| V7 错误路径 | PASS | robots 默认组/无规则/泛 UA 路径均正确 |
| V8 契约/文档 | **FAIL（文本）** | STATUS 3050 已修复；但 `regressions.md:94` REG-088 的“问题/原因”列仍写“CPython `can_fetch` 取**文件顺序第一个适用组**（`*` 在前则 `*` 生效）”“误实现为 specific-UA 优先”——这与实际 CPython（`_add_entry` 把 `*` 归默认组最后用）相反，且与同行“已修：恢复 `_add_entry` 语义”**自相矛盾**；也未如协调者所述“承认 R15 的误判与 R16 引入的回归” |
| V9 | PASS | `robots_specific_agent_wins_over_the_default_group` 断言四种组合且与 CPython 一致；无 `assert!(true)`/`#[ignore]` |

## 缺陷与缺口

1. **阻断（V8，仅文档）：REG-088 文本仍含错误的 CPython 描述。** `regressions.md:94` 的“问题”列称 CPython 取文件顺序第一个适用组（`*` 在前则 `*` 生效），“原因”列称“误实现为 specific-UA 优先”——两者都与 CPython 实际相反（`_add_entry` 把含 `*` 的组放入 `default_entry` 最后使用，具体 UA 组优先）。同行“已修（R16 二次更正）：恢复 CPython `_add_entry` 语义”才是正确表述，前后矛盾，且未明确记录“R15 verifier 误判 → R16 首次改动是回归 → R17 恢复”。
   建议改为类似：“R15 verifier 误读 `can_fetch` 的 first-match 措辞；R16 改为文件顺序首个适用组（回归）；R17 恢复 `_add_entry` 语义：具体 UA 组按文件顺序优先，含 `*` 的组仅作默认组最后使用（首个默认生效）。”即“问题”列应描述 **R16 回归**，而非误述 CPython。
2. 行为、测试、门禁、STATUS 计数均已正确；B（hive-senders）无需重验。

## 复跑命令

```sh
cd /Users/mac/hive/hive_rust

cd rust && cargo fmt --all --check \
  && cargo clippy -p hive-integrations -p hive-senders --all-targets -- -D warnings \
  && cargo test -p hive-integrations \
  && cargo test -p hive-senders \
  && cargo test --workspace && cd ..

uv run --no-project python scripts/check-tool-coverage.py
bash scripts/check-contracts.sh
uv run --no-project python scripts/check-doc-counts.py

# CPython 四种组合
python3 - <<'PY'
import urllib.robotparser as rp
def c(rules, ua, url):
    p=rp.RobotFileParser(); p.parse(rules.splitlines()); return p.can_fetch(ua,url)
A="User-agent: *\nDisallow: /private\n\nUser-agent: HiveScaper\nAllow: /private\n"
B="User-agent: HiveScaper\nDisallow: /private\n\nUser-agent: *\nAllow: /private\n"
print(c(A,"HiveScaper/1.0","/private/x"))  # True
print(c(B,"HiveScaper/1.0","/private/x"))  # False
PY
```

---

# 第十八轮（收口，Verdict: PASS）

## 快照

**2026-12-01 00:04 前后**，`HEAD = e388a7e`（working tree）。`docs/verification/regressions.md` mtime 2026-11-30 23:55:49 / 00:03:14；`STATUS.md` mtime 23:55:49。本次为续跑（上一轮曾因 API 502 中断，第十八轮结果由本轮补写）。

## 预期 vs 实测

| 项 | 预期 | 实测 |
| --- | --- | --- |
| `cargo test -p hive-integrations` | 162 passed | **162 passed**，0 failed、0 ignored |
| `cargo test -p hive-senders` | 56 passed | 56 passed |
| `cargo test --workspace` | 3050 passed | **3050 passed**，exit 0 |
| fmt / 两 crate clippy | exit 0 | fmt 0；`clippy -p hive-integrations -p hive-senders --all-targets -- -D warnings` 0 |
| gen `--check` / coverage / contracts / doc-counts | 全绿 | gen 0；`69/910 (16/110)` PASS；contracts PASS；`doc-counts: PASS (162 passed; 69/910 …)` |

## REG-088 文本复核

`regressions.md:94` 现为：

> web_scrape robots 组优先级经历两轮反复：R15 verifier 误读 CPython 语义，要求“文件顺序首个适用组”；R16 照做后引入回归（`*` 在前时会覆盖具体 UA 组）。CPython 实际为 `_add_entry` 把含 `*` 的组归入 `default_entry` 最后使用，具体 UA 组按文件顺序优先 | R15 误判被直接采信，缺少对 CPython 源码的交叉验证 | 已修（R17 最终）：恢复具体 UA 优先、`*` 作默认组；`robots_specific_agent_wins_over_the_default_group` 覆盖四种组合；R17 verifier 用 CPython 六场景实测逐项一致。

核对结论：
- 描述与 CPython `RobotFileParser._add_entry`/`can_fetch` 一致（含 `*` 的组 → `default_entry` 最后使用；具体 UA 组按文件顺序优先）。✓
- 准确记录了 R15 verifier 误读 → R16 回归 → R17 恢复的历史，不再自相矛盾。✓
- “六场景实测”与 R17 的实际对照一致（四种必需组合 + 泛 UA/混合组/两个 `*` 组边角；其中 ≥6 个场景逐项吻合）。✓
- 与代码 `robots_allows`（具体组文件顺序优先、`*` 默认组最后、首个默认生效）及测试 `robots_specific_agent_wins_over_the_default_group` 一致。✓

## 第十八轮判据结果（hive-integrations）

| 判据 | 结果 | 证据 |
| --- | --- | --- |
| V1 构建与 lint | PASS | fmt exit 0；clippy exit 0 |
| V2 测试 | PASS | 162 passed；senders 56；workspace 3050 |
| V3 无桩 | PASS | 无 `todo!`/`unimplemented!` |
| V4 无 unsafe | PASS | 仅 `#![forbid(unsafe_code)]` |
| V5 追踪标注 | PASS | news.rs/web_scrape.rs 等顶部 Trace + 上游路径 |
| V6 行为对等 | PASS | robots 四种组合 + 边角与 CPython 实测一致（R17），news_latest 单次请求一致（R16） |
| V7 错误路径 | PASS | latest 429 兜底、robots/SSRF/状态错误路径均返回上游形状 |
| V8 治理文档 | PASS | REG-088 文本准确、不自相矛盾；STATUS §7 为 162 passed、`69/910 (16/110)`、全工作区 3050 |
| V9 测试质量 | PASS | `robots_specific_agent_wins_over_the_default_group` 断言四种组合；无 `assert!(true)`/`#[ignore]` |

## 最终结论

- 历史：R1 FAIL → R2 PASS → R3–R6 FAIL → R7 PASS → R8 FAIL → R9 FAIL → R10 PASS → R11 FAIL → R12 FAIL → R13 PASS → R14 PASS → R15 FAIL → R16 FAIL → R17 FAIL → **R18 PASS**。
- R17 唯一剩余项（REG-088 文本矛盾）已消除；代码、测试、门禁、STATUS 与 REG 台账一致。
- B（GAP-05 `hive-senders`）已于 R15 独立验收 PASS（`docs/verification/hive-senders.md`）。

## 剩余问题

无阻断问题。已登记记录性差异（REG-056/070/072/079/081–088 等）按 ADR-003 处理，不影响 PASS。

## 复跑命令

```sh
cd /Users/mac/hive/hive_rust

cd rust && cargo fmt --all --check \
  && cargo clippy -p hive-integrations -p hive-senders --all-targets -- -D warnings \
  && cargo test -p hive-integrations \
  && cargo test -p hive-senders \
  && cargo test --workspace && cd ..

uv run --no-project python scripts/gen-integration-tools.py --check
uv run --no-project python scripts/check-tool-coverage.py
bash scripts/check-contracts.sh
uv run --no-project python scripts/check-doc-counts.py

sed -n '94p' docs/verification/regressions.md
```

---

# 第十九轮（dns_security + ssl_tls，Verdict: FAIL）

## 快照

**2026-12-01 08:55–09:15**，`HEAD = 54c86ad`（working tree）。`dns_security.rs` sha256 `e783fa72b99c…`、`ssl_tls.rs` `ccc146979424…`、`behaviour_dns.rs` `2c095fa17c29…`、`behaviour_ssl.rs` `ca6b0fa6272e…`；DER fixture `tests/fixtures/hive_test_cert.der` 824B。`Cargo.toml` 固定依赖与 `Cargo.lock` 一致：`hickory-resolver 0.26.4`、`rustls 0.23.46`、`x509-parser 0.18.1`、`webpki-roots 1.0.12`、`sha2 0.10.9`；ADR-021 已回写同样版本。

## 预期 vs 实测

| 项 | 预期 | 实测 |
| --- | --- | --- |
| `cargo test -p hive-integrations` | 182 passed | **182 passed**（28 单元 + 8 行为 + 14 arXiv + 5 CSV + 5 DNS + 15 HTTP + 30 HuggingFace + 18 News + 4 Port Scanner + 7 扫描 + 7 SimilarWeb + 9 SSL/TLS + 5 Tech Stack + 11 Web Scrape + 12 Web Search + 4 契约），0 ignored |
| `cargo test --workspace` | 3070 passed | **3070 passed**，exit 0 |
| fmt / clippy | exit 0 | fmt 0；`clippy -p hive-integrations -p hive-senders --all-targets -- -D warnings` 0 |
| gen / coverage / contracts / doc-counts | 全绿 | gen 0；`71/910 (18/110)` PASS；contracts PASS；`doc-counts: PASS (182 passed; 71/910 …)` |

## DNS 复核

| 项 | 结果 | 证据 |
| --- | --- | --- |
| SPF 策略优先级与 issue 文本 | PASS | `~all`(softfail)/`-all`(hardfail)/`+all`(pass_all)/`?all`(neutral)/无 all，逐字与上游一致（`spf_policy_variants_match_upstream_issue_texts`） |
| DMARC `p=` 语义 | PASS | 默认 none、`p=none` 有 issue、quarantine/reject 无 issue、缺 `p=` → none（`dmarc_policy_variants_and_missing_records`） |
| DKIM selector 集合 | PASS | 8 个 selector，found/missing 与上游顺序一致 |
| DNSSEC / MX / CAA / grade_input | PASS | DNSKEY→enabled；MX `"{pref} {exchange}"`；CAA 用 dnspython 实测 `0 issue "letsencrypt.org"` 一致；TXT 多串 `"a" "b"` 一致；grade_input 7 项一致 |
| AXFR 判定 | PASS（正常路径） | NS 解析失败 → `{"vulnerable":false,"error":"Could not resolve NS records"}`；首个 NS 失败、第二个成功；REG-091 近似 |
| **AXFR 零节点真值** | **FAIL（边角）** | Rust 需 `record_count>0` 才判 vulnerable；上游 `if zone:` —— 实测 `dns.zone.Zone` **没有 `__len__`**，空 Zone 为**真值**，故上游对“成功但 0 节点”的 AXFR 会报 vulnerable（record_count=0）。测试注释“zero-node zone is falsy in Python”不成立。实际 0 节点 AXFR 几乎不可达 |
| REG-091 | PASS | hickory 替代 libc、AXFR 最小实现、record_count 近似、5s 总超时：文本真实 |

## SSL/TLS 复核

| 项 | 结果 | 证据 |
| --- | --- | --- |
| 有效证书路径（字段/有效期/SAN/指纹/自签/TLS 版本/套件/bits/弱套件/过期/grade_input） | PASS | 测试与上游文本一致；`anon` 大写 quirk 保留；`cipher_bits` 由套件名推导（REG-090）；DER fixture 解析 subject/issuer/SAN 正确 |
| 错误文本/端口越界/缺参 | PASS | 超时/拒绝/其它错误文案一致；端口越界 `port must be 0-65535`（REG-092）；缺参 `{"error"}`（REG-093） |
| **证书校验失败回退路径** | **FAIL** | 上游 `SSLCertVerificationError` 后改用 `CERT_NONE` 重连，此时 Python `getpeercert()` **返回 `{}`**（本地实测：`repr == {}`，而 `getpeercert(binary_form=True)` 有 767B DER）。因此上游返回 `subject=""`、`issuer=""`、`not_before=""`、`not_after=""`、`san=[]`、`self_signed=true`、`cert_valid=false`，issues = [critical 校验失败, **high 自签**]，指纹为真实 DER 的 SHA-256。Rust `parse_certificate` 解析真实 DER → subject/issuer/日期/SAN 均真实、`self_signed` 按真实 DN（非自签为 false）、`cert_valid` 保持 true（除非过期），只追加校验失败一条 issue。本人直接运行上游 `ssl_tls_scan` 对本地自签服务得到上述结果（见复跑命令）。对“过期/主机名不匹配的真实 CA 证书”差异最明显 |

## 第十九轮判据结果（hive-integrations）

| 判据 | 结果 | 证据 |
| --- | --- | --- |
| V1 | PASS | fmt 0；clippy 0 |
| V2 | PASS | 182 passed；workspace 3070 |
| V3 | PASS | 无 `todo!`/`unimplemented!` |
| V4 | PASS | 仅 `#![forbid(unsafe_code)]`（新依赖均纯 Rust） |
| V5 | PASS | dns_security.rs / ssl_tls.rs 顶部 Trace + 上游路径 |
| V6 行为对等 | **FAIL** | SSL 校验失败回退的证书字段/`self_signed`/`cert_valid`/issues 与上游不同；DNS AXFR 零节点真值边角 |
| V7 错误路径 | PASS | 域名/主机名缺失、端口越界、连接超时/拒绝、DNS NS 失败均有对应错误 |
| V8 契约/文档 | PASS（附注） | 契约 `71/910 (18/110)`，dns_security_scan/ssl_tls_scan 参数正确；REG-089..093 文本真实，但**未记录**校验失败回退的证书语义差异（建议补 REG）。STATUS §7 的 GAP-05 行仍写“全工作区 3050 passed”，实测 3070（轻微） |
| V9 测试质量 | **FAIL** | `verification_failure_becomes_a_critical_finding` 断言 `cert_valid=true` 且仅 1 条 issue，与上游（`cert_valid=false`、2 条 issue、空 subject）相反；`zone_transfer_boundaries_and_error_paths` 的零节点真值注释错误 |

## 缺陷与缺口

1. **阻断（V6/V9）：SSL 证书校验失败回退的证书语义与上游不同。** 上游在 `CERT_NONE` 下 `getpeercert()` 返回 `{}`，故 subject/issuer/日期为空、`san=[]`、`self_signed=true`、`cert_valid=false`，并追加 "Self-signed certificate detected"（high）；Rust 解析真实 DER，返回真实字段、`self_signed` 按真实 DN、`cert_valid` 可能仍为 true，且无自签 find。建议按上游语义实现（校验失败时置空证书字段、`self_signed=true`、让自签分支追加 issue/置 `cert_valid=false`），或在 REG 明确记录为有意偏离并修正测试期望。
2. **轻微（V6/文档）：DNS AXFR 零节点真值假设错误。** `dns.zone.Zone` 无 `__len__`，空 Zone 为真值；上游对 0 节点成功 AXFR 会报 vulnerable，Rust 要求 `record_count>0`。实际不可达，但测试注释与行为需更正/记录。
3. **轻微（文档）：** `STATUS.md:157`（GAP-05 行）仍写“全工作区 3050 passed”，实测 3070。
4. **记录性：** REG-089（TLS 文本/信任源）、REG-090（套件名/bits）、REG-091（DNS hickory/AXFR）、REG-092（端口越界）、REG-093（缺参信封）均文本真实；但缺一条记录校验失败回退的证书语义差异。

## 复跑命令

```sh
cd /Users/mac/hive/hive_rust

cd rust && cargo fmt --all --check \
  && cargo clippy -p hive-integrations -p hive-senders --all-targets -- -D warnings \
  && cargo test -p hive-integrations \
  && cargo test --workspace && cd ..

uv run --no-project python scripts/check-tool-coverage.py
bash scripts/check-contracts.sh
uv run --no-project python scripts/check-doc-counts.py

# 上游校验失败回退语义（本地自签 TLS，离线）：
#   openssl req -x509 -newkey rsa:2048 -days 1 -nodes -subj "/CN=localhost" \
#     -addext "subjectAltName=DNS:localhost" -keyout key.pem -out cert.pem
#   用 PROTOCOL_TLS_SERVER 起服务；上游 ssl_tls_scan 先校验失败、再 CERT_NONE 重连；
#   实测 getpeercert() == {}，结果 certificate.subject/issuer 为空、self_signed=true、
#   cert_valid=false、issues 含 critical 校验失败 + high 自签。
```

---

# 第二十轮（R19 修复复核，Verdict: PASS）

## 快照

**2026-12-01 09:30**，`HEAD = 54c86ad`（working tree）。`ssl_tls.rs` sha256 `9e044425491a…`、`dns_security.rs` `10e197c35107…`、`behaviour_ssl.rs` `4e86e17d5cc3…`、`behaviour_dns.rs` `6ee05113d8a3…`；REG-095/096 已登记。

## 预期 vs 实测

| 项 | 预期 | 实测 |
| --- | --- | --- |
| `cargo test -p hive-integrations` | 182 passed | **182 passed**，0 failed、0 ignored |
| `cargo test --workspace` | 3070 passed | **3070 passed**，exit 0 |
| fmt / clippy | exit 0 | fmt 0；`clippy -p hive-integrations -p hive-senders --all-targets -- -D warnings` 0 |
| gen / coverage / contracts / doc-counts | 全绿 | gen 0；`71/910 (18/110)` PASS；contracts PASS；`doc-counts: PASS (182 passed; …)` |
| STATUS §7 | 3070 | `STATUS.md:157` 现为“全工作区 **3070 passed**” ✓ |

## R19 两项修复复核

### 1. SSL 证书校验失败回退语义（REG-095）— 已修复

- 代码 `ssl_tls.rs:549-598`：`verification_failed` 时 `subject/issuer/not_before_raw/not_after_raw` 置空、`not_before/not_after=None`、`san=[]`、`self_signed=true`；`days_until_expiry=null`；指纹仍由真实 DER 计算。后续 `self_signed` 分支追加 high 自签并置 `cert_valid=false`。
- 测试 `verification_failure_becomes_a_critical_finding` 断言：2 条 issue（critical 校验失败 + high 自签）、`subject/issuer/not_before/not_after=""`、`days_until_expiry=null`、`san=[]`、`self_signed=true`、`cert_valid=false`、指纹非空。定向 `--exact` 运行 **1 passed**。
- 本人直接运行上游 `ssl_tls_scan` 对本地自签 TLS 服务（先校验失败、再 CERT_NONE 重连），输出与之逐字段一致：`subject=""`、`issuer=""`、日期 `""`、`days_until_expiry=null`、`san=[]`、`self_signed=true`、`cert_valid=false`、issues 两条、指纹非空。

### 2. DNS AXFR 零节点（REG-096）— 已修复

- 代码 `dns_security.rs:461-475`：`try_zone_transfer` 返回 `Some(record_count)`（含 0）即报 `vulnerable=true`，不再要求 `record_count>0`。与上游 `if zone:`（`dns.zone.Zone` 无 `__len__`，空 Zone 为真值）一致。
- 测试 `zone_transfer_boundaries_and_error_paths` 对 `Some(0)` 断言 `vulnerable=true`；定向 `--exact` 运行 **1 passed**。

## 第二十轮判据结果（hive-integrations）

| 判据 | 结果 | 证据 |
| --- | --- | --- |
| V1 | PASS | fmt 0；clippy 0 |
| V2 | PASS | 182 passed；workspace 3070 |
| V3 | PASS | 无 `todo!`/`unimplemented!` |
| V4 | PASS | 仅 `#![forbid(unsafe_code)]` |
| V5 | PASS | dns_security.rs / ssl_tls.rs 顶部 Trace + 上游路径 |
| V6 行为对等 | PASS | 校验失败回退字段/issues/grade_input 与上游实测一致；AXFR 零节点与上游真值一致；SPF/DMARC/DKIM/DNSSEC/MX/CAA、有效证书路径此前已确认 |
| V7 错误路径 | PASS | 端口越界、连接超时/拒绝、DNS NS 失败、缺参均已覆盖 |
| V8 契约/文档 | PASS | 契约 `71/910 (18/110)`；REG-095/096 文本真实；STATUS 3070 与实测一致 |
| V9 测试质量 | PASS | 两处修复测试断言具体值；无 `assert!(true)`/`#[ignore]` |

## 最终结论

- 历史：R1 FAIL → R2 PASS → R3–R6 FAIL → R7 PASS → R8 FAIL → R9 FAIL → R10 PASS → R11 FAIL → R12 FAIL → R13 PASS → R14 PASS → R15 FAIL → R16 FAIL → R17 FAIL → R18 PASS → R19 FAIL → **R20 PASS**。
- R19 两项阻断均已消除；代码、测试、上游 harness、门禁、STATUS 与 REG 台账一致。

## 剩余问题

无阻断问题。已登记记录性差异：REG-089（TLS 文本/信任源）、REG-090（套件名/bits）、REG-091（DNS hickory/AXFR）、REG-092（端口越界）、REG-093（缺参信封）、REG-095（校验失败回退语义，现已按上游实现）、REG-096（AXFR 零节点，现已按上游实现）。B（GAP-05 `hive-senders`）已独立 PASS。

## 复跑命令

```sh
cd /Users/mac/hive/hive_rust

cd rust && cargo fmt --all --check \
  && cargo clippy -p hive-integrations -p hive-senders --all-targets -- -D warnings \
  && cargo test -p hive-integrations \
  && cargo test --workspace && cd ..

uv run --no-project python scripts/gen-integration-tools.py --check
uv run --no-project python scripts/check-tool-coverage.py
bash scripts/check-contracts.sh
uv run --no-project python scripts/check-doc-counts.py

# 上游校验失败回退语义（本地自签 TLS，离线）：
#   openssl req -x509 -newkey rsa:2048 -days 1 -nodes -subj "/CN=localhost" \
#     -addext "subjectAltName=DNS:localhost" -keyout key.pem -out cert.pem
#   PROTOCOL_TLS_SERVER 起服务；ssl_tls_scan 先校验失败再 CERT_NONE 重连；
#   结果 certificate 字段为空、self_signed=true、cert_valid=false、issues 两条、指纹非空。
```

---

# 第二十一轮（DB 批次 + BigQuery OAuth，Verdict: FAIL）

## 快照

**2026-12-01 10:25**，`HEAD = 6e49a0d`（working tree）。`bigquery.rs` sha256 `5a9360a974bf…`、`snowflake.rs` `2e400b216757…`、`azure_sql.rs` `f590d07f3ac0…`、`redshift.rs` `0af8a5754bcc…`、`behaviour_bigquery_auth.rs` `7bc5aa03ab4d…`；固定依赖 `ring =0.17.14`、`base64 =0.22.1`（ADR-023）。

## 预期 vs 实测

| 项 | 预期 | 实测 |
| --- | --- | --- |
| `cargo test -p hive-integrations` | 233 passed | **233 passed**（29 单元 + 8 行为 + 14 arXiv + 11 Azure SQL + 12 BigQuery + 7 BigQuery Auth + 5 CSV + 5 DNS + 15 HTTP + 30 HuggingFace + 18 News + 4 Port Scanner + 10 Redshift + 7 扫描 + 7 SimilarWeb + 10 Snowflake + 9 SSL/TLS + 5 Tech Stack + 11 Web Scrape + 12 Web Search + 4 契约），0 ignored |
| `cargo test --workspace` | 3121 passed | **3121 passed**，exit 0 |
| fmt / clippy | 0 | fmt 0；`clippy -p hive-integrations -p hive-senders --all-targets -- -D warnings` 0 |
| gen / coverage / contracts / doc-counts | 全绿 | gen 0；`86/910 (22/110)` PASS；contracts PASS；`doc-counts: PASS (233 passed; 86/910 …)` |
| 契约 | bigquery 2 / snowflake 3 / azure_sql 5 / redshift 5 | 与实测一致 |

## 逐项核验

| 模块 | 结果 | 证据 |
| --- | --- | --- |
| Snowflake（3） | PASS | headers/body 顺序一致；查询超时 `max(timeout+10,30)`（测试 `timeout=5→30`；代码对 60→70 与上游公式一致）；200→complete 投影/100 行截断、202→running、422→error、其它 `HTTP n: body[:500]`；配置/校验/错误文本一致 |
| Azure SQL（5） | PASS | `api-version=2023-08-01`、订阅/资源组 URL、`>=400` 文本、server/database/firewall 字段投影、必填校验、路径百分号编码一致 |
| Redshift（5） | PASS | **SigV4 固定向量用 Python `hmac`/`hashlib` 独立复算，签名 `2c67b3dd…8412` 与测试完全一致**；字段 union（isNull/stringValue/…）、100 行截断、5 个 action 投影、`HTTP n: body[:500]`、`Error or None` 一致；REG-099 紧凑 JSON 已登记 |
| BigQuery REST 查询/描述 | PASS（附注） | SQL 写关键字在去注释后拦截；`max_rows` 边界；`totalRows`/`rows_returned`/`query_truncated`、schema 投影、分页与一次轮询、INTEGER/FLOAT/BOOLEAN 还原及 REPEATED/RECORD 重建、describe_dataset 两次 GET、错误字典（auth/permission/not-found/query failed）与 500 截断一致 |
| BigQuery OAuth 声明/表单/缓存/项目优先级 | PASS | JWT claims `iss/scope/aud/iat/exp(3600)`、`grant_type`+`assertion` 表单、`Content-Type: application/x-www-form-urlencoded`、30s 超时；项目优先级 参数→`BIGQUERY_PROJECT_ID`→服务账号 `project_id`；进程内缓存（sha256 键/32/提前 60s）；REG-097/098 已登记。**JWT 头有差异（见缺陷 1）** |

## 第二十一轮判据结果（hive-integrations）

| 判据 | 结果 | 证据 |
| --- | --- | --- |
| V1 | PASS | fmt 0；clippy 0 |
| V2 | PASS | 233 passed；workspace 3121 |
| V3 | PASS | 无 `todo!`/`unimplemented!` |
| V4 | PASS | 仅 `#![forbid(unsafe_code)]`；`ring`/`base64` 无 unsafe 暴露 |
| V5 | PASS | 四个 DB 模块顶部 Trace + 上游路径 |
| V6 行为对等 | **FAIL** | BigQuery JWT 头缺少 `kid`（google-auth 在 `private_key_id` 存在时加入）；另类型还原与轮询上限为未登记近似 |
| V7 错误路径 | PASS | 配置/必填/HTTP/传输/JSON 错误均有显式错误字典（REG-100） |
| V8 契约/文档 | PASS（附注） | 契约 `86/910 (22/110)`；REG-097..100 文本真实；但**未登记** JWT `kid` 与类型/轮询近似。STATUS §7 数字（233/3121/86）与实测一致 |
| V9 测试质量 | **FAIL** | `behaviour_bigquery_auth` 的 fixture 含 `"private_key_id": "fake-key-id"`，但 `assert_token_body` 断言 JWT 头恰为 `{"alg":"RS256","typ":"JWT"}`，固化了缺少 `kid` 的偏差 |

## 缺陷与缺口

1. **阻断（V6/V9）：BigQuery JWT 头缺少 `kid`。** google-auth 的 `jwt.encode` 在 signer 的 `key_id`（服务账号 `private_key_id`）非空时会写入 `header["kid"]`；本地以 google-auth 实测：带 `key_id` 的 signer 产出 `{"typ":"JWT","alg":"RS256","kid":"fake-key-id"}`。Rust `signed_jwt` 固定为 `{"alg":"RS256","typ":"JWT"}` 并忽略 `private_key_id`；测试 fixture 含 `private_key_id` 却断言无 `kid`。Go 参考 `bigquery.go:221` 同样省略 `kid`，但任务要求对照 google-cloud-bigquery 鉴权语义。建议：解析 `private_key_id` 并在非空时加入 `kid`；或在 ADR/REG 明确记录“对齐 Go、省略 kid”的偏离并修正测试期望。
2. **轻微（V6/文档）：类型还原不完整。** Rust 仅把 INTEGER/FLOAT/BOOLEAN 还原为 JSON 数字/布尔，REPEATED/RECORD 重建；DATE/TIME/DATETIME/TIMESTAMP/NUMERIC/BIGNUMERIC/BYTES/JSON/GEOGRAPHY 仍为 REST 字符串，而 `google-cloud-bigquery` 返回原生 `date/time/datetime/Decimal/bytes/dict`，经 FastMCP 序列化后可能与字符串编码不同。模块头已注明仅数字/布尔转换，但 REG-097..100 未登记。
3. **轻微（V6/文档）：未完成查询轮询上限。** Rust 最多轮询 `MAX_POLL_ATTEMPTS=10`（每次 sleep 1s）后返回错误 `BigQuery query did not complete within 30 seconds`；上游 `job.result()` 会等待完成（无固定上限），且文案“30 seconds”与实际约 10s 不符。未登记。
4. **记录性：** REG-097（ADC/scope/universe/quota）、REG-098（缓存策略）、REG-099（SigV4 长期密钥/紧凑 JSON）、REG-100（传输异常/错误截断）均文本真实。

## 复跑命令

```sh
cd /Users/mac/hive/hive_rust

cd rust && cargo fmt --all --check \
  && cargo clippy -p hive-integrations -p hive-senders --all-targets -- -D warnings \
  && cargo test -p hive-integrations \
  && cargo test --workspace && cd ..

uv run --no-project python scripts/gen-integration-tools.py --check
uv run --no-project python scripts/check-tool-coverage.py
bash scripts/check-contracts.sh
uv run --no-project python scripts/check-doc-counts.py

# Redshift SigV4 固定向量独立复算（Python）：
#   用 hmac/sha256 按 content-type;host;x-amz-date;x-amz-target 构造 canonical request，
#   对 {"Sql":"SELECT 1","Database":"dev"} 得 2c67b3dde1d6df5fbb77bb4734c7730b0d15c172b33cc196e04c1f547ae98412。
# google-auth JWT 头：
#   google.auth.jwt.encode(signer_with_key_id_fake-key-id, {...}) 的头含 kid。
```

---

# 第二十二轮（R21 修复复核，Verdict: PASS）

## 快照

**2026-12-01 10:38**，`HEAD = 6e49a0d`（working tree）。`bigquery.rs` sha256 `c9dff50dba87…`、`behaviour_bigquery_auth.rs` `bcd19de900d5…`；REG-101/102/103 已登记；ADR-023 已补 `kid` 语义。

## 预期 vs 实测

| 项 | 预期 | 实测 |
| --- | --- | --- |
| `cargo test -p hive-integrations` | 233 passed | **233 passed**，0 failed、0 ignored |
| `cargo test --workspace` | 3121 passed | **3121 passed**，exit 0 |
| fmt / clippy | 0 | fmt 0；`clippy -p hive-integrations -p hive-senders --all-targets -- -D warnings` 0 |
| gen / coverage / contracts / doc-counts | 全绿 | gen 0；`86/910 (22/110)` PASS；contracts PASS；`doc-counts: PASS (233 passed; …)` |

## R21 三项处理复核

### 1. JWT 头 `kid`（REG-103）— 已修复

- `parse_service_account` 现解析 `private_key_id`；`signed_jwt` 以 `typ/alg` 构造头，`private_key_id` 非空时插入 `kid`（与 google-auth 顺序 `typ, alg, kid` 一致）。
- 测试 `service_account_json_is_exchanged_for_a_bearer_token`（fixture 含 `"private_key_id":"fake-key-id"`）断言头为 `{"typ":"JWT","alg":"RS256","kid":"fake-key-id"}`；定向 `--exact` 运行 **1 passed**。
- 本人用 google-auth `jwt.encode` 实测：带 `key_id` → `{"typ":"JWT","alg":"RS256","kid":"fake-key-id"}`；无 → `{"typ":"JWT","alg":"RS256"}`。用 crate 探针（`run_bigquery_query` + Mock）分别解码 token 表单中的 JWT 头：
  - 无 `private_key_id`：`{"typ":"JWT","alg":"RS256"}`
  - 含 `private_key_id`：`{"typ":"JWT","alg":"RS256","kid":"fake-key-id"}`
  
  两种情况均与 google-auth 一致。REG-103 已如实记录“缺失分支未单测覆盖”（本人探针已覆盖）。

### 2. BigQuery 类型还原（REG-101）— 已登记

REG-101 记录仅 INTEGER/FLOAT/BOOLEAN 与 REPEATED/RECORD 还原，DATE/TIME/TIMESTAMP/NUMERIC/BYTES/JSON/GEOGRAPHY 保持 REST 字符串（SDK 返回原生类型）；模块头亦注明。属已登记记录性差异。

### 3. 未完成查询轮询上限（REG-102）— 已登记

`MAX_POLL_ATTEMPTS = 30`（每次 1s），超时文案 “BigQuery query did not complete within 30 seconds” 与实际行为一致；上游 `job.result()` 无固定上限，记录为稳健性偏差。

### 4. ADR-023

已补充 JWT 头 `kid` 语义（`private_key_id` 非空时写入），与实现一致。

## 第二十二轮判据结果（hive-integrations）

| 判据 | 结果 | 证据 |
| --- | --- | --- |
| V1 | PASS | fmt 0；clippy 0 |
| V2 | PASS | 233 passed；workspace 3121 |
| V3 | PASS | 无 `todo!`/`unimplemented!` |
| V4 | PASS | 仅 `#![forbid(unsafe_code)]` |
| V5 | PASS | 四个 DB 模块顶部 Trace + 上游路径 |
| V6 行为对等 | PASS | JWT 头两种情形与 google-auth 实测一致；DB 四模块行为、SigV4 向量、错误字典此前已确认；REG-101/102 记录性差异已登记 |
| V7 错误路径 | PASS | 配置/必填/HTTP/传输/JSON 错误均有显式错误字典（REG-100） |
| V8 契约/文档 | PASS | 契约 `86/910 (22/110)`；REG-101/102/103 文本真实；ADR-023 已补 kid；STATUS 233/3121/86 与实测一致 |
| V9 测试质量 | PASS（附注） | 含 kid 分支有断言；无 kid 分支由 REG-103 记录未单测（本人探针已覆盖）；无 `assert!(true)`/`#[ignore]` |

## 最终结论

- 历史：R1 FAIL → R2 PASS → R3–R6 FAIL → R7 PASS → R8 FAIL → R9 FAIL → R10 PASS → R11 FAIL → R12 FAIL → R13 PASS → R14 PASS → R15 FAIL → R16 FAIL → R17 FAIL → R18 PASS → R19 FAIL → R20 PASS → R21 FAIL → **R22 PASS**。
- R21 的阻断（JWT `kid`）已修复并用 google-auth 两种情形复验一致；两条未登记项已登记；门禁、STATUS、契约与 REG 台账一致。

## 剩余问题

无阻断问题。已登记记录性差异：REG-097（ADC/scope/universe/quota）、REG-098（缓存策略）、REG-099（SigV4 长期密钥/紧凑 JSON）、REG-100（传输异常/错误截断）、REG-101（非数字/布尔类型还原）、REG-102（30×1s 轮询上限）、REG-103（JWT kid；缺失分支未单测）。

## 复跑命令

```sh
cd /Users/mac/hive/hive_rust

cd rust && cargo fmt --all --check \
  && cargo clippy -p hive-integrations -p hive-senders --all-targets -- -D warnings \
  && cargo test -p hive-integrations \
  && cargo test --workspace && cd ..

uv run --no-project python scripts/gen-integration-tools.py --check
uv run --no-project python scripts/check-tool-coverage.py
bash scripts/check-contracts.sh
uv run --no-project python scripts/check-doc-counts.py

# google-auth JWT 头（含/不含 private_key_id）：
cd /Users/mac/hive && ./.venv/bin/python - <<'PY'
import google.auth.jwt as J, base64, json
class S:
    algorithm="RS256"
    def __init__(self,k): self.key_id=k
    def sign(self,d): return b"\x00"*256
for k in ["fake-key-id", None]:
    t=J.encode(S(k), {"iss":"x"}); print(k, json.loads(base64.urlsafe_b64decode(t.split(b".")[0]+b"===")))
PY
```

---

# 第二十三轮（Prometheus / DuckDuckGo / YouTube + arxiv 竞态，Verdict: FAIL）

## 快照

**2026-12-01 11:10**，`HEAD = a3a6b2a`（working tree）。`prometheus.rs` sha256 `b8429dd9f91c…`、`duckduckgo.rs` `a232ceb8c25c…`、`youtube_transcript.rs` `96cee278351a…`；REG-104..108 已登记。

## 预期 vs 实测

| 项 | 预期 | 实测 |
| --- | --- | --- |
| `cargo test -p hive-integrations` | 266 passed | **266 passed**（29 单元 + 8 行为 + 14 arXiv + 11 Azure SQL + 12 BigQuery + 7 BigQuery Auth + 5 CSV + 5 DNS + 11 DuckDuckGo + 15 HTTP + 30 HuggingFace + 18 News + 4 Port Scanner + 11 Prometheus + 10 Redshift + 7 扫描 + 7 SimilarWeb + 10 Snowflake + 9 SSL/TLS + 5 Tech Stack + 11 Web Scrape + 12 Web Search + 11 YouTube Transcript + 4 契约），0 ignored |
| `cargo test --workspace` | 3154 passed | **3154 passed**，exit 0 |
| fmt / clippy / gen / contracts / doc-counts | 全绿 | fmt 0；clippy 0；gen 0；coverage `93/910 (25/110)` PASS；contracts PASS；doc-counts PASS |
| arxiv 竞态（REG-107） | 多轮稳定 | `cargo test -p hive-integrations --test behaviour_arxiv` 连跑 3 轮均 `14 passed`（9.0s/轮） |
| arxiv per-process 目录（REG-108） | `arxiv_papers_<pid>` | `arxiv.rs:416` `temp_dir/arxiv_papers_<process::id()>`；下载测试改用独立 paper `9999.00001v1`/`Retry Paper` |

## 逐项核验

| 项 | 结果 | 证据 |
| --- | --- | --- |
| Prometheus query/range 参数与超时 | PASS | `query`；range `query,start,end,step` 顺序；5s 默认、1..=30 外重置为 5；`len(query)` 按字符 1..=1000；`base_url.rstrip('/')` + `/api/v1/query(_range)`；非 200→`Prometheus returned status N`+`details`；`status!="success"`→`Prometheus query failed`/`range query failed`+`details`；success 字典含 `raw` |
| Prometheus auth/凭据 | PASS | 凭据适配器 `prometheus`/env `PROMETHEUS_BASE_URL`；Bearer 优先，Basic base64；缺凭据返回上游 `CREDENTIAL_SPECS.prometheus` 的 description/`api_key_instructions`（逐字，含 `don’t` 与尾换行）；REG-106 记录 auth 适配器接缝 |
| Prometheus 错误文本 | PASS | `Request to Prometheus timed out`、`Failed to connect to Prometheus`+help、`Unexpected error: …` 与上游一致 |
| DDG 参数映射 | PASS | web `q,b,kl,df,kp`（moderate→-1、off→-2）；news `l,o=json,noamp=1,q,vqd[,df]` 两步；images `l,o=json,q,vqd,p[,f]` 两步；`max_results` 1..=50；空 query→`query is required`；REG-104 记录 HTML GET/解析/无分页重试近似 |
| DDG 字段投影/错误前缀 | PASS | web `title,url,snippet(body)`；news `title,url,source,date,snippet`；images `title,image_url,thumbnail_url,source,width,height`；错误 `DuckDuckGo {search,news search,image search} failed: <detail>` 前缀一致 |
| YouTube 流程 | PASS | `GET /watch?v=<id>`（Accept-Language en-US）→ 提取 `INNERTUBE_API_KEY` → `POST /youtubei/v1/player?key=`（ANDROID 20.10.38 context）→ `captionTracks` → `GET <baseUrl>`（去 `fmt`）；字段 `video_id/language/language_code/is_generated/snippets[:500]/snippet_count`；list 手工轨先于生成轨；`preserve_formatting` 仅保留库的格式标签；REG-105 记录 consent/IP 重试/代理/regex/15s 近似 |
| **YouTube 库异常错误文本** | **FAIL** | 上游工具为 `{"error": f"{type(e).__name__}: {e!s}"}`；`e!s` 对 youtube-transcript-api 的 `CouldNotRetrieveTranscript` 子类调用其 `__str__`，产出多行包装（`Could not retrieve a transcript for the video <url>!` + `This is most likely caused by:` + cause + GitHub issue referral）。Rust 只输出短 cause，如 `VideoUnavailable: The video is no longer available`、`YouTubeRequestFailed: HTTP error 500: oops`、`TranscriptsDisabled: Subtitles are disabled for this video`。类型名一致、文本不同；REG-105 未登记该文本近似 |
| Prometheus `timeout` 契约/schema 默认 | **FAIL（次要）** | 契约 `contracts/integration-tools.json` 与 Rust `ToolDef` 的 `timeout.default` 为 `{"__python__": "DEFAULT_TIMEOUT"}`；上游 FastMCP 对 `timeout: int = DEFAULT_TIMEOUT` 会在定义时求值为 **5** 并暴露 `default: 5`。处理器默认/重置行为为 5（正确），但模型可见 schema 默认值不是 5。模块头说明了“契约记录表达式、handler 解析为 5”，但 REG 未登记 |

## 第二十三轮判据结果（hive-integrations）

| 判据 | 结果 | 证据 |
| --- | --- | --- |
| V1 | PASS | fmt 0；clippy 0 |
| V2 | PASS | 266 passed；workspace 3154 |
| V3 | PASS | 无 `todo!`/`unimplemented!` |
| V4 | PASS | 仅 `#![forbid(unsafe_code)]` |
| V5 | PASS | 三个新模块顶部 Trace + 上游路径 |
| V6 行为对等 | **FAIL** | YouTube 库异常错误文本未复刻（短 cause vs 库多行 `__str__`）；其余流程/字段/参数一致 |
| V7 错误路径 | PASS（文本缺口） | 各分支均返回显式错误字典；YouTube 库异常类型名正确但文本细节不同 |
| V8 契约/文档 | **FAIL（次要）** | Prometheus `timeout` 契约默认值为表达式标记而非解析后的 5；REG-104/106/107/108 文本真实，REG-105 未记录库错误文本近似 |
| V9 测试质量 | PASS（附注） | 测试断言具体值/请求；arXiv 竞态已用独立 paper；YouTube 错误测试断言的是短文本（与上游库完整 `str(e)` 不符） |

## 缺陷与缺口

1. **阻断（V6）：YouTube 库异常错误文本与上游不同。** 上游 `f"{type(e).__name__}: {e!s}"` 的 `e!s` 为 youtube-transcript-api 的 `CouldNotRetrieveTranscript.__str__`（`ERROR_MESSAGE` + `CAUSE_MESSAGE_INTRO` + cause + GitHub referral 的多行文本）；Rust 仅输出短 cause。例：上游 `VideoUnavailable` 含视频 URL、`This is most likely caused by:` 与说明；Rust 为 `VideoUnavailable: The video is no longer available`。`YouTubeRequestFailed` 上游为 `Request to YouTube failed: <http_error>` 再包一层，Rust 为 `HTTP error <status>: <body>`。库未安装/未锁定，属依赖移除近似，但 REG-105 未登记文本层差异。建议：复刻库的 `__str__` 包装，或在 REG-105 明确记录“错误文本仅保留类型名与 cause、省略库的多行包装”。
2. **次要（V8）：Prometheus `timeout` 契约默认值未求值。** 契约与 Rust `ToolDef` 的默认值为 `{"__python__": "DEFAULT_TIMEOUT"}`；上游 FastMCP 暴露 `default: 5`。处理器行为（默认/重置 5）正确，但模型可见 schema 默认值不同。建议生成器解析模块级常量，或在 REG 记录。
3. **记录性：** REG-104（DDG HTML GET/解析/无分页重试）、REG-105（YouTube consent/IP 重试/代理/regex/15s）、REG-106（Prometheus auth 接缝）、REG-107（arXiv 竞态修复）、REG-108（per-process 下载目录）文本真实；arXiv 竞态经 3 轮复跑确认稳定。

## 复跑命令

```sh
cd /Users/mac/hive/hive_rust

cd rust && cargo fmt --all --check \
  && cargo clippy -p hive-integrations -p hive-senders --all-targets -- -D warnings \
  && cargo test -p hive-integrations \
  && cargo test --workspace && cd ..

# arXiv 竞态多轮
cd rust && for i in 1 2 3; do cargo test -p hive-integrations --test behaviour_arxiv; done && cd ..

uv run --no-project python scripts/gen-integration-tools.py --check
uv run --no-project python scripts/check-tool-coverage.py
bash scripts/check-contracts.sh
uv run --no-project python scripts/check-doc-counts.py
```

---

# 第二十四轮（YouTube 异常包装 / 契约默认值 / arxiv 竞态，Verdict: FAIL）

- Date: 2026-12-01
- Verifier: independent verifier (ADR-013 / R-030–R-035)
- Verdict: **FAIL**
- Commit: `a3a6b2a`（working tree；`rust/crates/hive-integrations/`、`contracts/integration-tools.json`、`scripts/gen-integration-tools.py`、`docs/verification/` 均未提交）

## 快照

`HEAD = a3a6b2a`，working tree 未提交。本轮只核验 R23 修复后的当前工作树：YouTube 异常包装、契约常量默认值、arxiv 测试竞态。以下命令均为本轮实际运行。

## 第二十四轮判据结果（hive-integrations）

| 判据 | 结果 | 证据 |
| --- | --- | --- |
| V1 构建与 lint | PASS | `cargo fmt --all --check` exit 0；`cargo clippy -p hive-integrations -p hive-senders --all-targets -- -D warnings` exit 0（`Finished dev profile`） |
| V2 测试 | PASS | `cargo test -p hive-integrations` → **266 passed**（25 个测试目标），0 failed、0 ignored；`cargo test --workspace` → **3154 passed**（137 个目标），exit 0（另有 2 个既有 doctest ignored：`hive-server-config`/`hive-server-global`，与本次无关）；`cargo test -p hive-integrations --test behaviour_arxiv` 连跑两轮均 `14 passed`（9.02s/轮） |
| V3 无桩 | PASS | `hive-integrations`/`hive-senders` 源码无 `todo!`/`unimplemented!` |
| V4 无 unsafe | PASS | 仅 `crates/hive-integrations/src/lib.rs:20` 与 `crates/hive-senders/src/lib.rs:24` 的 `#![forbid(unsafe_code)]`；无其他内部属性、无 `unsafe` 使用 |
| V5 追踪标注 | PASS | `duckduckgo.rs`/`prometheus.rs`/`youtube_transcript.rs` 顶部均有 `//! Trace: TOOL-03. Upstream:` 与上游 `.py` 路径 |
| V6 行为对等 | **FAIL** | a) `VideoUnavailable`/`YouTubeRequestFailed` 与库 `__str__` 逐字一致；b) Prometheus `timeout` 契约/Rust 默认均 5、`gen --check` 0；c) per-process 目录与独立 paper、两轮稳定。但另有三条上游库异常仍未包装（见下） |
| V7 契约门禁 | PASS | `check-tool-coverage.py` → `93/910 actions (25/110 modules ported)` + PASS；`check-contracts.sh` exit 0（openapi 181 paths/226 ops、traceability 536/536、contracts PASS） |
| V8 治理文档 | PASS（附注） | `check-doc-counts.py` exit 0；STATUS §7 的 `266`/`3154`/`93` 与实测一致；REG-105/109 存在且所列事实为真（附注：REG-105 未提及仍以短文本输出的三类库异常） |
| V9 测试质量 | PASS（附注） | 无 `assert!(true)`、无 `#[ignore]`；断言均为具体 JSON/请求值（附注：`YouTubeDataUnparsable` 测试断言的正是当前非对等的短文本） |

## V6 逐项证据

**a) YouTube 异常文本（本轮重点）。** 读取库源码 `/Users/mac/.hermes/cache/uv/archive-v0/t6VAZBDloPwF6dLs/youtube_transcript_api/_errors.py`（`CouldNotRetrieveTranscript.__str__` = `ERROR_MESSAGE` + `CAUSE_MESSAGE_INTRO` + cause + `GITHUB_REFERRAL`），用 `/Users/mac/hive/.venv/bin/python` 实测：

- `str(VideoUnavailable("dQw4w9WgXcQ"))` 与 Rust 测试模板（`behaviour_youtube_transcript.rs` 的 `wrapped()`）逐字一致：**EXACT_MATCH，585 字符**。
- `str(YouTubeRequestFailed("dQw4w9WgXcQ", HTTPError("HTTP error 500: oops")))` 同样 **EXACT_MATCH，604 字符**。

实际 Rust 输出经 `cargo test -p hive-integrations` 中 `watch_page_failures_map_to_the_library_exception_names`、`player_failures_and_playability_statuses_are_reported`、`transcript_download_failures_are_reported` 断言等于上述模板且全部通过，故实际输出 = 库 `f"{type(e).__name__}: {e!s}"`。

**残余（致 FAIL）：** 另测库 `str()`，`RequestBlocked`（1471 字符）、`AgeRestricted`（874 字符）、`YouTubeDataUnparsable`（675 字符）三者均以 `\nCould not retrieve a transcript for the video …` 多行包装开头（`wrapped=True`）。但 Rust：

- `youtube_transcript.rs:330-345` 对 `LOGIN_REQUIRED` 的 bot/age 原因分别调用 `typed_error("RequestBlocked", "YouTube is blocking requests from your IP")` 与 `typed_error("AgeRestricted", "This video is age-restricted")`；
- `youtube_transcript.rs:404` 对缺失 `INNERTUBE_API_KEY` 调用 `typed_error("YouTubeDataUnparsable", "The data required to fetch the transcript is not parsable")`；
- 上游 `_transcripts.py:403-406` 对相同 reason 抛出 `RequestBlocked`/`AgeRestricted`，`:382` 抛出 `YouTubeDataUnparsable`，均为 `CouldNotRetrieveTranscript` 子类，上游工具统一 `f"{type(e).__name__}: {e!s}"` 输出多行包装。Rust 这三条路径没有包装，属同一修复范围内未闭合的行为差异（`behaviour_youtube_transcript.rs:368` 还把短文本写成了期望值）。

**b) 契约常量默认值。** `contracts/integration-tools.json` 中 `prometheus_query`、`prometheus_query_range` 的 `timeout.default` 均为 `5`（全文无 `__python__` 标记，`grep -c` = 0）；Rust `ParamDef::optional("timeout", "integer", json!(DEFAULT_TIMEOUT_SECS))` 且 `DEFAULT_TIMEOUT_SECS = 5`；`behaviour_prometheus.rs:71` 断言 `timeout.default == Some(json!(5))`；`scripts/gen-integration-tools.py --check` exit 0（`module_constants` 解析顶层常量并回填）。

**c) arxiv 竞态。** `arxiv.rs:416` 为 `temp_dir/arxiv_papers_<process::id()>`；`behaviour_arxiv.rs` 重试用例用 `9999.00001v1`/`Retry Paper`，成功用例用 `2207.13219v4`/`A Great Paper`，互不改写；`behaviour_arxiv` 两轮均 `14 passed`。

## 缺陷与缺口

1. **阻断（V6）：三条库异常仍未包装。** `RequestBlocked`、`AgeRestricted`、`YouTubeDataUnparsable` 都是上游 `CouldNotRetrieveTranscript` 子类，库 `str()` 均输出多行包装，上游工具经 `e!s` 原样返回；Rust 仍用 `typed_error` 输出短文本（且不含库的完整 `CAUSE_MESSAGE`）。建议：将这三条也改为 `library_error` 并补齐库 cause（`AgeRestricted` 完整说明、`RequestBlocked` 的 IP 封禁说明、`YouTubeDataUnparsable` 完整说明），或至少在 REG-105 明确登记该残余差异并同步修正测试期望。
2. **记录性（V8）：** REG-105 枚举的 7 个已覆盖类型属实，但开头“已复刻 `CouldNotRetrieveTranscript.__str__` 多行包装”未排除上述三类未包装路径；建议补记。REG-104/106/107/108/109 文本真实。
3. **R23 两项已确认修复：** `VideoUnavailable`/`YouTubeRequestFailed` 包装逐字一致；Prometheus `timeout` 默认值已解析为 5。

## 复跑命令

```sh
cd /Users/mac/hive/hive_rust

cd rust && cargo fmt --all --check \
  && cargo clippy -p hive-integrations -p hive-senders --all-targets -- -D warnings \
  && cargo test -p hive-integrations \
  && cargo test --workspace && cd ..

# arXiv 竞态两轮
cd rust && for i in 1 2; do cargo test -p hive-integrations --test behaviour_arxiv; done && cd ..

uv run --no-project python scripts/gen-integration-tools.py --check
uv run --no-project python scripts/check-tool-coverage.py
bash scripts/check-contracts.sh
uv run --no-project python scripts/check-doc-counts.py

# 库异常文本实测（VideoUnavailable/YouTubeRequestFailed 逐字一致；另三类仍为包装）
cd /tmp && /Users/mac/hive/.venv/bin/python - <<'PY'
import sys
sys.path.insert(0, "/Users/mac/.hermes/cache/uv/archive-v0/t6VAZBDloPwF6dLs")
from youtube_transcript_api._errors import (
    VideoUnavailable, YouTubeRequestFailed, RequestBlocked, AgeRestricted,
    YouTubeDataUnparsable,
)
from requests import HTTPError
print(repr(str(VideoUnavailable("dQw4w9WgXcQ"))))
print(repr(str(YouTubeRequestFailed("dQw4w9WgXcQ", HTTPError("HTTP error 500: oops")))))
for c in (RequestBlocked, AgeRestricted, YouTubeDataUnparsable):
    print(c.__name__, str(c("dQw4w9WgXcQ")).startswith("\nCould not retrieve a transcript"))
PY
```

---

# 第二十五轮（YouTube 异常包装补全，Verdict: PASS）

- Date: 2026-12-01
- Verifier: independent verifier (ADR-013 / R-030–R-035)
- Verdict: **PASS**
- Commit: `a3a6b2a`（working tree；`rust/crates/hive-integrations/`、`contracts/integration-tools.json`、`scripts/gen-integration-tools.py`、`docs/verification/` 均未提交）

## 快照

`HEAD = a3a6b2a`，working tree 未提交。本轮复验 R24 阻断修复：YouTube 库异常包装补全（`RequestBlocked`/`IpBlocked`/`AgeRestricted`/`YouTubeDataUnparsable`，含 g-recaptcha→IpBlocked），并重跑 V1–V9。

## 第二十五轮判据结果（hive-integrations）

| 判据 | 结果 | 证据 |
| --- | --- | --- |
| V1 构建与 lint | PASS | `cargo fmt --all --check` exit 0；`cargo clippy -p hive-integrations -p hive-senders --all-targets -- -D warnings` exit 0（`Finished dev profile`） |
| V2 测试 | PASS | `cargo test -p hive-integrations` → **268 passed**（25 目标，0 failed、0 ignored；YouTube 13 tests，较 R24 +2）；`cargo test --workspace` → **3156 passed**（137 目标，exit 0；2 个既有 doctest ignored 在 `hive-server-config`/`hive-server-global`，与本轮无关）；`--test behaviour_arxiv` 两轮均 `14 passed`（9.01s/轮） |
| V3 无桩 | PASS | 全 `rust/crates` 扫描无 `todo!`/`unimplemented!` |
| V4 无 unsafe | PASS | 仅 `hive-integrations/src/lib.rs:20`、`hive-senders/src/lib.rs:24` 的 `#![forbid(unsafe_code)]`；无其他内部属性、无 `unsafe` 使用 |
| V5 追踪标注 | PASS | `duckduckgo.rs`/`prometheus.rs`/`youtube_transcript.rs` 顶部均有 `//! Trace: TOOL-03. Upstream:` + 上游路径 |
| V6 行为对等 | PASS | 四类库异常 cause/包装与库对象逐字一致（见下）；契约 `timeout` 默认 5 / `gen --check` 0；arxiv per-process + 独立 paper 两轮稳定 |
| V7 契约门禁 | PASS | `check-tool-coverage.py` → `93/910 actions (25/110 modules ported)` + PASS；`check-contracts.sh` exit 0（openapi 181 paths/226 ops、traceability 536/536、contracts PASS） |
| V8 治理文档 | PASS | `check-doc-counts.py` exit 0（`268 passed`）；STATUS §7 的 `268`/`3156`/`93` 与实测一致；REG-105 已更新为 R25 覆盖 11 类（含四类新增），REG-109 仍属实 |
| V9 测试质量 | PASS（附注） | 无 `assert!(true)`/`#[ignore]`；新增 `blocked_and_age_restricted_statuses_use_the_library_wrapper`、`recaptcha_wall_reports_ip_blocked`；`YouTubeDataUnparsable` 期望改为完整 `wrapped(...)`；附注见下 |

## V6 逐项证据

**a) 四类库异常逐字比对（本轮重点）。** 读取库源码 `_errors.py` 的 `CAUSE_MESSAGE` 与 `CouldNotRetrieveTranscript.__str__`，用库对象实测，并解析 Rust 源码常量（`REQUEST_BLOCKED_CAUSE`、`IP_BLOCKED_CAUSE`、`AGE_RESTRICTED_CAUSE`、`DATA_UNPARSABLE_CAUSE`）+ `library_error` 模板构造 Rust 输出，与 `f"{type(e).__name__}: {e!s}"` 全串比较：

| 类型 | cause 相等 | 全串相等 | 长度（Rust=库） |
| --- | --- | --- | --- |
| `RequestBlocked` | True | True | 1487 |
| `IpBlocked` | True | True | 1126 |
| `AgeRestricted` | True | True | 889 |
| `YouTubeDataUnparsable` | True | True | 698 |

`ALL_EXACT = True`。运行路径亦被新增测试覆盖：`playability_error` 的 `LOGIN_REQUIRED` bot/age 分支调用 `library_error("RequestBlocked"/"AgeRestricted", video_id, 常量)`；`fetch_captions` 在缺 `INNERTUBE_API_KEY` 时先判 `class="g-recaptcha"` → `IpBlocked`，否则 `YouTubeDataUnparsable`（与库 `_extract_innertube_api_key` 的顺序一致）。R24 已逐字确认的 `VideoUnavailable`(585)/`YouTubeRequestFailed`(604) 仍由通过的测试覆盖。

**b) 契约常量默认值。** 契约 `prometheus_query`/`prometheus_query_range` 的 `timeout.default` 均为 `5`（全文 `__python__` 计数 0）；Rust `DEFAULT_TIMEOUT_SECS = 5` 且 `ParamDef::optional("timeout", "integer", json!(DEFAULT_TIMEOUT_SECS))`；`gen-integration-tools.py --check` exit 0。

**c) arxiv 竞态。** `arxiv.rs:416` 为 `temp_dir/arxiv_papers_<process::id()>`；重试用例 `9999.00001v1`/`Retry Paper`、成功用例 `2207.13219v4`/`A Great Paper`；`behaviour_arxiv` 两轮均 `14 passed`。

## 缺陷与缺口

1. **无阻断问题。** R24 的三条未包装异常（`RequestBlocked`/`AgeRestricted`/`YouTubeDataUnparsable`）与新增的 `IpBlocked` 均已与库 `__str__` 逐字一致；`typed_error` 仅保留给非库异常（`Timeout`/`ConnectionError`/`KeyError`/`ValueError`/`JSONDecodeError`），与上游 `{type}: {e!s}` 行为一致。
2. **附注（V9）：** 新增的 `assert_wrapped` 只断言前缀/原因片段/结尾，未做全串相等（`YouTubeDataUnparsable` 仍用完整 `wrapped(...)`）；本轮已用库对象独立完成全串比对，建议后续把 `assert_wrapped` 收紧为全串 `assert_eq!`。
3. **记录性：** REG-105 仍注明 cause 内部文本近似（如 `YouTubeRequestFailed` 由 status/body 构造 vs `requests` 的 reason），属已登记的依赖移除近似，不阻断。

## 复跑命令

```sh
cd /Users/mac/hive/hive_rust

cd rust && cargo fmt --all --check \
  && cargo clippy -p hive-integrations -p hive-senders --all-targets -- -D warnings \
  && cargo test -p hive-integrations \
  && cargo test --workspace && cd ..

# arXiv 竞态两轮
cd rust && for i in 1 2; do cargo test -p hive-integrations --test behaviour_arxiv; done && cd ..

uv run --no-project python scripts/gen-integration-tools.py --check
uv run --no-project python scripts/check-tool-coverage.py
bash scripts/check-contracts.sh
uv run --no-project python scripts/check-doc-counts.py

# 四类库异常逐字比对（cause + 全串）
cd /tmp && /Users/mac/hive/.venv/bin/python - <<'PY'
import re, sys, codecs
sys.path.insert(0, "/Users/mac/.hermes/cache/uv/archive-v0/t6VAZBDloPwF6dLs")
from youtube_transcript_api._errors import RequestBlocked, IpBlocked, AgeRestricted, YouTubeDataUnparsable
src = open("/Users/mac/hive/hive_rust/rust/crates/hive-integrations/src/tools/youtube_transcript.rs", encoding="utf-8").read()
def rc(n):
    return codecs.decode(re.search(r'const %s: &str = "(.*?)";' % n, src, re.S).group(1), 'unicode_escape')
G = ("\n\nIf you are sure that the described cause is not responsible for this error and that a transcript should be retrievable, "
     "please create an issue at https://github.com/jdepoix/youtube-transcript-api/issues. Please add which version of youtube_transcript_api "
     "you are using and provide the information needed to replicate the error. Also make sure that there are no open issues which already describe your problem!")
def wrap(vid, c):
    return ("\nCould not retrieve a transcript for the video https://www.youtube.com/watch?v=%s! This is most likely caused by:\n\n%s%s") % (vid, c, G)
vid="dQw4w9WgXcQ"
for kind,name,exc in [("RequestBlocked","REQUEST_BLOCKED_CAUSE",RequestBlocked(vid)),
                      ("IpBlocked","IP_BLOCKED_CAUSE",IpBlocked(vid)),
                      ("AgeRestricted","AGE_RESTRICTED_CAUSE",AgeRestricted(vid)),
                      ("YouTubeDataUnparsable","DATA_UNPARSABLE_CAUSE",YouTubeDataUnparsable(vid))]:
    print(kind, "%s: %s" % (kind, wrap(vid, rc(name))) == "%s: %s" % (kind, str(exc)))
PY
```

---

# 第二十六轮 A（G5 attach_file / image_gen / email，Verdict: PASS（A 批））

- Date: 2026-12-01
- Verifier: independent verifier (ADR-013 / R-030–R-035)
- Verdict: **PASS**（仅 A 批；整轮 R26 因 B 批 `hive-server-queens` 测试不稳定判 **FAIL**，见 `docs/verification/hive-server-queens-worker-control.md`）
- Commit: `934c4f8`（working tree；`rust/crates/hive-integrations/`、`contracts/integration-tools.json`、`scripts/gen-integration-tools.py`、`docs/verification/` 均未提交）

## 快照

`HEAD = 934c4f8`，working tree 未提交。本轮 A 批新增 `attach_file.rs`、`image_gen.rs`、`email.rs`、私有 `pyjson.rs` 与三个 behaviour 测试；未新增第三方依赖（`Cargo.lock` 仅随 B 批加入 workspace 依赖）。

## 第二十六轮 A 判据结果（hive-integrations）

| 判据 | 结果 | 证据 |
| --- | --- | --- |
| V1 | PASS | `cargo fmt --all --check` exit 0；`cargo clippy -p hive-integrations -p hive-server-queens -p hive-senders --all-targets -- -D warnings` exit 0 |
| V2 | PASS（A 批） | `cargo test -p hive-integrations` → **297 passed**（28 目标，0 failed/0 ignored；Attach File 6、Image Gen 11、Email 10）；`cargo test --workspace` → **3203 passed**（141 目标，exit 0）。整轮 V2 因 B 批 flaky 判 FAIL |
| V3 | PASS | `hive-integrations`/`hive-server-queens`/`hive-senders` 无 `todo!`/`unimplemented!` |
| V4 | PASS | 无 `unsafe`；新增 crate 代码无 unsafe（`hive-server-queens` 既有 `#![allow(clippy::result_large_err)]` 与本轮无关） |
| V5 | PASS | `attach_file.rs`（TOOL-06）、`image_gen.rs`（TOOL-06）、`email.rs`（TOOL-04）、`pyjson.rs`（TOOL-03/06）顶部均有 `//! Trace:` + 上游路径 |
| V6 | PASS | 三个工具与上游 `.py` 的行为对等（详见下）；差异均登记 REG-112/113/114 |
| V7 | PASS | `gen-integration-tools.py --check` exit 0；`check-tool-coverage.py` → **97/910 actions (28/110 modules)** + PASS；`check-contracts.sh` exit 0 |
| V8 | PASS | `check-doc-counts.py` exit 0（297）；STATUS §7 的 `297`/`3203`/`97` 与实测一致；REG-112/113/114 文本真实 |
| V9 | PASS（附注） | 无 `assert!(true)`/`#[ignore]`；断言具体（完整 JSON、请求 URL/头/体、MIME 结构）；latin-1 回退无直接用例（附注） |

## V6 行为对等证据（对照上游三个 .py）

**attach_file**（`attach_file_tool.py` + `utils/attachments.py`）：
- 候选顺序：绝对路径 → `session_cwd` → `$HIVE_STORAGE_PATH` → 进程 CWD（`resolve_path`，`session_cwd` 空串忽略）与上游 `_resolve_path` 一致。
- `MAX_PATHS = 10`、超限错误文本 `Too many paths: N provided, max 10 per call.` 逐字一致（测试 `validation_errors_match_upstream_shapes` 断言 11 路径）。
- `max_bytes = max(1, int(max_bytes_mb * 1024 * 1024))`：Rust `as i64` 与 Python `int()` 同为向零截断并下限 1。
- 8 KiB 预览：按字符截断（`chars().take(8192)` 对齐 Python 字符串切片），追加文本与上游 `TRUNCATION_NOTICE` 逐字一致（测试 `text_preview_is_capped_at_eight_kib`）。
- latin-1 回退：UTF-8 失败时逐字节 `char::from(byte)`，等价 Python `decode("latin-1")`（无 replacement），代码正确但无直接非 UTF-8 用例。
- 分类：`binary_preview`（pdf/png/jpg/jpeg/webp/gif）与 `TEXT_EXT_TO_MIME` 全表逐项核对无遗漏；未知扩展先嗅探前 4 KiB（无 NUL 且 UTF-8）再回落 blob。
- 结果形状：`[{"type":"text","text":json.dumps(summary)}, ...blocks]`，entry 键序 `path,resolved,kind,mime,bytes,filename` 与 `pyjson`（`, `/`: `、ensure_ascii）一致；`blob` 不产生块。
- R-016 加固：相对路径必须 canonicalize 在 base 内，`..`/symlink 逃逸被拒（REG-114，`relative_paths_cannot_escape_their_base_directory`）。

**image_gen**（`image_gen_tool.py`）：
- 请求体字段序 `model,prompt,size,quality,n,output_format[,image]` 与上游 dict 插入序一致；测试 `success_saves_base64_image_and_sends_upstream_request` 断言整串 `{"model":"gpt-image-2","prompt":...,"size":"1024x1024","quality":"low","n":1,"output_format":"png"}`（httpx `json=` 即 compact + `ensure_ascii=False`，Rust `serde_json` 同）。
- `n` clamp `1..=4`；`quality != "low"` 强制 low；`output_format ∉ {png,jpeg,webp}` 回落 png；`HIVE_API_KEY` Bearer、225s 超时、`HIVE_LLM_BASE_URL`/默认代理、`/v1/images/generations` 一致。
- 参考图：本地上限 10 MiB、总数 20 MiB、`http(s)` 先做公网地址校验再下载（follow redirects）、content-type 必须 `image/`、错误文本与上游一致。
- `b64_json` 解码落盘 `image_gen_<ms>_<idx>.<ext>`；无 b64 时下载 `url`（扩展，REG-112）；summary 键序 `images,model,n,usage,next_step[,note]` 与首个内联预览一致。
- 状态映射 402/401/403/429/400/其他 → `{"error":..., "status":...}` 文本逐字一致；Pillow 后处理未复刻（REG-112）。

**email**（`email_tool.py`，Resend SDK 2.21.0 / Gmail REST）：
- Resend：`https://api.resend.com/emails`，头 `Accept, Authorization, User-Agent: resend-python:2.21.0`（+ `Content-Type`），body 用 `json.dumps` 默认（`, `/`: `、ensure_ascii）——与 `requests(json=...)` 一致；`statusCode ∉ (None,200)` → `Resend API error: <message>`；content-type 非 JSON / JSON 解码失败文本与 SDK 一致（测试 `resend_errors_match_the_sdk_surface`）。
- Gmail send：`/gmail/v1/users/me/messages/send`，URL-safe base64 `raw`，MIME multipart/alternative + text/html（ASCII 7bit / 非 ASCII utf-8 base64 76 列），401 → token/help，其他 → `Gmail API error (HTTP N): <text>`，成功 `success/provider/id/to/subject`。
- reply：先 `GET .../messages/{id}?format=full`，线程信息取 `threadId`、`Message-ID`（含 `Message-Id` 回退）、Subject、From、Date、html/plain body；仅当 Message-ID 非空写 `In-Reply-To`/`References`；subject 加 `Re: `（不区分大小写判 `re:`）；引用块与 `html.escape` 的 `<pre>` 回退逐字一致；发送 body `{"raw":...,"threadId":...}`；成功含 `threadId`。
- `EMAIL_OVERRIDE_TO`：收件人替换、去 CC/BCC、主题 `[TEST -> ...]` 前缀一致。
- MIME 非字节级、`account` 别名未路由（统一 `google`）——REG-113。

## 缺陷与缺口（A 批，均非阻断）

1. **RESEND_API_URL 未生效**：Resend SDK 读取 `RESEND_API_URL`（默认 `https://api.resend.com`），Rust 硬编码 `https://api.resend.com/emails`；建议在 REG-113 补记（或支持该环境变量）。
2. **latin-1 回退无用例**：实现等价 Python，但 behaviour 测试未覆盖非 UTF-8 文本文件（V9 附注）。
3. **attach_file 列表元素投影**：上游 `str(p)`（Python repr，如 `{'a': 1}`）vs Rust JSON 字符串（`{"a":1}`），仅非字符串列表元素可见；建议记录。
4. **image_gen SSRF 分类**：手写 RFC1918/loopback/link-local/文档网段，模块头已注明与 `ipaddress.is_global` 的罕见网段差异，但 REG-112 未提及；建议补记。
5. **B 批阻断**（跨范围）：`hive-server-queens` 的 `os_signaller_kills_a_sigterm_ignoring_process_group` flaky，见另一报告。

## 复跑命令

```sh
cd /Users/mac/hive/hive_rust

cd rust && cargo fmt --all --check \
  && cargo clippy -p hive-integrations -p hive-server-queens -p hive-senders --all-targets -- -D warnings \
  && cargo test -p hive-integrations \
  && cargo test --workspace && cd ..

cd rust && cargo test -p hive-integrations --test behaviour_attach_file -- --nocapture
cd rust && cargo test -p hive-integrations --test behaviour_image_gen -- --nocapture
cd rust && cargo test -p hive-integrations --test behaviour_email -- --nocapture

uv run --no-project python scripts/gen-integration-tools.py --check
uv run --no-project python scripts/check-tool-coverage.py
bash scripts/check-contracts.sh
uv run --no-project python scripts/check-doc-counts.py
```

---

# 第二十八轮（G5 linear_tool / github_tool，Verdict: PASS）

- Date: 2026-12-01
- Verifier: independent verifier (ADR-013 / R-030–R-035)
- Verdict: **PASS**
- Commit: `afc2a4a`（working tree；`rust/crates/hive-integrations/`、`contracts/integration-tools.json`、`docs/verification/` 均未提交）

## 快照

新增 `src/tools/linear.rs`（21 action）、`src/tools/github.rs`（19 action）、`tests/behaviour_linear.rs`（13）、`tests/behaviour_github.rs`（17）；`HttpClient` 新增 `PATCH`（`update_issue`，纯增量，REG-117）；凭据 `linear`/`LINEAR_API_KEY`、`github`/`GITHUB_TOKEN`；REG-116 记录差异。上游对照：`linear_tool.py`（1410 行）、`github_tool.py`（1231 行）与 `credentials/{linear,github}.py`。

## 第二十八轮判据结果

| 判据 | 结果 | 证据 |
| --- | --- | --- |
| V1 | PASS | `cargo fmt --all --check` exit 0；`cargo clippy -p hive-integrations -p hive-server-queens -p hive-senders --all-targets -- -D warnings` exit 0 |
| V2 | PASS | `cargo test -p hive-integrations` → **327 passed**（30 目标，0 failed / 0 ignored；Linear 13、GitHub 17）；`cargo test --workspace` → **3233 passed**（143 目标，exit 0；2 个既有 doctest ignored 在 `hive-server-config`/`hive-server-global`，与本轮无关） |
| V3 | PASS | 三个 crate 无 `todo!`/`unimplemented!` |
| V4 | PASS | 仅 `#![forbid(unsafe_code)]`，无 `unsafe`（queens 既有 clippy allow 无关） |
| V5 | PASS | `linear.rs`/`github.rs` 顶部均有 `//! Trace: TOOL-05. Upstream:` + 上游路径 |
| V6 | PASS | 21 段 GraphQL 逐字节一致；Linear 变量/输入/错误/投影一致；GitHub 19 action 的 query 顺序、夹取、状态码、路径校验、email 两步一致（详见下） |
| V7 | PASS | `gen --check` exit 0；覆盖率 **137/910 actions (30/110 modules)** PASS；`check-contracts.sh` exit 0 |
| V8 | PASS | `check-doc-counts.py` PASS（327）；STATUS §7 的 `327`/`3233`/`137` 与实测一致；REG-116/117 存在且文本真实 |
| V9 | PASS（附注） | 无 `assert!(true)`/`#[ignore]`；表驱动断言 method/URL/query 顺序/headers/timeout/redirect/body 与返回 JSON；附注见下 |

## V6 行为对等证据

**Linear（21 action）。**
- **GraphQL 文本逐字节**：用 Python `ast` 提取上游 21 个 `_LinearClient` 方法内的三引号 `query`/`mutation` 字面量，与 `linear.rs` 的 21 个 `pub const ... r#"..."#` 全串比较：**21/21 EXACT**（`ALL_EXACT=True`；长度 e.g. `ISSUE_CREATE=561`、`ISSUE_GET=599`、`ISSUE_SEARCH=767`、`VIEWER=503`，其余同法）。每个 handler 使用的 const 与其 action 一一对应。
- **变量省略**：`_execute_query` 的 `if variables:` 等价为 `Null`/空对象不写 `variables` 键；`labels_list` 无 team 时省略（测试 `labels_list_without_a_team_omits_the_variables_key`）；`search` 空 filter 只发 `{"first": limit}`（测试 `search_omits_an_empty_filter_and_reports_empty_pages`）；无参 action（teams/users/viewer）payload 仅 `query`。
- **输入字段**：`create_issue` 用 truthiness（空值丢弃），`update_issue`/`update_project` 用 `is not None`（空串/空数组保留）——测试 `create_issue_drops_empty_optional_values_but_update_keeps_them`；输入字典键序（title/teamId/description/assigneeId/priority/labelIds/projectId/stateId 等）与上游插入序一致。
- **错误**：401/403/429 文本逐字；其他 `>=400` 取 JSON `message` 否则原文；GraphQL `errors` 以 `"; "` 拼接（无 `message` 时回落紧凑 JSON，REG-116）；成功体非法 JSON 显式报错；超时/网络错误文本一致；`result.get("<field>", result)` 投影与 `"error"` 短路一致。

**GitHub（19 action）。**
- **Query 顺序/夹取**：`list_repos`(visibility,sort,per_page)、`search_repos`(q,per_page[,sort])、`list_issues`/`list_pull_requests`(state,per_page,page)、`list_stargazers`(per_page,page)、`list_commits`(per_page,sha,author,since,until)、`list_workflow_runs`(per_page,branch,status)、`search_code`(q,per_page)、`list_branches`(per_page) 与上游一致；`per_page=min(limit,100)`、`page=max(1,page)`；默认 limit 30（workflow runs 20）、page 1。测试表覆盖 `per_page=100`、`page=0→1` 等。
- **状态码字典**：401/403/404/422（`Validation error: <message>`，非 JSON 回落 `Validation failed`）/其他 `GitHub API error (HTTP N): <detail>`；成功 `{"success": true, "data": ...}`，不可解码成功体 `data: {}`。
- **路径校验**：`_sanitize_path_param` 对 `owner`/`repo`/`username`/`branch` 拒绝 `/` 与 `..`，错误文本 `Invalid <name>: cannot contain '/' or '..'`；上游抛 `ValueError`，端口返回 `{"error": ...}`（REG-116）。
- **Payload**：`create_issue`（title+truthy body/labels/assignees）、`update_issue`（title/state truthy，body/labels `is not None`，PATCH）、`create_pull_request`（title/head/base/draft+truthy body）、`create_release`（tag_name/draft/prerelease+truthy name/body/target_commitish）键序与字段规则一致；body 采用 httpx `json=` 的 compact + `ensure_ascii=False` 拼写。
- **Email 两步流程**：先 `GET /users/{username}`（经 `_handle_response`，`{"success","data"}` 信封）再 `GET /users/{username}/events/public?per_page=30`；profile 邮件分支因上游信封嵌套而实际上不可达，端口按原样复现（测试断言仅 commit 邮件）；PushEvent commit 作者过滤 `@` 且排除 `noreply`（大小写不敏感）、按首次出现顺序去重并更新 source；profile 4xx/5xx 与 events 非 200 不中断；events 不可解码返回显式错误（REG-116）。
- **凭据/头/脱敏**：缺凭据文本与上游逐字（含 help）；Linear `Authorization: <key>` + JSON 头，GitHub `Bearer <token>` + `Accept: application/vnd.github+json` + `X-GitHub-Api-Version: 2022-11-28`；30s 超时；GitHub 传输错误含 `Authorization`/`Bearer` 时返回 `Network error occurred`（R-018，测试覆盖）。
- **PATCH**：`HttpMethod::Patch` 为纯增量，GET/POST/DELETE 未改（REG-117）。

## 缺陷与缺口（均非阻断）

1. **Linear 传输错误未脱敏**：与上游 `linear_tool.py` 一致（上游无 `_sanitize_error_message`），但 GitHub 路径有 R-018 脱敏；若 R-018 被解释为全局要求，建议 Linear 也加同款判断。
2. **缺少必填参数**：端口返回 `{"error": "<name> is required"}`，上游 FastMCP 在进入函数前以协议校验错误拒绝；与既有移植一致，REG-116 未单列该框架级差异。
3. **退化 JSON 边界**：成功体为合法非对象 JSON（数组/标量）时，上游 `data.get` 会抛异常，端口可能返回原值；属 ADR-003 边界，未在 REG-116 显式登记（正常对象/错误码/非法 JSON 路径已登记并覆盖）。
4. REG-116/117 文本真实；`account` 别名不路由（测试 `the_account_parameter_is_accepted_without_changing_the_credential`）。

## 复跑命令

```sh
cd /Users/mac/hive/hive_rust

cd rust && cargo fmt --all --check \
  && cargo clippy -p hive-integrations -p hive-server-queens -p hive-senders --all-targets -- -D warnings \
  && cargo test -p hive-integrations \
  && cargo test --workspace && cd ..

cd rust && cargo test -p hive-integrations --test behaviour_linear -- --nocapture
cd rust && cargo test -p hive-integrations --test behaviour_github -- --nocapture

uv run --no-project python scripts/gen-integration-tools.py --check
uv run --no-project python scripts/check-tool-coverage.py
bash scripts/check-contracts.sh
uv run --no-project python scripts/check-doc-counts.py

# 21 段 GraphQL 逐字节比对（Python ast vs Rust raw string）
cd /tmp && /Users/mac/hive/.venv/bin/python - <<'PY'
import ast, re, json
py = open("/Users/mac/hive/tools/src/aden_tools/tools/linear_tool/linear_tool.py", encoding="utf-8").read()
tree = ast.parse(py); ops = {}
for node in ast.walk(tree):
    if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)):
        for sub in ast.walk(node):
            if isinstance(sub, ast.Assign) and len(sub.targets)==1 and isinstance(sub.value, ast.Constant) and isinstance(sub.value.value, str):
                t = sub.targets[0]
                if isinstance(t, ast.Name) and sub.value.value.lstrip().startswith(("query ","mutation ")):
                    ops[node.name] = sub.value.value
rs = open("/Users/mac/hive/hive_rust/rust/crates/hive-integrations/src/tools/linear.rs", encoding="utf-8").read()
consts = dict(re.findall(r'pub const (\w+): &str = r#"(.*?)"#;', rs, re.S))
m = {"create_issue":"ISSUE_CREATE","get_issue":"ISSUE_GET","update_issue":"ISSUE_UPDATE","delete_issue":"ISSUE_DELETE",
 "search_issues":"ISSUE_SEARCH","add_comment":"COMMENT_CREATE","create_project":"PROJECT_CREATE","get_project":"PROJECT_GET",
 "update_project":"PROJECT_UPDATE","list_projects":"PROJECT_LIST","list_teams":"TEAMS_LIST","get_team":"TEAM_GET",
 "get_workflow_states":"WORKFLOW_STATES_GET","create_label":"LABEL_CREATE","list_labels":"LABELS_LIST",
 "list_cycles":"CYCLES_LIST","list_issue_comments":"ISSUE_COMMENTS_LIST","create_issue_relation":"ISSUE_RELATION_CREATE",
 "list_users":"USERS_LIST","get_user":"USER_GET","get_viewer":"VIEWER"}
print("ALL_EXACT=", all(ops[f] == consts[c] for f, c in m.items()), len(ops), len(consts))
PY
```

---

# 第二十九轮（G5 notion / jira / confluence / trello，Verdict: PASS）

- Date: 2026-12-01
- Verifier: independent verifier (ADR-013 / R-030–R-035)
- Verdict: **PASS**
- Commit: `c0ebd9f`（working tree；`rust/crates/hive-integrations/`、`contracts/integration-tools.json`、`docs/verification/` 均未提交）

## 快照

新增 `src/tools/notion.rs`（13）、`jira.rs`（9）、`confluence.rs`（8）、`trello.rs`（12）与 4 个 behaviour 测试（61 用例：Notion 18、Jira 10、Confluence 15、Trello 18）；`HttpClient` 新增 `PUT`（纯增量，REG-119）；REG-118 记录差异。上游对照：`notion_tool.py`（844 行）、`jira_tool.py`（516）、`confluence_tool.py`（446）、`trello_tool.py`+`trello_client.py`（376+229）。

## 第二十九轮判据结果

| 判据 | 结果 | 证据 |
| --- | --- | --- |
| V1 | PASS | `cargo fmt --all --check` exit 0；`cargo clippy -p hive-integrations -p hive-server-queens -p hive-senders --all-targets -- -D warnings` exit 0 |
| V2 | PASS | `cargo test -p hive-integrations` → **388 passed**（34 目标，0 failed / 0 ignored；Notion 18、Jira 10、Confluence 15、Trello 18）；`cargo test --workspace` → **3294 passed**（147 目标，exit 0；2 个既有 doctest ignored 在 `hive-server-config`/`hive-server-global`，与本轮无关） |
| V3 | PASS | 全 `rust/crates` 无 `todo!`/`unimplemented!` |
| V4 | PASS | 仅 `#![forbid(unsafe_code)]`，无 `unsafe`（queens 既有 clippy allow 无关） |
| V5 | PASS | 四个新模块顶部均有 `//! Trace: TOOL-06. Upstream:` + 上游路径 |
| V6 | PASS | 四个工具与上游行为对等（详见下）；差异登记 REG-118/119 |
| V7 | PASS | `gen --check` exit 0；覆盖率 **179/910 actions (34/110 modules)** PASS；`check-contracts.sh` exit 0 |
| V8 | PASS（附注） | `check-doc-counts.py` PASS（388）；STATUS §7 的 `388`/`3294`/`179` 与实测一致；REG-118/119 存在且主体真实（附注：REG-118 “缺参用本仓库错误对象”对 `trello_move_card` 不成立） |
| V9 | PASS（附注） | 无 `assert!(true)`/`#[ignore]`；断言具体（整 JSON、method/URL/query/headers/body）；`move_card` 缺参路径无直接用例（附注） |

## V6 行为对等证据

**Notion（13）。**
- 头 `Authorization: Bearer <token>`、`Notion-Version: 2022-06-28`、`Content-Type: application/json`；`https://api.notion.com/v1`；30s。
- `page_size = max(1, min(x, 100))`：search 默认 20、query_database 50、block children 50（测试 250→100、0→1、500→100）；search body 键序 `page_size,query,filter`，query_database `page_size,filter,sorts,start_cursor`。
- 投影：search（id/object/title/url/created/last_edited；page 用 `_extract_title`，database 用 title 数组拼接）、page（title/rich_text/select/multi_select/number/checkbox/date/status 简化）、database（type/id）、block children（id/type/has_children/可选 text）、get_block（+archived/时间）、create/update/delete 状态字段一致。
- 错误 401/403/404/429 逐字；非 200/201 → `Notion API error <status>: <body[:500]>`；超时/其他 → `Request to Notion timed out`/`Notion request failed: …`；`NOTION_API_TOKEN not set` + help 逐字。
- create_page 的 database/page 两分支、`title_property` 校验、`properties_json` 合并失败文本、update 的 `archived is not None`；update_block/append_blocks 的 BlockType 枚举（9 种）、Python `repr` 的非法值文本、逐行拆分去空、>100 块报错、`to_do.checked=false` 均一致。

**Jira（9）。**
- `https://<domain>/rest/api/3`，`Basic base64(email:token)`，`Content-Type`/`Accept: application/json`，30s。
- `/search/jql`（`jql,maxResults,fields`；clamp 1..100，默认 25）；`/project/search`（`maxResults` 默认 50、≤100；`query` truthy）；`/project/{key}?expand=description,lead,issueTypes`；Issue/comment/transition 端点与 method（update PUT、transition/comment POST）一致。
- `_text_to_adf` 结构逐字（doc/version/paragraph/text）；`_adf_to_text` 逐 block 取 text 后每块追加 `\n` 并 strip；labels `split(",")`→strip→去空。
- 401/403/404/429 逐字；非 200/201/204 → `Jira API error <status>: <body[:500]>`；**204 → `{"status":"success"}`**；超时/其他文本一致。
- 投影：search（key/summary/status/assignee/priority/issuetype）、get_issue（含 description ADF、reporter/project/labels/created/updated）、create（key/id/browse URL）、projects、comment、transitions、update/transition URL 均一致。

**Confluence（8）。**
- `_base_url`：显式 `https://` 保留并 `rstrip("/")`，否则加 `https://`（测试 `confluence_base_url_keeps_explicit_scheme`）；Basic auth、JSON 头、30s。
- v2 端点 `/wiki/api/v2/{spaces,pages,spaces/{id}/pages,pages/{id},pages/{id}/children}`；搜索 `/wiki/rest/api/search`。
- CQL 逐字：`type = page AND text ~ "{query}"` + 可选 ` AND space = "{space_key}"` + ` ORDER BY lastModified desc`；`limit` 夹取 1..250（search 1..50）。
- get_page `body-format` 参数、body 提取顺序 `(body_format, storage, view)`、>5000 字符截断为前 5000 + `... (truncated)`（测试断言字符数与后缀）；search excerpt 截断 300；create/update payload 键序（spaceId/status/title/body[/parentId]、id/status/title/body/version{number,message}）；204 或空 body → `{"status":"ok"}`；401/404/其他错误文本一致。

**Trello（12）。**
- query 顺序固定 `key,token` 后接 action 参数（测试断言完整 query 向量）：list_boards（fields 默认 `id,name,url`、limit）、get_member（`id,fullName,username,url`）、list_lists（`id,name,closed`）、list_cards（`id,name,desc,url`）、create_card（idList,name,desc,due,idMembers,idLabels,pos）、move/update PUT（update：name,desc,due,closed,idList,pos）、comment、attachment（url,name）、get_card（fields 默认 all + members/checklists/attachments 字段集）、create_list（idBoard,name,pos）、search（query,modelTypes=cards,cards_limit=min(limit,1000),idBoards）。
- 省略规则：`null` 省略、`false` 发 `"false"`、空字符串保留、空列表 join 后视为 None 省略；`closed` 未提供时不发。
- `limit` 1..1000 校验（`{error,field,help}` 逐字）、`desc` >16384 字符校验、card name/comment text/attachment_url/list name/query 必填文本逐字。
- 响应包装：数组 → `{"boards"|"lists"|"cards": [...]}`，对象原样；非 JSON 成功体 → `{"result": <text>}`；401/403/404/429 逐字，`>=400` 取 JSON message 否则原文；传输异常显式 `Trello request failed: …` 并用 key/token 做 `[REDACTED]`（上游抛出，REG-118/R-018）；凭据兼容 `trello_key`/`trello_token` 与 `trello_api_key`/`trello_api_token` + env。
- **PUT**：`HttpMethod::Put` 纯增量，GET/POST/PATCH/DELETE 未改（REG-119）。

## 缺陷与缺口（均非阻断）

1. **`trello_move_card` 缺参未返回错误对象。** 当 `card_id`/`list_id` 完全缺失时，端口用空串继续发送 `PUT /cards/`（query `idList=`），而其它工具/上游 FastMCP 会拒绝；REG-118 的“缺参用本仓库错误对象”对该 action 不成立，且无对应测试。建议补空值检查与用例（schema 已标 required，正常客户端不受影响）。
2. **退化 JSON 边界。** Notion/Jira/Confluence 的成功体若为合法非对象 JSON（数组/标量），上游后续 `.get` 会抛异常，端口可能返回原值或空；Confluence body 值为 `null` 时上游会 TypeError；属 ADR-003 边界，未在 REG-118 逐项登记。
3. **记录性：** REG-118（account 不路由、非 JSON serde 文本、Trello 传输/脱敏、凭据名兼容、缺参错误对象）与 REG-119（PUT 纯增量）主体真实；PUT 变更经 diff 确认仅新增。

## 复跑命令

```sh
cd /Users/mac/hive/hive_rust

cd rust && cargo fmt --all --check \
  && cargo clippy -p hive-integrations -p hive-server-queens -p hive-senders --all-targets -- -D warnings \
  && cargo test -p hive-integrations \
  && cargo test --workspace && cd ..

cd rust && cargo test -p hive-integrations --test behaviour_notion -- --nocapture
cd rust && cargo test -p hive-integrations --test behaviour_jira -- --nocapture
cd rust && cargo test -p hive-integrations --test behaviour_confluence -- --nocapture
cd rust && cargo test -p hive-integrations --test behaviour_trello -- --nocapture

uv run --no-project python scripts/gen-integration-tools.py --check
uv run --no-project python scripts/check-tool-coverage.py
bash scripts/check-contracts.sh
uv run --no-project python scripts/check-doc-counts.py
```

---

# 第三十轮（G5 stripe_tool + trello 缺参修复，Verdict: FAIL）

- Date: 2026-12-01
- Verifier: independent verifier (ADR-013 / R-030–R-035)
- Verdict: **FAIL**
- Commit: `b6c9f92`（working tree；`rust/crates/hive-integrations/`、`contracts/integration-tools.json`、`docs/verification/` 均未提交）

## 快照

新增 `src/tools/stripe.rs`（54 action，2892 行）与 `tests/behaviour_stripe.rs`（24 用例）；`trello_move_card` 空 `card_id`/`list_id` 返回错误对象且不发请求（R29 非阻断项修复），`behaviour_trello.rs` +1（19）；REG-120 记录差异。上游对照：`stripe_tool.py`（2772 行，驱动 stripe-python **14.3.0**，API 版本 `2026-01-28.clover`）。

## 第三十轮判据结果

| 判据 | 结果 | 证据 |
| --- | --- | --- |
| V1 | PASS | `cargo fmt --all --check` exit 0；`cargo clippy -p hive-integrations -p hive-server-queens -p hive-senders --all-targets -- -D warnings` exit 0 |
| V2 | PASS | `cargo test -p hive-integrations` → **413 passed**（35 目标，0 failed / 0 ignored；Stripe 24、Trello 19）；`cargo test --workspace` → **3319 passed**（148 目标，exit 0；2 个既有 doctest ignored 在 `hive-server-config`/`hive-server-global`） |
| V3 | PASS | 全 `rust/crates` 无 `todo!`/`unimplemented!` |
| V4 | PASS | 仅 `#![forbid(unsafe_code)]`，无 `unsafe` |
| V5 | PASS | `stripe.rs`（TOOL-04）、`trello.rs`（TOOL-06）均有 `//! Trace:` + 上游路径 |
| V6 | **FAIL** | 54 action 的 method/path/编码/头/分页/校验/投影与上游一致；但非 JSON 响应与缺/空 `error.message` 的错误文本与 stripe 14.3.0 不一致（见下） |
| V7 | PASS | `gen --check` exit 0；覆盖率 **233/910 actions (35/110 modules)** PASS；`check-contracts.sh` exit 0 |
| V8 | **FAIL（附注）** | `check-doc-counts.py` PASS（413）；STATUS §7 的 `413`/`3319`/`233` 一致；REG-120 存在，但“错误 message 均与上游一致”过度声明 |
| V9 | PASS（附注） | 无 `assert!(true)`/`#[ignore]`；请求/投影断言具体；但 `stripe_invalid_json_responses_are_reported` 固化了与上游不符的错误文本（见缺陷） |

## V6 证据

**通过部分（与上游一致）。**
- **请求方法/路径**：54 action 的 method 与 v1 路径逐项核对一致（customers/subscriptions/payment_intents/charges/refunds/invoices/invoiceitems/products/prices/payment_links/coupons/balance/balance_transactions/webhook_endpoints/payment_methods/disputes/events/checkout/sessions），含 `confirm|cancel|finalize|pay|void|detach|capture` 与 DELETE（取消订阅、删除 coupon/invoice item）。
- **编码/头**：`Authorization: Bearer`、`Stripe-Version: 2026-01-28.clover`（与 SDK `_ApiVersion.CURRENT` 一致）、POST `Content-Type: application/x-www-form-urlencoded`、每个 POST 生成 UUIDv4 形状 `Idempotency-Key`（SDK `_api_requestor.py:521` 自动生成）、80s（SDK `_http_client.py` 默认）；GET/DELETE 参数走 query，POST 走 form body。
- **form 展开**：`_api_encode` 语义一致——`None` 跳过、数组 `key[i]`、对象 `key[sub]`、布尔 `true/false`、`urlencode` 后恢复字面 `[`/`]`（SDK `_api_requestor.py:603-607` 同）；`metadata[k]`、`items[0][price]`、`line_items[0][price]` 逐字一致；`percent_off` 的 `str(float)`（`20.0`）一致。
- **分页/校验**：全部 list action `limit = min(limit, 100)`（默认 10）、`starting_after` 仅 truthy 才发送；各 wrapper 的 ID 前缀校验、`amount/unit_amount/quantity`、3 字母 currency、coupon 互斥与 duration、checkout `line_items_json`/mode/customer 前缀等校验文本逐字一致；`create_checkout_session` 上游参数确为 `line_items_json: str`（非 list）。
- **投影**：14 个 `_format_*` 与 Rust 字段集/顺序逐项一致（customer/subscription/payment_intent/charge/refund/invoice/invoice_item/product/price/payment_link/coupon/balance/balance_transaction/webhook_endpoint/payment_method/dispute/event/checkout_session/delete）；`has_more` 在列表键之前。
- **多请求语义**：`update_subscription` 先 GET 取 `items.data[0].id` 再 POST；`cancel_subscription(at_period_end)` 走 POST `cancel_at_period_end=true`，否则 DELETE；`update_subscription` 无 items 时返回 `Subscription has no items to update`；`get_subscription_status` 空列表返回 `no_subscription`；`get_customer_by_email` 先 list 再取首个。
- **正常错误路径**：HTTP 错误取 `error.message`，有 `request-id` 时前缀 `Request <id>: `（与 `StripeError.__str__` 一致）；`[REDACTED]` 脱敏。

**失败部分（逐字实测，stripe-python 14.3.0）。**
- 非 JSON 响应：SDK `_interpret_response` 构造 `StripeResponse` 时 `json.loads` 失败，抛 `APIError("Invalid response body from API: %s (HTTP response code was %d)")`。实测：
  - 200 `plain text` → `Invalid response body from API: plain text (HTTP response code was 200)`
  - 500 `oops`（带 `request-id`）→ `Invalid response body from API: oops (HTTP response code was 500)`（**无** `Request …` 前缀）
  - Rust（`stripe.rs:266-270`）→ `Invalid response object from API: "plain text" (HTTP response code was 200)` / `… "oops" …`（“object” vs “body”，Rust Debug 双引号 vs `%s` 原样）。
- JSON 错误体缺/空 `message`：SDK 构造 `StripeError(message=None)`，实测 `{"error": {}}` + `request-id: req_abc` → `Request req_abc: <empty message>`；Rust（`stripe.rs:302` 起，message 为 None 时回落 `invalid_response`）→ `Invalid response object from API: "{\"error\": {}}" (HTTP response code was 500)`。
- 测试 `stripe_invalid_json_responses_are_reported`（`behaviour_stripe.rs:1420,1437`）固化了上述错误文本。

## Trello 修复核验

`handler_move_card` 现对空 `card_id`/`list_id` 返回 `{"error": "card_id is required"}` / `{"error": "list_id is required"}`，且不发送请求；新用例 `move_card_requires_card_and_list_ids` 断言两种空值 + `mock.requests().is_empty()`；Trello 测试 18→19。R29 非阻断项已闭合。

## 缺陷与缺口

1. **阻断（V6）：Stripe 非 JSON 响应的错误文本不符。** 上游 `Invalid response body from API: <raw> (HTTP response code was N)`（无引号、词为 `body`），Rust 为 `Invalid response object from API: "<raw>" (HTTP response code was N)`；模块头（`stripe.rs:26`）与测试均按 Rust 文本描述。REG-120 只登记了“非 JSON body repr 用 Rust Debug”（引号差异），未登记 `object`/`body` 与 `%s` 原样输出的差异。建议改为上游文本，或扩展 REG-120 明确记录。
2. **阻断（V6）：缺/空 `error.message` 的错误文本不符。** 上游返回 `<empty message>`（有 `request-id` 时加 `Request <id>: ` 前缀），Rust 回落 `Invalid response object from API: …`。建议在 `stripe_error_body` 中把缺失/空 message 映射为 `<empty message>` 并保留 request 前缀，或登记 REG-120。
3. **V8：** REG-120 的“错误 message 均与上游一致”与上述两点矛盾；其余登记项（传输失败统一/未发 User-Agent/Idempotency 形状/缺参错误对象/不跟随重定向）属实。
4. **附注：** SDK 对 `error` 为字符串的 OAuth 错误走 OAuth 专用异常、对非 2xx JSON 无 `error` 键用 Python `%r`（单引号）——Rust 分别按 message 字符串/`invalid_response` 处理；后者 repr 差异已在 REG-120。

## 复跑命令

```sh
cd /Users/mac/hive/hive_rust

cd rust && cargo fmt --all --check \
  && cargo clippy -p hive-integrations -p hive-server-queens -p hive-senders --all-targets -- -D warnings \
  && cargo test -p hive-integrations \
  && cargo test --workspace && cd ..

cd rust && cargo test -p hive-integrations --test behaviour_stripe -- --nocapture
cd rust && cargo test -p hive-integrations --test behaviour_trello -- --nocapture

uv run --no-project python scripts/gen-integration-tools.py --check
uv run --no-project python scripts/check-tool-coverage.py
bash scripts/check-contracts.sh
uv run --no-project python scripts/check-doc-counts.py

# 上游 stripe-python 14.3.0 错误文本实测
cd /tmp && /Users/mac/hive/.venv/bin/python - <<'PY'
from stripe._api_requestor import _APIRequestor
r = _APIRequestor._global_instance()
for name, body, code, headers in [
    ("nonjson-200", "plain text", 200, {}),
    ("nonjson-500", "oops", 500, {"request-id": "req_abc"}),
    ("json-no-error-500", '{"type":"x"}', 500, {"request-id": "req_abc"}),
    ("json-error-empty-obj-500", '{"error": {}}', 500, {"request-id": "req_abc"}),
    ("json-error-msg-401", '{"error": {"message": "Invalid API Key provided."}}', 401, {"request-id": "req_123"}),
]:
    try:
        r._interpret_response(body, code, headers, "V1")
    except Exception as e:
        print(name, "->", repr(str(e)))
PY
```

---

# 第三十一轮（Stripe 错误文本修复复验，Verdict: PASS）

- Date: 2026-12-01
- Verifier: independent verifier (ADR-013 / R-030–R-035)
- Verdict: **PASS**
- Commit: `b6c9f92`（working tree；`rust/crates/hive-integrations/`、`contracts/integration-tools.json`、`docs/verification/` 均未提交）

## 快照

复验 R30 的两处 Stripe 错误文本修复：`invalid_response_body`（非 JSON 原文、无引号、`body` 措辞，2xx 解析失败与错误路径共用）、`<empty message>`（保留 `Request <id>: ` 前缀）、测试期望更新、REG-120 重写。上游为锁定版 stripe-python **14.3.0**（`api_version=2026-01-28.clover`）。其余 54 action 行为本轮未变。

## 第三十一轮判据结果

| 判据 | 结果 | 证据 |
| --- | --- | --- |
| V1 | PASS | `cargo fmt --all --check` exit 0；`cargo clippy -p hive-integrations -p hive-server-queens -p hive-senders --all-targets -- -D warnings` exit 0 |
| V2 | PASS | `cargo test -p hive-integrations` → **414 passed**（35 目标，0 failed / 0 ignored；Stripe 25、Trello 19）；`cargo test --workspace` → **3320 passed**（148 目标，exit 0；2 个既有 doctest ignored 在 `hive-server-config`/`hive-server-global`） |
| V3 | PASS | 全 `rust/crates` 无 `todo!`/`unimplemented!` |
| V4 | PASS | 仅 `#![forbid(unsafe_code)]`，无 `unsafe` |
| V5 | PASS | `stripe.rs` 顶部 `//! Trace: TOOL-04. Upstream:` + 上游路径 |
| V6 | PASS | 两类错误文本与 SDK 14.3.0 逐字一致（见下）；正常 `error.message` + Request 前缀、投影/编码/校验不变 |
| V7 | PASS | `gen --check` exit 0；覆盖率 **233/910 actions (35/110 modules)** PASS；`check-contracts.sh` exit 0 |
| V8 | PASS（附注） | `check-doc-counts.py` PASS（414）；STATUS §7 的 `414`/`3320`/`233` 一致；REG-120 已重写，包含修复历史与 `已修（R31）`，不再过度声明；附注：模块头仍残留旧措辞 |
| V9 | PASS（附注） | 无 `assert!(true)`/`#[ignore]`；新增 `empty_error_message_uses_the_library_placeholder`，`stripe_invalid_json_responses_are_reported` 期望改为上游文本 |

## V6 证据（stripe-python 14.3.0 实测 vs Rust）

用 `/Users/mac/hive/.venv/bin/python` 直接调用 `_APIRequestor._interpret_response` 测量，Rust 值由 `stripe.rs` 的分支/格式串与通过测试的输出核对：

| 响应 | SDK 14.3.0 输出 | Rust 输出 | 结果 |
| --- | --- | --- | --- |
| 200 `plain text` | `Invalid response body from API: plain text (HTTP response code was 200)` | 同左（`invalid_response_body`，`stripe.rs:266-271`） | 逐字一致 |
| 500 `oops` + `request-id` | `Invalid response body from API: oops (HTTP response code was 500)`（无 Request 前缀） | 同左 | 逐字一致 |
| `{"error": {}}` + `req_abc` | `Request req_abc: <empty message>` | 同左（`<empty message>` + request 前缀） | 逐字一致 |
| `{"error": {"message": ""}}` + `req_abc` | `Request req_abc: <empty message>` | 同左 | 逐字一致 |
| `{"error": {"message": "Invalid API Key provided."}}` + `req_123` | `Request req_123: Invalid API Key provided.` | 同左 | 逐字一致 |
| `{"type":"x"}`（JSON 无 `error`） | `Invalid response object from API: '{"type":"x"}' (HTTP response code was 500)`（Python `%r`） | `Invalid response object from API: "{\"type\":\"x\"}" ...`（Rust Debug） | repr 差异，REG-120 已登记 |

`interpret_response` 现按上游分流：2xx 解析失败与非 JSON 错误体 → `invalid_response_body`（原文）；JSON 无 `error` 键 → `invalid_response`（repr，已登记）；错误对象缺/空 `message` → `<empty message>`；有 `request-id` 时统一前缀 `Request <id>: `。

## 缺陷与缺口（均非阻断）

1. **模块头残留旧措辞（V8 附注）：** `stripe.rs:24-26` 仍写“a successful response that is not JSON becomes ... `Invalid response object from API`”，与已修代码（`Invalid response body from API`）不符；建议同步该行源码注释。
2. **未登记的极端边界：** SDK 对 `{"error": "<string>", "error_description": ...}`（OAuth 形态）抛专用 OAuth 异常、str 为 description（带 Request 前缀），Rust 把 `error` 字符串当 message；54 个 v1 action 不产生该形态，REG-120 未登记。另 `{"error": null}` 上游会抛未捕获 `AttributeError`，Rust 回落 repr invalid-response——均为退化边界。
3. REG-120 现文本真实（已修历史、body 原文、`<empty message>`、repr 差异、UA/重定向/Idempotency/缺参差异）；其余门禁与 STATUS 数字一致。

## 复跑命令

```sh
cd /Users/mac/hive/hive_rust

cd rust && cargo fmt --all --check \
  && cargo clippy -p hive-integrations -p hive-server-queens -p hive-senders --all-targets -- -D warnings \
  && cargo test -p hive-integrations \
  && cargo test --workspace && cd ..

cd rust && cargo test -p hive-integrations --test behaviour_stripe -- --nocapture

uv run --no-project python scripts/gen-integration-tools.py --check
uv run --no-project python scripts/check-tool-coverage.py
bash scripts/check-contracts.sh
uv run --no-project python scripts/check-doc-counts.py

# stripe 14.3.0 错误文本实测（非 JSON 200/500、{"error":{}} + request-id）
cd /tmp && /Users/mac/hive/.venv/bin/python - <<'PY'
from stripe._api_requestor import _APIRequestor
r = _APIRequestor._global_instance()
for name, body, code, headers in [
    ("nonjson-200", "plain text", 200, {}),
    ("nonjson-500", "oops", 500, {"request-id": "req_abc"}),
    ("json-error-empty-obj-500", '{"error": {}}', 500, {"request-id": "req_abc"}),
    ("json-error-empty-msg-500", '{"error": {"message": ""}}', 500, {"request-id": "req_abc"}),
    ("json-error-msg-401", '{"error": {"message": "Invalid API Key provided."}}', 401, {"request-id": "req_123"}),
]:
    try:
        r._interpret_response(body, code, headers, "V1")
    except Exception as e:
        print(name, "->", repr(str(e)))
PY
```

---

# 第三十二轮（MIG-01/MIG-06 CLI 字节对等，Verdict: PASS）

- Date: 2026-12-01
- Verifier: independent verifier (ADR-013 / R-030–R-035)
- Verdict: **PASS**
- Commit: `ce7e049`（working tree 干净且已推送；MIG 改动位于该提交及其后推送）

## 快照

验收 GOAL §6 / MIG-01、MIG-06 的 CLI 字节对等修复与自动对照：`hive-cli::util::json_pretty`/`json_compact`（Python `ensure_ascii=True` 与非 ASCII 代理对、compact 默认分隔符 `, `/`: `）、`hive-cli::queen::catalog_entry`（`custom` 位于 `portrait` 前）、`scripts/migration-check.py`、证据 `docs/evidence/2026-12-01-migration-cli.md`、REG-121/122 已修、REG-123/124 记录。二进制由当前源码 `cargo build -p hive-app --bin hive` 确认最新（0.24s，无重编）。

## 第三十二轮判据结果

| 判据 | 结果 | 证据 |
| --- | --- | --- |
| V1 | PASS | `cargo fmt --all --check` exit 0；`cargo clippy -p hive-integrations -p hive-server-queens -p hive-senders -p hive-cli --all-targets -- -D warnings` exit 0 |
| V2 | PASS | `cargo test --workspace` → **3324 passed**（148 目标，exit 0；较 R31 +4，为 `util` 的 `ensure_ascii` 单测；2 个既有 doctest ignored 在 `hive-server-config`/`hive-server-global`） |
| V3 | PASS | `hive-cli`/`hive-integrations` 等无 `todo!`/`unimplemented!` |
| V4 | PASS | `hive-cli/src/lib.rs:10` `#![forbid(unsafe_code)]`；无 `unsafe` |
| V5 | PASS | `util.rs`（CLI-01..07）、`queen.rs`（CLI-02）均有 `//! Trace:` + 上游路径 |
| V6 | PASS | `migration-check.py` **PASS 5/5（exit 0）**；真实 `~/.hive` 抽查 `queen`/`colony`/`mcp` 逐字节一致，`session` 仅 `uptime_seconds`（REG-123），`skill` 仅 20 个内置 `location`（REG-124），归一化后逐字节一致；非 ASCII `小周` 两端口均为 `小周` |
| V7 | PASS | 覆盖率 `233/910 actions (35/110 modules)` PASS；`check-contracts.sh` exit 0 |
| V8 | PASS（附注） | `check-doc-counts.py` PASS（414）；STATUS §7 的 `414`/`3324`/`233` 与实测一致；REG-121/122“已修”、123/124 记录真实；证据文档存在；附注：MAP MIG-01/06 状态待本轮后更新 |
| V9 | PASS | 无 `assert!(true)`/`#[ignore]`；`ensure_ascii` 单测断言 `小周` 与 `😀`，无平凡断言 |

## 自动对照与抽查（真实 `~/.hive`，只读）

`HIVE_HOME=/Users/mac/.hive`，Python 上游 `/Users/mac/hive/hive`（wrapper）与 Rust `rust/target/debug/hive` 同参数执行：

```sh
cd /Users/mac/hive/hive_rust
uv run --no-project python scripts/migration-check.py --python /Users/mac/hive/hive --rust rust/target/debug/hive
# PASS hive queen list --json / colony / mcp / session / skill
# migration-check: PASS (5/5)   exit 0
```

| 命令 | 实测 |
| --- | --- |
| `queen list --json` | 4618 B，双方 **sha256 相同**（`81522463…`），`custom` 键序与上游一致 |
| `colony list --json` | 181 B，**逐字节一致** |
| `mcp list --json` | 3 B，**逐字节一致** |
| `session list --json` | 2460 B，`diff` 仅 2 处 `uptime_seconds`（REG-123）；`小周` 两侧均为 `小周` |
| `skill list --json` | 195 技能；仅 20 个内置 `location` 前缀不同（12 `_default_skills` + 8 `_preset_skills`；上游 `…/core/framework/skills/…` vs Rust `~/.hive/cache/skills/bundled/…`，REG-124）；将这两段前缀替换后 158601 B **逐字节一致** |

## 缺陷与缺口（均非阻断）

1. **文档状态待更新（V8 附注）：** MAP.md:315 仍写 MIG-01“待 R32 独立复验”、MAP.md:320 MIG-06“todo”；本轮 PASS 后建议同步为已验收/部分（STATUS 侧 MIG-01 已写 5/5、MIG-06 已注明“其余命令待逐一对照”）。GOAL §6 的“待验收”可由协调方在收口时更新。
2. **理论边界（未覆盖）：** `ensure_ascii` 仅转义 `> 0x7F` 的字符，Python `json.dumps` 还会把 `U+007F`（DEL）转义为 `\u007f`；浮点极端值（如 `1e+20`、`1e-07`）Python 与 serde 的指数拼写可能不同。真实 `~/.hive` 的 5 条命令未触发；若后续命令引入 DEL 或极端浮点需补测。
3. `migration-check` 仅归一化 REG-123 时间键与 REG-124 内置 location，未比较 stderr；对本轮 JSON 字节对等目标足够，脚本在归一化规则失配时会失败（fail-closed）。

## 复跑命令

```sh
cd /Users/mac/hive/hive_rust

cd rust && cargo fmt --all --check \
  && cargo clippy -p hive-integrations -p hive-server-queens -p hive-senders -p hive-cli --all-targets -- -D warnings \
  && cargo test --workspace && cd ..

uv run --no-project python scripts/migration-check.py \
  --python /Users/mac/hive/hive --rust rust/target/debug/hive

# 抽查（真实 ~/.hive）
cd /Users/mac/hive && HIVE_HOME=/Users/mac/.hive ./hive queen list --json > /tmp/py.json
cd /Users/mac/hive/hive_rust && HIVE_HOME=/Users/mac/.hive rust/target/debug/hive queen list --json > /tmp/rs.json
diff -q /tmp/py.json /tmp/rs.json
cd /Users/mac/hive && HIVE_HOME=/Users/mac/.hive ./hive session list --json > /tmp/py_s.json
cd /Users/mac/hive/hive_rust && HIVE_HOME=/Users/mac/.hive rust/target/debug/hive session list --json > /tmp/rs_s.json
diff /tmp/py_s.json /tmp/rs_s.json    # 仅 uptime_seconds（REG-123）

uv run --no-project python scripts/check-tool-coverage.py
bash scripts/check-contracts.sh
uv run --no-project python scripts/check-doc-counts.py
```

---

# 第三十三轮（MIG-08 dashboard 托管 + MIG-02/07 证据 + MIG-03/04/05 审计，Verdict: FAIL）

- Date: 2026-12-01
- Verifier: independent verifier (ADR-013 / R-030–R-035)
- Verdict: **FAIL**
- Commit: `c59a166`（working tree 干净）

## 快照

验收 MIG-08 `FrontendDist::discover()` 候选修复、MIG-02/07 HTTP 对照证据，并独立审计 MIG-03/04/05 现有证据。二进制度由当前源码 `cargo build -p hive-app --bin hive` 重建（45.91s，目标 15:10）。上游 Python 为 `/Users/mac/hive` 仓库（wrapper `./hive`），HIVE_HOME=`/Users/mac/.hive`。

## 第三十三轮判据结果

| 判据 | 结果 | 证据 |
| --- | --- | --- |
| V1 | PASS | `cargo fmt --all --check` exit 0；`cargo clippy -p hive-integrations -p hive-server-queens -p hive-senders -p hive-cli --all-targets -- -D warnings` exit 0 |
| V2 | PASS | `cargo test --workspace` → **3325 passed**（148 目标，exit 0；较 R32 +1，为 `discover_checks_cwd_then_checkout_and_binary_layouts`；2 个既有 doctest ignored） |
| V3 | PASS | `hive-server`/`hive-server-app`/`hive-server-browser`/`hive-cli` 无 `todo!`/`unimplemented!` |
| V4 | PASS | 上述 crate 均 `#![forbid(unsafe_code)]`，无 `unsafe` |
| V5 | PASS | `static_files.rs` 顶部 `//! Trace: SRV-02, SRV-12. Parity: framework/server/app.py::...` |
| V6 | PASS | 真实 `~/.hive` Rust serve：`/` 200 字节一致、assets 200、SPA 200；`migration-check` 5/5；config 五端点语义一致（REG-126） |
| V7 | PASS | 覆盖率 `233/910 actions (35/110 modules)` PASS；`check-contracts.sh` exit 0 |
| V8 | **FAIL** | `check-doc-counts.py` PASS（414）；但 `docs/evidence/2026-12-01-migration-http.md`（`c59a166` 新增）仍写 Rust `/`=404/“必须修复”，与修复相反；STATUS MIG-02“待做”、MAP MIG-02/08 状态不一致 |
| V9 | PASS | 无 `assert!(true)`/`#[ignore]`；`discover` 用例断言 checkout/primary/binary 三种布局 |

## MIG-08 实测（从 `/Users/mac/hive` 启动）

```sh
cd /Users/mac/hive && HIVE_HOME=/Users/mac/.hive \
  /Users/mac/hive/hive_rust/rust/target/debug/hive serve --host 127.0.0.1 --port 18883
```

| 请求 | 结果 |
| --- | --- |
| `GET /` | **200**，450 B，sha256 `d31b0f0e3c6962eb71a2445bbcd1d12fcb9c4268c3634d1a1ac863478f024631`，与 `/Users/mac/hive/core/frontend/dist/index.html` **完全相同** |
| `GET /assets/_baseUniq-D5PQA7Vy.js` | **200**，8497 B，与 dist 文件等长 |
| `GET /colonies/not-a-real-route` | **200**，sha256 与 index.html 相同（SPA fallback） |

`discover_with` 候选顺序为 `cwd/frontend/dist` → `cwd/core/frontend/dist` → `exe/frontend/dist` → `exe/../frontend/dist` → `exe/../core/frontend/dist`；`discover_checks_cwd_then_checkout_and_binary_layouts` 覆盖 checkout、primary 优先级、binary-adjacent。功能修复 **PASS**。

## MIG-02/07 对照

`migration-check.py`：**PASS 5/5，exit 0**（queen/colony/mcp/session/skill）。
独立双跑（Python `./hive serve` 与 Rust，端口 18882/18883）比较：`/api/config/features`、`/api/config/llm`、`/api/config/models`、`/api/config/rate-limits`、`/api/health` 五端点 **JSON 语义相等**；原始字节差异仅为空白（Python `{"features": {` vs Rust `{"features":{`），与 REG-126 一致。MIG-02（语义/未知键保留）在本轮抽查范围内可信；MIG-07 仍为“226 路由已覆盖、真实前端/客户端对照待做”（STATUS 如实）。

## MIG-03/04/05 审计结论（不看声明，仅据代码/测试/实测）

**MIG-03（Fernet/存储后端）：部分可信。**
- `hive-credentials`（87 tests）含真实双向向量：`decrypts_python_golden_token`（Python 生成的 token → Rust 解密）与 `encrypts_python_fixed_iv_vector_byte_for_byte`（固定 IV/timestamp）。我独立用 Python `cryptography` 验证：`PYTHON_TOKEN` 解密为 `python-token-payload`；用 AES-CBC+HMAC-SHA256+PKCS7 重建的固定 IV token **与常量逐字节相同**，解密为 `golden-payload`。Fernet 双向互操作 **已证实**。
- `key_storage.rs` 覆盖 env/文件/shell config/desktop 门控等单元行为。
- 缺口：GOAL MIG-03 还要求“4 种存储后端可读、密钥引导路径一致”，无跨实现端到端测试；STATUS“4 后端互操作待端到端”属实。状态：**Fernet 核心 PASS，MIG-03 整体 PARTIAL**。

**MIG-04（SQLite schema/迁移）：未验证（NOT VERIFIED）。**
- 代码层面 `hive-tracker` 的 `BOOTSTRAP_SCHEMA`、`SCHEMA_VERSION=3`、四条 PRAGMA、`CHANGE_LOG_MAX=10000` 与上游 `core/framework/host/tracker_db.py` 结构一致（我逐项比对 DDL/列/约束/索引）。
- 测试（139 passed）有 `ensure_creates_fresh_schema_v3`、`ensure_is_idempotent`、`ensure_preserves_queen_tables`、`migration_from_v2_backfills_change_triggers`（测试名对齐上游 `test_tracker_db.py`），但 DB 均由 Rust 创建或合成 SQL 构造。
- `hive-storage` 不含 SQLite（`global-db` 为 HTTP 客户端，`rusqlite` 刻意不是依赖）。
- 缺口：**没有**“用 Python 生成的 `tracker.db` 夹具打开后 schema 不变”或“Rust 写入可被上游读取”的跨实现测试。因此协调方所称“上游 schema 对照测试”只到测试意图/DDL 对齐层；GOAL MIG-04 未被验证。STATUS“待做”、MAP“todo”准确。

**MIG-05（磁盘格式）：部分可信（PARTIAL）。**
- 有实际格式测试：`hive-session::state::upstream_fixture_round_trips`（Python `SessionState.model_dump()` 形状回环）；`hive-tasks` 的 `tasks.json` 精确格式（2 空格缩进、无尾换行、0600）与 `reminder_state.json` 精确字符串；`hive-skills` parser/writer/models 与枚举字符串。
- CLI 读路径经 MIG-01 5 命令真实对照。
- 缺口：worker/colony/tracker/memory 文件路径与 JSONL 写格式没有跨实现对照；STATUS“写路径与 JSONL 格式待专门测试”准确。状态：**PARTIAL**。

## 缺陷与缺口

1. **阻断（V8）：证据文件与修复相反。** `docs/evidence/2026-12-01-migration-http.md` 由修复提交 `c59a166` 新增，但表格第 13 行仍写 Rust `/`=**404**、说明“必须修复后才能关闭 MIG-08”；未记录修复后的 200/字节一致/assets/SPA。请更新该文件（或补一节“修复后”）后再验收。
2. **文档状态不一致：** STATUS.md:183 MIG-02“待做”与本轮证据（config 五端点语义一致）不符；MAP.md:316/321/322 的 MIG-02/07/08 状态（todo / 待 R33）亦需收口更新。
3. **MIG-04 需要真正的跨实现夹具测试**：Python 创建的 tracker.db（v3，含 `_tracker_*` 与用户表）→ Rust `ensure_tracker_db` 打开后 schema/`user_version`/数据不变；Rust 写入后 Python 可读。当前仅有 Rust 自建/合成 v2 测试。
4. **MIG-03** 需补 4 存储后端的端到端互操作；**MIG-05** 需补 worker/colony/tracker/memory 与 JSONL 写格式对照。以上不阻断 MIG-08，但阻断 MIG-03/04/05 的 GOAL 关闭。

## 复跑命令

```sh
cd /Users/mac/hive/hive_rust

cd rust && cargo fmt --all --check \
  && cargo clippy -p hive-integrations -p hive-server-queens -p hive-senders -p hive-cli --all-targets -- -D warnings \
  && cargo test --workspace && cd ..

uv run --no-project python scripts/migration-check.py \
  --python /Users/mac/hive/hive --rust rust/target/debug/hive

# MIG-08 实测
cd /Users/mac/hive/hive_rust/rust && cargo build -p hive-app --bin hive && cd /Users/mac/hive
HIVE_HOME=/Users/mac/.hive /Users/mac/hive/hive_rust/rust/target/debug/hive serve --host 127.0.0.1 --port 18883 &
sleep 2
curl -s -o /tmp/rs_index.html -w '%{http_code}\n' http://127.0.0.1:18883/
shasum -a 256 /tmp/rs_index.html /Users/mac/hive/core/frontend/dist/index.html
curl -s -o /dev/null -w '%{http_code}\n' http://127.0.0.1:18883/assets/_baseUniq-D5PQA7Vy.js
curl -s -o /tmp/rs_spa.html -w '%{http_code}\n' http://127.0.0.1:18883/colonies/not-a-real-route
shasum -a 256 /tmp/rs_spa.html

# MIG-03 Fernet 独立复核
cd /tmp && /Users/mac/hive/.venv/bin/python - <<'PY'
import base64, hmac, hashlib, struct
from cryptography.fernet import Fernet
from cryptography.hazmat.primitives.ciphers import Cipher, algorithms, modes
KEY="AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8="
TOKEN="gAAAAABq_D7giOz2HXg32Gm5vMm3gaLNvM_iOrdHsDme0fe1NF3lnq-X4Ud6PEFa1iJsocMfE2JyvBiDmfX1WNmlutuXPEUD_QVgioLZOrxRrQsjG9O6XB0="
FIXED="gAAAAABlU_EAAAECAwQFBgcICQoLDA0OD0AbwU_X0hb-Ze1suB3Wjac86ZymWWf-Onx57whALqhfeC8JYjZrwIZdaNcH9kbuBQ=="
f=Fernet(KEY.encode()); print(f.decrypt(TOKEN.encode()), f.decrypt(FIXED.encode()))
raw=base64.urlsafe_b64decode(KEY); signing,enc=raw[:16],raw[16:]
iv=bytes(range(16)); ts=1_700_000_000; plain=b"golden-payload"
pad=16-len(plain)%16; pt=plain+bytes([pad])*pad
ct=Cipher(algorithms.AES(enc), modes.CBC(iv)).encryptor().update(pt)
body=bytes([0x80])+struct.pack(">Q",ts)+iv+ct
print(base64.urlsafe_b64encode(body+hmac.new(signing,body,hashlib.sha256).digest()).decode()==FIXED)
PY

# MIG-03/04/05 定向测试
cd rust && cargo test -p hive-credentials && cargo test -p hive-storage \
  && cargo test -p hive-tracker && cargo test -p hive-session \
  && cargo test -p hive-tasks && cargo test -p hive-skills && cd ..

uv run --no-project python scripts/check-tool-coverage.py
bash scripts/check-contracts.sh
uv run --no-project python scripts/check-doc-counts.py
```

---

# 第三十四轮（R33 V8 修复 + MIG-04 双向证据 + ADR-025/REG-127，Verdict: PASS）

- Date: 2026-12-01
- Verifier: independent verifier (ADR-013 / R-030–R-035)
- Verdict: **PASS**
- Commit: `65186db`（working tree 干净）

## 快照

复验 R33 V8 修复：证据文档 dashboard 行、STATUS/MAP 同步；新增 MIG-04 双向证据（`scripts/mig-tracker-roundtrip.py` + `hive-tracker` example + `docs/evidence/2026-12-01-migration-tracker-db.md`）；ADR-025 / R-036 用户决定；REG-127 `skill remove` clap panic 修复与 MIG-09 证据。

## 第三十四轮判据结果

| 判据 | 结果 | 证据 |
| --- | --- | --- |
| V1 | PASS | `cargo fmt --all --check` exit 0；`cargo clippy -p hive-integrations -p hive-server-queens -p hive-senders -p hive-cli -p hive-tracker --all-targets -- -D warnings` exit 0 |
| V2 | PASS | `cargo test --workspace` → **3326 passed**（148 目标，exit 0；较 R33 +1，为 `flag_access_with_an_undefined_id_is_none`；2 个既有 doctest ignored） |
| V3 | PASS | 相关 crate 无 `todo!`/`unimplemented!` |
| V4 | PASS | 相关 crate `#![forbid(unsafe_code)]`，无 `unsafe` |
| V5 | PASS | `mig_roundtrip.rs` 有 `//! Trace: GAP/MIG-04`；既有模块 Trace 不变 |
| V6 | PASS | `migration-check` **5/5 exit 0**；`mig-tracker-roundtrip.py` **PASS exit 0**；真实 skill fork/remove 双跑通过（见下） |
| V7 | PASS | 覆盖率 `233/910 actions (35/110 modules)` PASS；`check-contracts.sh` exit 0 |
| V8 | PASS（附注） | `check-doc-counts.py` PASS（414）；证据文档已改为修复后 200/字节一致；STATUS MIG-02 与 MAP MIG-02/07/08 已同步；ADR-025/R-036/REG-127 存在且真实；附注见下 |
| V9 | PASS | 无 `assert!(true)`/`#[ignore]`；新增 flag/discover 用例断言具体值 |

## R33 V8 修复核验

`docs/evidence/2026-12-01-migration-http.md` 现记录：`/`（dashboard）Python 200、Rust **200（修复 REG-125 后）**、**字节一致（sha256 相同，450 B）**，assets/SPA 200 → MIG-08 关闭。与 R33 实测（sha256 `d31b0f0e…`）一致。STATUS.md:183 MIG-02 改为“已对照 …（JSON 空白差异 REG-126，按 ADR-025 不阻塞）”；MAP.md:316/322 MIG-02/MIG-08 同步；MAP MIG-07 为“226/226 路由已覆盖，需前端/客户端对照”。

## MIG-04 双向证据核验

执行 `uv run --no-project python scripts/mig-tracker-roundtrip.py`（exit 0）：

```
rust probe ok: version=3 tables=["_tracker_changes", "_tracker_meta", "_tracker_registry"]
python read-back ok: version=3, rust meta + probe row visible
mig-tracker-roundtrip: PASS
```

脚本使用上游 `framework.host.tracker_db.ensure_tracker_db`（`uv run --project /Users/mac/hive`）创建 v3 DB 并写入 `mig_python_key`；Rust example 打印/校验 `user_version=3`、`_tracker_meta` 与 Python meta，写入 `mig_rust_key` 与 `mig_probe` 行；Python 读回 `PRAGMA user_version=3`、`mig_rust_key=rust-value`、`mig_probe.note=written-by-rust`。**Python→Rust→Python 数据互操作已实测**。

## ADR-025 / R-036 边界确认

ADR-025（DECISIONS.md:562）与 RULES R-036（RULES.md:50）一致：放松的是日志（tracing/logging）、诊断/警告文本、库异常 message、帮助文本排版、非契约错误描述（语义等价、可定位即可）；**仍要求对等**：HTTP JSON 的字段/类型/状态码/错误信封结构、CLI `--json` 的字段与值、`HIVE_HOME` 磁盘格式、SQLite schema、Fernet 密文、SSE 帧字段。REG-126 的 JSON 空白属非契约格式（不在“字段/类型/状态码/错误信封”之列），STATUS 据此不阻塞是自洽的；若要求 JSON 字节级格式，需另行收紧 ADR。MIG-07/STATUS 已按此调整（config/health/dashboard 实跑通过，真实非浏览器客户端待做）。

## REG-127 / MIG-09 核验

- `hive-cli::flag`/`flag_bool`/`flag_many` 已改 `try_get_one`/`try_get_many`；单测 `flag_access_with_an_undefined_id_is_none` 断言未定义 id 返回 `None/false`。
- 真实执行：`HIVE_HOME=<empty> hive skill remove no-such-skill --json` → rc=1，`{"error":"skill 'no-such-skill' not found"}`，**无 clap panic**。
- 我在全新临时 `HIVE_HOME` 上独立复跑双向：Rust `skill fork hive.error-recovery --name mig-rust-fork` → Python `skill list` 可见；Python fork `mig-py-fork` → Rust list 可见；Rust remove 两者 → Python list 计数 0。MIG-09 技能双向写/删证据成立（Python 输出的 `SKILL_NAME_MISMATCH` 属 `~/.agents/skills` 诊断文本，按 ADR-025 不阻塞）。

## 缺陷与缺口（均非阻断）

1. **MIG-04 证据可加强：** Rust 侧使用 example 里的原始 `rusqlite::Connection`，未走生产 `hive_tracker::db::ensure_tracker_db`；example 只断言 `_tracker_meta`，三表是打印而非断言；也未测“Rust 创建的 DB → Python 打开”。建议用生产 `ensure_tracker_db` 打开 Python v3 DB（断言 schema/`user_version` 不变且三表齐全），并补反向方向；sessions/colony DB 仍待做（STATUS/MAP 已注明“其余 DB 待做”）。
2. **文档小差异：** MAP.md:315 MIG-01 仍写“待 R32 独立复验”（R32 已 PASS）；MAP MIG-03/05/06 为 todo 而 STATUS 为 partial，粒度不一致，建议同步。
3. **剩余 MIG 缺口（状态如实）：** MIG-03 四存储后端端到端；MIG-05 JSONL/worker/colony/tracker/memory 写格式；MIG-09 session/colony/credentials 双跑。以上不阻断本轮修复，但阻断对应 GOAL 关闭。

## 复跑命令

```sh
cd /Users/mac/hive/hive_rust

cd rust && cargo fmt --all --check \
  && cargo clippy -p hive-integrations -p hive-server-queens -p hive-senders -p hive-cli -p hive-tracker --all-targets -- -D warnings \
  && cargo test --workspace && cd ..

uv run --no-project python scripts/migration-check.py \
  --python /Users/mac/hive/hive --rust rust/target/debug/hive
uv run --no-project python scripts/mig-tracker-roundtrip.py

# REG-127 / MIG-09 抽查
cd rust && cargo build -p hive-app --bin hive && cd ..
tmp=$(mktemp -d)
HIVE_HOME=$tmp rust/target/debug/hive skill remove no-such-skill --json   # rc=1 JSON error, no panic
HIVE_HOME=$tmp rust/target/debug/hive skill fork hive.error-recovery --name mig-rust-fork --json --yes
cd /Users/mac/hive && HIVE_HOME=$tmp ./hive skill list --json | grep mig-rust-fork && cd /Users/mac/hive/hive_rust
HIVE_HOME=$tmp rust/target/debug/hive skill remove mig-rust-fork --json

uv run --no-project python scripts/check-tool-coverage.py
bash scripts/check-contracts.sh
uv run --no-project python scripts/check-doc-counts.py
```

---

# 第三十五轮（MIG-03 凭据规格目录 + server specs 接入，Verdict: FAIL）

- Date: 2026-12-01
- Verifier: independent verifier (ADR-013 / R-030–R-035)
- Verdict: **FAIL**
- Commit: `c81e0c3`（验收期间 HEAD 从提交说明的 `f86afb7` 前进到 `c81e0c3`「serve upstream credential specs」；目录本身在 f86afb7）

## 快照

`f86afb7`：`scripts/gen-credential-specs.py`（ADR-026）+ `contracts/credential-specs.json` + `specs_generated.rs`（114 条）；`hive-cred browse/inspect` 使用生成表；`check-contracts.sh` 新增 `--check`；REG-129。验收期间 `c81e0c3` 将生成目录注入 `hive-server-app`，`/api/credentials/specs` 返回 115 行；REG-130 + 证据补充。最终 working tree 干净，以下门禁在 `c81e0c3` 上复跑。

## 第三十五轮判据结果

| 判据 | 结果 | 证据 |
| --- | --- | --- |
| V1 | PASS | `cargo fmt --all --check` exit 0；`cargo clippy -p hive-integrations -p hive-server-queens -p hive-senders -p hive-cli -p hive-credentials -p hive-tracker -p hive-server-app -p hive-server-config --all-targets -- -D warnings` exit 0 |
| V2 | PASS | `cargo test --workspace` → **3326 passed**（148 目标，exit 0；2 个既有 doctest ignored） |
| V3 | PASS | 相关 crate 无 `todo!`/`unimplemented!` |
| V4 | PASS | 相关 crate `#![forbid(unsafe_code)]`，无 `unsafe` |
| V5 | PASS | 生成器/目录/CLI 均有 Trace（G5/TOOL-04、MIG-03） |
| V6 | **FAIL** | 名称 114/114 与 browse/inspect 抽样一致；但生成目录与运行期 `CREDENTIAL_SPECS` 有 7 处字段不符，server 端点有 12 处不符（见下） |
| V7 | PASS | `gen-credential-specs.py --check` → `credential-specs: up to date (114 specs)` exit 0；`check-contracts.sh` PASS（含新门禁）；覆盖率 233/910 (35/110) PASS |
| V8 | **FAIL** | REG-129/130、`c81e0c3` 提交信息与证据称“字段值一致/字节差仅空白”，实测不符 |
| V9 | PASS | 无 `assert!(true)`/`#[ignore]`；相关测试具体 |

## 核验结果

**CLI 面（通过）。**
- `hive-cred browse --json`：Python `/Users/mac/hive/.venv/bin/hive-cred` 与 Rust 均 5,115 B，**sha256 相同**（`7d4f10d9cdb32b8d…`）。
- `inspect`：slack、cloudflare、airtable_pat、postgres、mattermost、telegram、freshdesk 两侧输出**逐字节一致**（inspect 仅暴露 credential_id/account/accounts/keys/type，不含 tools/group）。
- `gen-credential-specs.py --check` 与 contracts 门禁、migration-check 5/5、mig-tracker-roundtrip PASS 均通过。

**生成目录 vs Python `CREDENTIAL_SPECS`（失败）。** 名称 114/114 相等；抽样 slack/cloudflare/airtable_pat 字段一致（cloudflare `name != credential_id` 正确）；但全量字段比较有 **7 处不一致**：

| spec | 字段 | Python 运行期 | 生成目录 |
| --- | --- | --- | --- |
| mattermost, mattermost_url | `health_check_endpoint` | `None` | `""` |
| postgres | `health_check_endpoint` | `None` | `""` |
| postgres | `health_check_method` | `None` | `"GET"` |
| telegram | `aden_provider_name` | `None` | `""` |
| freshdesk, freshdesk_domain | `tools` | 17 个 | **`[]`** |

根因：生成器 `tools=_FRESHDESK_TOOLS`（Name）无法 `literal_eval` → 回落默认 `[]`；显式 `None` 被“Sanitise explicit None”为字段默认值。`--check` 只验证“重新生成结果一致”，不验证与运行期语义一致。

**`/api/credentials/specs`（c81e0c3 接入后，失败）。** 同一 `~/.hive` 双跑：Python 200/115 行/103,897 B，Rust 200/115 行/98,972 B；`credential_id` 集合相同，但除 `available` 外有 **12 处字段差异**：

- `freshdesk`、`freshdesk_domain`：`tools` Python 17 vs Rust **0**。
- `credential_group`：`aws_access_key`/`aws_secret_key`/`redshift_access_key`/`redshift_secret_key`（`aws`）、`bigquery`/`google_analytics`（`google_cloud`）、`google_cse`/`google_search`（`google_custom_search`）、`razorpay`/`razorpay_secret`（`razorpay`）共 10 行，Python 有值 vs Rust `""`（Rust `CredentialSpec` 无该字段，端点硬编码 `""`）。

因此 REG-130 的“字段值一致；字节差仅 JSON 空白（REG-126）”和证据“语义一致”不成立；98,972 vs 103,897 的差包含缺失的结构化数据（tools/group），不仅是空白。ADR-025 明确结构化数据仍需对等，不能用日志放松条款豁免。

## 缺陷与缺口

1. **阻断（V6）：生成目录不是运行期 `CREDENTIAL_SPECS` 的忠实副本。** freshdesk/freshdesk_domain 丢失 17 个 tools；postgres/mattermost/telegram 的 None 被改成默认字符串。建议生成器改为直接执行上游包并序列化 `CREDENTIAL_SPECS`（或解析模块级常量并按 `Option` 保留 None），并新增“生成目录 vs 运行期对象全字段”测试，而非仅 `--check` 再生成。
2. **阻断（V6/V8）：server 端点字段不符。** `c81e0c3` 已把目录接入 `/api/credentials/specs`，但 freshdesk tools 与 10 个 `credential_group` 行与 Python 不同；REG-130/提交信息/证据过度声明“字段值一致”。需要给 Rust `CredentialSpec` 增加 `credential_group` 并在端点输出，修复生成器的 tools/None 问题，或明确登记为差异（但 ADR-025 下结构化差异不可豁免）。
3. **流程：** 验收期间 HEAD 由 `f86afb7` 前进到 `c81e0c3`（服务器接入在验证过程中出现）；本报告结论基于最终 `c81e0c3`。目录文件（contracts/credential-specs.json、specs_generated.rs）在两次提交间未变。

## 复跑命令

```sh
cd /Users/mac/hive/hive_rust

cd rust && cargo fmt --all --check \
  && cargo clippy -p hive-integrations -p hive-server-queens -p hive-senders -p hive-cli -p hive-credentials -p hive-tracker -p hive-server-app -p hive-server-config --all-targets -- -D warnings \
  && cargo test --workspace && cd ..

uv run --no-project python scripts/gen-credential-specs.py --check
bash scripts/check-contracts.sh
uv run --no-project python scripts/check-tool-coverage.py
uv run --no-project python scripts/check-doc-counts.py
uv run --no-project python scripts/migration-check.py --python /Users/mac/hive/hive --rust rust/target/debug/hive
uv run --no-project python scripts/mig-tracker-roundtrip.py

# 生成目录 vs 运行期 CREDENTIAL_SPECS（全字段）
cd /Users/mac/hive && /Users/mac/hive/.venv/bin/python - <<'PY'
import sys, json, dataclasses
sys.path.insert(0, '/Users/mac/hive/tools/src')
from aden_tools.credentials import CREDENTIAL_SPECS
d=json.load(open('/Users/mac/hive/hive_rust/contracts/credential-specs.json'))
by={e['name']:e for e in d['specs']}
fields=[f.name for f in dataclasses.fields(CREDENTIAL_SPECS['slack'])]
print("names_equal", set(CREDENTIAL_SPECS)==set(by))
for n,s in CREDENTIAL_SPECS.items():
    for f in fields:
        if getattr(s,f)!=by[n].get(f):
            print("DIFF",n,f,repr(getattr(s,f))[:80],repr(by[n].get(f))[:80])
PY

# browse/inspect 字节复核
/Users/mac/hive/.venv/bin/hive-cred browse --json > /tmp/py_browse.json
rust/target/debug/hive-cred browse --json > /tmp/rs_browse.json
diff -q /tmp/py_browse.json /tmp/rs_browse.json

# /api/credentials/specs 双跑（Python/Rust serve）后比较字段
```

---

# 第三十六轮（slack + 凭据目录全字段 + GAP-02 + MIG-07，Verdict: PASS）

- Date: 2026-12-01
- Verifier: independent verifier (ADR-013 / R-030–R-035)
- Verdict: **PASS**
- Commit: `4a2eeae`（验收开始时干净；收尾时 HEAD 已前进到 `92dd6aa`，后续提交仅改 `hive-skills`（MIG-05/REG-124 checkout 路径）与 STATUS/evidence/regressions，未触及本轮 Slack/凭据/GAP-02/MIG-07 产物）

## 快照

`slack.rs`（51 action，3077 行）+ `behaviour_slack.rs`（71）；凭据生成器修复（模块常量/Option/credential_group）；`hive-tracker::agent_bridge` + `hive-server-runtime` queen chat 会话注册表；MIG-07 九端点证据。REG-131..135。

## 第三十六轮判据结果

| 判据 | 结果 | 证据 |
| --- | --- | --- |
| V1 | PASS | `cargo fmt --all --check` exit 0；`cargo clippy -p hive-integrations -p hive-senders -p hive-server-queens -p hive-cli -p hive-tracker -p hive-server-runtime -p hive-server-app -p hive-server-config -p hive-server-global -p hive-server-browser -p hive-credentials --all-targets -- -D warnings` exit 0 |
| V2 | PASS | `cargo test --workspace` → **3399 passed**（150 目标，exit 0；integrations **485**，Slack 71；2 个既有 doctest ignored） |
| V3 | PASS | 相关 crate 无 `todo!`/`unimplemented!` |
| V4 | PASS | 相关 crate `#![forbid(unsafe_code)]`，无 `unsafe` |
| V5 | PASS | `slack.rs`（TOOL-05）、`agent_bridge.rs`（GAP-02）、runtime（SRV-03/08）Trace 齐全 |
| V6 | PASS | Slack 契约/流程/信封/脱敏一致；凭据 114/114 与端点 115 行字段 0 diff（序列化差异见附注） |
| V7 | PASS | `gen-integration-tools.py --check` 0；覆盖率 **284/910 (36/110)** PASS；`check-contracts.sh` PASS（含 credential-specs `--check`） |
| V8 | PASS（附注） | `check-doc-counts.py` PASS（485 passed / 284/910）；STATUS/MAP/REG-131..135 与实测一致；“字节仅空白”措辞不精确（附注） |
| V9 | PASS | 无 `assert!(true)`/`#[ignore]`；测试断言完整 JSON/请求/错误码 |

## Slack（51 action）

- 契约 JSON `slack_tool` **51** 条；`behaviour_slack` 中注册测试 `tools.len()==51`；71 tests 全过。
- 信封：非 200 → `{"error":"HTTP error <status>: <body>"}`；`ok` 非真 → `{"error","error_code"}`；8 条友好文本（invalid_auth/token_revoked/channel_not_found/not_in_channel/is_archived/msg_too_long/ratelimited/missing_scope(needed)）+ 未知 `Slack API error: <code>`；`search.messages` 的 `not_allowed_token_type` 提示与 help 逐字。
- 多步流程：`upload_file` 三步（GET `files.getUploadURLExternal` filename+byte length → POST upload_url `application/octet-stream` 60s → POST `files.completeUploadExternal` `files[{id,title}]`/`channel_id`/`initial_comment`，失败文本与 `success/file` 投影一致）；`send_dm`（`conversations.open`→`chat.postMessage`，失败 "Failed to open DM channel"）；`get_messages_for_analysis`（history + 线程回复 skip parent + note）；`get_conversation_context`（users.info 缓存/real_name）；`get_team_stats`（team.info + users.list limit 1）；`search_messages` 使用用户 token；`trigger_workflow` 无头、非 200 文本。
- 脱敏：bot/user token 与 workflow webhook URL 在传输错误中以 `[REDACTED]` 替换（测试 `slack_network_error_redacts_bot_token`、`slack_trigger_workflow_redacts_webhook_url`）。
- REG-133 记录的差异（account 不路由、非 JSON/嵌套非对象、serde 文本、`SLACK_USER_TOKEN` 回退、trigger 头）属适配/库文本，结构化请求与错误码已对齐（ADR-025）。

## 凭据目录全字段

- Python `CREDENTIAL_SPECS` vs `contracts/credential-specs.json`：名称 **114/114**，16 字段 **0 diff**；freshdesk/freshdesk_domain `tools`=17、postgres endpoint/method=`None`、telegram provider=`None`、`credential_group` 均正确（R35 的 7 处已修）。
- 真实双跑 `/api/credentials/specs`：两侧 200/115 行，`credential_id` 集合相同，**字段（含 available）0 diff**；字节 103,897 vs 99,944。
- 附注：整 JSON 解析后 `specs` 数组**行序不同**（Python `CREDENTIAL_SPECS` 插入序 vs Rust 按名称排序）；排序后完全相等。前端 `core/frontend/src/pages/credentials.tsx:197` 会自行排序，属非契约顺序。字节差还包含 `ensure_ascii` 转义（Python `’` vs Rust 字面 `’`），REG-126 的原因描述已含 `ensure_ascii=True`，但“仅空白”不精确。

## GAP-02

`hive_tracker::agent_bridge::register_into` 把 tracker `Registry` 适配为 `hive_tools::ToolRegistry`（定义/参数/执行 JSON）；`hive-server-runtime` 的 `session_tool_registry` 为每次 queen chat 构建 builtins +（有 colony 时）`register_tracker_tools(..., "queen")` 并注入 `ToolExecutor`/`AgentLoop`（runtime lib.rs:202/324/328）。测试通过：`session_registry_has_builtins_and_colony_tracker_tools`（无 colony 无 tracker_sql、有 colony 有）与 `registers_tracker_tools_and_executes_through_the_runtime`（名称/schema 对等、无绑定执行返回 error）。REG-132 如实注明 worker 路径与其他入口待接。

## MIG-07 九端点

证据表（health/sessions/queens/colonies/config×3/skills/version）：我复核 `/api/skills` 两侧 195/195 同名同序、仅 20 个内置 `location`（REG-124）；`/api/version` Python 为 SPA HTML、Rust 为 JSON（REG-134，openapi 契约缺口，前端不调用）；config/health 语义一致（REG-126 空白/转义）。REG-135 文本真实。

## 缺陷与缺口（均非阻断）

1. **序列化措辞：** 端点字节差并非“仅空白”，还包含 `ensure_ascii` 转义与 specs 行序（前端自排序）；建议修正 REG-126/证据措辞，或生成时保留上游顺序。
2. **GAP-02 部分：** worker 路径与其他 queen 入口未接（REG-132 已注明）。
3. **`/api/version`：** 上游无该路由（SPA fallback），Rust 按 openapi 返回 JSON；REG-134/135 已登记，前端不调用。
4. **流程：** 验收后期另一 worker 开始修改工作树（STATUS/regressions/hive-skills），本轮结论锚定 `4a2eeae`。

## 复跑命令

```sh
cd /Users/mac/hive/hive_rust

cd rust && cargo fmt --all --check \
  && cargo clippy -p hive-integrations -p hive-senders -p hive-server-queens -p hive-cli -p hive-tracker -p hive-server-runtime -p hive-server-app -p hive-server-config -p hive-server-global -p hive-server-browser -p hive-credentials --all-targets -- -D warnings \
  && cargo test --workspace && cd ..

uv run --no-project python scripts/gen-integration-tools.py --check
bash scripts/check-contracts.sh
uv run --no-project python scripts/check-tool-coverage.py
uv run --no-project python scripts/check-doc-counts.py
uv run --no-project python scripts/migration-check.py --python /Users/mac/hive/hive --rust rust/target/debug/hive
uv run --no-project python scripts/mig-tracker-roundtrip.py

# 凭据全字段（0 diff）
cd /Users/mac/hive && /Users/mac/hive/.venv/bin/python - <<'PY'
import sys, json, dataclasses
sys.path.insert(0, '/Users/mac/hive/tools/src')
from aden_tools.credentials import CREDENTIAL_SPECS
d=json.load(open('/Users/mac/hive/hive_rust/contracts/credential-specs.json'))
by={e['name']:e for e in d['specs']}
fields=[f.name for f in dataclasses.fields(CREDENTIAL_SPECS['slack'])]
print("names_equal", set(CREDENTIAL_SPECS)==set(by))
print("diffs", sum(1 for n,s in CREDENTIAL_SPECS.items() for f in fields if getattr(s,f)!=by[n].get(f)))
PY

# /api/credentials/specs 双跑后按名称比较字段（0 diff；行序/转义差异见 REG-126）
# 启动 Python/Rust serve 后：
# curl -s localhost:PY/api/credentials/specs > /tmp/py_specs.json
# curl -s localhost:RS/api/credentials/specs > /tmp/rs_specs.json
```

---

# 第三十七轮（内置技能 checkout location + REG-126 措辞修复，Verdict: PASS）

- Date: 2026-12-01
- Verifier: independent verifier (ADR-013 / R-030–R-035)
- Verdict: **PASS**
- Commit: `3e989f8`（working tree 干净；R36 后改动为 `fc283b2` checkout location 与后续 REG-126 文档修正）

## 快照

`hive-skills::bundled::checkout_location`（在 `cwd/core/framework/skills` 或 `../core/...` 存在时，把内置技能 `location` 映射到源码树）与 `discovery` 重写；REG-124/126 文本修正。验收从 `/Users/mac/hive`（checkout 根，`core/framework/skills` 存在）执行，`HIVE_HOME=/Users/mac/.hive`。

## 第三十七轮判据结果

| 判据 | 结果 | 证据 |
| --- | --- | --- |
| V1 | PASS | `cargo fmt --all --check` exit 0；`cargo clippy -p hive-integrations -p hive-senders -p hive-server-queens -p hive-cli -p hive-tracker -p hive-server-runtime -p hive-server-app -p hive-server-config -p hive-skills -p hive-credentials --all-targets -- -D warnings` exit 0 |
| V2 | PASS | `cargo test --workspace` → **3399 passed**（150 目标，exit 0；2 个既有 doctest ignored） |
| V3 | PASS | `hive-skills` 无 `todo!`/`unimplemented!` |
| V4 | PASS | `#![forbid(unsafe_code)]`；仅有 `is_unsafe_relative_path` 等标识符，无 `unsafe` 代码 |
| V5 | PASS | `bundled.rs` 顶部 `//! Trace: DATA-07. Upstream: framework/skills/_default_skills/ ...` |
| V6 | PASS | checkout `skill list --json` 逐字节一致；`/api/skills` 字段 0 diff |
| V7 | PASS | 覆盖率 **284/910 actions (36/110 modules)** PASS；`check-contracts.sh` PASS（含 credential-specs `--check`） |
| V8 | PASS（附注） | `check-doc-counts.py` PASS（485 passed / 284/910）；REG-124/126 已修正且与实现一致；附注：REG-130 仍残留旧“仅空白”措辞 |
| V9 | PASS（附注） | 无 `assert!(true)`/`#[ignore]`；`checkout_location` 无单独单测，由真实字节对照覆盖 |

## 核验结果

**CLI（逐字节一致）。** 在 `/Users/mac/hive` 上：

```sh
HIVE_HOME=/Users/mac/.hive ./hive skill list --json                 # Python
HIVE_HOME=/Users/mac/.hive hive_rust/rust/target/debug/hive skill list --json
```

两侧均 **159,181 B**，sha256 均为 `068980ec8756617cd4e1030f4ef083cf4e34b7c15deb7c85f9524d81b23d2cc7`，`diff` 无输出。实现：`checkout_location` 从缓存根剥离相对路径，依次尝试 `core/framework/skills/<rel>`、`../core/framework/skills/<rel>`，存在则 `canonicalize`；`discovery` 仅对 framework/preset 内置技能改写；独立二进制（无源码树）仍回落缓存路径（REG-124 已注明）。

**`/api/skills`（字段 0 diff）。** 同一 checkout 根下并行启动 Python/Rust serve：两侧 200，解析 JSON `semantic_equal = True`（含全部 `location`；无任何字段/顺序差异）。原始字节 247,815 vs 190,306 的差异为默认分隔符与 `ensure_ascii`（REG-126 修正后的措辞已覆盖：分隔符、`ensure_ascii`、数组顺序），字段/值/集合一致。

**REG 文本。**
- REG-124：已修（checkout 场景），`discovery` 报告 `cwd/core/framework/skills`；独立二进制仍用缓存——与本轮实测一致。
- REG-126：已改为“默认分隔符、`ensure_ascii` 转义、数组顺序（如 specs 行序）”，并注明 JSON 语义一致、前端自排序、如需字节级一致需自定义序列化——与 R36/R37 观测一致。
- 附注：REG-130 仍写“字节差仅 JSON 空白（REG-126）”，与修正后的 REG-126 不一致（措辞残留，非行为问题）。

## 缺陷与缺口（均非阻断）

1. **REG-130 措辞残留**：仍称“字节差仅 JSON 空白”，应同步为 REG-126 的新表述（分隔符/ensure_ascii/行序）。
2. **无单独单测**：`checkout_location`/discovery 重写由真实 checkout 字节对照与 `/api/skills` 字段对照覆盖；建议补一个 `checkout_location` 的定向单测（临时目录 + 源树/无源树两种情形）。
3. **独立二进制**：无源码树时仍报告缓存路径（REG-124 记录，属部署形态差异）。

## 复跑命令

```sh
cd /Users/mac/hive/hive_rust

cd rust && cargo fmt --all --check \
  && cargo clippy -p hive-integrations -p hive-senders -p hive-server-queens -p hive-cli -p hive-tracker -p hive-server-runtime -p hive-server-app -p hive-server-config -p hive-skills -p hive-credentials --all-targets -- -D warnings \
  && cargo test --workspace && cd ..

uv run --no-project python scripts/check-tool-coverage.py
bash scripts/check-contracts.sh
uv run --no-project python scripts/check-doc-counts.py
uv run --no-project python scripts/migration-check.py --python /Users/mac/hive/hive --rust rust/target/debug/hive

# checkout skill list 字节一致
cd /Users/mac/hive
HIVE_HOME=/Users/mac/.hive ./hive skill list --json > /tmp/py_skill.json
HIVE_HOME=/Users/mac/.hive hive_rust/rust/target/debug/hive skill list --json > /tmp/rs_skill.json
diff -q /tmp/py_skill.json /tmp/rs_skill.json
shasum -a 256 /tmp/py_skill.json /tmp/rs_skill.json

# /api/skills 字段对照（同一 cwd=/Users/mac/hive 启动两侧 serve 后解析比较）
```

---

# 第三十八轮（cloudflare/freshdesk/attio/hubspot + 本地凭据 + MIG + GAP-04 审计，Verdict: FAIL）

- Date: 2026-12-01
- Verifier: independent verifier (ADR-013 / R-030–R-035)
- Verdict: **FAIL**（仅 GAP-04 关闭判据未满足；三批实现/凭据/MIG 均 PASS）
- Commit: `d82021e`（本轮基准；验收期间 HEAD 前进到 `c9b4fd7`（GAP-03 默认 worker control 注入 + 文档），未改动本轮产物）

## 第三十八轮判据结果

| 判据 | 结果 | 证据 |
| --- | --- | --- |
| V1 | PASS | `cargo fmt --all --check` exit 0；`cargo clippy`（integrations/senders/queens/cli/tracker/runtime/server-*/credentials/colony）exit 0 |
| V2 | PASS | `cargo test --workspace` → **3484 passed**（156 目标，exit 0；integrations **553**；cloudflare 30、freshdesk 15、attio 12、hubspot 11；2 个既有 doctest ignored） |
| V3 | PASS | 新工具/local 源码无 `todo!`/`unimplemented!` |
| V4 | PASS | 相关 crate `#![forbid(unsafe_code)]`，无 unsafe |
| V5 | PASS | cloudflare（TOOL-05）、freshdesk（TOOL-07）、attio/hubspot、local.rs（DATA-11/REG-137）Trace 齐全 |
| V6 | PASS | 三批工具契约/请求/错误映射抽查一致；本地凭据路由/模型测试通过；MIG 脚本通过（附注见下） |
| V7 | PASS | 覆盖率 **385/910 (40/110)** PASS；`check-contracts.sh` PASS（含 credential-specs `--check`） |
| V8 | PASS（附注） | `check-doc-counts.py` PASS（553 passed / 385/910）；REG-136..141、ADR-027 与实现一致；附注：GAP-04 的 schema 契约测试缺失 |
| V9 | PASS | 无 `assert!(true)`/`#[ignore]`；测试断言完整请求/JSON |
| GAP-04 | **FAIL（不可关闭）** | 字段级对等已证实，但缺少 `worker-profile.schema.json` 契约测试；worker_definition/queen 未审计 |

## 三批工具（契约/请求形状抽查）

- 契约：`cloudflare_tool` **54**、`freshdesk_tool` **17**、`attio_tool` **15**、`hubspot_tool` **15**（合计 47）；contract 测试保证名称/参数/类型/默认值与生成契约一致。
- 测试：cloudflare 30、freshdesk 15、attio 12、hubspot 11（合计 38）全部通过。
- 请求形状抽查与上游一致：Cloudflare `https://api.cloudflare.com/client/v4`、Bearer+JSON、信封 401/403/404/429、`HTTP <status>: <errors[0].message|body[:500]>`、`success:false`→`errors[0].message|Unknown error`、`result`/`full_response`、`result_info`、`page`/`per_page`（≤100）；Freshdesk `https://<domain>/api/v2`、`Basic base64(api_key:X)`、401/403/404/429 与 `Freshdesk API error <status>: <text[:500]>`；Attio `https://api.attio.com/v2`+Bearer 与 401/403/429、`Attio API error (HTTP <status>)`；HubSpot `https://api.hubapi.com`+Bearer、CRM v3/v4 路径与 401/403/404/429、`HubSpot API error (HTTP <status>)`。REG-138 登记的 Cloudflare 适配/异常差异符合 ADR-025。
- 说明：未对 101 个 action 逐一复刻请求体；依据为契约测试+behaviour 全量请求断言+helper 对照（抽查）。

## 本地凭据注册表（REG-137/141）

- 路由测试 `local_credential_routes_persist_and_delete`、`local_credential_validation_matches_upstream`、`local_credential_primary_key_and_extra_fields` 通过；`hive-credentials::local` 12 tests 通过（对象形状/0600/覆盖/删除/列表/unknown 健康状态）。
- 实现：存储 ID `slack_work`，对象键 `api_key/_alias/_integration_type/_status`，写入既有 `EncryptedFileStorage`；密钥路径 `<HIVE_HOME>/secrets/credential_key`（与 Python 共享）；未注入健康检查时 `status=unknown`（REG-141）。
- **未独立复跑**跨语言（Rust 写→Python `EncryptedFileStorage.load`、Python 写→Rust inspect）；证据文档记录了这些步骤，且 Fernet 双向字节对等已在 R34 独立验证、本轮相关 Rust 测试通过。

## MIG 修复（REG-136/139/140，ADR-027）

```
migration-check: PASS (7/7)   # 新增 session list --cold、hive-cred browse
mig-tracker-roundtrip: PASS
mig-colony-db-roundtrip: PASS # python wrote py-run / rust probe 2 rows / python read-back ok
```
- REG-136：workspace `serde_json` 已启用 `float_roundtrip`（Cargo.toml:17）；`session list --cold` 对照通过。
- REG-139：runtime 创建会话写 `{session}/meta.json`（`queen_id/created_at/phase`），冷列表 7/7 覆盖。
- REG-140：colony.db Python→Rust→Python PASS（playbook_runs）。

## GAP-04 审计结论（单独结论：**不可关闭**）

**字段级 diff（worker_profiles.py ↔ hive-colony::metadata）**

| 上游字段 | 默认/序列化 | Rust | 对等 |
| --- | --- | --- | --- |
| name (str) | 必填；from_dict 去空白 | String；trim | 是 |
| task (str) | ""；总是序列化 | String；总是序列化 | 是 |
| skill_name (str) | ""；总是 | String；总是 | 是 |
| integrations (dict[str,str]) | {}；总是 | Map<String,Value>；总是；过滤空键值 | 是（Rust 额外 trim） |
| concurrency_hint (int\|None) | None；None 省略；>0 | Option<i64>；skip_none；>0 | 是 |
| prompt_override (str\|None) | None；None 省略 | Option<String>；skip_none | 是（非字符串 truthy 边界不同） |
| tool_filter (list\|None) | None；None 省略 | Option<Vec<Value>>；skip_none | 是 |
| browser_profile (str) | ""；空省略 | String；skip_empty | 是 |

- `validate_profile_name`：正则 `^[a-z0-9][a-z0-9_-]{0,63}$` 与错误文本逐字一致；`worker_spec_path`（default/unnamed→`worker.json`，named→`profiles/<name>/worker.json`）一致；`list`（无/空列表→合成 default；跳过空/重复/非法名）、`get`、`save`（colony 不存在→`Colony '<id>' not found`；重复名 ValueError；空列表→default；输入顺序保留）、`upsert`（保留兄弟）、`delete`（拒绝 default；布尔返回）语义一致。
- 边界差异（不影响有效 `to_dict` 数据）：显式 `null`/非字符串经 `from_dict` 时 Python `str(None)="None"` vs Rust `""`；Rust 对 integrations 的 key/alias 做 trim（Python 不 trim）；`prompt_override` 非字符串 truthy Python 保留原值、Rust 丢弃。建议登记为记录性差异。
- **关闭阻断**：GAP-04 判据要求“`worker-profile.schema.json` 契约测试”，但全仓无 Rust 测试引用 `contracts/worker-profile.schema.json`（`grep -rn "worker-profile.schema" rust/` 仅 MAP/文件本身）。现有覆盖为 12 个 metadata 单测 + route 测试（GET/POST/DELETE/非法名/default），未加载 schema 本身。
- 另：`worker_definition.py` 实际位于 `framework/agents/queen/worker_definition.py`（MAP 写作 `framework/host/...`，路径需修正）；`hive-loader` 的 `WorkerDefinition` 未在本轮做字段级 diff；`hive-queen` 的 verifier PASS 未重审。
- **结论：worker_profiles/metadata 子项字段级对等成立（可作为关闭证据）；GAP-04 整体不可关闭**，需补 schema 契约测试 + worker_definition/queen 字段审计（及修正 MAP 路径）。

## 缺陷与缺口

1. **阻断（GAP-04）**：缺 `worker-profile.schema.json` 契约测试；worker_definition/queen 未独立审计。
2. 附注：本地凭据跨语言写入本轮未独立复跑；101 action 未逐一复刻请求体（抽查+测试覆盖）。
3. HEAD 前进到 `c9b4fd7`（GAP-03 默认注入/文档），不影响本轮产物结论。

## 复跑命令

```sh
cd /Users/mac/hive/hive_rust

cd rust && cargo fmt --all --check \
  && cargo clippy -p hive-integrations -p hive-senders -p hive-server-queens -p hive-cli -p hive-tracker -p hive-server-runtime -p hive-server-app -p hive-server-config -p hive-credentials -p hive-colony --all-targets -- -D warnings \
  && cargo test --workspace && cd ..

uv run --no-project python scripts/check-tool-coverage.py
bash scripts/check-contracts.sh
uv run --no-project python scripts/check-doc-counts.py
uv run --no-project python scripts/migration-check.py --python /Users/mac/hive/hive --rust rust/target/debug/hive
uv run --no-project python scripts/mig-tracker-roundtrip.py
uv run --no-project python scripts/mig-colony-db-roundtrip.py

# GAP-04 字段/测试证据
cd rust && cargo test -p hive-colony metadata && cd ..
grep -rn "worker-profile.schema" rust/ | grep -v target   # 预期：无测试引用
```

## GAP-04 审计结论补充（字段级 diff 命令）

```sh
diff -u /Users/mac/hive/core/framework/host/worker_profiles.py \
        /Users/mac/hive/hive_rust/rust/crates/hive-colony/src/metadata.rs
# 对照字段/默认/省略：见上表；测试：
cd /Users/mac/hive/hive_rust/rust && cargo test -p hive-colony metadata
cd .. && cargo test -p hive-server-queens colony_tools_index_and_worker_profiles
```

---

# 第三十九轮（GAP-04 关闭 + 凭据跨语言 + telegram/google_docs/intercom/graph，Verdict: PASS）

- Date: 2026-12-01
- Verifier: independent verifier (ADR-013 / R-030–R-035)
- Verdict: **PASS**
- Commit: `7450568`（本轮基准；收尾 HEAD `f2ba398` 仅 MAP/TIME/regressions（REG-143/144），未触及本轮产物）

## 第三十九轮判据结果

| 判据 | 结果 | 证据 |
| --- | --- | --- |
| V1 | PASS | `cargo fmt --all --check` exit 0；`cargo clippy -p hive-integrations -p hive-senders -p hive-server-queens -p hive-cli -p hive-tracker -p hive-server-runtime -p hive-server-app -p hive-server-config -p hive-credentials -p hive-colony -p hive-loader --all-targets -- -D warnings` exit 0 |
| V2 | PASS | `cargo test --workspace` → **3563 passed**（162 目标，exit 0；integrations **629**；telegram 17、google_docs 19、intercom 21、microsoft_graph 19 = 76；2 个既有 doctest ignored） |
| V3 | PASS | 新模块/脚本无 `todo!`/`unimplemented!` |
| V4 | PASS | 相关 crate `#![forbid(unsafe_code)]`，无 unsafe |
| V5 | PASS | 四个新模块均 `//! Trace: TOOL-08. Upstream:`；schema 测试有 GAP-04 Trace |
| V6 | PASS | 契约 13/11/11/11（46）、请求形状抽查一致；凭据跨语言 PASS |
| V7 | PASS | 覆盖率 **431/910 (44/110)** PASS；`check-contracts.sh` PASS（credential-specs `--check` up to date） |
| V8 | PASS | `check-doc-counts.py` PASS（629 passed / 431/910）；REG-142 与实现一致 |
| V9 | PASS | 无 `assert!(true)`/`#[ignore]`；schema/behaviour 断言具体 |
| GAP-04 | **PASS（可关闭）** | 两个 schema 契约测试通过（见下） |

## GAP-04 独立结论：**可关闭**

- `hive-colony/tests/worker_profile_schema.rs`（通过）：加载 `contracts/worker-profile.schema.json`；全字段 `WorkerProfile` 序列化键集合与 schema 的 8 个 properties **完全相等**；`required == ["name"]`；仅有 name 时 `concurrency_hint/prompt_override/tool_filter/browser_profile` 均省略。
- `hive-loader/tests/worker_schema_contract.rs`（通过）：加载 `contracts/worker.schema.json`；`build_meta` 形状的 `worker.json`（name/description/system_prompt/tools/goal/loop_config 等）经 `load_worker_definition` 加载成功，`worker_name/tools/system_prompt/goal` 正确。
- 配合 R38 的字段级 diff（8/8 字段、默认值、序列化省略、validate/spec path/list/upsert/delete 对等），MAP 路径已改为 `framework/agents/queen/worker_definition.py`；queen 定义由既有 `hive-queen` verifier PASS 覆盖。
- 残余（非阻断）：R38 记录的边界 coercion（显式 null/非字符串 `str(None)` vs `""`、integrations key/alias trim）仍建议登记为记录性差异；不影响有效 `to_dict` 数据。
- **结论：GAP-04 可关闭。**

## 凭据跨语言（`scripts/mig-credential-roundtrip.py`）

```
python decrypt ok: slack/work
python wrote: hubspot team
mig-credential-roundtrip: PASS
```

流程：Rust `POST /api/credentials/local`（临时 HOME）写 `slack/work` → 共享 `secrets/credential_key` 的 Python `EncryptedFileStorage.load('slack/work')` 解密并校验 `SLACK_BOT_TOKEN=xoxb-rust` → Python `LocalCredentialRegistry` 写 `hubspot/team` → Rust `hive-cred inspect hubspot --json` 与 `browse --json` 均可见。存储 ID 分隔符 `/` 与 Python 文件名 `_` 转换一致。

## 新 SaaS 模块（46 action / 76 tests）

- 契约：telegram **13**、google_docs **11**、intercom **11**、microsoft_graph **11**；行为测试 17/19/21/19。
- 请求形状抽查：Telegram `POST https://api.telegram.org/bot<token>/<method>`（JSON，`Content-Type: application/json`）；Google Docs `https://docs.googleapis.com/v1` + Drive v3（comments/export），export 用 `send_bytes` 返回 `content_base64/size_bytes`；Intercom `https://api.intercom.io` + `Authorization: Bearer` + `Intercom-Version: 2.11`；Graph `https://graph.microsoft.com/v1.0` + Bearer，OneDrive download 仅带 `Authorization`、60s、`send_bytes`。
- `HttpClient::send_bytes` 为纯增量（trait 默认复用 `send` 转 UTF-8 + `ReqwestClient` 保留原始字节；未改 `send/get/delete`）。
- REG-142 记录的差异（account 不路由、非 JSON 显式错误、Google 图片 scheme 哈希序、ISO 解析、畸形嵌套回退、文本下载有损 UTF-8）符合 ADR-025。

## MIG 复跑

```
migration-check: PASS (7/7)
mig-tracker-roundtrip: PASS
mig-colony-db-roundtrip: PASS
mig-credential-roundtrip: PASS
```

## 缺陷与缺口（均非阻断）

1. GAP-04 边界 coercion 建议补 REG 记录（不影响有效数据）。
2. 46 个 action 为契约测试+behaviour 全量请求断言+helper 抽查，未逐条复刻请求体。
3. 收尾 HEAD `f2ba398` 新增 REG-143/144（worker/memory 磁盘格式），属后续轮次。

## 复跑命令

```sh
cd /Users/mac/hive/hive_rust

cd rust && cargo fmt --all --check \
  && cargo clippy -p hive-integrations -p hive-senders -p hive-server-queens -p hive-cli -p hive-tracker -p hive-server-runtime -p hive-server-app -p hive-server-config -p hive-credentials -p hive-colony -p hive-loader --all-targets -- -D warnings \
  && cargo test --workspace && cd ..

uv run --no-project python scripts/check-tool-coverage.py
bash scripts/check-contracts.sh
uv run --no-project python scripts/check-doc-counts.py
uv run --no-project python scripts/migration-check.py --python /Users/mac/hive/hive --rust rust/target/debug/hive
uv run --no-project python scripts/mig-tracker-roundtrip.py
uv run --no-project python scripts/mig-colony-db-roundtrip.py
uv run --no-project python scripts/mig-credential-roundtrip.py

# GAP-04 schema contract tests
cd rust && cargo test -p hive-colony --test worker_profile_schema \
  && cargo test -p hive-loader --test worker_schema_contract && cd ..
```

---

# 第四十轮（pipedrive/redis/gmail/google_sheets/airtable + MIG-09 复核，Verdict: FAIL）

- Date: 2026-12-01
- Verifier: independent verifier (ADR-013 / R-030–R-035)
- Verdict: **FAIL**（仅 MIG-09 标记一致性未满足；模块/门禁/GAP-04 均 PASS）
- Commit: `3c21d29`（本轮 5 模块；验收期间 HEAD 到 `d68c39c`（checkpoint），工作树含下一批未提交模块）

## 第四十轮判据结果

| 判据 | 结果 | 证据 |
| --- | --- | --- |
| V1 | PASS | fmt exit 0；clippy（integrations/senders/queens/cli/tracker/runtime/server-*/credentials/colony/loader）exit 0 |
| V2 | PASS | `cargo test --workspace` → **3647 passed**（167 目标；integrations **713**（含 behaviour.rs 8），本次运行未包含下一批模块；2 个既有 doctest ignored） |
| V3 | PASS | 5 个新模块无 `todo!`/`unimplemented!` |
| V4 | PASS | 无 `unsafe`（`#![forbid(unsafe_code)]`） |
| V5 | PASS | 5 个模块均 `//! Trace: TOOL-04. Upstream:` |
| V6 | PASS | 契约 13/11/10/10/9（53）；请求形状抽查一致；MIG 脚本通过；GAP-04 仍成立；REG-143 更正属实 |
| V7 | PASS | 清洁 R40 态覆盖率 **484/910 (49/110)**（git archive 3c21d29）；contracts PASS（credential-specs up to date） |
| V8 | **FAIL** | STATUS/MAP 的 MIG-09 仍写“session/colony/credentials 待做”，与 GOAL ✅ 及 roundtrip 脚本不一致；doc-counts 在当前污染工作树测到 754/538 而漂移（清洁 R40 为 713/484） |
| V9 | PASS | 无 `assert!(true)`/`#[ignore]`；测试断言具体 |

## 五个模块（53 action / 84 tests）

- 契约：pipedrive **13**、redis **11**、gmail **10**、google_sheets **10**、airtable **9**；行为测试 18/18/20/14/14。
- 请求形状抽查：
  - Pipedrive：`PIPEDRIVE_DOMAIN`（默认 `https://api.pipedrive.com/v1`，补 scheme/去尾 `/`），每次请求 query 以 `api_token` 开头。
  - Gmail：`https://gmail.googleapis.com/gmail/v1/users/me`；ASCII MIME 头序/`MIME-Version`/7bit|base64 逐字节，`raw` URL-safe base64。
  - Google Sheets：`https://sheets.googleapis.com/v4/spreadsheets`；`values` 2-D JSON 字符串、`batchUpdate`、`values`/`valueInputOption` 顺序。
  - Airtable：`https://api.airtable.com/v0` + Bearer；`records`/`typecast`、`maxRecords`/`offset`/`has_more`、`HTTP <status>: <body[:500]>`。
  - Redis：RESP2 直接 `tokio::net::TcpStream`（无新依赖）、`socket_timeout=10s`、INFO 解析；`rediss://`/`unix://` 拒绝（REG-146）。
- REG-142/146/147 差异（account 不路由、非 JSON、MIME 非字节级、Google 图片 scheme 哈希序、ISO 常见形式、Redis 传输文本）符合 ADR-025。

## MIG 复跑

```
migration-check: PASS (7/7)
mig-tracker-roundtrip: PASS
mig-colony-db-roundtrip: PASS
mig-credential-roundtrip: PASS
mig-memory-roundtrip: PASS
```

## GAP-04 / REG-143 / MIG-09 复核

- GAP-04 关闭仍成立：R40 workspace 日志中 `serialized_profile_fields_match_the_contract` 与 `build_meta_shape_loads_into_a_worker_definition` 均 **ok**；R39 结论不变。
- REG-143 更正属实：`hive-colony::runtime::write_worker_meta` 写入 12 字段——`worker_id/queen_session_id/queen_name/colony_id/spawned_at/task[:500]/profile_name/batch_id(空→null)/batch_index/batch_size/worker_seq/goal(null)`，与上游 `_meta` 对应。
- **MIG-09（FAIL）**：
  - GOAL.md:183 标 ✅“技能、colony、会话、凭据、memory 双向通过；差异均已登记”。
  - 证据/脚本：skills（migration-cli.md）、session（`session list --cold` + 会话双向证据）、colony（`mig-colony-db-roundtrip.py`）、credentials（`mig-credential-roundtrip.py`）、memory（`mig-memory-roundtrip.py`）——本轮四个脚本全部 PASS。
  - 但 STATUS.md:192 仍为“session/colony/credentials 双跑待做”，MAP.md:326 为“部分…待做”。三处标记不一致，故该项 FAIL。

## 环境说明（gate 污染）

验收期间另一 worker 在未提交状态加入下一批模块（`asana/brevo/calcom/gitlab/greenhouse/pinecone`，`mod.rs` 已修改、源/测试未跟踪）。因此：

- R40 workspace 运行未包含这些模块（其测试未出现在日志），**3647** 为清洁 R40 值；integrations 由日志求和 = 713（705 + `behaviour.rs` 8）。
- 当前工作树覆盖率与 doc-counts 测到 **754 passed / 538/910 (55/110)**，故 `check-doc-counts.py` 以 exit 1 报漂移；这不属于 R40 产物。清洁 R40 覆盖率用 `git archive 3c21d29` 复算为 **484/910 (49/110)**。

## 缺陷与缺口

1. **阻断（V8）**：STATUS/MAP MIG-09 标记未随 GOAL/证据更新（仍写 session/colony/credentials 待做）——请同步为“技能/colony/会话/凭据/memory 双向通过”。
2. 环境：下一批未提交模块导致 doc-counts 当前树漂移；待该批提交并更新 STATUS 后复跑 doc-counts（清洁 R40 值 713/484 已独立验证）。
3. 53 个 action 为契约测试 + behaviour 全量请求断言 + helper 抽查，未逐条复刻请求体。

## 复跑命令

```sh
cd /Users/mac/hive/hive_rust

cd rust && cargo fmt --all --check \
  && cargo clippy -p hive-integrations -p hive-senders -p hive-server-queens -p hive-cli -p hive-tracker -p hive-server-runtime -p hive-server-app -p hive-server-config -p hive-credentials -p hive-colony -p hive-loader --all-targets -- -D warnings \
  && cargo test --workspace && cd ..

cd rust && cargo test -p hive-integrations && cd ..
# 清洁 R40 覆盖率（若工作树被下一批污染）：
#   rm -rf /tmp/r40-clean && mkdir -p /tmp/r40-clean
#   git archive 3c21d29 | tar -x -C /tmp/r40-clean
#   cd /tmp/r40-clean && uv run --no-project python scripts/check-tool-coverage.py

bash scripts/check-contracts.sh
uv run --no-project python scripts/migration-check.py --python /Users/mac/hive/hive --rust rust/target/debug/hive
uv run --no-project python scripts/mig-tracker-roundtrip.py
uv run --no-project python scripts/mig-colony-db-roundtrip.py
uv run --no-project python scripts/mig-credential-roundtrip.py
uv run --no-project python scripts/mig-memory-roundtrip.py
```

---

# 第四十一轮（MIG 标记同步 + asana/brevo/calcom/gitlab/greenhouse/pinecone，Verdict: PASS）

- Date: 2026-12-01
- Verifier: independent verifier (ADR-013 / R-030–R-035)
- Verdict: **PASS**
- Commit: `3f18690`（本轮 6 模块；收尾时工作树含下一批未提交改动）

## 第四十一轮判据结果

| 判据 | 结果 | 证据 |
| --- | --- | --- |
| V1 | PASS | fmt exit 0；clippy（integrations/senders/queens/cli/tracker/runtime/server-*/credentials/colony/loader）exit 0 |
| V2 | PASS | `cargo test --workspace` → **3729 passed**（173 目标；integrations **795**，含 6 模块 82 tests；2 个既有 doctest ignored） |
| V3 | PASS | 6 个新模块无 `todo!`/`unimplemented!` |
| V4 | PASS | 无 `unsafe`（`#![forbid(unsafe_code)]`） |
| V5 | PASS | 6 模块均 `//! Trace: TOOL-04. Upstream:` |
| V6 | PASS | 契约 6×9=54；请求形状/认证/分页/状态/投影抽查一致；REG-148 |
| V7 | PASS | 清洁 R41 覆盖率 **538/910 (55/110)**；gen-integration-tools / gen-credential-specs `--check` exit 0；openapi 181/226、traceability 536/536 |
| V8 | PASS（附注） | MIG-06/09 三处文本一致；STATUS 795/538 与清洁实测一致；合并 gate 受下一批未提交改动影响（附注） |
| V9 | PASS | 无 `assert!(true)`/`#[ignore]`；测试断言具体 |

## MIG 标记复核（三处一致）

- GOAL.md:180 MIG-06 ✅“7 项 CLI 字节一致 + 其余命令契约测试”；STATUS.md:189 ✅ 同；MAP.md:324 ✅ migration-check 7/7 + 契约测试。
- GOAL.md:183 MIG-09 ✅“技能、colony、会话、凭据、memory 双向通过；差异均已登记”；STATUS.md:192 ✅ 同；MAP.md:327 ✅“技能/colony/会话/凭据/memory（4 个 roundtrip 脚本）”。

## 六个模块（54 action / 82 tests）

| 模块 | 契约 | tests | 抽查要点 |
| --- | --- | --- | --- |
| asana | 9 | 14 | `https://app.asana.com/api/1.0` + Bearer；GET 状态映射，POST/PUT 包 `{"data":...}`；`limit` 1..=100 |
| brevo | 9 | 13 | `https://api.brevo.com/v3` + `api-key`；401/403/404/429；`limit` 1..=1000 + offset |
| calcom | 9 | 14 | `https://api.cal.com/v1`；`apiKey` 作为首个 query；状态表 + `Cal.com API error (HTTP N)` |
| gitlab | 9 | 14 | 默认 `https://gitlab.com`（`GITLAB_URL` 覆盖）；`per_page` 1..=100；`GitLab API error N: <body[:500]>` |
| greenhouse | 9 | 14 | `https://harvest.greenhouse.io/v1` + Basic `base64("<token>:")`；`per_page` 1..=500；200/201 |
| pinecone | 9 | 13 | 控制面 `https://api.pinecone.io` + `2025-04`；数据面 `{index_host}`；`top_k` 1..=10000 |

REG-148 记录的差异（非 JSON 成功体、GitLab 非整数 assignee、Cal.com message 非字符串、畸形响应回退、传输文本）符合 ADR-025。

## MIG 复跑

```
migration-check: PASS (7/7)
mig-tracker-roundtrip: PASS
mig-colony-db-roundtrip: PASS
mig-credential-roundtrip: PASS
mig-memory-roundtrip: PASS
```

## 环境说明（合并 gate 受污染）

收尾期间另一 worker 在未提交状态加入下一批改动（`http.rs` 修改 + `aws_s3/shopify/vision/zoom` 未跟踪），使 `check-contracts.sh` 内的 `cargo run --example dump-catalog` 编译失败（exit 101），`check-doc-counts.py` 因此报 “cargo test did not pass”。这不是 R41 产物问题，清洁 R41 证据：

- workspace 日志（本轮运行未含下一批）：3729 passed；integrations 求和 = **795**（含 `behaviour.rs` 8）。
- 覆盖率在污染前测得 **538/910 (55/110)**（与 STATUS 一致）。
- `gen-integration-tools.py --check`、`gen-credential-specs.py --check` exit 0；openapi/cli-surface/traceability 检查通过。
- STATUS.md:155/156 为 538/910、**795 passed**，与清洁实测一致。

建议下一批提交后重跑 `bash scripts/check-contracts.sh` 与 `check-doc-counts.py` 取得完整 exit 0。

## 缺陷与缺口（均非阻断）

1. 环境：下一批未提交改动导致合并 gate 在污染树无法跑通（清洁 R41 等价证据已逐项核对）。
2. 54 个 action 为契约测试 + behaviour 全量请求断言 + helper 抽查，未逐条复刻请求体。
3. 收尾 HEAD 仍 `3f18690`，工作树含下一批未提交文件（`http.rs` M、`aws_s3/shopify/vision/zoom` 未跟踪）。

## 复跑命令

```sh
cd /Users/mac/hive/hive_rust

cd rust && cargo fmt --all --check \
  && cargo clippy -p hive-integrations -p hive-senders -p hive-server-queens -p hive-cli -p hive-tracker -p hive-server-runtime -p hive-server-app -p hive-server-config -p hive-credentials -p hive-colony -p hive-loader --all-targets -- -D warnings \
  && cargo test --workspace && cd ..

cd rust && cargo test -p hive-integrations && cd ..
uv run --no-project python scripts/check-tool-coverage.py
bash scripts/check-contracts.sh
uv run --no-project python scripts/check-doc-counts.py
uv run --no-project python scripts/migration-check.py --python /Users/mac/hive/hive --rust rust/target/debug/hive
uv run --no-project python scripts/mig-tracker-roundtrip.py
uv run --no-project python scripts/mig-colony-db-roundtrip.py
uv run --no-project python scripts/mig-credential-roundtrip.py
uv run --no-project python scripts/mig-memory-roundtrip.py
```











