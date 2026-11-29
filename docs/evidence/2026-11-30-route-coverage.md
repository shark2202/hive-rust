# 证据：OpenAPI 226/226 路由覆盖（2026-11-30）

```sh
uv run --no-project python scripts/check-route-coverage.py
operations: 226/226 covered
```

实现分布：

- `hive-server`：health/startup/features/version、静态 dashboard、SSE 传输
- `hive-server-sessions`：sessions/execution/messages/events/attachments/report
- `hive-server-queens`：queens/colonies/workers/agents/tasks/mcp/skills/memories/prompts/channels
- `hive-server-config`：config/credentials/models/llm/sentinel/maintenance/logs/notifications
- `hive-server-global`：global data / CRM（无 cloud 会话时 401/501）
- `hive-server-browser`：browser/discover/root（无 bridge 时 offline 形状）

组合冒烟（`hive serve --port 18793`）：

```
/api/health                    200
/api/global/crm/status         501 {"error":"CRM is not available in this build",...}
/api/browser/status            200 {"bridge":false,"health":"offline"}
/api/discover                  200 {}
/api/global/data/tables        401 {"signed_out":true,...}
/api/crm/grid/schema           401 {"signed_out":true,...}
```
