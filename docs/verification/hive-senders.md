# Verification: hive-senders（GAP-05）

- Date: 2026-11-30
- Verifier: independent verifier (ADR-013 / R-030–R-035)
- Verdict: **PASS**
- Commit: `e388a7e`（working tree；`rust/crates/hive-senders/` 未提交）

## 范围

GAP-05：上游 `/Users/mac/hive/tools/src/aden_tools/senders/**`（7 个 Python 文件，1505 行）移植为
新 crate `rust/crates/hive-senders/`（providers/registry/rotation/sendlog/threads/setup/pyjson/atomic，
5787 行含 56 个测试）。ADR-022 记录云端/SMTP trait seam、`reqwest blocking` feature 与本地
`sends.json` 适配。上游对照：`providers.py`、`registry.py`、`rotation.py`、`sendlog.py`、
`threads.py`、`setup.py`。

## 判据结果

| 判据 | 结果 | 证据（命令 / 输出摘要） |
| --- | --- | --- |
| V1 构建与 lint | PASS | `cargo fmt --all --check` exit 0；`cargo clippy -p hive-senders --all-targets -- -D warnings` exit 0（与 integrations 同批运行 exit 0） |
| V2 测试 | PASS | `cargo test -p hive-senders` → **56 passed**，0 failed、0 ignored；`cargo test --workspace` → **3048 passed** |
| V3 无桩 | PASS | 生产 cloud/SMTP 为 trait seam，未注入时返回显式错误（REG-084/085），无 `todo!`/`unimplemented!` |
| V4 无 unsafe | PASS | crate 继承 workspace `unsafe_code = "forbid"` |
| V5 追踪标注 | PASS | 各模块顶部 `Trace: TOOL-07 (GAP-05)` + 上游/Go 路径（如 `rotation.rs`、`threads.rs`、`pyjson.rs`） |
| V6 行为对等 | PASS | 逐项对照上游（见下节） |
| V7 错误路径 | PASS | provider 401/非 2xx/超时/网络错误文本；sendlog 云端不可达的“有上限拒绝/无上限放行”非对称；本地 suppressed/duplicate/cap 路径 |
| V8 契约 | PASS | `usage.json`/`threads.json` 字节格式与权限、`sends.json` 本地格式、setup 深链；ADR-022 与实现相符 |
| V9 无自证 | PASS | 所有外部 seam 均为 trait fake（`test_support.rs`），测试不访问公网（R-020）；断言具体 JSON 字节/字段 |

## 抽检的行为（上游 vs Rust）

