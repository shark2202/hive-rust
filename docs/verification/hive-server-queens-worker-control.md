# Verification: hive-server-queens worker control (GAP-03)

- Date: 2026-12-01（第二十六轮）… 2026-12-01（第二十七轮）
- Verifier: independent verifier (ADR-013 / R-030–R-035)
- Verdict: **PASS**（第二十七轮：R26 阻断已修——测试就绪屏障 + `alive()` 区分 EPERM + MAP/REG 更新；`cargo test -p hive-server-queens` 全量 5/5、定向 5/5 均 `52 passed`/`1 passed`，integrations 297、workspace 3203、fmt/clippy/contracts/doc-counts 全绿。历史：R26 FAIL → R27 PASS。）
- Commit: `934c4f8`（working tree；`rust/crates/hive-server-queens/`、`rust/Cargo.lock`、`docs/verification/` 均未提交）

## 快照

`HEAD = 934c4f8`，working tree 未提交。验收范围：GAP-03 worker 实时控制——新增
`src/worker_control.rs`（`WorkerControl` trait + `DiskWorkerControl` + `WorkerEventStream`）、
`tests/worker_control.rs`（6 用例）、`routes/workers.rs` 接线、`GroupState::with_worker_control`、
ADR-024、REG-110..114。对照上游
`core/framework/server/routes_workers.py`、`routes_colony_workers.py`、`go_hive/internal/server/routes_workers.go`
（reference）。

## 第二十六轮 B 判据结果

| 判据 | 结果 | 证据 |
| --- | --- | --- |
| V1 构建与 lint | PASS | `cargo fmt --all --check` exit 0；`cargo clippy -p hive-integrations -p hive-server-queens -p hive-senders --all-targets -- -D warnings` exit 0 |
| V2 测试 | **FAIL（不稳定）** | `cargo test -p hive-server-queens` 预期 **52 passed**；7 次全量运行中 **4 次 52 passed / 3 次 rc=101（13 passed, 1 failed）**，失败均为 `worker_control::tests::os_signaller_kills_a_sigterm_ignoring_process_group`（`worker_control.rs:1732` `assert!(outcome.forced)`），stderr `kill: -<pgid>: Operation not permitted`。`cargo test --workspace` 本轮 **3203 passed**（141 目标，exit 0），但同样依赖该不稳定用例 |
| V3 无桩 | PASS | 无 `todo!`/`unimplemented!` |
| V4 无 unsafe | PASS | `#![forbid(unsafe_code)]`；无 `unsafe`（既有 `#![allow(clippy::result_large_err)]` 与本轮无关） |
| V5 追踪标注 | PASS | `worker_control.rs` 顶部 `//! Trace: SRV-04, RT-11 (GAP-03). Upstream:` + 上游/参考路径 |
| V6 行为对等 | PASS（功能） | 503 未注入、注入后 list/stop/stop-all/reap、五类 SSE 帧、SIGTERM→5s→SIGKILL、Unsupported、Drop 退订、15s keepalive、reap 形状均符合 R26 判据与 REG-110/111 |
| V7 契约门禁 | PASS | `gen --check` exit 0；`97/910 (28/110)` PASS；`check-contracts.sh` exit 0 |
| V8 治理文档 | PASS（附注） | `check-doc-counts.py` exit 0；STATUS §7 `297`/`3203`/`97` 与实测一致；REG-110..114 存在且文本真实（附注：MAP 的 GAP-03 判据与 ADR-024 措辞冲突，见下） |
| V9 测试质量 | **FAIL** | 无 `assert!(true)`/`#[ignore]`，但 `os_signaller_kills_a_sigterm_ignoring_process_group` 为不确定性测试（见缺陷 1） |

## V6 逐项证据

**未注入保持 503 且 `UNIMPLEMENTED` 未删。**
- `tests/worker_control.rs::worker_control_routes_are_503_without_injection` 对 `GET stream`、`POST {id}/stop`、`POST stop-all`、`GET reap-timeline` 四条路由断言 `503` + `error` 字符串。
- `routes/mod.rs:161-176` 仍保留 `workers`/`workers/stream`/`workers/{id}/stop`/`workers/stop-all`/`workers/{id}/reap-timeline` 的 `UnimplementedRoute` 条目；未注入时 handler 返回 `unavailable(WORKER_RUNTIME_REASON)`。

