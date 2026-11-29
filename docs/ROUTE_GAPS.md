# 路由覆盖缺口（自动生成）

目标：226 操作；当前覆盖：197；缺失：29。

由 `scripts/check-route-coverage.py` 生成；实现后重跑该脚本。

## browser（6）
- [ ] GET `/api/browser/contexts`
- [ ] GET `/api/browser/status`
- [ ] GET `/api/browser/status/stream`
- [ ] GET `/api/browser/tabs`
- [ ] POST `/api/browser/contexts/close`
- [ ] POST `/api/browser/tab/reveal`

## crm（11）
- [ ] DELETE `/api/crm/grid/{}/{}`
- [ ] GET `/api/crm/grid/schema`
- [ ] GET `/api/crm/grid/{}/{}`
- [ ] PATCH `/api/crm/grid/{}/{}`
- [ ] POST `/api/crm/changed`
- [ ] POST `/api/crm/claim`
- [ ] POST `/api/crm/grid/{}`
- [ ] POST `/api/crm/grid/{}/group-counts`
- [ ] POST `/api/crm/grid/{}/query`
- [ ] POST `/api/crm/grid/{}/{}/stage`
- [ ] POST `/api/crm/release`

## discover（1）
- [ ] GET `/api/discover`

## global（10）
- [ ] DELETE `/api/global/data/tables/{}/rows`
- [ ] GET `/api/global/crm/status`
- [ ] GET `/api/global/data/changes`
- [ ] GET `/api/global/data/foreign-keys`
- [ ] GET `/api/global/data/tables`
- [ ] GET `/api/global/data/tables/{}/rows`
- [ ] PATCH `/api/global/data/tables/{}/rows`
- [ ] POST `/api/global/data/tables/{}/group-counts`
- [ ] POST `/api/global/data/tables/{}/query`
- [ ] POST `/api/global/data/tables/{}/rows`

## root（1）
- [ ] GET `/`