| 行为 | 上游 | Rust | 测试 | 结论 |
| --- | --- | --- | --- | --- |
| Google/Gmail 发送 | POST `gmail.../messages/send`，`raw` URL-safe base64；401 → 固定文案；非 200 → `Gmail API error (HTTP n): body` | 同 | `gmail_maps_status_and_reads_id`、`mime_raw_orders_plain_before_html_and_wraps_headers` | 一致（MIME 非字节级，REG-086） |
| SendGrid | 202/200 成功，`X-Message-Id`；text 先于 html；401 文案 | 同 | `sendgrid_orders_content_and_reads_message_header` | 一致 |
| Mailjet | basic auth；200/201；`Messages[0].To[0].MessageID`；status≠success 报错；401 文案 | 同 | `mailjet_handles_success_rejection_and_basic_auth` | 一致 |
| HubSpot | `emailId` + single-send；401/403 专属文案 | 同 | `hubspot_body_and_status_mapping` | 一致 |
| SMTP | 缺 host/user/password → 固定错误；TLS/STARTTLS 决策；认证/收件人/SMTP/OSError 文案 | 事件经 `SmtpTransport` seam（REG-085） | `smtp_maps_missing_secret_and_transport_failures`、`smtp_secret_port_coercion_rejects_bad_values` | 一致（协议待接库） |
| `send_one` 分派 | provider→函数；OAuth token/secret 缺失文案；Timeout→`Request timed out`、RequestError→`Network error: {e}` | 同 | `send_one_dispatches_and_normalizes_transport_errors`、`send_one_requires_hubspot_email_id_and_resolved_token` | 一致 |
| registry `from_dict` | `weight=int(d.get("weight",1) or 0)`；daily_limit 可空；tags list；secret 仅 dict；enabled bool | 同（`"abc"`→`invalid literal`，`7` tags→错误） | `from_dict_applies_upstream_defaults_and_coercions`、`from_dict_rejects_non_integer_fields` | 一致 |
| registry `public_view` | 不含 secret；保留 `from_name`/`daily_limit` 的 null | 同 | `public_view_is_secret_free_and_keeps_null_keys` | 一致 |
| registry 缓存/TTL/refresh/token | 60s TTL；`refresh` 强制；`get` id 精确 + name 大小写不敏感；OAuth token 按 integration_id | 同 | `registry_caches_by_ttl_and_refresh_forces_reload` 等 | 一致（云端为 seam，REG-084） |
| rotation `usage.json` | `$HIVE_HOME/senders/usage.json`；`json.dump`（默认分隔符、ASCII）；mkstemp+replace；按 UTC 日重置 usage、保留 cursors；`round_robin/weighted/least_used` | `pyjson::dumps` 复刻字节；`write_atomic(...,0o600)`；同策略/cursor key | `record_send_writes_python_compact_json_with_private_mode`（断言 `{"date": "2026-11-30", "usage": {"a": 1}}`、0o600）、`pick_*`、`new_utc_day_resets_usage_but_keeps_cursors` | 一致（已用 Python `json.dumps` 复核分隔符） |
| sendlog idempotency | `sha256("|".join([colony,campaign,to.strip().lower(),subject.strip(),str(step)]))[:40]` | 同 | `default_key_is_stable_and_step_sensitive` | 一致 |
| sendlog reserve | 有 `daily_limit` 且云端不可达 → 拒绝；无上限 → 放行 + `unlogged`；payload 截断 subject 998 / provider id 998 / error 2000 | 同 | `no_cloud_and_cloud_error_keep_the_asymmetry`、`cloud_reserve_builds_payload_with_truncation_and_default_key` | 一致 |
| sendlog 本地 `sends.json` | 上游仅云端；本地为 Go 适配扩展 | 镜像 Go：0600、2 空格缩进；本地 cap/duplicate/suppression | `local_file_matches_go_layout_and_permissions`、`local_reserve_refuses_suppressed_duplicate_and_cap_then_releases_failure` | 记录性（ADR-022） |
| threads Message-ID/token | `secrets.token_hex(8)`→16 hex；`<hive.{token}@{domain}>`；`_domain_of` 无 `@`→`hive.local`；`hive\.([a-z0-9]{8,32})@` 大小写不敏感、token 小写 | 同（token.len()==16、正则/小写） | `mint_and_extract_round_trip_with_header_order` | 一致 |
| threads 记录/文件 | `json.dump(indent=2)`；`references:[message_id]`、`last_reply_at:null`、`sent_at` ISO（零微秒省略） | `pyjson` indent=2、0o600、无尾换行；isoformat 6 位微秒/零省略 | `file_matches_python_indent_two_and_private_mode`、`isoformat_omits_zero_microseconds_like_python`、`record_get_and_reply_round_trip` | 一致（Python isoformat 实测 `+00:00`/`.123456+00:00`） |
| setup 启发式 | provider 别名、`smtp.X`→`imap.X`、`hive://senders/add?`（urlencode）、api_key/OAuth/SMTP 分支与 needs_user/error/saved、`from_verified` | 同 | `handoff_url_uses_python_quote_plus_and_skips_empty_fields`、setup 各用例 | 一致 |

## 缺陷与缺口

1. **记录性（REG-084）：** Aden 云客户端为 `SenderCloud` trait seam，生产实现依赖 DATA-11；未注入返回显式错误，不伪造成功。
2. **记录性（REG-085）：** SMTP 生产协议未接线（workspace 无 SMTP 依赖），仅 `SmtpTransport` seam；消息构建/TLS 决策/错误文本已测。
3. **记录性（REG-086）：** MIME 与 Python `email` 非字节级一致（boundary/charset 策略不同）；结构、plain→html 顺序与 URL-safe base64 已测。
4. **记录性（ADR-022）：** 本地 `sends.json` 为 Go 适配扩展（上游仅云端），格式镜像 Go。

## 复跑命令

```sh
cd /Users/mac/hive/hive_rust

cd rust && cargo fmt --all --check \
  && cargo clippy -p hive-senders --all-targets -- -D warnings \
  && cargo test -p hive-senders && cd ..

cd rust && cargo test --workspace && cd ..

# Python 黄金值对照
cd /Users/mac/hive && ./.venv/bin/python - <<'PY'
import json, hashlib
print(json.dumps({"date": "2026-11-30", "usage": {"a": 1}}))
print(hashlib.sha256("|".join(["c","camp","sarah@example.com","Hi","1"]).encode()).hexdigest()[:40])
PY
```