**注入后 list/stop/stop-all/reap。**
- `injected_control_serves_list_stop_stop_all_and_reap`：list 返回 `w1,w2`；stop 返回 `stopped:true` 与 `detail.mechanism=process_group`；stop-all 返回 `stopped:[w1,w2]`、`stopped_count:2`；reap 返回 `ordering_ok`。
- `list_merges_live_workers_before_disk_history`：live 行在磁盘历史之前，`is_active` 合并正确。
- `stop_error_paths_map_to_http_statuses`：NotFound→404、Unsupported→503、already-terminated→200 `stopped:false` + `Worker already terminated`（与上游 `routes_workers.py:158-159` 一致）。
- `reap_timeline_reports_recorded_timestamps` 与 `reap_timeline` 形状（`worker_id/status/profile_name/timestamps/deltas_ms/ordering_ok/reap_result`）对齐上游 `routes_workers.py:251-270`。

**五类 SSE 帧与 `contracts/sse-frames/` 规则。**
- `stream_emits_lifecycle_frames_in_order`：头 `Content-Type: text/event-stream`、`Cache-Control: no-cache, no-transform`；5 帧 `worker.started/output/question/completed/failed`；每帧 `event: ...\ndata: <compact json>`（`SseFrame` 规范），字段 `started(worker_id,task,status,is_active,started_at,profile_name)`、`output(worker_id,content,seq)`、`question(worker_id,request_id,question)`、`completed(worker_id,status,summary,result)`、`failed(worker_id,status,error)`。
- 单测 `lifecycle_event_names_and_payloads_are_stable` 固定事件名与 payload；`bus_events_map_to_lifecycle_frames` 覆盖 bus→帧映射（含 `subagent_report` 的 completed/failed 分流）。
- 与上游差异（上游仅 2s `snapshot`）已登记 REG-110。

**stop 语义与 Unsupported。**
- `stop_signals_group_and_writes_terminal_state`：向 `process_group` 发 SIGTERM，写 `control.json` `status=stopped`、`mechanism=process_group`、发布 `subagent_report`；`stop_escalates_to_kill_after_grace`：grace 后 SIGKILL 且 `control.json.signal=SIGKILL`。
- `disk_control_lists_recorded_active_workers`：无 pid/pgid 的 active worker → `WorkerControlError::Unsupported`（含 `"no recorded process group"`），路由映射 503，不伪造成功。
- `DiskWorkerControl` 默认 `STOP_GRACE=5s`、`STOP_PROBE=50ms`；信号经 `kill(1)` 子进程（无 unsafe）。

**Drop 退订与 keepalive。**
- `event_stream_drop_runs_cleanup`：`WorkerEventStream::drop` 执行清理闭包；`stream_seeds_active_workers_maps_bus_and_unsubscribes`：订阅后 `bus.subscription_count()==1`，drop 后为 0。
- `WORKER_STREAM_HEARTBEAT=15s`，`WorkerSseStream` 在 `Poll::Pending` 时发 `: keepalive`（`hive_server::sse::keepalive_frame`）。

## 缺陷与缺口

1. **阻断（V2/V9）：`os_signaller_kills_a_sigterm_ignoring_process_group` 不稳定。** 7 次全量运行 3 次失败；失败输出 `kill: -<pgid>: Operation not permitted`，`assert!(outcome.forced)` 失败。
   - 根因：测试 `spawn` `sh -c "trap '' TERM; sleep 30"`（`process_group(0)`）后立即写 meta 并 `stop()`，没有等待子进程安装 TERM trap。若 SIGTERM 在 trap 生效前到达，shell 直接死亡，尚未 spawn 的 `sleep` 不存在，进程组只剩未回收的 zombie；macOS 对“全部为 zombie”的进程组执行 `kill -0 -pgid` 返回 **EPERM**。`OsProcessSignaller::alive()` 把任何非零退出都当作 `false`，于是 `stop()` 跳过 grace/KILL，`forced=false`。
   - 独立复现：Python `os.setpgrp` + `kill -0 -<pgid>` 对全 zombie 组返回 `rc=1, Operation not permitted`；对“zombie leader + live child”组返回 `rc=0`。
   - 建议：测试等待子进程就绪（例如子进程写 ready 标记/输出后再 stop，或使用保证忽略 TERM 的进程），不要把 `forced` 建立在“TERM 一定晚于 trap”的竞态上；同时考虑让 `alive()` 区分 EPERM 与 ESRCH（EPERM 表示存在但无权限），避免生产环境把无权限误判为已退出。
