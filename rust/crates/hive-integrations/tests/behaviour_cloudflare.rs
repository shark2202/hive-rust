//! Behaviour parity for the Cloudflare module (TOOL-05).
//!
//! Every test drives the ported tools through `MockHttpClient`; no test touches
//! the public network (R-020). The shared table covers the 46 single-request
//! actions with their real method, URL, query ordering, headers, timeout,
//! request body and complete returned JSON; dedicated tests cover the
//! multi-request actions (`list_zone_certificates`, `check_domain_dns_health`,
//! the five setting bundles and `list_advanced_services`) plus the
//! `create_firewall_rule` entrypoint fallback. Error cases cover the credential
//! guard for all 54 actions, the status dictionary (401/403/404/429/204),
//! `HTTP <status>` mapping, `success:false`, invalid JSON, transport failures
//! with token redaction, zone/domain validation and missing arguments.

use std::sync::Arc;
use std::time::Duration;

use serde_json::{Map, Value, json};

use hive_integrations::RegisteredTool;
use hive_integrations::catalog::ToolContext;
use hive_integrations::credentials::EnvCredentials;
use hive_integrations::http::{HttpMethod, MockHttpClient};
use hive_integrations::tools::cloudflare;

const API: &str = "https://api.cloudflare.com/client/v4";
const TOKEN: &str = "cf-fake-test-token";
const ZONE: &str = "023e105f4ecef8ad9ca31a8372d0c353";
const ACCOUNT: &str = "acc-0123456789";
const RECORD: &str = "372e67954025e0ba6aaa6d586b9e0b59";

fn tool(name: &str) -> RegisteredTool {
    cloudflare::tools()
        .into_iter()
        .find(|registered| registered.definition.name == name)
        .unwrap_or_else(|| panic!("missing tool {name}"))
}

fn context(mock: Arc<MockHttpClient>, token: &str) -> ToolContext {
    let credentials =
        EnvCredentials::for_testing(&[("cloudflare", token), ("cloudflare_api_token", token)]);
    ToolContext::new(mock, Arc::new(credentials))
}

/// Token-less context. Empty overrides keep these tests hermetic even when
/// `CLOUDFLARE_API_TOKEN` is present in the process environment.
fn no_token_context(mock: Arc<MockHttpClient>) -> ToolContext {
    context(mock, "")
}

fn args(pairs: &[(&str, Value)]) -> Map<String, Value> {
    pairs
        .iter()
        .map(|(name, value)| ((*name).to_string(), value.clone()))
        .collect()
}

fn url(path: &str) -> String {
    format!("{API}{path}")
}

fn q(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    pairs
        .iter()
        .map(|(name, value)| ((*name).to_string(), (*value).to_string()))
        .collect()
}

fn expected_headers() -> Vec<(String, String)> {
    vec![
        ("Authorization".to_string(), format!("Bearer {TOKEN}")),
        ("Content-Type".to_string(), "application/json".to_string()),
    ]
}

fn auth_error() -> Value {
    json!({
        "error": "CLOUDFLARE_API_TOKEN is required",
        "help": "Set CLOUDFLARE_API_TOKEN env var or configure credential store",
    })
}

fn envelope(result: Value) -> Value {
    json!({"success": true, "result": result})
}

fn full_envelope(result: Value, info: Value) -> Value {
    json!({"success": true, "result": result, "result_info": info})
}

fn zone_arg() -> (&'static str, Value) {
    ("zone_id", json!(ZONE))
}

