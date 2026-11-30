# Rust migration plan: tools (Python)

3 packages, 390 source files (76144 lines), 170 test files, 0 UI files, grouped into 133 units.

| Ready | Caution | Blocked | Keep in source language |
| ---: | ---: | ---: | ---: |
| 120 | 13 | 0 | 0 |

## Start here

Best first ports: safe to port (readiness) and worth porting (loops and string work, tests, size).

| # | Unit | Lines | Priority | Readiness | Tests | Bridge | Main risks |
| ---: | --- | ---: | ---: | ---: | ---: | --- | --- |
| 1 | `src/aden_tools/tools/file_system_toolkits/` | 41 | 80 | 100 | 1 | PyO3 | String offsets and slicing (1); Exceptions (6) |
| 2 | `src/aden_tools/tools/subdomain_enumerator/` | 149 | 80 | 85 | 1 | PyO3 | Hash iteration order (2); String offsets and slicing (1); Async and promises (3) |
| 3 | `src/aden_tools/tools/csv_tool/` | 266 | 79 | 91 | 1 | PyO3 | Exceptions (7); Number semantics (1) |
| 4 | `src/aden_tools/tools/plaid_tool/` | 317 | 77 | 94 | 1 | PyO3 | Number semantics (4); Exceptions (1) |
| 5 | `src/aden_tools/tools/dns_security_scanner/` | 209 | 77 | 89 | 1 | PyO3 | String offsets and slicing (1); Exceptions (9) |
| 6 | `src/aden_tools/tools/tech_stack_detector/` | 331 | 77 | 88 | 2 | PyO3 | Async and promises (5); Number semantics (7); Exceptions (2) |
| 7 | `src/aden_tools/tools/wikipedia_tool/` | 66 | 76 | 100 | 1 | PyO3 | Exceptions (1) |
| 8 | `src/aden_tools/utils/` | 153 | 76 | 96 | 1 | PyO3 | String offsets and slicing (1); Number semantics (3); Exceptions (2) |
| 9 | `src/aden_tools/tools/duckduckgo_tool/` | 154 | 76 | 95 | 1 | PyO3 | Exceptions (3) |
| 10 | `src/aden_tools/tools/powerbi_tool/` | 208 | 76 | 91 | 1 | PyO3 | String offsets and slicing (2); Number semantics (3) |

### `src/aden_tools/tools/file_system_toolkits/`

41 lines in 2 files, wave 0, priority 80, readiness 100, bridge **PyO3**.

- Leaf: imports no other unit.
- 1 test file imports it directly.
- String offsets and slicing x1: `src/aden_tools/tools/file_system_toolkits/security.py:49`
- Exceptions x6: `src/aden_tools/tools/file_system_toolkits/security.py:20`, `src/aden_tools/tools/file_system_toolkits/security.py:30`, `src/aden_tools/tools/file_system_toolkits/security.py:41`

### `src/aden_tools/tools/subdomain_enumerator/`

149 lines in 2 files, wave 0, priority 80, readiness 85, bridge **PyO3**.

- 1 PyPI dependency not in the crate table: check it by hand.
- Leaf: imports no other unit.
- 1 test file imports it directly.
- Hash iteration order x2: `src/aden_tools/tools/subdomain_enumerator/subdomain_enumerator.py:124`, `src/aden_tools/tools/subdomain_enumerator/subdomain_enumerator.py:135`
- String offsets and slicing x1: `src/aden_tools/tools/subdomain_enumerator/subdomain_enumerator.py:139`
- Async and promises x3: `src/aden_tools/tools/subdomain_enumerator/subdomain_enumerator.py:79`, `src/aden_tools/tools/subdomain_enumerator/subdomain_enumerator.py:105`
- Exceptions x1: `src/aden_tools/tools/subdomain_enumerator/subdomain_enumerator.py:103`

### `src/aden_tools/tools/csv_tool/`

266 lines in 2 files, wave 1, priority 79, readiness 91, bridge **PyO3**.

- 2 PyPI dependencies not in the crate table: check them by hand.
- Imports `src/aden_tools/tools/file_system_toolkits/`: port it first, or port them together.
- 1 test file imports it directly.
- Exceptions x7: `src/aden_tools/tools/csv_tool/csv_tool.py:34`, `src/aden_tools/tools/csv_tool/csv_tool.py:101`, `src/aden_tools/tools/csv_tool/csv_tool.py:149`
- Number semantics x1: `src/aden_tools/tools/csv_tool/csv_tool.py:18`

### `src/aden_tools/tools/plaid_tool/`

317 lines in 2 files, wave 1, priority 77, readiness 94, bridge **PyO3**.

- 1 PyPI dependency not in the crate table: check it by hand.
- Imports `src/aden_tools/credentials/`: port it first, or port them together.
- 1 test file imports it directly.
- Number semantics x4: `src/aden_tools/tools/plaid_tool/plaid_tool.py:31`, `src/aden_tools/tools/plaid_tool/plaid_tool.py:76`
- Exceptions x1: `src/aden_tools/tools/plaid_tool/plaid_tool.py:49`

### `src/aden_tools/tools/dns_security_scanner/`

209 lines in 2 files, wave 0, priority 77, readiness 89, bridge **PyO3**.

- 2 PyPI dependencies not in the crate table: check them by hand.
- Leaf: imports no other unit.
- 1 test file imports it directly.
- String offsets and slicing x1: `src/aden_tools/tools/dns_security_scanner/dns_security_scanner.py:146`
- Exceptions x9: `src/aden_tools/tools/dns_security_scanner/dns_security_scanner.py:12`, `src/aden_tools/tools/dns_security_scanner/dns_security_scanner.py:96`, `src/aden_tools/tools/dns_security_scanner/dns_security_scanner.py:136`

## Order by package

Packages come after the workspace packages they use. Inside a package, port by wave: a unit's imports are in earlier waves.

### 1. aden-tools (`.`, portable, 155 test files)

| Wave | Unit | Status | Lines | Readiness | Bridge | Main risks |
| ---: | --- | --- | ---: | ---: | --- | --- |
| 1 | `chart_tools_server.py` | ready | 11 | 100 | PyO3 | - |
| 1 | `memory_tools_server.py` | ready | 10 | 100 | PyO3 | - |
| 2 | `manual_click_debug.py` | caution | 110 | 81 | PyO3 | String offsets and slicing (1); Async and promises (39) |
| 3 | `terminal_tools_server.py` | ready | 14 | 100 | PyO3 | - |
| 4 | `files_server.py` | ready | 68 | 98 | PyO3 | - |
| 4 | `mcp_server.py` | ready | 85 | 97 | PyO3 | Exceptions (1) |

### 2. hive-tools (`src`, portable, 15 test files)

