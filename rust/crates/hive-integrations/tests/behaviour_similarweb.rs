//! Behaviour parity for the SimilarWeb V5 module (TOOL-03, MAP B3d).
//!
//! Every test drives the ported tools through `MockHttpClient`; no test touches
//! the public network (R-020). The table-driven cases cover all 29 actions with
//! their real endpoint, query ordering, credentials header, timeout and the
//! complete returned JSON object; the error tests cover the shared paths
//! (missing credentials, 401/404/5xx, timeout, network failure, invalid JSON,
//! missing required arguments).

use std::sync::Arc;
use std::time::Duration;

use serde_json::{Map, Value, json};

use hive_integrations::RegisteredTool;
use hive_integrations::catalog::ToolContext;
use hive_integrations::credentials::EnvCredentials;
use hive_integrations::http::{HttpMethod, MockHttpClient};
use hive_integrations::tools::similarweb;

const API: &str = "https://api.similarweb.com/v5";
const KEY: &str = "sw-test-key";

fn tool(name: &str) -> RegisteredTool {
    similarweb::tools()
        .into_iter()
        .find(|registered| registered.definition.name == name)
        .unwrap_or_else(|| panic!("missing tool {name}"))
}

fn context(mock: Arc<MockHttpClient>, key: &str) -> ToolContext {
    let credentials = EnvCredentials::for_testing(&[("similarweb", key)]);
    ToolContext::new(mock, Arc::new(credentials))
}

/// Token-less context. The empty override keeps these tests hermetic even when
/// `SIMILARWEB_API_KEY` is present in the process environment.
fn no_key_context(mock: Arc<MockHttpClient>) -> ToolContext {
    context(mock, "")
}

fn args(pairs: &[(&str, Value)]) -> Map<String, Value> {
    pairs
        .iter()
        .map(|(name, value)| ((*name).to_string(), value.clone()))
        .collect()
}

fn expected_query(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    pairs
        .iter()
        .map(|(name, value)| ((*name).to_string(), (*value).to_string()))
        .collect()
}

fn expected_headers(key: &str) -> Vec<(String, String)> {
    vec![
        ("api-key".to_string(), key.to_string()),
        ("Accept".to_string(), "application/json".to_string()),
    ]
}

fn url(endpoint: &str) -> String {
    format!("{API}/{endpoint}")
}