/// One success case for one action.
struct Case {
    name: &'static str,
    method: HttpMethod,
    url: String,
    args: Vec<(&'static str, Value)>,
    query: Vec<(&'static str, &'static str)>,
    body: Option<Value>,
    response: Value,
    expected: Value,
}

#[allow(clippy::too_many_arguments)]
fn case(
    name: &'static str,
    method: HttpMethod,
    path: String,
    args: Vec<(&'static str, Value)>,
    query: Vec<(&'static str, &'static str)>,
    body: Option<Value>,
    response: Value,
    expected: Value,
) -> Case {
    Case {
        name,
        method,
        url: url(&path),
        args,
        query,
        body,
        response,
        expected,
    }
}

fn dns_record() -> Value {
    json!({
        "id": RECORD,
        "type": "A",
        "name": "www.example.com",
        "content": "192.0.2.1",
        "ttl": 300,
        "proxied": true,
        "priority": 10,
        "created_on": "2026-01-01T00:00:00Z",
        "modified_on": "2026-01-02T00:00:00Z",
    })
}

fn cases() -> Vec<Case> {
    vec![
        case(
            "cloudflare_list_zones",
            HttpMethod::Get,
            "/zones".to_string(),
            vec![
                ("page", json!(2)),
                ("per_page", json!(200)),
                ("name", json!("  Example.COM  ")),
            ],
            vec![("page", "2"), ("per_page", "100"), ("name", "Example.COM")],
            None,
            full_envelope(
                json!([
                    {
                        "id": "zone-1",
                        "name": "example.com",
                        "status": "active",
                        "name_servers": ["ns1.example.com"],
                        "plan": {"name": "pro"},
                    },
                    {"id": "zone-2"},
                ]),
                json!({"total_count": 7}),
            ),
            json!({
                "zones": [
                    {
                        "id": "zone-1",
                        "name": "example.com",
                        "status": "active",
                        "name_servers": ["ns1.example.com"],
                        "plan": "pro",
                    },
                    {
                        "id": "zone-2",
                        "name": null,
                        "status": null,
                        "name_servers": [],
                        "plan": null,
                    },
                ],
                "page": 2,
                "per_page": 100,
                "total": 7,
            }),
        ),
        case(
            "cloudflare_get_zone",
            HttpMethod::Get,
            format!("/zones/{ZONE}"),
            vec![zone_arg()],
            vec![],
            None,
            envelope(json!({
                "id": ZONE,
                "name": "example.com",
                "status": "active",
                "name_servers": ["ns1.example.com", "ns2.example.com"],
                "created_on": "2026-01-01T00:00:00Z",
                "modified_on": "2026-02-01T00:00:00Z",
                "plan": {"name": "business"},
                "type": "full",
                "extra": "ignored",
            })),
            json!({
                "id": ZONE,
                "name": "example.com",
                "status": "active",
                "name_servers": ["ns1.example.com", "ns2.example.com"],
                "created_on": "2026-01-01T00:00:00Z",
                "modified_on": "2026-02-01T00:00:00Z",
                "plan": "business",
                "type": "full",
            }),
        ),
        case(
            "cloudflare_get_zone_settings",
            HttpMethod::Get,
            format!("/zones/{ZONE}/settings"),
            vec![zone_arg()],
            vec![],
            None,
            envelope(json!([{"id": "ssl", "value": "full"}])),
            json!({"settings": [{"id": "ssl", "value": "full"}]}),
        ),
        case(
            "cloudflare_list_zone_custom_pages",
            HttpMethod::Get,
            format!("/zones/{ZONE}/custom_pages"),
            vec![zone_arg()],
            vec![],
            None,
            envelope(json!([{"id": "page-1", "url": "https://example.com/404"}])),
            json!({"custom_pages": [{"id": "page-1", "url": "https://example.com/404"}]}),
        ),
        case(
            "cloudflare_get_ssl_verification",
            HttpMethod::Get,
            format!("/zones/{ZONE}/ssl/verification"),
            vec![zone_arg()],
            vec![],
            None,
            envelope(json!([{"id": "ver-1", "status": "pending"}])),
            json!({"ssl_verification": [{"id": "ver-1", "status": "pending"}]}),
        ),
        case(
            "cloudflare_list_zone_subscriptions",
            HttpMethod::Get,
            format!("/zones/{ZONE}/subscriptions"),
            vec![zone_arg()],
            vec![],
            None,
            envelope(json!([{"id": "sub-1", "rate_plan": {"id": "pro"}}])),
            json!({"subscriptions": [{"id": "sub-1", "rate_plan": {"id": "pro"}}]}),
        ),
        case(
            "cloudflare_get_dnssec_status",
            HttpMethod::Get,
            format!("/zones/{ZONE}/dnssec"),
            vec![zone_arg()],
            vec![],
            None,
            envelope(json!({"status": "active", "ds": "2371"})),
            json!({"dnssec": {"status": "active", "ds": "2371"}}),
        ),
        case(
            "cloudflare_update_zone_setting",
            HttpMethod::Patch,
            format!("/zones/{ZONE}/settings/ipv6"),
            vec![
                zone_arg(),
                ("setting_id", json!("ipv6")),
                ("value", json!({"enabled": true})),
            ],
            vec![],
            Some(json!({"value": {"enabled": true}})),
            envelope(json!({"id": "ipv6", "value": {"enabled": true}})),
            json!({"updated_setting": {"id": "ipv6", "value": {"enabled": true}}}),
        ),
        case(
            "cloudflare_list_dns_records",
            HttpMethod::Get,
            format!("/zones/{ZONE}/dns_records"),
            vec![
                zone_arg(),
                ("name", json!(" www.Example.COM ")),
                ("type", json!("a")),
                ("page", json!(0)),
                ("per_page", json!(500)),
            ],
            vec![
                ("page", "1"),
                ("per_page", "100"),
                ("name", "www.Example.COM"),
                ("type", "A"),
            ],
            None,
            full_envelope(
                json!([
                    dns_record(),
                    {"id": "record-2"},
                ]),
                json!({"total_count": 2}),
            ),
            json!({
                "records": [
                    {
                        "id": RECORD,
                        "type": "A",
                        "name": "www.example.com",
                        "content": "192.0.2.1",
                        "ttl": 300,
                        "proxied": true,
                        "priority": 10,
                    },
                    {
                        "id": "record-2",
                        "type": null,
                        "name": null,
                        "content": null,
                        "ttl": null,
                        "proxied": null,
                        "priority": null,
                    },
                ],
                "zone_id": ZONE,
                "page": 1,
                "per_page": 100,
                "total": 2,
            }),
        ),
        case(
            "cloudflare_get_dns_record",
            HttpMethod::Get,
            format!("/zones/{ZONE}/dns_records/{RECORD}"),
            vec![zone_arg(), ("record_id", json!(RECORD))],
            vec![],
            None,
            envelope(dns_record()),
            json!({
                "id": RECORD,
                "type": "A",
                "name": "www.example.com",
                "content": "192.0.2.1",
                "ttl": 300,
                "proxied": true,
                "priority": 10,
                "created_on": "2026-01-01T00:00:00Z",
                "modified_on": "2026-01-02T00:00:00Z",
            }),
        ),
        case(
            "cloudflare_list_dns_record_scan",
            HttpMethod::Post,
            format!("/zones/{ZONE}/dns_records/scan"),
            vec![zone_arg()],
            vec![],
            None,
            envelope(json!({"records": ["A", "MX"]})),
            json!({"scan_result": {"records": ["A", "MX"]}}),
        ),
        case(
            "cloudflare_get_dns_settings",
            HttpMethod::Get,
            format!("/zones/{ZONE}/dns_settings"),
            vec![zone_arg()],
            vec![],
            None,
            envelope(json!({"type": "full", "zone_mode": "standard"})),
            json!({"dns_settings": {"type": "full", "zone_mode": "standard"}}),
        ),
        case(
            "cloudflare_list_dns_analytics_report",
            HttpMethod::Get,
            format!("/zones/{ZONE}/dns_analytics/report"),
            vec![zone_arg(), ("limit", json!(5))],
            vec![],
            None,
            envelope(json!({"totals": {"query_type": {"A": 10}}})),
            json!({"dns_analytics": {"totals": {"query_type": {"A": 10}}}}),
        ),
        case(
            "cloudflare_create_dns_record",
            HttpMethod::Post,
            format!("/zones/{ZONE}/dns_records"),
            vec![
                zone_arg(),
                ("type", json!("a")),
                ("name", json!("www.example.com")),
                ("content", json!("192.0.2.1")),
                ("ttl", json!(120)),
                ("proxied", json!(true)),
                ("priority", json!(10)),
            ],
            vec![],
            Some(json!({
                "type": "A",
                "name": "www.example.com",
                "content": "192.0.2.1",
                "ttl": 120,
                "proxied": true,
                "priority": 10,
            })),
            envelope(json!({"id": RECORD, "type": "A"})),
            json!({"created_record": {"id": RECORD, "type": "A"}}),
        ),
        case(
            "cloudflare_update_dns_record",
            HttpMethod::Patch,
            format!("/zones/{ZONE}/dns_records/{RECORD}"),
            vec![
                zone_arg(),
                ("record_id", json!(RECORD)),
                ("type", json!("cname")),
                ("name", json!("www.example.com")),
                ("content", json!("target.example.com")),
                ("ttl", json!(60)),
                ("proxied", json!(false)),
            ],
            vec![],
            Some(json!({
                "type": "CNAME",
                "name": "www.example.com",
                "content": "target.example.com",
                "ttl": 60,
                "proxied": false,
            })),
            envelope(json!({"id": RECORD, "type": "CNAME"})),
            json!({"updated_record": {"id": RECORD, "type": "CNAME"}}),
        ),
        case(
            "cloudflare_delete_dns_record",
            HttpMethod::Delete,
            format!("/zones/{ZONE}/dns_records/{RECORD}"),
            vec![zone_arg(), ("record_id", json!(RECORD))],
            vec![],
            None,
            envelope(json!({"id": RECORD})),
            json!({"deleted": {"id": RECORD}}),
        ),
        case(
            "cloudflare_get_zone_analytics",
            HttpMethod::Get,
            format!("/zones/{ZONE}/analytics/dashboard"),
            vec![zone_arg()],
            vec![],
            None,
            envelope(json!({
                "totals": {
                    "requests": {"all": 100},
                    "bandwidth": {"all": 2000},
                    "threats": {"all": 3},
                    "pageviews": {"all": 40},
                    "uniques": {"all": 30},
                },
                "query": {"since": "2026-01-01T00:00:00Z", "until": "2026-01-02T00:00:00Z"},
            })),
            json!({
                "requests": 100,
                "bandwidth_bytes": 2000,
                "threats": 3,
                "pageviews": 40,
                "uniques": 30,
                "since": "2026-01-01T00:00:00Z",
                "until": "2026-01-02T00:00:00Z",
            }),
        ),
        case(
            "cloudflare_get_top_analytics",
            HttpMethod::Get,
            format!("/zones/{ZONE}/analytics/dashboard"),
            vec![zone_arg()],
            vec![],
            None,
            envelope(json!({
                "totals": {"requests": {
                    "country": {"US": 60},
                    "http_status": {"200": 50},
                    "content_type": {"text/html": 40},
                }},
            })),
            json!({
                "top_countries": {"US": 60},
                "top_http_status": {"200": 50},
                "top_content_types": {"text/html": 40},
            }),
        ),
        case(
            "cloudflare_get_security_analytics",
            HttpMethod::Get,
            format!("/zones/{ZONE}/security/analytics"),
            vec![zone_arg()],
            vec![],
            None,
            envelope(json!({"waf": {"blocked": 5}})),
            json!({"security_analytics": {"waf": {"blocked": 5}}}),
        ),
        case(
            "cloudflare_get_cache_analytics",
            HttpMethod::Get,
            format!("/zones/{ZONE}/cache/analytics/dashboard"),
            vec![zone_arg()],
            vec![],
            None,
            envelope(json!({"hit_ratio": 0.92, "bandwidth_saved": 500})),
            json!({"cache_analytics": {"hit_ratio": 0.92, "bandwidth_saved": 500}}),
        ),
        case(
            "cloudflare_get_performance_analytics",
            HttpMethod::Get,
            format!("/zones/{ZONE}/analytics/dashboard"),
            vec![zone_arg()],
            vec![],
            None,
            envelope(json!({"totals": {"performance": {"ttfb": 123, "load": 456}}})),
            json!({"performance_metrics": {"ttfb": 123, "load": 456}}),
        ),
        case(
            "cloudflare_get_http_analytics_report",
            HttpMethod::Get,
            format!("/zones/{ZONE}/analytics/dashboard"),
            vec![zone_arg()],
            vec![],
            None,
            envelope(json!({
                "totals": {"requests": {
                    "http_status": {"200": 50, "404": 2},
                    "content_type": {"text/html": 40},
                    "threats": {"all": 1},
                }},
            })),
            json!({
                "status_codes": {"200": 50, "404": 2},
                "content_types": {"text/html": 40},
                "threats": {"all": 1},
            }),
        ),
        case(
            "cloudflare_list_firewall_events",
            HttpMethod::Get,
            format!("/zones/{ZONE}/firewall/events"),
            vec![zone_arg(), ("limit", json!(2))],
            vec![("per_page", "2")],
            None,
            envelope(json!([{"id": "e1"}, {"id": "e2"}, {"id": "e3"}])),
            json!({"events": [{"id": "e1"}, {"id": "e2"}]}),
        ),
        case(
            "cloudflare_list_page_rules",
            HttpMethod::Get,
            format!("/zones/{ZONE}/pagerules"),
            vec![zone_arg()],
            vec![],
            None,
            envelope(json!([{
                "id": "pr-1",
                "targets": [{"target": "url", "constraint": {"operator": "matches", "value": "*"}}],
                "actions": [{"id": "always_online", "value": "on"}],
                "priority": 1,
                "status": "active",
                "extra": "ignored",
            }])),
            json!({"rules": [{
                "id": "pr-1",
                "targets": [{"target": "url", "constraint": {"operator": "matches", "value": "*"}}],
                "actions": [{"id": "always_online", "value": "on"}],
                "priority": 1,
                "status": "active",
            }]}),
        ),
        case(
            "cloudflare_list_waf_rulesets",
            HttpMethod::Get,
            format!("/zones/{ZONE}/rulesets"),
            vec![zone_arg()],
            vec![],
            None,
            envelope(json!([{"id": "rs-1", "phase": "http_request_firewall_custom"}])),
            json!({"waf_rulesets": [{"id": "rs-1", "phase": "http_request_firewall_custom"}]}),
        ),
        case(
            "cloudflare_get_bot_management_settings",
            HttpMethod::Get,
            format!("/zones/{ZONE}/bot_management"),
            vec![zone_arg()],
            vec![],
            None,
            envelope(json!({"fight_mode": true, "enable_js": true})),
            json!({"bot_management": {"fight_mode": true, "enable_js": true}}),
        ),
        case(
            "cloudflare_list_managed_transforms",
            HttpMethod::Get,
            format!("/zones/{ZONE}/managed_headers"),
            vec![zone_arg()],
            vec![],
            None,
            envelope(json!([{"id": "mt-1", "enabled": true}])),
            json!({"managed_transforms": [{"id": "mt-1", "enabled": true}]}),
        ),
        case(
            "cloudflare_get_ddos_protection_settings",
            HttpMethod::Get,
            format!("/zones/{ZONE}/ddos_protection/settings"),
            vec![zone_arg()],
            vec![],
            None,
            envelope(json!({"http": {"enabled": true}})),
            json!({"ddos_protection": {"http": {"enabled": true}}}),
        ),
        case(
            "cloudflare_create_firewall_rule",
            HttpMethod::Post,
            format!("/zones/{ZONE}/rulesets/phases/http_request_firewall_custom/entrypoint/rules"),
            vec![
                zone_arg(),
                ("action", json!("BLOCK")),
                ("expression", json!("ip.src eq 1.1.1.1")),
            ],
            vec![],
            Some(json!({
                "action": "block",
                "expression": "ip.src eq 1.1.1.1",
                "description": "Rule created via MCP",
                "enabled": true,
            })),
            envelope(json!({"id": "rule-1", "action": "block"})),
            json!({"created_rules": {"id": "rule-1", "action": "block"}}),
        ),
        case(
            "cloudflare_delete_firewall_rule",
            HttpMethod::Delete,
            format!(
                "/zones/{ZONE}/rulesets/phases/http_request_firewall_custom/entrypoint/rules/rule-1"
            ),
            vec![zone_arg(), ("rule_id", json!("rule-1"))],
            vec![],
            None,
            envelope(json!({"id": "rule-1"})),
            json!({"deleted": {"id": "rule-1"}}),
        ),
        case(
            "cloudflare_purge_cache_all",
            HttpMethod::Post,
            format!("/zones/{ZONE}/purge_cache"),
            vec![zone_arg()],
            vec![],
            Some(json!({"purge_everything": true})),
            envelope(json!({"id": "purge-1"})),
            json!({"purge_status": {"id": "purge-1"}}),
        ),
        case(
            "cloudflare_purge_cache_files",
            HttpMethod::Post,
            format!("/zones/{ZONE}/purge_cache"),
            vec![
                zone_arg(),
                (
                    "urls",
                    json!(["https://example.com/a", "https://example.com/b"]),
                ),
            ],
            vec![],
            Some(json!({"files": ["https://example.com/a", "https://example.com/b"]})),
            envelope(json!({"id": "purge-2"})),
            json!({"purge_status": {"id": "purge-2"}}),
        ),
        case(
            "cloudflare_list_accounts",
            HttpMethod::Get,
            "/accounts".to_string(),
            vec![("page", json!(1)), ("per_page", json!(60))],
            vec![("page", "1"), ("per_page", "50")],
            None,
            full_envelope(
                json!([
                    {"id": ACCOUNT, "name": "Main", "status": "active", "settings": {"x": 1}},
                    {"id": "acc-2"},
                ]),
                json!({"total_count": 3}),
            ),
            json!({
                "accounts": [
                    {"id": ACCOUNT, "name": "Main", "status": "active"},
                    {"id": "acc-2", "name": null, "status": null},
                ],
                "total": 3,
                "page": 1,
                "per_page": 60,
            }),
        ),
        case(
            "cloudflare_get_account_details",
            HttpMethod::Get,
            format!("/accounts/{ACCOUNT}"),
            vec![("account_id", json!(ACCOUNT))],
            vec![],
            None,
            envelope(json!({
                "id": ACCOUNT,
                "name": "Main",
                "settings": {"enforce_twofactor": true},
                "created_on": "2026-01-01T00:00:00Z",
            })),
            json!({
                "id": ACCOUNT,
                "name": "Main",
                "settings": {"enforce_twofactor": true},
                "created_on": "2026-01-01T00:00:00Z",
            }),
        ),
        case(
            "cloudflare_list_account_members",
            HttpMethod::Get,
            format!("/accounts/{ACCOUNT}/members"),
            vec![("account_id", json!(ACCOUNT))],
            vec![],
            None,
            envelope(json!([{"id": "member-1", "email": "a@example.com"}])),
            json!({"members": [{"id": "member-1", "email": "a@example.com"}]}),
        ),
        case(
            "cloudflare_invite_account_member",
            HttpMethod::Post,
            format!("/accounts/{ACCOUNT}/members"),
            vec![
                ("account_id", json!(ACCOUNT)),
                ("email", json!("new@example.com")),
                ("roles", json!(["admin"])),
            ],
            vec![],
            Some(json!({"email": "new@example.com", "roles": ["admin"]})),
            envelope(json!({"id": "invite-1", "email": "new@example.com"})),
            json!({"invitation": {"id": "invite-1", "email": "new@example.com"}}),
        ),
        case(
            "cloudflare_delete_account_member",
            HttpMethod::Delete,
            format!("/accounts/{ACCOUNT}/members/member-1"),
            vec![
                ("account_id", json!(ACCOUNT)),
                ("member_id", json!("member-1")),
            ],
            vec![],
            None,
            envelope(json!({"id": "member-1"})),
            json!({"deleted": {"id": "member-1"}}),
        ),
        case(
            "cloudflare_list_custom_hostnames",
            HttpMethod::Get,
            format!("/zones/{ZONE}/custom_hostnames"),
            vec![zone_arg()],
            vec![],
            None,
            envelope(json!([{"id": "host-1", "hostname": "shop.example.com"}])),
            json!({"custom_hostnames": [{"id": "host-1", "hostname": "shop.example.com"}]}),
        ),
        case(
            "cloudflare_list_audit_logs",
            HttpMethod::Get,
            format!("/accounts/{ACCOUNT}/audit_logs"),
            vec![("account_id", json!(ACCOUNT)), ("limit", json!(2))],
            vec![("per_page", "2")],
            None,
            envelope(json!([{"id": "log-1"}, {"id": "log-2"}, {"id": "log-3"}])),
            json!({"audit_logs": [{"id": "log-1"}, {"id": "log-2"}]}),
        ),
        case(
            "cloudflare_list_firewall_rules",
            HttpMethod::Get,
            format!("/zones/{ZONE}/rulesets/phases/http_request_firewall_custom/entrypoint"),
            vec![zone_arg()],
            vec![],
            None,
            envelope(json!({"rules": [{"id": "rule-1", "action": "block"}], "phase": "x"})),
            json!({"firewall_rules": [{"id": "rule-1", "action": "block"}]}),
        ),
        case(
            "cloudflare_list_access_applications",
            HttpMethod::Get,
            format!("/accounts/{ACCOUNT}/access/apps"),
            vec![("account_id", json!(ACCOUNT))],
            vec![],
            None,
            envelope(json!([{"id": "app-1", "name": "Wiki"}])),
            json!({"access_applications": [{"id": "app-1", "name": "Wiki"}]}),
        ),
        case(
            "cloudflare_list_r2_buckets",
            HttpMethod::Get,
            format!("/accounts/{ACCOUNT}/r2/buckets"),
            vec![("account_id", json!(ACCOUNT))],
            vec![],
            None,
            envelope(json!([{"name": "bucket-1", "creation_date": "2026-01-01"}])),
            json!({"r2_buckets": [{"name": "bucket-1", "creation_date": "2026-01-01"}]}),
        ),
        case(
            "cloudflare_list_pages_projects",
            HttpMethod::Get,
            format!("/accounts/{ACCOUNT}/pages/projects"),
            vec![("account_id", json!(ACCOUNT))],
            vec![],
            None,
            envelope(json!([{"name": "proj-1", "subdomain": "proj-1.pages.dev"}])),
            json!({"pages_projects": [{"name": "proj-1", "subdomain": "proj-1.pages.dev"}]}),
        ),
        case(
            "cloudflare_create_access_policy",
            HttpMethod::Post,
            format!("/accounts/{ACCOUNT}/access/apps/app-1/policies"),
            vec![
                ("account_id", json!(ACCOUNT)),
                ("application_id", json!("app-1")),
                ("name", json!("Allow team")),
                ("decision", json!("allow")),
                ("include", json!([{"email": {"email": "user@example.com"}}])),
            ],
            vec![],
            Some(json!({
                "name": "Allow team",
                "decision": "allow",
                "include": [{"email": {"email": "user@example.com"}}],
            })),
            envelope(json!({"id": "policy-1", "name": "Allow team"})),
            json!({"policy": {"id": "policy-1", "name": "Allow team"}}),
        ),
        case(
            "cloudflare_create_worker_route",
            HttpMethod::Post,
            format!("/zones/{ZONE}/workers/routes"),
            vec![
                zone_arg(),
                ("pattern", json!("api.example.com/*")),
                ("script_name", json!("api-worker")),
            ],
            vec![],
            Some(json!({"pattern": "api.example.com/*", "script": "api-worker"})),
            envelope(json!({"id": "route-1", "pattern": "api.example.com/*"})),
            json!({"route": {"id": "route-1", "pattern": "api.example.com/*"}}),
        ),
        case(
            "cloudflare_set_ssl_mode",
            HttpMethod::Patch,
            format!("/zones/{ZONE}/settings/ssl"),
            vec![zone_arg(), ("mode", json!("strict"))],
            vec![],
            Some(json!({"value": "strict"})),
            envelope(json!({"id": "ssl", "value": "strict"})),
            json!({"ssl_update": {"id": "ssl", "value": "strict"}}),
        ),
    ]
}

#[test]
fn module_registers_all_54_actions() {
    let tools = cloudflare::tools();
    assert_eq!(tools.len(), 54);
    assert!(
        tools
            .iter()
            .all(|tool| tool.definition.module == "cloudflare_tool")
    );
}

#[tokio::test]
async fn every_single_request_action_returns_the_upstream_json_and_sends_the_request() {
    let cases = cases();
    assert_eq!(cases.len(), 46);

    for case in cases {
        let mock = Arc::new(MockHttpClient::new().with_response_for(
            case.method,
            &case.url,
            200,
            case.response.to_string(),
        ));
        let ctx = context(mock.clone(), TOKEN);

        let value = tool(case.name).call(args(&case.args), &ctx).await;
        assert_eq!(value, case.expected, "returned JSON for {}", case.name);

        let requests = mock.requests();
        assert_eq!(requests.len(), 1, "request count for {}", case.name);
        assert_eq!(requests[0].method, case.method, "method for {}", case.name);
        assert_eq!(requests[0].url, case.url, "url for {}", case.name);
        assert_eq!(requests[0].query, q(&case.query), "query for {}", case.name);
        assert_eq!(
            requests[0].headers,
            expected_headers(),
            "headers for {}",
            case.name
        );
        assert_eq!(
            requests[0].timeout,
            Duration::from_secs(30),
            "timeout for {}",
            case.name
        );
        assert!(
            !requests[0].follow_redirects,
            "redirect policy for {}",
            case.name
        );
        match &case.body {
            Some(body) => {
                let sent: Value = serde_json::from_str(
                    requests[0]
                        .body
                        .as_deref()
                        .unwrap_or_else(|| panic!("body for {}", case.name)),
                )
                .unwrap_or_else(|error| panic!("body JSON for {}: {error}", case.name));
                assert_eq!(sent, *body, "request body for {}", case.name);
            }
            None => assert!(
                requests[0].body.is_none(),
                "unexpected body for {}",
                case.name
            ),
        }
    }
}

#[tokio::test]
async fn every_action_reports_missing_credentials_before_validating_arguments() {
    for registered in cloudflare::tools() {
        let mock = Arc::new(MockHttpClient::new());
        let ctx = no_token_context(mock.clone());
        let value = registered.call(Map::new(), &ctx).await;
        assert_eq!(
            value,
            auth_error(),
            "auth error for {}",
            registered.definition.name
        );
        assert!(
            mock.requests().is_empty(),
            "network for {}",
            registered.definition.name
        );
    }
}

/// Actions whose upstream handler does not inspect the error object and wraps
/// whatever `_make_request` returns in a named field.
fn wrapped_field(name: &str) -> Option<&'static str> {
    Some(match name {
        "cloudflare_update_zone_setting" => "updated_setting",
        "cloudflare_create_dns_record" => "created_record",
        "cloudflare_update_dns_record" => "updated_record",
        "cloudflare_delete_dns_record" | "cloudflare_delete_firewall_rule" => "deleted",
        "cloudflare_get_ddos_protection_settings" => "ddos_protection",
        "cloudflare_create_firewall_rule" => "created_rules",
        "cloudflare_purge_cache_all" | "cloudflare_purge_cache_files" => "purge_status",
        "cloudflare_list_account_members" => "members",
        "cloudflare_invite_account_member" => "invitation",
        "cloudflare_delete_account_member" => "deleted",
        "cloudflare_list_r2_buckets" => "r2_buckets",
        "cloudflare_list_pages_projects" => "pages_projects",
        "cloudflare_create_access_policy" => "policy",
        "cloudflare_create_worker_route" => "route",
        "cloudflare_set_ssl_mode" => "ssl_update",
        _ => return None,
    })
}

#[tokio::test]
async fn every_single_request_action_maps_the_status_dictionary() {
    for case in cases() {
        // `create_firewall_rule` retries a 404 through the PUT entrypoint, so
        // its status behaviour is covered by the dedicated fallback test.
        if case.name == "cloudflare_create_firewall_rule" {
            continue;
        }
        for (status, headers, body, base) in [
            (
                401u16,
                Vec::new(),
                "ignored".to_string(),
                json!({
                    "error": "Unauthorized - invalid or missing CLOUDFLARE_API_TOKEN",
                    "status_code": 401,
                }),
            ),
            (
                403,
                Vec::new(),
                "ignored".to_string(),
                json!({
                    "error": "Forbidden - token lacks required permissions (Zone/DNS read or edit)",
                    "status_code": 403,
                }),
            ),
            (
                404,
                Vec::new(),
                "ignored".to_string(),
                json!({"error": "Not found", "status_code": 404}),
            ),
            (
                429,
                vec![("Retry-After".to_string(), "7".to_string())],
                "ignored".to_string(),
                json!({
                    "error": "Too many requests - rate limited",
                    "status_code": 429,
                    "retry_after": "7",
                }),
            ),
            (
                429,
                Vec::new(),
                "ignored".to_string(),
                json!({
                    "error": "Too many requests - rate limited",
                    "status_code": 429,
                    "retry_after": null,
                }),
            ),
            (
                500,
                Vec::new(),
                json!({"errors": [{"message": "boom"}]}).to_string(),
                json!({"error": "HTTP 500: boom", "status_code": 500}),
            ),
            (
                502,
                Vec::new(),
                "bad gateway".to_string(),
                json!({"error": "HTTP 502: bad gateway", "status_code": 502}),
            ),
        ] {
            let mock = Arc::new(MockHttpClient::new().with_response_headers(
                case.method,
                &case.url,
                status,
                headers,
                body,
            ));
            let ctx = context(mock, TOKEN);
            let value = tool(case.name).call(args(&case.args), &ctx).await;
            let expected = match wrapped_field(case.name) {
                Some(field) => {
                    let mut wrapper = Map::new();
                    wrapper.insert(field.to_string(), base);
                    Value::Object(wrapper)
                }
                None => base,
            };
            assert_eq!(value, expected, "status {status} for {}", case.name);
        }
    }
}

#[tokio::test]
async fn a_204_is_reported_as_the_upstream_success_object() {
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &url(&format!("/zones/{ZONE}/dnssec")),
        204,
        String::new(),
    ));
    let ctx = context(mock, TOKEN);
    let value = tool("cloudflare_get_dnssec_status")
        .call(args(&[zone_arg()]), &ctx)
        .await;
    assert_eq!(
        value,
        json!({"dnssec": {"success": true, "message": "Operation completed successfully"}})
    );

    // A projecting action turns the same envelope into its empty result: the
    // upstream `result.get("result", [])` default.
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &url("/zones"),
        204,
        String::new(),
    ));
    let ctx = context(mock, TOKEN);
    let value = tool("cloudflare_list_zones").call(Map::new(), &ctx).await;
    assert_eq!(
        value,
        json!({"zones": [], "page": 1, "per_page": 20, "total": 0})
    );
}

