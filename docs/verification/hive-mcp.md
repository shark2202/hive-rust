# Verification: hive-mcp

- Date: 2026-11-30
- Verifier: independent-verifier（ADR-013 / R-030–R-035；默认 FAIL）
- Verdict: **PASS**（1 处非契约面差异记录，见 G1）
- Commit: `215b9ce`
- Upstream: `framework/loader/mcp_registry.py`、`mcp_registry_cli.py`、`mcp_client.py`、
  `mcp_connection_manager.py`、`mcp_errors.py`、`mcp_cli.py`
- Reference: `go_hive/go-hive/internal/mcpregistry`（registry/resolve/CLI）、
  `.../mcpregistry/nativecli`（JSON-RPC、newline/LSP stdio framing、进程组清理）
- 契约面：`$HIVE_HOME/mcp_registry` 文件形状、entry 字段、错误信封
  `[CODE]\nWhat failed/Why/Fix`、stdio 帧与握手、tools/list 分页、tools/call 结果映射、
  反向请求应答、连接池 refcount/复用、超时/坏配置、进程清理

## 判据结果

| 判据 | 结果 | 证据（命令/行号/输出摘要） |
| --- | --- | --- |
| V0 workspace | PASS | `scripts/verify-crate.sh hive-mcp 300` → `PASS V0 workspace metadata loads` |
| V1 构建与 lint | PASS | 同命令：`PASS V1a cargo fmt --check`、`PASS V1b cargo clippy -D warnings`（rc=0） |
| V2 测试 | PASS | `PASS V2a cargo test（80 passed, 7s）`；`cargo test -p hive-mcp -- --list \| grep -c ': test$'` → `80` |
| V3 无桩 | PASS | 脚本 `PASS V3 no todo!/unimplemented!` |
| V4 无 unsafe | PASS | `lib.rs:22 #![forbid(unsafe_code)]`；脚本 `PASS V4 no unsafe blocks` |
| V5 追踪标注 | PASS | `src/lib.rs:1-22` 标注 `Trace: RT-08` 与上游/参考路径 |
| V6 行为抽检 | PASS | 见「抽检的行为」第 1–8 行，均与 Python/Go 逐字段或逐字节一致 |
| V7 错误路径 | PASS | 工具不存在→`MCP_TOOL_NOT_FOUND` 信封（`error.rs:118-125`）；server `isError`→`[Server:…][Transport:…] Tool '…' failed:`（`tools.rs:164-181`），测试 `server_is_error_and_unknown_tool_are_errors`；早退/握手挂起/超时/坏 header 均有 `Err` 与测试 |
| V8 契约 | PASS（1 处记录） | 错误信封、entry 文件、index url、transport 集合与 Python 一致；HTTP 请求超时取 `connect_timeout`（10s）而非 Python 的 30s（G1，已记录，不影响本判据结论） |
| V9 无自证 | PASS | `fake_mcp_server` 是 ADR-012 允许的脚本化假服务，测试走真实进程/真实 JSON-RPC 帧并断言具体输出；未读取录制结果回写、无 `assert!(true)`/空测试 |
| V10 清晰性 | PASS | 命名对应 `GLOSSARY`（`McpClient`、`ConnectionManager`、`McpRegistry`、`McpErrorCode`）；SSE/UNIX 显式报不支持（R-021） |

## 抽检的行为