/// One success case for one action.
struct Case {
    name: &'static str,
    endpoint: &'static str,
    args: Vec<(&'static str, Value)>,
    query: Vec<(&'static str, &'static str)>,
}

fn case(
    name: &'static str,
    endpoint: &'static str,
    args: &[(&'static str, Value)],
    query: &[(&'static str, &'static str)],
) -> Case {
    Case {
        name,
        endpoint,
        args: args.to_vec(),
        query: query.to_vec(),
    }
}

/// The upstream response for a case. Each body carries the action name so the
/// returned JSON is a distinct, per-action projection (the port returns the
/// decoded body unchanged).
fn body(name: &str) -> Value {
    json!({"tool": name, "result": {"visits": 1234, "ok": true}})
}

/// All 29 actions, exercising defaults, optional dates (present and absent),
/// custom countries and every query ordering used upstream.
fn cases() -> Vec<Case> {
    const METRICS: &str = "visits,bounce_rate,avg_visit_duration,pages_per_visit,total_page_views";
    vec![
        case(
            "similarweb_v5_traffic_and_engagement",
            "website-analysis/websites/traffic-and-engagement",
            &[
                ("domain", json!("example.com")),
                ("start_date", json!("2026-01")),
                ("end_date", json!("2026-02")),
                ("country", json!("us")),
                ("granularity", json!("weekly")),
            ],
            &[
                ("metrics", METRICS),
                ("country", "us"),
                ("granularity", "weekly"),
                ("start_date", "2026-01"),
                ("end_date", "2026-02"),
                ("domain", "example.com"),
                ("web_source", "desktop"),
            ],
        ),
        case(
            "similarweb_v5_website_rank",
            "website-analysis/websites/website-rank",
            &[("domain", json!("example.com"))],
            &[("domain", "example.com")],
        ),
        case(
            "similarweb_v5_traffic_sources",
            "website-analysis/websites/traffic-sources",
            &[
                ("domain", json!("example.com")),
                ("start_date", json!("2026-01")),
                ("country", json!("de")),
            ],
            &[
                ("country", "de"),
                ("start_date", "2026-01"),
                ("domain", "example.com"),
            ],
        ),
        case(
            "similarweb_v5_geography",
            "website-analysis/websites/traffic-geography",
            &[
                ("domain", json!("example.com")),
                ("end_date", json!("2026-03")),
            ],
            &[("end_date", "2026-03"), ("domain", "example.com")],
        ),
        case(
            "similarweb_v5_demographics",
            "website-analysis/websites/demographics/aggregated",
            &[("domain", json!("example.com"))],
            &[("domain", "example.com")],
        ),
        case(
            "similarweb_v5_company_info",
            "website-analysis/websites/company-info/company-info",
            &[("domain", json!("example.com"))],
            &[("domain", "example.com")],
        ),
        case(
            "similarweb_v5_top_sites_by_category",
            "website-analysis/websites/top-sites-by-category/aggregated",
            &[("category", json!("Games")), ("country", json!("us"))],
            &[("category", "Games"), ("country", "us")],
        ),
        case(
            "similarweb_v5_referrals",
            "website-analysis/websites/referrals/aggregated",
            &[("domain", json!("example.com"))],
            &[("country", "world"), ("domain", "example.com")],
        ),
        case(
            "similarweb_v5_ppc_spend",
            "website-analysis/websites/ppc-spend",
            &[
                ("domain", json!("example.com")),
                ("start_date", json!("2026-01")),
                ("end_date", json!("2026-02")),
                ("country", json!("fr")),
            ],
            &[
                ("country", "fr"),
                ("start_date", "2026-01"),
                ("end_date", "2026-02"),
                ("domain", "example.com"),
            ],
        ),
        case(
            "similarweb_v5_geography_details",
            "website-analysis/websites/geography/aggregated",
            &[("domain", json!("example.com"))],
            &[("domain", "example.com")],
        ),
        case(
            "similarweb_v5_similar_sites",
            "website-analysis/websites/similar-sites/aggregated",
            &[("domain", json!("example.com"))],
            &[("domain", "example.com")],
        ),
        case(
            "similarweb_v5_ad_networks",
            "website-analysis/ad-networks/aggregated",
            &[("domain", json!("example.com")), ("country", json!("us"))],
            &[("country", "us"), ("domain", "example.com")],
        ),
        case(
            "similarweb_v5_demographics_traffic",
            "website-analysis/websites/traffic-by-demographics/aggregated",
            &[("domain", json!("example.com"))],
            &[("domain", "example.com")],
        ),
        case(
            "similarweb_v5_deduplicated_audience",
            "website-analysis/websites/deduplicated-audience",
            &[
                ("domains", json!("a.com,b.com")),
                ("start_date", json!("2026-01")),
                ("country", json!("uk")),
            ],
            &[
                ("domains", "a.com,b.com"),
                ("country", "uk"),
                ("start_date", "2026-01"),
            ],
        ),
        case(
            "similarweb_v5_audience_interests",
            "website-analysis/websites/audience-interests/aggregated",
            &[("domain", json!("example.com"))],
            &[("domain", "example.com")],
        ),
        case(
            "similarweb_v5_audience_overlap",
            "website-analysis/websites/audience-overlap/aggregated",
            &[
                ("domain", json!("example.com")),
                ("compare_to", json!("other.com")),
            ],
            &[("domain", "example.com"), ("compare_to", "other.com")],
        ),
        case(
            "similarweb_v5_technologies",
            "website-analysis/websites/technologies/aggregated",
            &[("domain", json!("example.com"))],
            &[("domain", "example.com")],
        ),
        case(
            "similarweb_v5_leading_folders",
            "website-analysis/websites/pages/leading-folders/aggregated",
            &[
                ("domain", json!("example.com")),
                ("end_date", json!("2026-04")),
                ("country", json!("jp")),
            ],
            &[
                ("country", "jp"),
                ("end_date", "2026-04"),
                ("domain", "example.com"),
            ],
        ),
        case(
            "similarweb_v5_popular_pages",
            "website-content/pages/popular-pages/aggregated",
            &[
                ("domain", json!("example.com")),
                ("start_date", json!("2026-01")),
                ("end_date", json!("2026-02")),
                ("country", json!("ca")),
            ],
            &[
                ("country", "ca"),
                ("start_date", "2026-01"),
                ("end_date", "2026-02"),
                ("domain", "example.com"),
            ],
        ),
        case(
            "similarweb_v5_subdomains",
            "website-content/subdomains/aggregated",
            &[("domain", json!("example.com"))],
            &[("country", "world"), ("domain", "example.com")],
        ),
        case(
            "similarweb_v5_keyword_competitors",
            "website-analysis/websites/keywords-competitors/aggregated",
            &[("domain", json!("example.com"))],
            &[("domain", "example.com")],
        ),
        case(
            "similarweb_v5_keyword_opportunities",
            "website-analysis/websites/keywords-opportunities/aggregated",
            &[("domain", json!("example.com"))],
            &[("domain", "example.com")],
        ),
        case(
            "similarweb_v5_serp_features",
            "website-analysis/websites/keywords/serp-features",
            &[("domain", json!("example.com"))],
            &[("domain", "example.com")],
        ),
        case(
            "similarweb_v5_organic_keywords",
            "website-analysis/websites/keywords/organic/aggregated",
            &[("domain", json!("example.com")), ("country", json!("au"))],
            &[("country", "au"), ("domain", "example.com")],
        ),
        case(
            "similarweb_v5_paid_keywords",
            "website-analysis/websites/keywords/paid/aggregated",
            &[
                ("domain", json!("example.com")),
                ("start_date", json!("2026-01")),
            ],
            &[
                ("country", "world"),
                ("start_date", "2026-01"),
                ("domain", "example.com"),
            ],
        ),
        case(
            "similarweb_v5_serp_players",
            "website-analysis/websites/keywords/serp-players/aggregated",
            &[("domain", json!("example.com"))],
            &[("domain", "example.com")],
        ),
        case(
            "similarweb_v5_social_referrals",
            "website-analysis/websites/social-referrals/aggregated",
            &[
                ("domain", json!("example.com")),
                ("end_date", json!("2026-05")),
                ("country", json!("de")),
            ],
            &[
                ("country", "de"),
                ("end_date", "2026-05"),
                ("domain", "example.com"),
            ],
        ),
        case(
            "similarweb_v5_segments_list",
            "segment-analysis/segments/describe",
            &[("domain", json!("example.com"))],
            &[("domain", "example.com")],
        ),
        case(
            "similarweb_v5_segment_analysis",
            "segment-analysis/segments/traffic-and-engagement",
            &[
                ("segment_id", json!("seg-1")),
                ("start_date", json!("2026-01")),
                ("end_date", json!("2026-02")),
                ("country", json!("us")),
            ],
            &[
                ("country", "us"),
                ("start_date", "2026-01"),
                ("end_date", "2026-02"),
                ("segment", "seg-1"),
            ],
        ),
    ]
}

fn auth_error() -> Value {
    json!({
        "error": "SimilarWeb credentials not configured",
        "help": "Set SIMILARWEB_API_KEY environment variable or configure via credential store. Get a key at https://developer.similarweb.com/",
    })
}

#[test]
fn module_registers_all_29_actions() {
    let tools = similarweb::tools();
    assert_eq!(tools.len(), 29);
    assert!(
        tools
            .iter()
            .all(|tool| tool.definition.module == "similarweb_tool")
    );
}

#[tokio::test]
async fn every_action_returns_the_decoded_body_and_sends_the_upstream_request() {
    let cases = cases();
    assert_eq!(cases.len(), 29);

    for case in cases {
        let response = body(case.name);
        let url = url(case.endpoint);
        let mock = Arc::new(MockHttpClient::new().with_response(&url, 200, response.to_string()));
        let ctx = context(mock.clone(), KEY);

        let value = tool(case.name).call(args(&case.args), &ctx).await;
        assert_eq!(value, response, "returned JSON for {}", case.name);

        let requests = mock.requests();
        assert_eq!(requests.len(), 1, "request count for {}", case.name);
        assert_eq!(
            requests[0].method,
            HttpMethod::Get,
            "method for {}",
            case.name
        );
        assert_eq!(requests[0].url, url, "url for {}", case.name);
        assert_eq!(
            requests[0].query,
            expected_query(&case.query),
            "query for {}",
            case.name
        );
        assert_eq!(
            requests[0].headers,
            expected_headers(KEY),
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
    }
}

#[tokio::test]
async fn every_action_reports_missing_credentials_before_validating_arguments() {
    for case in cases() {
        let mock = Arc::new(MockHttpClient::new());
        let ctx = no_key_context(mock.clone());
        // Deliberately empty arguments: the credential guard runs first
        // (`_get_api_key` precedes parameter construction upstream).
        let value = tool(case.name).call(Map::new(), &ctx).await;
        assert_eq!(value, auth_error(), "auth error for {}", case.name);
        assert!(mock.requests().is_empty(), "network for {}", case.name);
    }
}

#[tokio::test]
async fn every_action_maps_401_404_and_5xx_to_the_upstream_http_error_dictionary() {
    for case in cases() {
        let url = url(case.endpoint);
        for (status, text) in [(401u16, "unauthorized"), (404, "not found"), (500, "boom")] {
            let mock = Arc::new(MockHttpClient::new().with_response(&url, status, text));
            let ctx = context(mock, KEY);
            let value = tool(case.name).call(args(&case.args), &ctx).await;
            assert_eq!(
                value,
                json!({"error": format!("HTTP error {status}: {text}")}),
                "status {status} for {}",
                case.name
            );
        }
    }
}

#[tokio::test]
async fn every_action_maps_timeouts_to_the_upstream_request_failed_dictionary() {
    for case in cases() {
        let mock = Arc::new(MockHttpClient::new().with_timeout(&url(case.endpoint)));
        let ctx = context(mock, KEY);
        let value = tool(case.name).call(args(&case.args), &ctx).await;
        assert_eq!(
            value,
            json!({"error": "Request failed: timed out"}),
            "timeout for {}",
            case.name
        );
    }
}

#[tokio::test]
async fn network_failures_and_invalid_json_keep_the_request_failed_prefix() {
    let case = &cases()[0];
    let mock = Arc::new(
        MockHttpClient::new().with_network_error(&url(case.endpoint), "connection refused"),
    );
    let ctx = context(mock, KEY);
    let value = tool(case.name).call(args(&case.args), &ctx).await;
    assert_eq!(
        value,
        json!({"error": "Request failed: connection refused"})
    );

    let mock = Arc::new(MockHttpClient::new().with_response(&url(case.endpoint), 200, "not json"));
    let ctx = context(mock, KEY);
    let value = tool(case.name).call(args(&case.args), &ctx).await;
    let error = value["error"].as_str().unwrap_or_default();
    assert!(
        value.get("error").is_some() && error.starts_with("Request failed: "),
        "unexpected invalid-JSON payload: {value}"
    );
}

#[tokio::test]
async fn missing_required_arguments_are_reported_without_a_request() {
    let mock = Arc::new(MockHttpClient::new());
    let ctx = context(mock.clone(), KEY);
    let checks = [
        (
            "similarweb_v5_website_rank",
            Map::new(),
            "domain is required",
        ),
        (
            "similarweb_v5_top_sites_by_category",
            args(&[("country", json!("us"))]),
            "category is required",
        ),
        (
            "similarweb_v5_deduplicated_audience",
            args(&[("country", json!("us"))]),
            "domains is required",
        ),
        (
            "similarweb_v5_audience_overlap",
            args(&[("domain", json!("example.com"))]),
            "compare_to is required",
        ),
        (
            "similarweb_v5_segment_analysis",
            args(&[("country", json!("us"))]),
            "segment_id is required",
        ),
    ];
    for (name, arguments, expected) in checks {
        let value = tool(name).call(arguments, &ctx).await;
        assert_eq!(value, json!({"error": expected}), "missing args for {name}");
    }
    assert!(mock.requests().is_empty());
}