#[tokio::test]
async fn a_500_without_a_json_message_uses_the_first_500_characters() {
    let body = "x".repeat(600);
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &url(&format!("/zones/{ZONE}")),
        500,
        body.clone(),
    ));
    let ctx = context(mock, TOKEN);
    let value = tool("cloudflare_get_zone")
        .call(args(&[zone_arg()]), &ctx)
        .await;
    assert_eq!(
        value,
        json!({"error": format!("HTTP 500: {}", "x".repeat(500)), "status_code": 500})
    );
}

#[tokio::test]
async fn success_false_reports_the_first_error_message_or_unknown_error() {
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &url(&format!("/zones/{ZONE}")),
        200,
        json!({"success": false, "errors": [{"message": "bad token"}]}).to_string(),
    ));
    let ctx = context(mock, TOKEN);
    let value = tool("cloudflare_get_zone")
        .call(args(&[zone_arg()]), &ctx)
        .await;
    assert_eq!(value, json!({"error": "bad token"}));

    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &url(&format!("/zones/{ZONE}")),
        200,
        json!({"success": false, "errors": []}).to_string(),
    ));
    let ctx = context(mock, TOKEN);
    let value = tool("cloudflare_get_zone")
        .call(args(&[zone_arg()]), &ctx)
        .await;
    assert_eq!(value, json!({"error": "Unknown error"}));
}

