# 证据：`hive serve` 冒烟（2026-11-30）

```sh
cd /Users/mac/hive/hive_rust/rust
cargo build -p hive-app
./target/debug/hive serve --port 18787 &
curl -s -w '%{http_code}' http://127.0.0.1:18787/api/health
```

实测输出：

```
200
{"status":"ok","sessions":0,"agents_loaded":0,"resources":{"verdict":"unknown"},"request_executor":{"max_workers":32,"active":0,"queued":0}}
```

服务端日志：

```
hive server listening on http://127.0.0.1:18787
[access] GET /api/health -> 200 (0ms)
```

结论：Axum 服务、全局中间件、健康路由与访问日志已可运行。业务路由组
（sessions/config/queens）仍在移植，尚未合并进组合入口。

## 合并路由组后（同一日）

```
/api/health             200 {"status":"ok",...}
/api/sessions/history   200 {"sessions":[]}
/api/queen/profiles     200 {"queens":[...]}
```

结论：server-sessions 与 server-queens 路由组已合并进统一中间件栈。