2. **记录性（V8）：MAP 的 GAP-03 判据写“UNIMPLEMENTED 清单移除对应条目”，而 ADR-024 与本轮判据要求“未注入保持 503 且清单不删除”。** 两者冲突；建议更新 MAP 措辞（运行时注入落地后再移除）。
3. **记录性：** REG-110（上游仅 `snapshot`、Rust 五类生命周期帧）、REG-111（磁盘控制仅能停 pid/pgid；进程内/queued/reap 待 runtime 注入）、REG-112（image 后处理/URL 下载）、REG-113（MIME/account）、REG-114（attach 相对路径加固）文本真实。REG-113 未覆盖 `RESEND_API_URL` 覆盖差异（见 `hive-integrations.md` 第二十六轮 A 附注）。
4. **非阻断：** stop 成功响应 `detail` 为 `DiskWorkerControl` 的 `{worker_id,status,stopped,forced,mechanism,reason}`，上游为 colony `stop_worker` summary；属运行时差异，建议归入 REG-111。

## 复跑命令

```sh
cd /Users/mac/hive/hive_rust

cd rust && cargo fmt --all --check \
  && cargo clippy -p hive-integrations -p hive-server-queens -p hive-senders --all-targets -- -D warnings \
  && cargo test -p hive-integrations \
  && cargo test --workspace && cd ..

# 稳定性复现（应连续 52 passed；当前会出现 13 passed / 1 failed）
cd rust && for i in $(seq 1 6); do cargo test -p hive-server-queens; echo "run $i rc=$?"; done && cd ..

# 单用例复现
cd rust && for i in $(seq 1 8); do \
  cargo test -p hive-server-queens --lib os_signaller_kills_a_sigterm_ignoring_process_group; \
done && cd ..

# 确认 UNIMPLEMENTED 清单仍含 worker 路由
grep -n "workers/stream\|workers/stop-all\|reap-timeline\|workers/{worker_id}/stop" \
  rust/crates/hive-server-queens/src/routes/mod.rs

uv run --no-project python scripts/gen-integration-tools.py --check
uv run --no-project python scripts/check-tool-coverage.py
bash scripts/check-contracts.sh
uv run --no-project python scripts/check-doc-counts.py
```

---

# 第二十七轮（B 批 blocker 修复复验，Verdict: PASS）

- Date: 2026-12-01
- Verifier: independent verifier (ADR-013 / R-030–R-035)
- Verdict: **PASS**
- Commit: `934c4f8`（working tree；`rust/crates/hive-server-queens/`、`rust/Cargo.lock`、`MAP.md`、`docs/verification/` 均未提交）

## 快照

复验 R26 的 B 批阻断修复：测试就绪屏障、`OsProcessSignaller::alive()` 的 EPERM 处理、MAP GAP-03 判据措辞、REG-111/112/113 补充与新增 REG-115。A 批（G5）在 R26 已 PASS，本轮未重验。

## 第二十七轮判据结果