#[tokio::test]
async fn an_undecodable_success_body_becomes_an_error_object() {
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &url(&format!("/zones/{ZONE}")),
        200,
        "not json",
    ));
    let ctx = context(mock, TOKEN);
    let value = tool("cloudflare_get_zone")
        .call(args(&[zone_arg()]), &ctx)
        .await;
    let error = value["error"].as_str().unwrap_or_default();
    assert!(
        error.starts_with("Unexpected error:"),
        "unexpected payload: {value}"
    );
}

#[tokio::test]
async fn transport_failures_keep_the_upstream_texts_and_redact_the_token() {
    let zone_url = url(&format!("/zones/{ZONE}"));

    let mock = Arc::new(MockHttpClient::new().with_timeout_for(HttpMethod::Get, &zone_url));
    let ctx = context(mock, TOKEN);
    let value = tool("cloudflare_get_zone")
        .call(args(&[zone_arg()]), &ctx)
        .await;
    assert_eq!(value, json!({"error": "Request timed out"}));

    let mock = Arc::new(MockHttpClient::new().with_network_error_for(
        HttpMethod::Get,
        &zone_url,
        "connection refused",
    ));
    let ctx = context(mock, TOKEN);
    let value = tool("cloudflare_get_zone")
        .call(args(&[zone_arg()]), &ctx)
        .await;
    assert_eq!(
        value,
        json!({"error": "Request failed: connection refused"})
    );

    let mock = Arc::new(MockHttpClient::new().with_network_error_for(
        HttpMethod::Get,
        &zone_url,
        &format!("connect with {TOKEN}"),
    ));
    let ctx = context(mock, TOKEN);
    let value = tool("cloudflare_get_zone")
        .call(args(&[zone_arg()]), &ctx)
        .await;
    assert_eq!(
        value,
        json!({"error": "Request failed: connect with [REDACTED]"})
    );

    let mock = Arc::new(MockHttpClient::new().with_network_error_for(
        HttpMethod::Get,
        &zone_url,
        &format!("Authorization: Bearer {TOKEN}"),
    ));
    let ctx = context(mock, TOKEN);
    let value = tool("cloudflare_get_zone")
        .call(args(&[zone_arg()]), &ctx)
        .await;
    assert_eq!(value, json!({"error": "Request failed: [REDACTED]"}));
}