| Wave | Unit | Status | Lines | Readiness | Bridge | Main risks |
| ---: | --- | --- | ---: | ---: | --- | --- |
| 0 | `src/aden_tools/tools/file_system_toolkits/` | ready | 41 | 100 | PyO3 | String offsets and slicing (1); Exceptions (6) |
| 0 | `src/aden_tools/tools/time_tool/` | ready | 46 | 100 | PyO3 | Exceptions (1); Clock and random numbers (1) |
| 0 | `src/aden_tools/tools/wikipedia_tool/` | ready | 66 | 100 | PyO3 | Exceptions (1) |
| 0 | `src/aden_tools/tools/openmeteo_tool/` | ready | 87 | 97 | PyO3 | Exceptions (2) |
| 0 | `src/aden_tools/utils/` | ready | 153 | 96 | PyO3 | String offsets and slicing (1); Number semantics (3) |
| 0 | `src/aden_tools/tools/duckduckgo_tool/` | ready | 154 | 95 | PyO3 | Exceptions (3) |
| 0 | `src/aden_tools/tools/powerbi_tool/` | ready | 208 | 91 | PyO3 | String offsets and slicing (2); Number semantics (3) |
| 0 | `src/aden_tools/tools/azure_sql_tool/` | ready | 181 | 90 | PyO3 | String offsets and slicing (1); Dynamic typing (5) |
| 0 | `src/aden_tools/tools/ssl_tls_scanner/` | ready | 192 | 90 | PyO3 | Hash iteration order (2); Exceptions (3) |
| 0 | `src/aden_tools/tools/dns_security_scanner/` | ready | 209 | 89 | PyO3 | String offsets and slicing (1); Exceptions (9) |
| 0 | `src/aden_tools/tools/http_headers_scanner/` | ready | 143 | 89 | PyO3 | Hash iteration order (2); Async and promises (3) |
| 0 | `src/aden_tools/tools/risk_scorer/` | ready | 231 | 89 | PyO3 | String offsets and slicing (1); Dynamic typing (1) |
| 0 | `src/aden_tools/tools/tines_tool/` | ready | 212 | 89 | PyO3 | String offsets and slicing (1); Dynamic typing (5) |
| 0 | `src/aden_tools/tools/twitter_tool/` | ready | 305 | 89 | PyO3 | String offsets and slicing (2); Number semantics (2) |
| 0 | `src/aden_tools/tools/youtube_transcript_tool/` | ready | 96 | 89 | PyO3 | String offsets and slicing (1); Dynamic typing (2) |
| 0 | `src/aden_tools/tools/calendly_tool/` | ready | 339 | 88 | PyO3 | String offsets and slicing (2); Number semantics (2) |
| 0 | `src/aden_tools/tools/tech_stack_detector/` | ready | 331 | 88 | PyO3 | Async and promises (5); Number semantics (7) |
| 0 | `src/aden_tools/tools/snowflake_tool/` | ready | 138 | 87 | PyO3 | String offsets and slicing (4); Dynamic typing (3) |
| 0 | `src/aden_tools/tools/arxiv_tool/` | ready | 172 | 86 | PyO3 | String offsets and slicing (1); Regexes built at runtime (1) |
| 0 | `src/aden_tools/tools/pagerduty_tool/` | ready | 358 | 86 | PyO3 | String offsets and slicing (3); Number semantics (2) |
| 0 | `src/aden_tools/tools/terraform_tool/` | ready | 233 | 86 | PyO3 | String offsets and slicing (2); Dynamic typing (5) |
| 0 | `src/aden_tools/tools/redshift_tool/` | ready | 256 | 85 | PyO3 | String offsets and slicing (2); Dynamic typing (5) |
| 0 | `src/aden_tools/tools/subdomain_enumerator/` | ready | 149 | 85 | PyO3 | Hash iteration order (2); String offsets and slicing (1) |
| 0 | `src/aden_tools/tools/kafka_tool/` | ready | 213 | 84 | PyO3 | String offsets and slicing (3); Dynamic typing (7) |
| 0 | `src/aden_tools/tools/lusha_tool/` | ready | 383 | 84 | PyO3 | String offsets and slicing (2); Dynamic typing (1) |
| 0 | `src/aden_tools/tools/mongodb_tool/` | ready | 289 | 84 | PyO3 | String offsets and slicing (1); Dynamic typing (7) |
| 0 | `src/aden_tools/tools/yahoo_finance_tool/` | ready | 194 | 81 | PyO3 | String offsets and slicing (3); Dynamic typing (4) |
| 0 | `src/aden_tools/tools/quickbooks_tool/` | ready | 354 | 79 | PyO3 | String offsets and slicing (2); Dynamic typing (12) |
| 0 | `src/aden_tools/tools/airtable_tool/` | ready | 404 | 78 | PyO3 | String offsets and slicing (5); Dynamic typing (2) |
| 0 | `src/gcu/browser/hooks/` | ready | 203 | 77 | PyO3 | Hash iteration order (2); Async and promises (9) |
| 0 | `src/aden_tools/tools/port_scanner/` | ready | 238 | 72 | PyO3 | Hash iteration order (8); Async and promises (13) |
| 0 | `src/aden_tools/tools/pdf_read_tool/` | ready | 411 | 70 | PyO3 | Hash iteration order (2); String offsets and slicing (1) |
| 0 | `src/aden_tools/tools/aws_s3_tool/` | ready | 382 | 69 | PyO3 | String offsets and slicing (16); Dynamic typing (9) |
| 0 | `src/aden_tools/tools/image_gen_tool/` | ready | 348 | 64 | PyO3 | String offsets and slicing (2); Hash iteration order (2) |
| 0 | `src/chart_tools/` | ready | 824 | 52 | PyO3 | Async and promises (61); Dynamic typing (4) |
| 0 | `src/aden_tools/tools/web_scrape_tool/` | caution | 368 | 47 | PyO3 | String offsets and slicing (10); Regexes built at runtime (1) |
| 0 | `src/aden_tools/tools/cloudflare_tool/` | caution | 1436 | 45 | PyO3 | String offsets and slicing (4); Dynamic typing (102) |
| 0 | `src/terminal_tools/common/` | caution | 1010 | 42 | PyO3 | String offsets and slicing (4); Regex features the `regex` crate lacks (1) |
| 0 | `src/aden_tools/credentials/` | caution | 6884 | 0 | PyO3 | Hash iteration order (15); Regexes built at runtime (5) |
| 0 | `src/memory_tools/` | caution | 2106 | 0 | PyO3 | String offsets and slicing (25); Hash iteration order (13) |
| 1 | `src/aden_tools/tools/account_info_tool/` | ready | 29 | 97 | PyO3 | Number semantics (1) |
| 1 | `src/aden_tools/tools/prometheus_tool/` | ready | 197 | 97 | PyO3 | Number semantics (5); Exceptions (2) |
| 1 | `src/aden_tools/tools/plaid_tool/` | ready | 317 | 94 | PyO3 | Number semantics (4); Exceptions (1) |
| 1 | `src/aden_tools/tools/csv_tool/` | ready | 266 | 91 | PyO3 | Exceptions (7); Number semantics (1) |
| 1 | `src/aden_tools/tools/redis_tool/` | ready | 287 | 89 | PyO3 | String offsets and slicing (1); Exceptions (11) |
| 1 | `src/aden_tools/tools/web_search_tool/` | ready | 208 | 88 | PyO3 | String offsets and slicing (2); Integer width and overflow (2) |
| 1 | `src/aden_tools/tools/zoho_crm_tool/` | ready | 283 | 88 | PyO3 | String offsets and slicing (2); Number semantics (5) |
| 1 | `src/aden_tools/tools/cloudinary_tool/` | ready | 359 | 87 | PyO3 | String offsets and slicing (1); Dynamic typing (1) |
| 1 | `src/aden_tools/tools/n8n_tool/` | ready | 358 | 87 | PyO3 | Dynamic typing (6); Exceptions (7) |
| 1 | `src/aden_tools/tools/databricks_tool/` | ready | 277 | 86 | PyO3 | String offsets and slicing (3); Number semantics (6) |
| 1 | `src/aden_tools/tools/docker_hub_tool/` | ready | 308 | 86 | PyO3 | String offsets and slicing (3); Number semantics (4) |
| 1 | `src/aden_tools/tools/sap_tool/` | ready | 276 | 86 | PyO3 | String offsets and slicing (1); Dynamic typing (5) |
| 1 | `src/aden_tools/tools/twilio_tool/` | ready | 299 | 86 | PyO3 | String offsets and slicing (2); Dynamic typing (1) |
| 1 | `src/aden_tools/tools/wandb_tool/` | ready | 379 | 86 | PyO3 | Dynamic typing (6); Exceptions (7) |
| 1 | `src/aden_tools/tools/bigquery_tool/` | ready | 308 | 85 | PyO3 | Regexes built at runtime (1); Exceptions (6) |
| 1 | `src/aden_tools/tools/langfuse_tool/` | ready | 435 | 85 | PyO3 | Dynamic typing (6); Exceptions (7) |
| 1 | `src/aden_tools/tools/vercel_tool/` | ready | 280 | 85 | PyO3 | String offsets and slicing (4); Number semantics (5) |
| 1 | `src/aden_tools/tools/exa_search_tool/` | ready | 531 | 84 | PyO3 | Integer width and overflow (1); Exceptions (7) |
| 1 | `src/aden_tools/tools/email_tool/` | ready | 383 | 83 | PyO3 | Dynamic typing (2); Number semantics (24) |
| 1 | `src/aden_tools/tools/youtube_tool/` | ready | 502 | 83 | PyO3 | String offsets and slicing (2); Number semantics (3) |
| 1 | `src/aden_tools/tools/zendesk_tool/` | ready | 358 | 83 | PyO3 | String offsets and slicing (3); Dynamic typing (1) |
| 1 | `src/aden_tools/tools/confluence_tool/` | ready | 383 | 82 | PyO3 | String offsets and slicing (3); Dynamic typing (1) |
| 1 | `src/aden_tools/tools/pinecone_tool/` | ready | 388 | 82 | PyO3 | String offsets and slicing (2); Dynamic typing (2) |
| 1 | `src/aden_tools/tools/discord_tool/` | ready | 366 | 81 | PyO3 | Dynamic typing (12); Integer width and overflow (1) |
| 1 | `src/aden_tools/tools/obsidian_tool/` | ready | 299 | 81 | PyO3 | String offsets and slicing (1); Dynamic typing (17) |
| 1 | `src/aden_tools/tools/razorpay_tool/` | ready | 474 | 81 | PyO3 | Dynamic typing (9); Number semantics (16) |
| 1 | `src/aden_tools/tools/attach_file_tool/` | ready | 244 | 80 | PyO3 | String offsets and slicing (2); Dynamic typing (3) |
| 1 | `src/aden_tools/tools/google_analytics_tool/` | ready | 387 | 80 | PyO3 | Dynamic typing (9); Exceptions (9) |
| 1 | `src/aden_tools/tools/google_search_console_tool/` | ready | 377 | 80 | PyO3 | String offsets and slicing (6); Exceptions (4) |
| 1 | `src/aden_tools/tools/mattermost_tool/` | ready | 383 | 80 | PyO3 | Dynamic typing (19); Integer width and overflow (1) |
| 1 | `src/aden_tools/tools/salesforce_tool/` | ready | 389 | 80 | PyO3 | String offsets and slicing (1); Dynamic typing (11) |
| 1 | `src/aden_tools/tools/supabase_tool/` | ready | 347 | 80 | PyO3 | String offsets and slicing (6); Exceptions (10) |
| 1 | `src/aden_tools/tools/zoom_tool/` | ready | 555 | 80 | PyO3 | Dynamic typing (9); Exceptions (10) |
| 1 | `src/aden_tools/tools/apify_tool/` | ready | 299 | 79 | PyO3 | String offsets and slicing (7); Dynamic typing (1) |
| 1 | `src/aden_tools/tools/asana_tool/` | ready | 409 | 79 | PyO3 | String offsets and slicing (6); Number semantics (7) |
| 1 | `src/aden_tools/tools/calcom_tool/` | ready | 518 | 79 | PyO3 | Dynamic typing (10); Number semantics (19) |
| 1 | `src/aden_tools/tools/jira_tool/` | ready | 442 | 79 | PyO3 | String offsets and slicing (1); Dynamic typing (11) |
| 1 | `src/aden_tools/tools/shopify_tool/` | ready | 597 | 79 | PyO3 | Dynamic typing (10); Exceptions (11) |
| 1 | `src/aden_tools/tools/microsoft_graph_tool/` | ready | 505 | 78 | PyO3 | String offsets and slicing (5); Exceptions (4) |
| 1 | `src/aden_tools/tools/similarweb_tool/` | ready | 466 | 78 | PyO3 | Dynamic typing (29); Number semantics (33) |
| 1 | `src/aden_tools/tools/trello_tool/` | ready | 544 | 78 | PyO3 | Dynamic typing (16); Number semantics (36) |
| 1 | `src/aden_tools/tools/brevo_tool/` | ready | 572 | 77 | PyO3 | Dynamic typing (11); Number semantics (21) |
| 1 | `src/aden_tools/tools/hubspot_tool/` | ready | 581 | 77 | PyO3 | Dynamic typing (17); Exceptions (17) |
| 1 | `src/aden_tools/tools/pushover_tool/` | ready | 323 | 77 | PyO3 | String offsets and slicing (12); Exceptions (7) |
| 1 | `src/aden_tools/tools/serpapi_tool/` | ready | 628 | 77 | PyO3 | Dynamic typing (8); Number semantics (17) |
| 1 | `src/aden_tools/tools/google_maps_tool/` | ready | 587 | 75 | PyO3 | String offsets and slicing (6); Exceptions (6) |
| 1 | `src/aden_tools/tools/news_tool/` | ready | 627 | 75 | PyO3 | Dynamic typing (3); Integer width and overflow (2) |
| 1 | `src/aden_tools/tools/attio_tool/` | ready | 640 | 74 | PyO3 | Dynamic typing (17); Exceptions (22) |
| 1 | `src/aden_tools/tools/gmail_tool/` | ready | 673 | 74 | PyO3 | Dynamic typing (11); Number semantics (22) |
| 1 | `src/aden_tools/tools/greenhouse_tool/` | ready | 441 | 74 | PyO3 | String offsets and slicing (3); Dynamic typing (17) |
| 1 | `src/aden_tools/tools/intercom_tool/` | ready | 630 | 74 | PyO3 | Dynamic typing (17); Number semantics (18) |
| 1 | `src/aden_tools/tools/notion_tool/` | ready | 712 | 74 | PyO3 | String offsets and slicing (1); Dynamic typing (1) |
| 1 | `src/aden_tools/tools/pipedrive_tool/` | ready | 634 | 74 | PyO3 | String offsets and slicing (5); Number semantics (6) |
| 1 | `src/aden_tools/tools/vision_tool/` | ready | 431 | 74 | PyO3 | String offsets and slicing (5); Dynamic typing (9) |
| 1 | `src/aden_tools/tools/reddit_tool/` | ready | 373 | 72 | PyO3 | String offsets and slicing (6); Dynamic typing (14) |
| 1 | `src/aden_tools/tools/google_sheets_tool/` | ready | 543 | 71 | PyO3 | String offsets and slicing (1); Dynamic typing (20) |
| 1 | `src/aden_tools/tools/huggingface_tool/` | ready | 447 | 69 | PyO3 | String offsets and slicing (6); Dynamic typing (23) |
| 1 | `src/aden_tools/tools/postgres_tool/` | ready | 601 | 69 | PyO3 | String offsets and slicing (2); Regexes built at runtime (1) |
| 1 | `src/aden_tools/tools/telegram_tool/` | ready | 724 | 68 | PyO3 | Hash iteration order (1); Dynamic typing (17) |
| 1 | `src/aden_tools/tools/apollo_tool/` | ready | 672 | 67 | PyO3 | String offsets and slicing (3); Dynamic typing (10) |
| 1 | `src/aden_tools/tools/freshdesk_tool/` | ready | 764 | 67 | PyO3 | String offsets and slicing (5); Dynamic typing (2) |
| 1 | `src/aden_tools/tools/gitlab_tool/` | ready | 500 | 67 | PyO3 | String offsets and slicing (8); Dynamic typing (18) |
| 1 | `src/aden_tools/tools/excel_tool/` | ready | 525 | 65 | PyO3 | String offsets and slicing (4); Dynamic typing (2) |
| 1 | `src/aden_tools/tools/google_docs_tool/` | ready | 696 | 65 | PyO3 | Regexes built at runtime (1); Hash iteration order (1) |
| 1 | `src/terminal_tools/jobs/` | ready | 623 | 64 | PyO3 | Hash iteration order (1); Dynamic typing (10) |
| 1 | `src/aden_tools/tools/github_tool/` | ready | 1064 | 62 | PyO3 | Dynamic typing (22); Number semantics (37) |
| 1 | `src/terminal_tools/pty/` | ready | 494 | 59 | PyO3 | String offsets and slicing (5); Regexes built at runtime (3) |
| 1 | `src/aden_tools/tools/calendar_tool/` | ready | 763 | 57 | PyO3 | String offsets and slicing (4); Hash iteration order (1) |
| 1 | `src/aden_tools/tools/linear_tool/` | ready | 1273 | 56 | PyO3 | Dynamic typing (23); Number semantics (59) |
| 1 | `src/terminal_tools/search/` | ready | 522 | 54 | PyO3 | String offsets and slicing (8); Hash iteration order (3) |
| 1 | `src/aden_tools/tools/stripe_tool/` | caution | 2400 | 19 | PyO3 | Dynamic typing (63); Number semantics (155) |
| 1 | `src/aden_tools/tools/slack_tool/` | caution | 2668 | 7 | PyO3 | String offsets and slicing (5); Dynamic typing (53) |
| 1 | `src/gcu/browser/` | caution | 6340 | 0 | PyO3 | Hash iteration order (28); String offsets and slicing (19) |
| 1 | `src/gcu/browser/tools/` | caution | 4777 | 0 | PyO3 | Hash iteration order (21); String offsets and slicing (7) |
| 2 | `src/terminal_tools/` | ready | 457 | 65 | PyO3 | Hash iteration order (2); Async and promises (6) |
| 2 | `src/aden_tools/tools/senders_tool/` | ready | 642 | 59 | PyO3 | Hash iteration order (4); String offsets and slicing (1) |
| 2 | `src/gcu/` | caution | 1191 | 29 | PyO3 | String offsets and slicing (5); Async and promises (47) |
| 2 | `src/gcu/cli_commands/` | caution | 1058 | 23 | PyO3 | String offsets and slicing (4); Hash iteration order (2) |
| 3 | `src/aden_tools/tools/` | ready | 309 | 84 | PyO3 | Hash iteration order (4); Number semantics (3) |
| 3 | `src/aden_tools/` | caution | 1673 | 0 | PyO3 | String offsets and slicing (48); Hash iteration order (8) |
| 4 | `src/gcu/files/` | ready | 17 | 100 | PyO3 | - |

