# 路由覆盖缺口（自动生成）

目标：226 操作；当前覆盖：**226**；缺失：**0**。

由 `scripts/check-route-coverage.py` 生成。所有 OpenAPI 操作都有对应 axum 路由；
需要外部服务（cloud global DB / CRM / browser bridge）的路由返回上游一致的
401/501/503，不伪造成功。