#[tokio::test]
async fn zone_ids_are_validated_before_any_request() {
    let mock = Arc::new(MockHttpClient::new());
    let ctx = context(mock.clone(), TOKEN);
    for (zone_id, expected) in [
        (json!("short"), "Invalid zone_id format: short"),
        (
            json!("zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz"),
            "Invalid zone_id format: zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz",
        ),
        (json!(""), "zone_id must be a non-empty string"),
        (json!(null), "zone_id must be a non-empty string"),
        (json!(42), "zone_id must be a non-empty string"),
    ] {
        let value = tool("cloudflare_get_zone")
            .call(args(&[("zone_id", zone_id)]), &ctx)
            .await;
        assert_eq!(value, json!({"error": expected}));
    }
    assert!(mock.requests().is_empty());
}

#[tokio::test]
async fn domains_are_validated_with_the_upstream_messages() {
    let mock = Arc::new(MockHttpClient::new());
    let ctx = context(mock.clone(), TOKEN);
    for (domain, expected) in [
        (json!(""), "domain must be a non-empty string"),
        (json!(null), "domain must be a non-empty string"),
        (json!("ab"), "Domain length must be 3-255 characters: ab"),
        (json!("bad_domain!"), "Invalid domain format: bad_domain!"),
    ] {
        let value = tool("cloudflare_check_domain_dns_health")
            .call(args(&[("domain", domain)]), &ctx)
            .await;
        assert_eq!(value, json!({"error": expected}));
    }
    assert!(mock.requests().is_empty());
}