### 3. src/aden_tools/senders (`src/aden_tools/senders`, portable, 0 test files)

| Wave | Unit | Status | Lines | Readiness | Bridge | Main risks |
| ---: | --- | --- | ---: | ---: | --- | --- |
| 0 | `src/aden_tools/senders/threads.py` | ready | 124 | 90 | PyO3 | Dynamic typing (1); Exceptions (2) |
| 0 | `src/aden_tools/senders/registry.py` | ready | 157 | 78 | PyO3 | Dynamic typing (2); Number semantics (9) |
| 1 | `src/aden_tools/senders/__init__.py` | ready | 16 | 98 | PyO3 | - |
| 1 | `src/aden_tools/senders/providers.py` | ready | 294 | 87 | PyO3 | Number semantics (12); Exceptions (2) |
| 1 | `src/aden_tools/senders/rotation.py` | ready | 137 | 85 | PyO3 | Division and modulo (4); Dynamic typing (1) |
| 1 | `src/aden_tools/senders/sendlog.py` | ready | 164 | 81 | PyO3 | String offsets and slicing (4); Exceptions (6) |

## PyPI dependencies

| Package | Units | Rust | Fit | Note |
| --- | ---: | --- | --- | --- |
| `fastmcp` | 116 | ? | unknown |  |
| `framework` | 6 | ? | unknown |  |
| `mcp` | 4 | ? | unknown |  |
| `duckdb` | 2 | ? | unknown |  |
| `google` | 2 | ? | unknown |  |
| `playwright` | 2 | ? | unknown |  |
| `arxiv` | 1 | ? | unknown |  |
| `dns` | 1 | ? | unknown |  |
| `dotenv` | 1 | ? | unknown |  |
| `duckduckgo-search` | 1 | ? | unknown |  |
| `openpyxl` | 1 | ? | unknown |  |
| `pdfplumber` | 1 | ? | unknown |  |
| `playwright-stealth` | 1 | ? | unknown |  |
| `resend` | 1 | ? | unknown |  |
| `stripe` | 1 | ? | unknown |  |
| `yfinance` | 1 | ? | unknown |  |
| `youtube-transcript-api` | 1 | ? | unknown |  |
| `pydantic` | 3 | serde, garde | partial | Validation errors will differ. |
| `pil` | 2 | image | partial |  |
| `bs4` | 1 | quick-xml, scraper | partial |  |
| `pandas` | 1 | polars | partial | Different API; port by behavior, not by call. |
| `psycopg2` | 1 | sqlx | partial | ORM layers port by hand. |
| `httpx` | 86 | reqwest | good |  |
| `rich` | 6 | owo-colors, anstream | good |  |
| `redis` | 1 | redis | good |  |
| `requests` | 1 | reqwest | good |  |
| `websockets` | 1 | tokio-tungstenite | good |  |

