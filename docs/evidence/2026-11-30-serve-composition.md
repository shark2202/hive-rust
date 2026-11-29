# 证据：`hive serve` 组合修复（2026-11-30）

独立 verifier 的 F1–F5 已修复：

- **F1** config 路由组已合并；`/api/config/features` 由 config 组唯一拥有，
  base meta 与 queens 的重复注册已移除。
- **F2** `DefaultQueens::bundled()` 编译期内嵌 13 个随包 persona；server-app 注入。
- **F3** `ServeOptions.frontend_dist` 经 `FrontendDist::resolve` 生效。
- **F4** 启动写 `$HIVE_HOME/maintenance/server.lock`（0600），SIGINT/SIGTERM 优雅关闭并清除。
- **F5** 组合测试增至 10 个：config 路由、13 queens、中间件头、显式 dist、marker。

实测（`HIVE_HOME=/tmp/hive-smoke-home`，端口 18790）：

```
/api/health                     200 {"status":"ok",...}
/api/config/llm                 200 {"provider":"","model":"",...}
/api/config/features            200 {"features":{...}}
/api/queen/profiles             200 queens=13
/api/sessions/history           200 {"sessions":[]}
/api/colony/demo/notifications  404 {"error":"Colony 'demo' not found"}
marker: {"pid":...,"port":18790,"started_at":...}
SIGTERM -> marker cleared
```