#[tokio::test]
async fn missing_required_arguments_are_reported_without_a_request() {
    let mock = Arc::new(MockHttpClient::new());
    let ctx = context(mock.clone(), TOKEN);
    let checks = [
        (
            "cloudflare_get_zone",
            Map::new(),
            "Missing required argument: 'zone_id'",
        ),
        (
            "cloudflare_update_zone_setting",
            args(&[zone_arg()]),
            "Missing required argument: 'value'",
        ),
        (
            "cloudflare_create_dns_record",
            args(&[zone_arg()]),
            "Missing required argument: 'type'",
        ),
        (
            "cloudflare_get_dns_record",
            args(&[zone_arg()]),
            "Missing required argument: 'record_id'",
        ),
        (
            "cloudflare_update_dns_record",
            args(&[zone_arg()]),
            "Missing required argument: 'record_id'",
        ),
        (
            "cloudflare_delete_dns_record",
            args(&[zone_arg()]),
            "Missing required argument: 'record_id'",
        ),
        (
            "cloudflare_purge_cache_files",
            args(&[zone_arg()]),
            "Missing required argument: 'urls'",
        ),
        (
            "cloudflare_create_firewall_rule",
            args(&[zone_arg()]),
            "Missing required argument: 'action'",
        ),
        (
            "cloudflare_create_worker_route",
            args(&[zone_arg()]),
            "Missing required argument: 'pattern'",
        ),
        (
            "cloudflare_set_ssl_mode",
            args(&[zone_arg()]),
            "Missing required argument: 'mode'",
        ),
        (
            "cloudflare_invite_account_member",
            args(&[
                ("account_id", json!(ACCOUNT)),
                ("email", json!("a@example.com")),
            ]),
            "Missing required argument: 'roles'",
        ),
        (
            "cloudflare_create_access_policy",
            args(&[
                ("account_id", json!(ACCOUNT)),
                ("application_id", json!("app-1")),
                ("name", json!("policy")),
                ("decision", json!("allow")),
            ]),
            "Missing required argument: 'include'",
        ),
        (
            "cloudflare_get_account_details",
            Map::new(),
            "Missing required argument: 'account_id'",
        ),
    ];
    for (name, arguments, expected) in checks {
        let value = tool(name).call(arguments, &ctx).await;
        assert_eq!(value, json!({"error": expected}), "missing args for {name}");
    }
    assert!(mock.requests().is_empty());
}

#[tokio::test]
async fn get_dns_record_rejects_an_empty_record_id() {
    let mock = Arc::new(MockHttpClient::new());
    let ctx = context(mock.clone(), TOKEN);
    let value = tool("cloudflare_get_dns_record")
        .call(args(&[zone_arg(), ("record_id", json!(""))]), &ctx)
        .await;
    assert_eq!(
        value,
        json!({"error": "record_id must be a non-empty string"})
    );
    assert!(mock.requests().is_empty());
}

#[tokio::test]
async fn update_dns_record_omits_falsy_fields_but_keeps_false_proxied() {
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Patch,
        &url(&format!("/zones/{ZONE}/dns_records/{RECORD}")),
        200,
        envelope(json!({"id": RECORD})).to_string(),
    ));
    let ctx = context(mock.clone(), TOKEN);
    let value = tool("cloudflare_update_dns_record")
        .call(
            args(&[
                zone_arg(),
                ("record_id", json!(RECORD)),
                ("type", json!("")),
                ("name", json!("")),
                ("content", json!("")),
                ("ttl", json!(0)),
                ("proxied", json!(false)),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(value, json!({"updated_record": {"id": RECORD}}));
    let requests = mock.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(
        serde_json::from_str::<Value>(requests[0].body.as_deref().unwrap_or("null")).unwrap(),
        json!({"proxied": false})
    );
}

// ---------------------------------------------------------------------------
// Multi-request actions
// ---------------------------------------------------------------------------

#[tokio::test]
async fn list_zone_certificates_combines_universal_and_custom() {
    let universal_url = url(&format!("/zones/{ZONE}/ssl/universal/settings"));
    let custom_url = url(&format!("/zones/{ZONE}/custom_certificates"));
    let mock = Arc::new(
        MockHttpClient::new()
            .with_response(
                &universal_url,
                200,
                envelope(json!({"enabled": true, "certificate_authority": "digicert"})).to_string(),
            )
            .with_response(
                &custom_url,
                200,
                envelope(json!([{"id": "cert-1", "hosts": ["example.com"]}])).to_string(),
            ),
    );
    let ctx = context(mock.clone(), TOKEN);
    let value = tool("cloudflare_list_zone_certificates")
        .call(args(&[zone_arg()]), &ctx)
        .await;
    assert_eq!(
        value,
        json!({
            "universal_ssl": {"enabled": true, "certificate_authority": "digicert"},
            "custom_certificates": [{"id": "cert-1", "hosts": ["example.com"]}],
        })
    );
    let requests = mock.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].url, universal_url);
    assert_eq!(requests[1].url, custom_url);
    for request in requests {
        assert_eq!(request.method, HttpMethod::Get);
        assert_eq!(request.headers, expected_headers());
        assert_eq!(request.timeout, Duration::from_secs(30));
        assert!(request.query.is_empty());
        assert!(request.body.is_none());
    }
}

#[tokio::test]
async fn check_domain_dns_health_reports_a_healthy_zone() {
    let zone_url = url("/zones");
    let records_url = url(&format!("/zones/{ZONE}/dns_records"));
    let records = json!([
        {"id": "r1", "type": "A", "name": "example.com", "content": "192.0.2.1", "ttl": 300, "proxied": false},
        {"id": "r2", "type": "CNAME", "name": "www.example.com", "content": "example.com", "ttl": 300, "proxied": false},
        {"id": "r3", "type": "MX", "name": "example.com", "content": "mail.example.com", "ttl": 300, "proxied": false, "priority": 10},
        {"id": "r4", "type": "NS", "name": "example.com", "content": "ns1.example.com", "ttl": 300, "proxied": false},
    ]);
    let mock = Arc::new(
        MockHttpClient::new()
            .with_response(
                &zone_url,
                200,
                envelope(json!([{"id": ZONE, "name": "example.com", "status": "active"}]))
                    .to_string(),
            )
            .with_response(&records_url, 200, envelope(records.clone()).to_string()),
    );
    let ctx = context(mock.clone(), TOKEN);
    let value = tool("cloudflare_check_domain_dns_health")
        .call(args(&[("domain", json!("Example.COM"))]), &ctx)
        .await;
    assert_eq!(
        value,
        json!({
            "domain": "example.com",
            "zone_found": true,
            "zone_id": ZONE,
            "zone_status": "active",
            "root_records": [records[0]],
            "www_records": [],
            "mx_records": [records[2]],
            "ns_records": [records[3]],
            "total_records": 4,
            "issues": [],
            "summary": "Zone is active. Found 4 DNS records. No obvious DNS configuration issues detected.",
        })
    );
    let requests = mock.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].url, zone_url);
    assert_eq!(
        requests[0].query,
        q(&[("name", "example.com"), ("per_page", "1")])
    );
    assert_eq!(requests[1].url, records_url);
    assert_eq!(requests[1].query, q(&[("per_page", "100")]));
}

#[tokio::test]
async fn check_domain_dns_health_reports_every_issue_in_order() {
    let zone_url = url("/zones");
    let records_url = url(&format!("/zones/{ZONE}/dns_records"));
    let records = json!([
        {"id": "r1", "type": "A", "name": "www.example.com", "content": "", "ttl": 300, "proxied": true},
    ]);
    let mock = Arc::new(
        MockHttpClient::new()
            .with_response(
                &zone_url,
                200,
                envelope(json!([{"id": ZONE, "name": "example.com", "status": "pending"}]))
                    .to_string(),
            )
            .with_response(&records_url, 200, envelope(records.clone()).to_string()),
    );
    let ctx = context(mock, TOKEN);
    let value = tool("cloudflare_check_domain_dns_health")
        .call(args(&[("domain", json!("example.com"))]), &ctx)
        .await;
    assert_eq!(
        value,
        json!({
            "domain": "example.com",
            "zone_found": true,
            "zone_id": ZONE,
            "zone_status": "pending",
            "root_records": [],
            "www_records": [records[0]],
            "mx_records": [],
            "ns_records": [],
            "total_records": 1,
            "issues": [
                {"code": "ZONE_INACTIVE", "message": "Zone status is pending, should be 'active'"},
                {"code": "ROOT_MISSING", "message": "No A/AAAA records found for root domain example.com"},
                {"code": "MX_MISSING", "message": "No MX records configured for example.com"},
                {"code": "PROXY_INVALID", "message": "Proxied record www.example.com has no target"},
            ],
            "summary": "Zone is pending. Found 1 DNS records. Issues detected: ZONE_INACTIVE, ROOT_MISSING, MX_MISSING, PROXY_INVALID.",
        })
    );
}