## Risk guide

- **String offsets and slicing** (High): Rust slices strings at UTF-8 byte offsets that fall on character boundaries. Convert offsets from the source's indexing units as needed and test with non-ASCII text.
- **Regex features the `regex` crate lacks** (High): Lookaround, backreferences and the `y` flag are not in the `regex` crate. Use `fancy-regex` for those patterns, or rewrite them, and test them on non-ASCII text: `\w`, `\b` and case-insensitive matching differ between engines even where a pattern compiles. JS `/i` without `u` never matches a non-ASCII letter to an ASCII one, Rust `(?i)` does (`ſ` matches `s`, the Kelvin sign `K` matches `k`): write `(?i-u)` or compare with `eq_ignore_ascii_case`.
- **Regexes built at runtime** (High): Patterns come from data or config in JS syntax. Rust regex syntax differs, so user-visible behavior can change. Pin it with tests on real patterns.
- **Dynamic typing** (Medium): Values whose shape is checked at runtime need an explicit Rust enum or `serde_json::Value`.
- **Exceptions** (Low): Represent source exceptions with `Result`. Preserve the original exception type and message when errors cross the bridge.
- **Async and promises** (Medium): Promises become futures. Bridge with napi-rs `async fn` or `wasm-bindgen-futures`, or keep the async shell in JS and port the sync core.
- **Generators** (Medium): Lazy generators become iterators, or return a collected Vec across the bridge.
- **Class inheritance** (Medium): Class hierarchies become traits plus composition; `instanceof` checks become enums.
- **Number semantics** (Low): JS numbers are f64; bitwise ops truncate to i32; parseInt is lenient. Pick Rust integer types deliberately. Printing differs: `${n}` gives `1e+21`, `1e-7` and `0` for -0 where Rust's `{}` does not, so use `js::number_to_string`. `Math.round` rounds halves up (-2.5 gives -2), Rust's `round` away from zero: use `js::math_round`. `toFixed` rounds exact halves up ((2.5).toFixed(0) is "3"), Rust's `{:.0}` to even.
- **Integer width and overflow** (Medium): Python ints never overflow; C, Go and Java ints wrap or are undefined on overflow. Pick i64, i128 or a bignum crate deliberately, and use wrapping_* where the source wraps.
- **Division and modulo** (Medium): Python `//` and `%` floor toward negative infinity; Rust `/` and `%` truncate: use `div_euclid`/`rem_euclid` or explicit floor math. C division by zero is undefined.
- **Hash iteration order** (High): Set and map iteration order comes from the source language's hash function. A port cannot reproduce it: sort before output, or make the order part of the contract.
- **Concurrency** (Medium): Threads, goroutines and locks need a design in Rust (channels, Send/Sync), not a line-by-line translation; keep concurrency in the caller where possible.
- **Clock and random numbers** (Low): Results that depend on the time or on random numbers differ on every run, so a plain recording cannot pin them down. Record with `record --pin-clock` (TS/JS with the napi bridge, Python): `Date.now()`, `new Date()` and `Math.random` (`time.time`, `datetime.now` and `random`) then return fixed values during record, diff and gate, and the port reads the same ones from `src/port/pinned.rs` (`now_ms()`, `random()`, a documented mulberry32). Or pass the time and the seed in as parameters.

