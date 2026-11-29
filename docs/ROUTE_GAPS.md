# 路由覆盖缺口（自动生成）

目标：226 操作；当前覆盖：151；缺失：75。

由 `scripts/check-route-coverage.py` 生成；实现后重跑该脚本。

## browser（6）
- [ ] GET `/api/browser/contexts`
- [ ] GET `/api/browser/status`
- [ ] GET `/api/browser/status/stream`
- [ ] GET `/api/browser/tabs`
- [ ] POST `/api/browser/contexts/close`
- [ ] POST `/api/browser/tab/reveal`

## colonies（2）
- [ ] PATCH `/api/colonies/{}/data/tables/{}/rows`
- [ ] POST `/api/colonies/{}/worker_profiles`

## colony（2）
- [ ] PATCH `/api/colony/{}/tools`
- [ ] PUT `/api/colony/{}/notifications`

## config（10）
- [ ] POST `/api/config/profile/avatar`
- [ ] PUT `/api/config/external-skills`
- [ ] PUT `/api/config/features`
- [ ] PUT `/api/config/llm`
- [ ] PUT `/api/config/llm-sections`
- [ ] PUT `/api/config/memory`
- [ ] PUT `/api/config/profile`
- [ ] PUT `/api/config/provider-library`
- [ ] PUT `/api/config/rate-limits`
- [ ] PUT `/api/config/sentinel`

## credentials（2）
- [ ] DELETE `/api/credentials/{}`
- [ ] POST `/api/credentials`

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

## mcp（1）
- [ ] POST `/api/mcp/servers`

## memories（3）
- [ ] DELETE `/api/memories/file`
- [ ] POST `/api/memories/file`
- [ ] PUT `/api/memories/file`

## models（2）
- [ ] DELETE `/api/models/endpoints/{}`
- [ ] DELETE `/api/models/slots/{}`

## prompts（2）
- [ ] DELETE `/api/prompts/{}`
- [ ] POST `/api/prompts`

## queen（11）
- [ ] DELETE `/api/queen/{}/avatar`
- [ ] DELETE `/api/queen/{}/skills/{}`
- [ ] DELETE `/api/queen/{}/tools`
- [ ] PATCH `/api/queen/{}/profile`
- [ ] PATCH `/api/queen/{}/tools`
- [ ] POST `/api/queen/{}/avatar`
- [ ] POST `/api/queen/{}/skills`
- [ ] PUT `/api/queen/{}/llm`
- [ ] PUT `/api/queen/{}/persona`
- [ ] PUT `/api/queen/{}/skills/{}/body`
- [ ] PUT `/api/queen/{}/soul`

## root（1）
- [ ] GET `/`

## sessions（11）
- [ ] DELETE `/api/sessions/{}`
- [ ] DELETE `/api/sessions/{}/colony`
- [ ] DELETE `/api/sessions/{}/reminders`
- [ ] DELETE `/api/sessions/{}/{}`
- [ ] GET `/api/sessions/{}/colony/skills`
- [ ] GET `/api/sessions/{}/colony/tools`
- [ ] GET `/api/sessions/{}/reminders`
- [ ] GET `/api/sessions/{}/skill-installs`
- [ ] POST `/api/sessions`
- [ ] POST `/api/sessions/{}/skill-installs/{}`
- [ ] POST `/api/sessions/{}/triggers`