#[tokio::test]
async fn check_domain_dns_health_reports_a_missing_zone() {
    let mock = Arc::new(MockHttpClient::new().with_response(
        &url("/zones"),
        200,
        envelope(json!([])).to_string(),
    ));
    let ctx = context(mock.clone(), TOKEN);
    let value = tool("cloudflare_check_domain_dns_health")
        .call(args(&[("domain", json!("example.com"))]), &ctx)
        .await;
    assert_eq!(
        value,
        json!({
            "domain": "example.com",
            "zone_found": false,
            "issues": [{"code": "ZONE_NOT_FOUND", "message": "No zone found for domain example.com"}],
            "summary": "Zone not found for example.com.",
        })
    );
    assert_eq!(mock.requests().len(), 1);
}

#[tokio::test]
async fn check_domain_dns_health_reports_a_zone_lookup_error() {
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &url("/zones"),
        500,
        json!({"errors": [{"message": "zones down"}]}).to_string(),
    ));
    let ctx = context(mock.clone(), TOKEN);
    let value = tool("cloudflare_check_domain_dns_health")
        .call(args(&[("domain", json!("example.com"))]), &ctx)
        .await;
    assert_eq!(
        value,
        json!({
            "domain": "example.com",
            "zone_found": false,
            "error": "HTTP 500: zones down",
            "issues": [{"code": "ZONE_NOT_FOUND", "message": "No zone found for domain example.com"}],
        })
    );
    assert_eq!(mock.requests().len(), 1);
}

#[tokio::test]
async fn check_domain_dns_health_reports_a_records_lookup_error() {
    let zone_url = url("/zones");
    let records_url = url(&format!("/zones/{ZONE}/dns_records"));
    let mock = Arc::new(
        MockHttpClient::new()
            .with_response(
                &zone_url,
                200,
                envelope(json!([{"id": ZONE, "name": "example.com", "status": "active"}]))
                    .to_string(),
            )
            .with_response_for(
                HttpMethod::Get,
                &records_url,
                500,
                json!({"errors": [{"message": "records down"}]}).to_string(),
            ),
    );
    let ctx = context(mock, TOKEN);
    let value = tool("cloudflare_check_domain_dns_health")
        .call(args(&[("domain", json!("example.com"))]), &ctx)
        .await;
    assert_eq!(
        value,
        json!({
            "domain": "example.com",
            "zone_found": true,
            "zone_status": "active",
            "error": "HTTP 500: records down",
            "issues": [{"code": "FETCH_ERROR", "message": "Failed to fetch DNS records"}],
        })
    );
}

#[tokio::test]
async fn create_firewall_rule_creates_the_phase_entrypoint_when_it_is_missing() {
    let rules_url = url(&format!(
        "/zones/{ZONE}/rulesets/phases/http_request_firewall_custom/entrypoint/rules"
    ));
    let entrypoint_url = url(&format!(
        "/zones/{ZONE}/rulesets/phases/http_request_firewall_custom/entrypoint"
    ));
    let mock = Arc::new(
        MockHttpClient::new()
            .with_response_for(
                HttpMethod::Post,
                &rules_url,
                404,
                json!({"errors": [{"message": "not found"}]}).to_string(),
            )
            .with_response_for(
                HttpMethod::Put,
                &entrypoint_url,
                200,
                envelope(json!({"id": "rs-1", "rules": [{"id": "rule-1"}]})).to_string(),
            ),
    );
    let ctx = context(mock.clone(), TOKEN);
    let value = tool("cloudflare_create_firewall_rule")
        .call(
            args(&[
                zone_arg(),
                ("action", json!("challenge")),
                ("expression", json!("cf.client.bot")),
                ("description", json!("Bots")),
                ("priority", json!(5)),
            ]),
            &ctx,
        )
        .await;
    let new_rule = json!({
        "action": "challenge",
        "expression": "cf.client.bot",
        "description": "Bots",
        "enabled": true,
    });
    assert_eq!(
        value,
        json!({"created_rules": {"id": "rs-1", "rules": [{"id": "rule-1"}]}})
    );
    let requests = mock.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].method, HttpMethod::Post);
    assert_eq!(requests[0].url, rules_url);
    assert_eq!(
        serde_json::from_str::<Value>(requests[0].body.as_deref().unwrap_or("null")).unwrap(),
        new_rule
    );
    assert_eq!(requests[1].method, HttpMethod::Put);
    assert_eq!(requests[1].url, entrypoint_url);
    assert_eq!(
        serde_json::from_str::<Value>(requests[1].body.as_deref().unwrap_or("null")).unwrap(),
        json!({"rules": [new_rule]})
    );
}

fn setting_value(value: Value) -> String {
    envelope(json!({"id": "setting", "value": value})).to_string()
}

#[tokio::test]
async fn security_settings_bundle_maps_three_settings() {
    let base = format!("/zones/{ZONE}/settings");
    let mock = Arc::new(
        MockHttpClient::new()
            .with_response(
                &url(&format!("{base}/security_level")),
                200,
                setting_value(json!("high")),
            )
            .with_response(
                &url(&format!("{base}/ssl")),
                200,
                setting_value(json!("full")),
            )
            .with_response(
                &url(&format!("{base}/waf")),
                200,
                setting_value(json!("on")),
            ),
    );
    let ctx = context(mock.clone(), TOKEN);
    let value = tool("cloudflare_get_security_settings")
        .call(args(&[zone_arg()]), &ctx)
        .await;
    assert_eq!(
        value,
        json!({"security_level": "high", "ssl_mode": "full", "waf_enabled": true})
    );
    assert_three_gets(
        &mock,
        &[
            format!("{base}/security_level"),
            format!("{base}/ssl"),
            format!("{base}/waf"),
        ],
    );
}

#[tokio::test]
async fn speed_settings_bundle_maps_three_settings() {
    let base = format!("/zones/{ZONE}/settings");
    let mock = Arc::new(
        MockHttpClient::new()
            .with_response(
                &url(&format!("{base}/minify")),
                200,
                setting_value(json!({"js": "on"})),
            )
            .with_response(
                &url(&format!("{base}/brotli")),
                200,
                setting_value(json!("on")),
            )
            .with_response(
                &url(&format!("{base}/rocket_loader")),
                200,
                setting_value(json!("off")),
            ),
    );
    let ctx = context(mock.clone(), TOKEN);
    let value = tool("cloudflare_get_speed_settings")
        .call(args(&[zone_arg()]), &ctx)
        .await;
    assert_eq!(
        value,
        json!({"minify": {"js": "on"}, "brotli": "on", "rocket_loader": "off"})
    );
    assert_three_gets(
        &mock,
        &[
            format!("{base}/minify"),
            format!("{base}/brotli"),
            format!("{base}/rocket_loader"),
        ],
    );
}

#[tokio::test]
async fn cache_settings_bundle_maps_three_settings() {
    let base = format!("/zones/{ZONE}/settings");
    let mock = Arc::new(
        MockHttpClient::new()
            .with_response(
                &url(&format!("{base}/browser_cache_ttl")),
                200,
                setting_value(json!(14400)),
            )
            .with_response(
                &url(&format!("{base}/development_mode")),
                200,
                setting_value(json!("off")),
            )
            .with_response(
                &url(&format!("{base}/cache_level")),
                200,
                setting_value(json!("aggressive")),
            ),
    );
    let ctx = context(mock.clone(), TOKEN);
    let value = tool("cloudflare_get_cache_settings")
        .call(args(&[zone_arg()]), &ctx)
        .await;
    assert_eq!(
        value,
        json!({"browser_cache_ttl": 14400, "development_mode": "off", "cache_level": "aggressive"})
    );
    assert_three_gets(
        &mock,
        &[
            format!("{base}/browser_cache_ttl"),
            format!("{base}/development_mode"),
            format!("{base}/cache_level"),
        ],
    );
}