## Whole app

Shape: **cli**.

| Entry point | Kind | Found from |
| --- | --- | --- |
| hive-browser: `gcu.cli:main` | cli | pyproject.toml scripts |
| `chart_tools_server.py` | cli | `if __name__ == "__main__"` at chart_tools_server.py:15 |
| `files_server.py` | cli | `if __name__ == "__main__"` at files_server.py:97 |
| `manual_click_debug.py` | cli | `if __name__ == "__main__"` at manual_click_debug.py:148 |
| `mcp_server.py` | cli | `if __name__ == "__main__"` at mcp_server.py:125 |
| `memory_tools_server.py` | cli | `if __name__ == "__main__"` at memory_tools_server.py:14 |
| `src/chart_tools/server.py` | cli | `if __name__ == "__main__"` at src/chart_tools/server.py:147 |
| `src/gcu/bridge_host.py` | cli | `if __name__ == "__main__"` at src/gcu/bridge_host.py:480 |
| `src/gcu/cli.py` | cli | `if __name__ == "__main__"` at src/gcu/cli.py:383 |
| `src/gcu/server.py` | cli | `if __name__ == "__main__"` at src/gcu/server.py:352 |
| `src/memory_tools/server.py` | cli | `if __name__ == "__main__"` at src/memory_tools/server.py:69 |
| `src/terminal_tools/server.py` | cli | `if __name__ == "__main__"` at src/terminal_tools/server.py:174 |
| `terminal_tools_server.py` | cli | `if __name__ == "__main__"` at terminal_tools_server.py:19 |

### Every dependency