| 判据 | 结果 | 证据 |
| --- | --- | --- |
| V1 构建与 lint | PASS | `cargo fmt --all --check` exit 0；`cargo clippy -p hive-integrations -p hive-server-queens -p hive-senders --all-targets -- -D warnings` exit 0 |
| V2 测试 | **PASS（稳定性已修）** | 定向 `os_signaller_kills_a_sigterm_ignoring_process_group` **5/5 通过**（每次 1 passed）；`cargo test -p hive-server-queens` **全量 5/5 通过**（每次 **52 passed**，0 failed）；`cargo test -p hive-integrations` **297 passed**（exit 0）；`cargo test --workspace` **3203 passed**（141 目标，exit 0，0 failed） |
| V3 无桩 | PASS | 三个 crate 无 `todo!`/`unimplemented!` |
| V4 无 unsafe | PASS | `#![forbid(unsafe_code)]`；无 `unsafe`（既有 `#![allow(clippy::result_large_err)]` 与本轮无关） |
| V5 追踪标注 | PASS | `worker_control.rs` 顶部 `//! Trace: SRV-04, RT-11 (GAP-03). Upstream:` 保持不变 |
| V6 行为对等 | PASS | 功能行为未改动：未注入 4 路由 503 + `UNIMPLEMENTED` 保留；注入后 list/stop/stop-all/reap；五类 SSE 帧；SIGTERM→grace→SIGKILL；无 pid→Unsupported；Drop 退订；15s keepalive |
| V7 契约门禁 | PASS | `gen --check` exit 0；`97/910 (28/110)` PASS；`check-contracts.sh` exit 0 |
| V8 治理文档 | PASS（附注） | `check-doc-counts.py` PASS（297）；STATUS §7 297/3203/97 一致；MAP GAP-03 判据已改为“未注入保持 503 与 `UNIMPLEMENTED` 清单”；REG-111/112/113 补充、REG-115 新增且文本真实 |
| V9 测试质量 | PASS（附注） | 无 `assert!(true)`/`#[ignore]`；原 flaky 用例连续 5 次定向 + 5 次全量均稳定通过；附注见下 |

## 修复核验

1. **就绪屏障（测试竞态）。** `worker_control.rs:1721-1740`：shell 执行 `trap '' TERM; touch '<ready>'; sleep 30`，测试在 `stop()` 前轮询 ready 文件（200×10ms）并 `assert!(ready.exists())`。这保证 SIGTERM 不会早于 trap 安装；随后 shell/sleep 均忽略 TERM，grace 到期确定性触发 SIGKILL。本轮定向 5/5、全量 5/5 无失败。
2. **`alive()` EPERM 判定。** `worker_control.rs:525-543`：`kill -0` 非成功时读取 stderr，若含 `"not permitted"`（EPERM）视为存活，仅其他错误（ESRCH）为死。修复了 macOS 上“全 zombie 进程组 `kill -0` 返回 EPERM 被误判已死、跳过 KILL”的问题。
3. **MAP/REG 文本。** MAP.md:292 的 GAP-03 判据已改为“未注入保持 503 与 `UNIMPLEMENTED` 清单，注入后由 runtime 决定清单”（与 ADR-024 一致）；REG-111 补 stop `detail` 形状、REG-112 补 SSRF 近似、REG-113 补 `RESEND_API_URL`、新增 REG-115 记录本缺陷与修复。REG-115 声称的“连续 5 次定向 + 3 轮全量稳定通过”与本轮实测（5 定向 + 5 全量）一致。

## 缺陷与缺口

1. **无阻断问题。** R26 的不确定性测试已通过就绪屏障消除；EPERM 误判已修正；MAP 与 ADR-024 的措辞冲突已消除。
2. **附注（V9）：** `alive()` 的 EPERM 分支目前没有直接用例（就绪屏障使真实运行不再产生全 zombie 组；FakeSignaller 也不模拟 EPERM）。建议补一个“子进程退出未回收 → 组只剩 zombie → `alive()` 为 true”的定向测试，覆盖该防御分支。
3. **附注（V8）：** MAP.md:292 状态列仍写“待 R26”，R27 PASS 后建议更新为“R27 PASS”。
4. **记录性：** REG-110（SSE 形态）、REG-111（进程内/queued/reap 待 runtime）、REG-112/113/114（A 批差异）文本真实；A 批其余非阻断附注见 `hive-integrations.md` 第二十六轮 A。

## 复跑命令

```sh
cd /Users/mac/hive/hive_rust

cd rust && cargo fmt --all --check \
  && cargo clippy -p hive-integrations -p hive-server-queens -p hive-senders --all-targets -- -D warnings \
  && cargo test -p hive-integrations \
  && cargo test --workspace && cd ..

# 稳定性：定向 + 全量各连跑 5 轮（预期 1 passed / 52 passed，零失败）
cd rust && for i in $(seq 1 5); do \
  cargo test -p hive-server-queens --lib os_signaller_kills_a_sigterm_ignoring_process_group; \
done && cd ..
cd rust && for i in $(seq 1 5); do cargo test -p hive-server-queens; done && cd ..

uv run --no-project python scripts/gen-integration-tools.py --check
uv run --no-project python scripts/check-tool-coverage.py
bash scripts/check-contracts.sh
uv run --no-project python scripts/check-doc-counts.py
```