#[tokio::test]
async fn http_config_bundle_maps_three_settings() {
    let base = format!("/zones/{ZONE}/settings");
    let mock = Arc::new(
        MockHttpClient::new()
            .with_response(
                &url(&format!("{base}/http2")),
                200,
                setting_value(json!("on")),
            )
            .with_response(
                &url(&format!("{base}/http3")),
                200,
                setting_value(json!("on")),
            )
            .with_response(
                &url(&format!("{base}/0rtt")),
                200,
                setting_value(json!("off")),
            ),
    );
    let ctx = context(mock.clone(), TOKEN);
    let value = tool("cloudflare_get_http_config")
        .call(args(&[zone_arg()]), &ctx)
        .await;
    assert_eq!(value, json!({"http2": "on", "http3": "on", "0rtt": "off"}));
    assert_three_gets(
        &mock,
        &[
            format!("{base}/http2"),
            format!("{base}/http3"),
            format!("{base}/0rtt"),
        ],
    );
}

#[tokio::test]
async fn network_settings_bundle_maps_three_settings() {
    let base = format!("/zones/{ZONE}/settings");
    let mock = Arc::new(
        MockHttpClient::new()
            .with_response(
                &url(&format!("{base}/websockets")),
                200,
                setting_value(json!("on")),
            )
            .with_response(
                &url(&format!("{base}/onion_routing")),
                200,
                setting_value(json!("off")),
            )
            .with_response(
                &url(&format!("{base}/ipv6")),
                200,
                setting_value(json!("on")),
            ),
    );
    let ctx = context(mock.clone(), TOKEN);
    let value = tool("cloudflare_get_network_settings")
        .call(args(&[zone_arg()]), &ctx)
        .await;
    assert_eq!(
        value,
        json!({"websockets": "on", "onion_routing": "off", "ipv6": "on"})
    );
    assert_three_gets(
        &mock,
        &[
            format!("{base}/websockets"),
            format!("{base}/onion_routing"),
            format!("{base}/ipv6"),
        ],
    );
}

fn assert_three_gets(mock: &MockHttpClient, paths: &[String]) {
    let requests = mock.requests();
    assert_eq!(requests.len(), 3);
    for (request, path) in requests.iter().zip(paths) {
        assert_eq!(request.method, HttpMethod::Get);
        assert_eq!(request.url, url(path));
        assert_eq!(request.headers, expected_headers());
        assert_eq!(request.timeout, Duration::from_secs(30));
        assert!(request.query.is_empty());
        assert!(request.body.is_none());
    }
}

#[tokio::test]
async fn bundle_actions_ignore_error_objects_and_return_null_values() {
    let base = format!("/zones/{ZONE}/settings");
    let mock = Arc::new(
        MockHttpClient::new()
            .with_response_for(
                HttpMethod::Get,
                &url(&format!("{base}/security_level")),
                403,
                "no",
            )
            .with_response_for(HttpMethod::Get, &url(&format!("{base}/ssl")), 403, "no")
            .with_response_for(HttpMethod::Get, &url(&format!("{base}/waf")), 403, "no"),
    );
    let ctx = context(mock, TOKEN);
    let value = tool("cloudflare_get_security_settings")
        .call(args(&[zone_arg()]), &ctx)
        .await;
    assert_eq!(
        value,
        json!({"security_level": null, "ssl_mode": null, "waf_enabled": false})
    );
}

#[tokio::test]
async fn list_advanced_services_counts_lists_and_ignores_errors() {
    let zone_url = url(&format!("/zones/{ZONE}/workers/scripts"));
    let lb_url = url(&format!("/zones/{ZONE}/load_balancers"));
    let mock = Arc::new(
        MockHttpClient::new()
            .with_response(
                &zone_url,
                200,
                envelope(json!([{"id": "w1"}, {"id": "w2"}])).to_string(),
            )
            .with_response(&lb_url, 200, envelope(json!([{"id": "lb1"}])).to_string()),
    );
    let ctx = context(mock.clone(), TOKEN);
    let value = tool("cloudflare_list_advanced_services")
        .call(args(&[zone_arg()]), &ctx)
        .await;
    assert_eq!(
        value,
        json!({
            "workers_count": 2,
            "load_balancers_count": 1,
            "load_balancers": [{"id": "lb1"}],
        })
    );
    let requests = mock.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].url, zone_url);
    assert_eq!(requests[1].url, lb_url);

    let mock = Arc::new(MockHttpClient::new());
    let ctx = context(mock, TOKEN);
    let value = tool("cloudflare_list_advanced_services")
        .call(args(&[zone_arg()]), &ctx)
        .await;
    assert_eq!(
        value,
        json!({"workers_count": 0, "load_balancers_count": 0, "load_balancers": []})
    );
}

// ---------------------------------------------------------------------------
// Defaults and pagination
// ---------------------------------------------------------------------------

#[tokio::test]
async fn pagination_defaults_and_clamps_match_upstream() {
    let accounts_url = url("/accounts");
    let mock = Arc::new(
        MockHttpClient::new()
            .with_response(
                &url("/zones"),
                200,
                full_envelope(json!([]), json!({})).to_string(),
            )
            .with_response(
                &url(&format!("/zones/{ZONE}/dns_records")),
                200,
                full_envelope(json!([]), json!({})).to_string(),
            )
            .with_response(
                &url(&format!("/zones/{ZONE}/firewall/events")),
                200,
                envelope(json!([])).to_string(),
            )
            .with_response(
                &url(&format!("/accounts/{ACCOUNT}/audit_logs")),
                200,
                envelope(json!([])).to_string(),
            )
            .with_response(
                &accounts_url,
                200,
                full_envelope(json!([]), json!({})).to_string(),
            ),
    );
    let ctx = context(mock.clone(), TOKEN);

    let value = tool("cloudflare_list_zones").call(Map::new(), &ctx).await;
    assert_eq!(
        value,
        json!({"zones": [], "page": 1, "per_page": 20, "total": 0})
    );
    let value = tool("cloudflare_list_dns_records")
        .call(args(&[zone_arg()]), &ctx)
        .await;
    assert_eq!(
        value,
        json!({"records": [], "zone_id": ZONE, "page": 1, "per_page": 20, "total": 0})
    );
    tool("cloudflare_list_firewall_events")
        .call(args(&[zone_arg()]), &ctx)
        .await;
    tool("cloudflare_list_audit_logs")
        .call(args(&[("account_id", json!(ACCOUNT))]), &ctx)
        .await;
    let value = tool("cloudflare_list_accounts")
        .call(Map::new(), &ctx)
        .await;
    assert_eq!(
        value,
        json!({"accounts": [], "total": 0, "page": 1, "per_page": 20})
    );

    let requests = mock.requests();
    assert_eq!(requests[0].query, q(&[("page", "1"), ("per_page", "20")]));
    assert_eq!(requests[1].query, q(&[("page", "1"), ("per_page", "20")]));
    assert_eq!(requests[2].query, q(&[("per_page", "10")]));
    assert_eq!(requests[3].query, q(&[("per_page", "20")]));
    assert_eq!(requests[4].query, q(&[("page", "1"), ("per_page", "20")]));
}

#[tokio::test]
async fn list_accounts_echoes_the_unclamped_per_page() {
    let mock = Arc::new(
        MockHttpClient::new().with_response(
            &url("/accounts"),
            200,
            full_envelope(
                json!([{"id": ACCOUNT, "name": "Main", "status": "active"}]),
                json!({"count": 1}),
            )
            .to_string(),
        ),
    );
    let ctx = context(mock.clone(), TOKEN);
    let value = tool("cloudflare_list_accounts")
        .call(args(&[("page", json!(3)), ("per_page", json!(80))]), &ctx)
        .await;
    assert_eq!(
        value,
        json!({
            "accounts": [{"id": ACCOUNT, "name": "Main", "status": "active"}],
            "total": 1,
            "page": 3,
            "per_page": 80,
        })
    );
    assert_eq!(
        mock.requests()[0].query,
        q(&[("page", "3"), ("per_page", "50")])
    );
}