| Dependency | Declared | Used by | Rust | Fit | Note |
| --- | --- | --- | --- | --- | --- |
| `fastmcp` | yes | 116 | ? | unknown |  |
| `framework` | no | 6 | ? | unknown |  |
| `mcp` | no | 4 | ? | unknown |  |
| `duckdb` | no | 2 | ? | unknown |  |
| `google` | no | 2 | ? | unknown |  |
| `playwright` | yes | 2 | ? | unknown |  |
| `arxiv` | yes | 1 | ? | unknown |  |
| `dns` | no | 1 | ? | unknown |  |
| `dotenv` | no | 1 | ? | unknown |  |
| `duckduckgo-search` | no | 1 | ? | unknown |  |
| `openpyxl` | no | 1 | ? | unknown |  |
| `pdfplumber` | yes | 1 | ? | unknown |  |
| `playwright-stealth` | yes | 1 | ? | unknown |  |
| `resend` | yes | 1 | ? | unknown |  |
| `stripe` | yes | 1 | ? | unknown |  |
| `yfinance` | no | 1 | ? | unknown |  |
| `youtube-transcript-api` | no | 1 | ? | unknown |  |
| `aden-hive` | yes | 0 | ? | unknown |  |
| `asana` | yes | 0 | ? | unknown |  |
| `diff-match-patch` | yes | 0 | ? | unknown |  |
| `dnspython` | yes | 0 | ? | unknown |  |
| `fpdf2` | yes | 0 | ? | unknown |  |
| `google-analytics-data` | yes | 0 | ? | unknown |  |
| `jsonpath-ng` | yes | 0 | ? | unknown |  |
| `litellm` | yes | 0 | ? | unknown |  |
| `psycopg2-binary` | yes | 0 | ? | unknown |  |
| `pypdf` | yes | 0 | ? | unknown |  |
| `pypdfium2` | yes | 0 | ? | unknown |  |
| `pytesseract` | yes | 0 | ? | unknown |  |
| `python-dotenv` | yes | 0 | ? | unknown |  |
| `reportlab` | yes | 0 | ? | unknown |  |
| `pydantic` | yes | 3 | serde, garde | partial | Validation errors will differ. |
| `pillow` (also `pil`) | yes | 2 | image | partial |  |
| `beautifulsoup4` (also `bs4`) | yes | 1 | quick-xml, scraper | partial |  |
| `pandas` | yes | 1 | polars | partial | Different API; port by behavior, not by call. |
| `psycopg2` | no | 1 | sqlx | partial | ORM layers port by hand. |
| `httpx` (also `requests`) | yes | 87 | reqwest | good |  |
| `rich` | no | 6 | owo-colors, anstream | good |  |
| `redis` | no | 1 | redis | good |  |
| `websockets` | yes | 1 | tokio-tungstenite | good |  |

### Pieces, in port order

