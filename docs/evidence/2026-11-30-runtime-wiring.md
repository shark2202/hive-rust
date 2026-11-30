# 证据：server 运行时接线（2026-11-30）

新增 `hive-server-runtime`，把真实 `AgentLoop` 与 LLM 传输接到 `hive serve`：

- `SessionRuntime::create`：在 `HIVE_HOME/queens/<queen>/sessions/<id>` 建立会话并写权威
  `state.json`，登记 live session。
- `SessionRuntime::chat`：用配置的 provider 跑一轮 `AgentLoop`，把 user/assistant parts
  写入 `conversations/parts`；返回 `{"status":"queued","delivered":true}`。
- `SessionQuery`：`/api/health` 与 `/api/sessions` 能看到 live session。
- `SessionEventSource`：agentloop 的 `EventBusEmitter` → EventBus → 广播通道 →
  `/api/sessions/{id}/events` SSE；事件按 session stream_id 过滤。

实测（本地假 OpenAI `127.0.0.1:18800`，`HIVE_HOME=/tmp/hive-rt3`）：

```
POST /api/sessions           201 {"session_id":"session_...","queen_name":"default",...}
GET  /api/sessions           200 {"sessions":[{...}]}
POST /api/sessions/{id}/chat 200 {"status":"queued","delivered":true}
conversations/parts          2 个 json part（user + assistant）
```

SSE（`GET /api/sessions/{id}/events`）实际帧：

```
session_snapshot
loop_state_changed  activity=executing
node_loop_started   max_iterations=50
node_loop_iteration iteration=0
llm_text_delta      "hello from fake"
llm_turn_complete   stop_reason=stop, gpt-4o-mini
judge_verdict       ACCEPT
node_loop_completed iterations=1
```

无 provider 时 chat 仍返回 503 `{"error":"No LLM configured for this session"}`，不伪造成功。