| # | 上游（Python / Go） | Rust | 测试 | 结论 |
| --- | --- | --- | --- | --- |
| 1 | 结构化错误信封 `[{code}]\nWhat failed: …\nWhy: …\nFix: …`（`mcp_errors.py:20-28`；codes `mcp_errors.py:6-16`） | `error.rs:69-79` `thiserror` 模板 + `error.rs:18-53` 码表 | `error.rs` 单测；`registry.rs:541-551` 版本冲突文本 | **逐字符一致** |
| 2 | stdio 工具错误文本 `[Server: {name}] [Transport: {transport}] Tool '{tool}' failed: {error_text}`（`mcp_client.py:824-829`） | `tools.rs:164-181` | `server_is_error_and_unknown_tool_are_errors` 断言完整 `[Server: fixture] [Transport: stdio] Tool 'boom' failed: boom failed` | **一致** |
| 3 | `_split_mcp_content`：文本 `\n` 连接；PDF→`file` 块（`_meta.filename`，默认 `document.pdf`）；其他→`image_url` data URI（`mcp_client.py:89-139`） | `tools.rs:116-160` | `image_and_pdf_content_become_openai_blocks`（断言 pdf 文件名 `документ.pdf` 与 base64）、`text_and_non_ascii_results_round_trip` | **一致** |
| 4 | MCP 握手：`initialize`（`protocolVersion`/`clientInfo`）+ `notifications/initialized`；server 应答版本优先（Go `nativecli/jsonrpc.go:12-14,152-170`，`mcp_client.py` 经 SDK） | `jsonrpc.rs:14-30`（`2025-11-25`、`mcp2cli 3.8.0`）、`client.rs:332-390` `connect_stdio` | `handshake_discovers_every_fixture_tool`（12 个工具、schema）、`hung_handshake_fails_within_the_connect_timeout` | **一致** |
| 5 | stdio 帧：先按 newline，遇 `Content-Length` 切 LSP header 帧并此后发 header（Go `transport_stdio.go`；Python SDK） | `stdio.rs:98-135` `send`/`receive`，`content_length` 大小写不敏感 | `lsp_content_length_framing_is_adopted`、`tools_list_follows_next_cursor`（12 工具跨页）、`line_trimming_handles_crlf` | **一致** |
| 6 | `tools/list` 分页 + `tools/call` 结果映射；反向请求（`roots/list`/`ping`）在等待响应期间应答（Go `jsonrpc.go:55-120`） | `client.rs:437-500` `stdio_list_tools`/`stdio_exchange`、`jsonrpc.rs` `parse_tools_page`/`answer` | `server_initiated_ping_is_answered_mid_call` 断言 `pong-answered`；`jsonrpc.rs` 单测断言 `roots`/`ping`/`-32601` | **一致** |
| 7 | 连接池：按 server 复用、refcount、最后一个释放断开、reconnect 保留计数（`mcp_connection_manager.py`） | `pool.rs:114-356`（acquire/release/reconnect/cleanup_all + transition latch） | `acquire_reuses_one_client_and_counts_references`、`concurrent_acquires_connect_once`（spawn 日志 1 行）、`release_last_reference_disconnects_and_next_acquire_rebuilds`、`reconnect_replaces_a_dead_client_and_keeps_the_refcount`、`cleanup_all_disconnects_everything` | **一致** |
| 8 | 进程清理：断开杀子进程（POSIX process group）；超时/死会话触发重连一次；坏配置显式报错 | `stdio.rs:147-176`（close 优雅等待 2s→`kill_process_group`）、`client.rs:513-524`（dead session 重连） | `process_death_reconnects_and_retries`、`disconnect_terminates_the_child`、`release_kills_the_child_process`（`kill -0` 轮询消失）、`call_timeout_abandons_the_call`、`failed_reconnect_arms_a_cooldown`、`early_exit_fails_connect`、`unsupported_transport_fails_loudly`、`http_connect_rejects_missing_url_and_bad_headers` | **一致** |
| 9 | 注册表默认文件：`$HIVE_HOME/mcp_registry/installed.json`=`{"servers":{}}`、`config.json`=`index_url`+`refresh_interval_hours`、默认索引 URL（`mcp_registry.py:28,117-130`） | `registry.rs:315-320,382-386`；`DEFAULT_INDEX_URL`（`registry.rs:32-34`）= Python 同值 | `initialize_creates_default_files`（断言 URL、pretty+尾换行、幂等保留用户编辑）、`damaged_installed_json_surfaces_as_a_json_error` | **一致** |

## 缺陷与缺口

### G1（记录性，非冻结契约面）HTTP 每请求超时取 `connect_timeout`，非 Python 的 30s

`client.rs:396` 以 `self.options.connect_timeout`（默认 10s，`client.rs:40`）构造
`HttpClient`；`http.rs:65` 用该值设置 reqwest 的**整体请求**超时。因此 HTTP 的 `tools/list`/`tools/call`
默认 10s 超时，而 Python `MCPClient._connect_http` 用 `httpx.Client(timeout=30.0)`
（`mcp_client.py:475-479`，unix 分支 `:497-502` 同为 30s）。`http.rs:22` 定义了
`DEFAULT_HTTP_TIMEOUT = 30s` 但**未被引用**（疑似应接到请求超时上）。
影响：11–30s 的合法 HTTP 工具调用在 Rust 会超时失败、Python 成功。属可观察行为差异；
但 ADR-003/ADR-004 未把超时时长列入冻结契约，且 stdio（主路径）使用独立 `call_timeout` 正确，
故本判据不判 FAIL，记录为需修复项。建议把 `HttpClient` 请求超时接到
`DEFAULT_HTTP_TIMEOUT`/`call_timeout`，并补一个“慢 HTTP 调用在 30s 内成功”的回归用例。

### G2（记录性）池化 HTTP 健康检查超时

`client.rs:283-289` 对已连接 HTTP 客户端调用 `client.health()`，沿用 10s；
Python `mcp_connection_manager.py:221-228` 的 `/health` 用 `timeout=5.0`。同 G1 根因。
独立探测路径 `http::probe_health`（`http.rs:180-198`）已正确用 `HEALTH_TIMEOUT=5s`。

### G3（有意差异，非缺陷）单连接串行化调用

`lib.rs:20-23` 明确：Python SDK 在一个会话上多路复用并发调用，本移植在池化 client 的 async mutex
后串行化。线协议仍合法、跨 worker 仍共享同一连接；属 ADR-003 允许的实现差异，已在 crate 文档声明。

### 范围说明（非缺陷）

SSE 与 UNIX transport 在注册表中解析，但连接时返回显式 `Unsupported transport: ...`（`client.rs:326-331`），
符合 R-021 与 crate 自述的 RT-08 范围；registry 与 selection 的其余行为由 80 个测试覆盖。

## 复跑命令

```sh
cd /Users/mac/hive/hive_rust
bash scripts/verify-crate.sh hive-mcp 300

cd rust
cargo fmt -p hive-mcp -- --check
cargo clippy -p hive-mcp --all-targets -- -D warnings
cargo test -p hive-mcp
cargo test -p hive-mcp -- --list | grep -c ': test$'   # 80
```