- wave 0: `src/aden_tools/credentials/` (6884 lines)
- wave 0: `src/aden_tools/senders/registry.py` (157 lines)
- wave 0: `src/aden_tools/senders/threads.py` (124 lines)
- wave 0: `src/aden_tools/tools/airtable_tool/` (404 lines)
- wave 0: `src/aden_tools/tools/arxiv_tool/` (172 lines)
- wave 0: `src/aden_tools/tools/aws_s3_tool/` (382 lines)
- wave 0: `src/aden_tools/tools/azure_sql_tool/` (181 lines)
- wave 0: `src/aden_tools/tools/calendly_tool/` (339 lines)
- wave 0: `src/aden_tools/tools/cloudflare_tool/` (1436 lines)
- wave 0: `src/aden_tools/tools/dns_security_scanner/` (209 lines)
- wave 0: `src/aden_tools/tools/duckduckgo_tool/` (154 lines)
- wave 0: `src/aden_tools/tools/file_system_toolkits/` (41 lines)
- wave 0: `src/aden_tools/tools/http_headers_scanner/` (143 lines)
- wave 0: `src/aden_tools/tools/image_gen_tool/` (348 lines)
- wave 0: `src/aden_tools/tools/kafka_tool/` (213 lines)
- wave 0: `src/aden_tools/tools/lusha_tool/` (383 lines)
- wave 0: `src/aden_tools/tools/mongodb_tool/` (289 lines)
- wave 0: `src/aden_tools/tools/openmeteo_tool/` (87 lines)
- wave 0: `src/aden_tools/tools/pagerduty_tool/` (358 lines)
- wave 0: `src/aden_tools/tools/pdf_read_tool/` (411 lines)
- wave 0: `src/aden_tools/tools/port_scanner/` (238 lines)
- wave 0: `src/aden_tools/tools/powerbi_tool/` (208 lines)
- wave 0: `src/aden_tools/tools/quickbooks_tool/` (354 lines)
- wave 0: `src/aden_tools/tools/redshift_tool/` (256 lines)
- wave 0: `src/aden_tools/tools/risk_scorer/` (231 lines)
- wave 0: `src/aden_tools/tools/snowflake_tool/` (138 lines)
- wave 0: `src/aden_tools/tools/ssl_tls_scanner/` (192 lines)
- wave 0: `src/aden_tools/tools/subdomain_enumerator/` (149 lines)
- wave 0: `src/aden_tools/tools/tech_stack_detector/` (331 lines)
- wave 0: `src/aden_tools/tools/terraform_tool/` (233 lines)
- wave 0: `src/aden_tools/tools/time_tool/` (46 lines)
- wave 0: `src/aden_tools/tools/tines_tool/` (212 lines)
- wave 0: `src/aden_tools/tools/twitter_tool/` (305 lines)
- wave 0: `src/aden_tools/tools/web_scrape_tool/` (368 lines)
- wave 0: `src/aden_tools/tools/wikipedia_tool/` (66 lines)
- wave 0: `src/aden_tools/tools/yahoo_finance_tool/` (194 lines)
- wave 0: `src/aden_tools/tools/youtube_transcript_tool/` (96 lines)
- wave 0: `src/aden_tools/utils/` (153 lines)
- wave 0: `src/chart_tools/` (824 lines)
- wave 0: `src/gcu/browser/hooks/` (203 lines)
- wave 0: `src/memory_tools/` (2106 lines)
- wave 0: `src/terminal_tools/common/` (1010 lines)
- wave 1: `chart_tools_server.py` (11 lines)
- wave 1: `memory_tools_server.py` (10 lines)
- wave 1: `src/aden_tools/senders/__init__.py` (16 lines)
- wave 1: `src/aden_tools/senders/providers.py` (294 lines)
- wave 1: `src/aden_tools/senders/rotation.py` (137 lines)
- wave 1: `src/aden_tools/senders/sendlog.py` (164 lines)
- wave 1: `src/aden_tools/tools/account_info_tool/` (29 lines)
- wave 1: `src/aden_tools/tools/apify_tool/` (299 lines)
- wave 1: `src/aden_tools/tools/apollo_tool/` (672 lines)
- wave 1: `src/aden_tools/tools/asana_tool/` (409 lines)
- wave 1: `src/aden_tools/tools/attach_file_tool/` (244 lines)
- wave 1: `src/aden_tools/tools/attio_tool/` (640 lines)
- wave 1: `src/aden_tools/tools/bigquery_tool/` (308 lines)
- wave 1: `src/aden_tools/tools/brevo_tool/` (572 lines)
- wave 1: `src/aden_tools/tools/calcom_tool/` (518 lines)
- wave 1: `src/aden_tools/tools/calendar_tool/` (763 lines)
- wave 1: `src/aden_tools/tools/cloudinary_tool/` (359 lines)
- wave 1: `src/aden_tools/tools/confluence_tool/` (383 lines)
- wave 1: `src/aden_tools/tools/csv_tool/` (266 lines)
- wave 1: `src/aden_tools/tools/databricks_tool/` (277 lines)
- wave 1: `src/aden_tools/tools/discord_tool/` (366 lines)
- wave 1: `src/aden_tools/tools/docker_hub_tool/` (308 lines)
- wave 1: `src/aden_tools/tools/email_tool/` (383 lines)
- wave 1: `src/aden_tools/tools/exa_search_tool/` (531 lines)
- wave 1: `src/aden_tools/tools/excel_tool/` (525 lines)
- wave 1: `src/aden_tools/tools/freshdesk_tool/` (764 lines)
- wave 1: `src/aden_tools/tools/github_tool/` (1064 lines)
- wave 1: `src/aden_tools/tools/gitlab_tool/` (500 lines)
- wave 1: `src/aden_tools/tools/gmail_tool/` (673 lines)
- wave 1: `src/aden_tools/tools/google_analytics_tool/` (387 lines)
- wave 1: `src/aden_tools/tools/google_docs_tool/` (696 lines)
- wave 1: `src/aden_tools/tools/google_maps_tool/` (587 lines)
- wave 1: `src/aden_tools/tools/google_search_console_tool/` (377 lines)
- wave 1: `src/aden_tools/tools/google_sheets_tool/` (543 lines)
- wave 1: `src/aden_tools/tools/greenhouse_tool/` (441 lines)
- wave 1: `src/aden_tools/tools/hubspot_tool/` (581 lines)
- wave 1: `src/aden_tools/tools/huggingface_tool/` (447 lines)
- wave 1: `src/aden_tools/tools/intercom_tool/` (630 lines)
- wave 1: `src/aden_tools/tools/jira_tool/` (442 lines)
- wave 1: `src/aden_tools/tools/langfuse_tool/` (435 lines)
- wave 1: `src/aden_tools/tools/linear_tool/` (1273 lines)
- wave 1: `src/aden_tools/tools/mattermost_tool/` (383 lines)
- wave 1: `src/aden_tools/tools/microsoft_graph_tool/` (505 lines)
- wave 1: `src/aden_tools/tools/n8n_tool/` (358 lines)
- wave 1: `src/aden_tools/tools/news_tool/` (627 lines)
- wave 1: `src/aden_tools/tools/notion_tool/` (712 lines)
- wave 1: `src/aden_tools/tools/obsidian_tool/` (299 lines)
- wave 1: `src/aden_tools/tools/pinecone_tool/` (388 lines)
- wave 1: `src/aden_tools/tools/pipedrive_tool/` (634 lines)
- wave 1: `src/aden_tools/tools/plaid_tool/` (317 lines)
- wave 1: `src/aden_tools/tools/postgres_tool/` (601 lines)
- wave 1: `src/aden_tools/tools/prometheus_tool/` (197 lines)
- wave 1: `src/aden_tools/tools/pushover_tool/` (323 lines)
- wave 1: `src/aden_tools/tools/razorpay_tool/` (474 lines)
- wave 1: `src/aden_tools/tools/reddit_tool/` (373 lines)
- wave 1: `src/aden_tools/tools/redis_tool/` (287 lines)
- wave 1: `src/aden_tools/tools/salesforce_tool/` (389 lines)
- wave 1: `src/aden_tools/tools/sap_tool/` (276 lines)
- wave 1: `src/aden_tools/tools/serpapi_tool/` (628 lines)
- wave 1: `src/aden_tools/tools/shopify_tool/` (597 lines)
- wave 1: `src/aden_tools/tools/similarweb_tool/` (466 lines)
- wave 1: `src/aden_tools/tools/slack_tool/` (2668 lines)
- wave 1: `src/aden_tools/tools/stripe_tool/` (2400 lines)
- wave 1: `src/aden_tools/tools/supabase_tool/` (347 lines)
- wave 1: `src/aden_tools/tools/telegram_tool/` (724 lines)
- wave 1: `src/aden_tools/tools/trello_tool/` (544 lines)
- wave 1: `src/aden_tools/tools/twilio_tool/` (299 lines)
- wave 1: `src/aden_tools/tools/vercel_tool/` (280 lines)
- wave 1: `src/aden_tools/tools/vision_tool/` (431 lines)
- wave 1: `src/aden_tools/tools/wandb_tool/` (379 lines)
- wave 1: `src/aden_tools/tools/web_search_tool/` (208 lines)
- wave 1: `src/aden_tools/tools/youtube_tool/` (502 lines)
- wave 1: `src/aden_tools/tools/zendesk_tool/` (358 lines)
- wave 1: `src/aden_tools/tools/zoho_crm_tool/` (283 lines)
- wave 1: `src/aden_tools/tools/zoom_tool/` (555 lines)
- wave 1: `src/gcu/browser/`, `src/gcu/browser/tools/`, tangled: one piece (11117 lines)
- wave 1: `src/terminal_tools/jobs/` (623 lines)
- wave 1: `src/terminal_tools/pty/` (494 lines)
- wave 1: `src/terminal_tools/search/` (522 lines)
- wave 2: `manual_click_debug.py` (110 lines)
- wave 2: `src/aden_tools/tools/senders_tool/` (642 lines)
- wave 2: `src/gcu/`, `src/gcu/cli_commands/`, tangled: one piece (2249 lines)
- wave 2: `src/terminal_tools/` (457 lines)
- wave 3: `src/aden_tools/`, `src/aden_tools/tools/`, tangled: one piece (1982 lines)
- wave 3: `terminal_tools_server.py` (14 lines)
- wave 4: `files_server.py` (68 lines)
- wave 4: `mcp_server.py` (85 lines)
- wave 4: `src/gcu/files/` (17 lines)

### Decisions for the user

**D1** (shape): The app is a cli, entered through hive-browser (gcu.cli:main), chart_tools_server.py, files_server.py, manual_click_debug.py, mcp_server.py, memory_tools_server.py, src/chart_tools/server.py, src/gcu/bridge_host.py, src/gcu/cli.py, src/gcu/server.py, src/memory_tools/server.py, src/terminal_tools/server.py, terminal_tools_server.py. Port every entry point, in that shape?

> Yes: a clap front door (`app front-door`) takes every command over first

**D2** (dependency fastmcp): Which crate replaces fastmcp (used by 116 units)?

> Research it against primary sources into rust/research/fastmcp.md before porting what uses it

**D3** (dependency framework): Which crate replaces framework (used by 6 units)?

> Research it against primary sources into rust/research/framework.md before porting what uses it

**D4** (dependency mcp): Which crate replaces mcp (used by 4 units)?

> Research it against primary sources into rust/research/mcp.md before porting what uses it

**D5** (dependency duckdb): Which crate replaces duckdb (used by 2 units)?

> Research it against primary sources into rust/research/duckdb.md before porting what uses it

**D6** (dependency google): Which crate replaces google (used by 2 units)?

> Research it against primary sources into rust/research/google.md before porting what uses it

**D7** (dependency playwright): Which crate replaces playwright (used by 2 units)?

> Research it against primary sources into rust/research/playwright.md before porting what uses it

**D8** (dependency arxiv): Which crate replaces arxiv (used by 1 unit)?

> Research it against primary sources into rust/research/arxiv.md before porting what uses it

**D9** (dependency dns): Which crate replaces dns (used by 1 unit)?

> Research it against primary sources into rust/research/dns.md before porting what uses it

**D10** (dependency dotenv): Which crate replaces dotenv (used by 1 unit)?

> Research it against primary sources into rust/research/dotenv.md before porting what uses it

**D11** (dependency duckduckgo-search): Which crate replaces duckduckgo-search (used by 1 unit)?

> Research it against primary sources into rust/research/duckduckgo-search.md before porting what uses it

**D12** (dependency openpyxl): Which crate replaces openpyxl (used by 1 unit)?

> Research it against primary sources into rust/research/openpyxl.md before porting what uses it

**D13** (dependency pdfplumber): Which crate replaces pdfplumber (used by 1 unit)?

> Research it against primary sources into rust/research/pdfplumber.md before porting what uses it

**D14** (dependency playwright-stealth): Which crate replaces playwright-stealth (used by 1 unit)?

> Research it against primary sources into rust/research/playwright-stealth.md before porting what uses it

**D15** (dependency resend): Which crate replaces resend (used by 1 unit)?

> Research it against primary sources into rust/research/resend.md before porting what uses it

**D16** (dependency stripe): Which crate replaces stripe (used by 1 unit)?

> Research it against primary sources into rust/research/stripe.md before porting what uses it

**D17** (dependency yfinance): Which crate replaces yfinance (used by 1 unit)?

> Research it against primary sources into rust/research/yfinance.md before porting what uses it

**D18** (dependency youtube-transcript-api): Which crate replaces youtube-transcript-api (used by 1 unit)?

> Research it against primary sources into rust/research/youtube-transcript-api.md before porting what uses it

**D19** (dependency aden-hive): Which crate replaces aden-hive (declared, no unit imports it)?

> Research it against primary sources into rust/research/aden-hive.md before porting what uses it

**D20** (dependency asana): Which crate replaces asana (declared, no unit imports it)?

> Research it against primary sources into rust/research/asana.md before porting what uses it

**D21** (dependency diff-match-patch): Which crate replaces diff-match-patch (declared, no unit imports it)?

> Research it against primary sources into rust/research/diff-match-patch.md before porting what uses it

**D22** (dependency dnspython): Which crate replaces dnspython (declared, no unit imports it)?

> Research it against primary sources into rust/research/dnspython.md before porting what uses it

**D23** (dependency fpdf2): Which crate replaces fpdf2 (declared, no unit imports it)?

> Research it against primary sources into rust/research/fpdf2.md before porting what uses it

**D24** (dependency google-analytics-data): Which crate replaces google-analytics-data (declared, no unit imports it)?

> Research it against primary sources into rust/research/google-analytics-data.md before porting what uses it

**D25** (dependency jsonpath-ng): Which crate replaces jsonpath-ng (declared, no unit imports it)?

> Research it against primary sources into rust/research/jsonpath-ng.md before porting what uses it

**D26** (dependency litellm): Which crate replaces litellm (declared, no unit imports it)?

> Research it against primary sources into rust/research/litellm.md before porting what uses it

**D27** (dependency psycopg2-binary): Which crate replaces psycopg2-binary (declared, no unit imports it)?

> Research it against primary sources into rust/research/psycopg2-binary.md before porting what uses it

**D28** (dependency pypdf): Which crate replaces pypdf (declared, no unit imports it)?

> Research it against primary sources into rust/research/pypdf.md before porting what uses it

**D29** (dependency pypdfium2): Which crate replaces pypdfium2 (declared, no unit imports it)?

> Research it against primary sources into rust/research/pypdfium2.md before porting what uses it

**D30** (dependency pytesseract): Which crate replaces pytesseract (declared, no unit imports it)?

> Research it against primary sources into rust/research/pytesseract.md before porting what uses it

**D31** (dependency python-dotenv): Which crate replaces python-dotenv (declared, no unit imports it)?

> Research it against primary sources into rust/research/python-dotenv.md before porting what uses it

**D32** (dependency reportlab): Which crate replaces reportlab (declared, no unit imports it)?

> Research it against primary sources into rust/research/reportlab.md before porting what uses it

**D33** (dependency pydantic): pydantic maps to serde, garde only in part (used by 3 units; Validation errors will differ). Use it?

> Use serde, garde, and record cases for the behavior it does not cover

**D34** (dependency pillow): pillow maps to image only in part (used by 2 units). Use it?

> Use image, and record cases for the behavior it does not cover

**D35** (dependency beautifulsoup4): beautifulsoup4 maps to quick-xml, scraper only in part (used by 1 unit). Use it?

> Use quick-xml, scraper, and record cases for the behavior it does not cover

**D36** (dependency pandas): pandas maps to polars only in part (used by 1 unit; Different API; port by behavior, not by call). Use it?

> Use polars, and record cases for the behavior it does not cover

**D37** (dependency psycopg2): psycopg2 maps to sqlx only in part (used by 1 unit; ORM layers port by hand). Use it?

> Use sqlx, and record cases for the behavior it does not cover

**D38** (tangled units): src/gcu/browser/, src/gcu/browser/tools/ import each other (11117 lines). Port them as one piece?

> Yes: one piece in wave 1, no glue between its parts

**D39** (tangled units): src/gcu/, src/gcu/cli_commands/ import each other (2249 lines). Port them as one piece?

> Yes: one piece in wave 2, no glue between its parts

**D40** (tangled units): src/aden_tools/, src/aden_tools/tools/ import each other (1982 lines). Port them as one piece?

> Yes: one piece in wave 3, no glue between its parts

