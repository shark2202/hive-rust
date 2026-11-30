//! SimilarWeb V5 traffic and competitor insights.
//!
//! Trace: TOOL-03 (MAP B3d). Upstream:
//! `tools/src/aden_tools/tools/similarweb_tool/similarweb_tool.py` (29 actions).
//! Credentials: `tools/src/aden_tools/credentials/similarweb.py`
//! (`similarweb` → `SIMILARWEB_API_KEY`).
//!
//! Parity: every action GETs `https://api.similarweb.com/v5/<endpoint>` with
//! the upstream `api-key` + `Accept: application/json` headers and a 30 s
//! timeout, keeps the upstream query order (`metrics`/`country`/`granularity`
//! before the optional dates, `domain`/`web_source` after them), and returns
//! the decoded JSON body unchanged. Errors keep the upstream dictionaries: the
//! missing-key `{"error", "help"}` object, `HTTP error <status>: <body>` for
//! `status >= 400` (`raise_for_status`), and `Request failed: <message>` for
//! transport or JSON-decode failures (`except Exception`).
//!
//! Known differences: transport and decode failures carry the Rust error text
//! after the upstream `Request failed: ` prefix, and a timeout uses httpx's
//! measured `timed out` text (ADR-003 does not treat library messages as a
//! byte contract). An adapter value that is empty falls through to `None`
//! instead of re-reading the environment (hermetic tests, as in the other
//! credential-aware modules).

use std::time::Duration;

use serde_json::{Map, Value, json};

use crate::catalog::{
    ParamDef, RegisteredTool, ToolContext, ToolDef, error_object, optional_str, required_str,
};
use crate::http::HttpError;
use crate::tools::ToolFuture;

/// Upstream module name.
pub const MODULE: &str = "similarweb_tool";
/// SimilarWeb API v5 root.
pub const API_ROOT: &str = "https://api.similarweb.com/v5";
/// Upstream request timeout (`httpx.get(..., timeout=30.0)`).
pub const TIMEOUT: Duration = Duration::from_secs(30);

fn api_key(ctx: &ToolContext) -> Option<String> {
    ctx.credentials
        .get("similarweb")
        .or_else(|| std::env::var("SIMILARWEB_API_KEY").ok())
        .filter(|key| !key.is_empty())
}

fn auth_error() -> Value {
    json!({
        "error": "SimilarWeb credentials not configured",
        "help": "Set SIMILARWEB_API_KEY environment variable or configure via credential store. Get a key at https://developer.similarweb.com/",
    })
}

fn request_headers(api_key: &str) -> Vec<(&'static str, String)> {
    vec![
        ("api-key", api_key.to_string()),
        ("Accept", "application/json".to_string()),
    ]
}

fn required_arg(args: &Map<String, Value>, name: &str) -> Result<String, Value> {
    required_str(args, name).map_err(|_| error_object(format!("{name} is required")))
}

/// Upstream appends `start_date`/`end_date` only when they are truthy.
fn push_date_params(args: &Map<String, Value>, params: &mut Vec<(&'static str, String)>) {
    for name in ["start_date", "end_date"] {
        let value = optional_str(args, name, "");
        if !value.is_empty() {
            params.push((name, value));
        }
    }
}

/// Map a transport failure onto the upstream `except Exception` dictionary.
fn transport_error(error: HttpError) -> Value {
    match error {
        // Parity: `httpx.TimeoutException` stringifies to `timed out`.
        HttpError::Timeout => error_object("Request failed: timed out"),
        HttpError::Network(message) | HttpError::Other(message) => {
            error_object(format!("Request failed: {message}"))
        }
    }
}

async fn request(
    ctx: &ToolContext,
    api_key: &str,
    endpoint: &str,
    params: &[(&str, String)],
) -> Value {
    let url = format!("{API_ROOT}/{endpoint}");
    let response = match ctx
        .http
        .get(&url, params, &request_headers(api_key), TIMEOUT)
        .await
    {
        Ok(response) => response,
        Err(error) => return transport_error(error),
    };
    // Parity: `response.raise_for_status()` raises for 4xx/5xx only; a 3xx
    // falls through to `response.json()` (redirects are not followed).
    if response.status >= 400 {
        return error_object(format!("HTTP error {}: {}", response.status, response.body));
    }
    match serde_json::from_str(&response.body) {
        Ok(value) => value,
        Err(error) => error_object(format!("Request failed: {error}")),
    }
}

/// Handler factory for the actions that send only `domain`.
fn domain_only(
    endpoint: &'static str,
) -> impl Fn(Map<String, Value>, &ToolContext) -> ToolFuture + Send + Sync + 'static {
    move |args, ctx| {
        let ctx = ctx.clone();
        Box::pin(async move {
            let Some(key) = api_key(&ctx) else {
                return auth_error();
            };
            let Ok(domain) = required_arg(&args, "domain") else {
                return error_object("domain is required");
            };
            request(&ctx, &key, endpoint, &[("domain", domain)]).await
        })
    }
}

/// Handler factory for `domain` + optional dates (no country).
fn domain_dates(
    endpoint: &'static str,
) -> impl Fn(Map<String, Value>, &ToolContext) -> ToolFuture + Send + Sync + 'static {
    move |args, ctx| {
        let ctx = ctx.clone();
        Box::pin(async move {
            let Some(key) = api_key(&ctx) else {
                return auth_error();
            };
            let Ok(domain) = required_arg(&args, "domain") else {
                return error_object("domain is required");
            };
            let mut params = Vec::new();
            push_date_params(&args, &mut params);
            params.push(("domain", domain));
            request(&ctx, &key, endpoint, &params).await
        })
    }
}

/// Handler factory for `country` + optional dates + `domain` (upstream order).
fn domain_country_dates(
    endpoint: &'static str,
) -> impl Fn(Map<String, Value>, &ToolContext) -> ToolFuture + Send + Sync + 'static {
    move |args, ctx| {
        let ctx = ctx.clone();
        Box::pin(async move {
            let Some(key) = api_key(&ctx) else {
                return auth_error();
            };
            let Ok(domain) = required_arg(&args, "domain") else {
                return error_object("domain is required");
            };
            let mut params = vec![("country", optional_str(&args, "country", "world"))];
            push_date_params(&args, &mut params);
            params.push(("domain", domain));
            request(&ctx, &key, endpoint, &params).await
        })
    }
}

fn handler_traffic_and_engagement(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(key) = api_key(&ctx) else {
            return auth_error();
        };
        let Ok(domain) = required_arg(&args, "domain") else {
            return error_object("domain is required");
        };
        let mut params = vec![
            (
                "metrics",
                "visits,bounce_rate,avg_visit_duration,pages_per_visit,total_page_views"
                    .to_string(),
            ),
            ("country", optional_str(&args, "country", "world")),
            ("granularity", optional_str(&args, "granularity", "monthly")),
        ];
        push_date_params(&args, &mut params);
        params.push(("domain", domain));
        params.push(("web_source", "desktop".to_string()));
        request(
            &ctx,
            &key,
            "website-analysis/websites/traffic-and-engagement",
            &params,
        )
        .await
    })
}

fn handler_top_sites_by_category(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(key) = api_key(&ctx) else {
            return auth_error();
        };
        let Ok(category) = required_arg(&args, "category") else {
            return error_object("category is required");
        };
        let params = vec![
            ("category", category),
            ("country", optional_str(&args, "country", "world")),
        ];
        request(
            &ctx,
            &key,
            "website-analysis/websites/top-sites-by-category/aggregated",
            &params,
        )
        .await
    })
}

fn handler_deduplicated_audience(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(key) = api_key(&ctx) else {
            return auth_error();
        };
        let Ok(domains) = required_arg(&args, "domains") else {
            return error_object("domains is required");
        };
        let mut params = vec![
            ("domains", domains),
            ("country", optional_str(&args, "country", "world")),
        ];
        push_date_params(&args, &mut params);
        request(
            &ctx,
            &key,
            "website-analysis/websites/deduplicated-audience",
            &params,
        )
        .await
    })
}

fn handler_audience_overlap(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(key) = api_key(&ctx) else {
            return auth_error();
        };
        let Ok(domain) = required_arg(&args, "domain") else {
            return error_object("domain is required");
        };
        let Ok(compare_to) = required_arg(&args, "compare_to") else {
            return error_object("compare_to is required");
        };
        let params = vec![("domain", domain), ("compare_to", compare_to)];
        request(
            &ctx,
            &key,
            "website-analysis/websites/audience-overlap/aggregated",
            &params,
        )
        .await
    })
}

fn handler_segment_analysis(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(key) = api_key(&ctx) else {
            return auth_error();
        };
        let Ok(segment) = required_arg(&args, "segment_id") else {
            return error_object("segment_id is required");
        };
        let mut params = vec![("country", optional_str(&args, "country", "world"))];
        push_date_params(&args, &mut params);
        params.push(("segment", segment));
        request(
            &ctx,
            &key,
            "segment-analysis/segments/traffic-and-engagement",
            &params,
        )
        .await
    })
}

fn domain_params() -> Vec<ParamDef> {
    vec![ParamDef::required("domain", "string")]
}

fn domain_dates_params() -> Vec<ParamDef> {
    vec![
        ParamDef::required("domain", "string"),
        ParamDef::optional("start_date", "string", json!(null)),
        ParamDef::optional("end_date", "string", json!(null)),
    ]
}

fn domain_country_dates_params() -> Vec<ParamDef> {
    vec![
        ParamDef::required("domain", "string"),
        ParamDef::optional("start_date", "string", json!(null)),
        ParamDef::optional("end_date", "string", json!(null)),
        ParamDef::optional("country", "string", json!("world")),
    ]
}

fn domain_definition(name: &'static str, description: &'static str) -> ToolDef {
    ToolDef::new(MODULE, name, description, domain_params())
}

fn domain_dates_definition(name: &'static str, description: &'static str) -> ToolDef {
    ToolDef::new(MODULE, name, description, domain_dates_params())
}

fn domain_country_dates_definition(name: &'static str, description: &'static str) -> ToolDef {
    ToolDef::new(MODULE, name, description, domain_country_dates_params())
}

/// Every tool in this module, in upstream registration order.
pub fn tools() -> Vec<RegisteredTool> {
    vec![
        RegisteredTool::new(
            ToolDef::new(
                MODULE,
                "similarweb_v5_traffic_and_engagement",
                "Get traffic and engagement metrics for a website using V5 API.",
                vec![
                    ParamDef::required("domain", "string"),
                    ParamDef::optional("start_date", "string", json!(null)),
                    ParamDef::optional("end_date", "string", json!(null)),
                    ParamDef::optional("country", "string", json!("world")),
                    ParamDef::optional("granularity", "string", json!("monthly")),
                ],
            ),
            handler_traffic_and_engagement,
        ),
        RegisteredTool::new(
            domain_definition(
                "similarweb_v5_website_rank",
                "Get global, country, and category ranks for a website.",
            ),
            domain_only("website-analysis/websites/website-rank"),
        ),
        RegisteredTool::new(
            domain_country_dates_definition(
                "similarweb_v5_traffic_sources",
                "Get marketing channels (traffic sources) breakdown for a website.",
            ),
            domain_country_dates("website-analysis/websites/traffic-sources"),
        ),
        RegisteredTool::new(
            domain_dates_definition(
                "similarweb_v5_geography",
                "Get traffic distribution by geography for a website.",
            ),
            domain_dates("website-analysis/websites/traffic-geography"),
        ),
        RegisteredTool::new(
            domain_definition(
                "similarweb_v5_demographics",
                "Get audience demographics (age and gender) for a website.",
            ),
            domain_only("website-analysis/websites/demographics/aggregated"),
        ),
        RegisteredTool::new(
            domain_definition(
                "similarweb_v5_company_info",
                "Get company information (HQ, industry, etc.) for a website domain.",
            ),
            domain_only("website-analysis/websites/company-info/company-info"),
        ),
        RegisteredTool::new(
            ToolDef::new(
                MODULE,
                "similarweb_v5_top_sites_by_category",
                "Get top sites in a specific category (e.g., 'Games', 'Lifestyle').",
                vec![
                    ParamDef::required("category", "string"),
                    ParamDef::optional("country", "string", json!("world")),
                ],
            ),
            handler_top_sites_by_category,
        ),
        RegisteredTool::new(
            domain_country_dates_definition(
                "similarweb_v5_referrals",
                "Get detailed referral traffic sources for a domain.",
            ),
            domain_country_dates("website-analysis/websites/referrals/aggregated"),
        ),
        RegisteredTool::new(
            domain_country_dates_definition(
                "similarweb_v5_ppc_spend",
                "Get estimated PPC spend for a website domain.",
            ),
            domain_country_dates("website-analysis/websites/ppc-spend"),
        ),
        RegisteredTool::new(
            domain_dates_definition(
                "similarweb_v5_geography_details",
                "Get detailed traffic distribution by country (aggregated).",
            ),
            domain_dates("website-analysis/websites/geography/aggregated"),
        ),
        RegisteredTool::new(
            domain_definition(
                "similarweb_v5_similar_sites",
                "Get a list of websites similar to the given domain.",
            ),
            domain_only("website-analysis/websites/similar-sites/aggregated"),
        ),
        RegisteredTool::new(
            domain_country_dates_definition(
                "similarweb_v5_ad_networks",
                "Get performance data across different ad networks for a domain.",
            ),
            domain_country_dates("website-analysis/ad-networks/aggregated"),
        ),
        RegisteredTool::new(
            domain_definition(
                "similarweb_v5_demographics_traffic",
                "Get traffic breakdown by audience demographic segments.",
            ),
            domain_only("website-analysis/websites/traffic-by-demographics/aggregated"),
        ),
        RegisteredTool::new(
            ToolDef::new(
                MODULE,
                "similarweb_v5_deduplicated_audience",
                "Get unique visitor count across multiple domains (comma-separated).",
                vec![
                    ParamDef::required("domains", "string"),
                    ParamDef::optional("start_date", "string", json!(null)),
                    ParamDef::optional("end_date", "string", json!(null)),
                    ParamDef::optional("country", "string", json!("world")),
                ],
            ),
            handler_deduplicated_audience,
        ),
        RegisteredTool::new(
            domain_definition(
                "similarweb_v5_audience_interests",
                "Get interests and categories relevant to the website's audience.",
            ),
            domain_only("website-analysis/websites/audience-interests/aggregated"),
        ),
        RegisteredTool::new(
            ToolDef::new(
                MODULE,
                "similarweb_v5_audience_overlap",
                "Get shared audience between the main domain and a comparison domain.",
                vec![
                    ParamDef::required("domain", "string"),
                    ParamDef::required("compare_to", "string"),
                ],
            ),
            handler_audience_overlap,
        ),
        RegisteredTool::new(
            domain_definition(
                "similarweb_v5_technologies",
                "Get technologies used on the website (CMS, Ads, Analytics, etc.).",
            ),
            domain_only("website-analysis/websites/technologies/aggregated"),
        ),
        RegisteredTool::new(
            domain_country_dates_definition(
                "similarweb_v5_leading_folders",
                "Get top sub-folders by traffic for a domain.",
            ),
            domain_country_dates("website-analysis/websites/pages/leading-folders/aggregated"),
        ),
        RegisteredTool::new(
            domain_country_dates_definition(
                "similarweb_v5_popular_pages",
                "Get most visited pages on the given domain.",
            ),
            domain_country_dates("website-content/pages/popular-pages/aggregated"),
        ),
        RegisteredTool::new(
            domain_country_dates_definition(
                "similarweb_v5_subdomains",
                "Get traffic breakdown by subdomain for a domain.",
            ),
            domain_country_dates("website-content/subdomains/aggregated"),
        ),
        RegisteredTool::new(
            domain_definition(
                "similarweb_v5_keyword_competitors",
                "Get organic and paid keyword competitors for a domain.",
            ),
            domain_only("website-analysis/websites/keywords-competitors/aggregated"),
        ),
        RegisteredTool::new(
            domain_definition(
                "similarweb_v5_keyword_opportunities",
                "Get keyword gap analysis and opportunities for a domain.",
            ),
            domain_only("website-analysis/websites/keywords-opportunities/aggregated"),
        ),
        RegisteredTool::new(
            domain_definition(
                "similarweb_v5_serp_features",
                "Get SERP features analysis for the domain.",
            ),
            domain_only("website-analysis/websites/keywords/serp-features"),
        ),
        RegisteredTool::new(
            domain_country_dates_definition(
                "similarweb_v5_organic_keywords",
                "Get detailed organic keyword performance for a domain.",
            ),
            domain_country_dates("website-analysis/websites/keywords/organic/aggregated"),
        ),
        RegisteredTool::new(
            domain_country_dates_definition(
                "similarweb_v5_paid_keywords",
                "Get detailed paid keyword performance for a domain.",
            ),
            domain_country_dates("website-analysis/websites/keywords/paid/aggregated"),
        ),
        RegisteredTool::new(
            domain_definition(
                "similarweb_v5_serp_players",
                "Get top websites driving search traffic for keywords (SERP players).",
            ),
            domain_only("website-analysis/websites/keywords/serp-players/aggregated"),
        ),
        RegisteredTool::new(
            domain_country_dates_definition(
                "similarweb_v5_social_referrals",
                "Get traffic distribution from social networks for a domain.",
            ),
            domain_country_dates("website-analysis/websites/social-referrals/aggregated"),
        ),
        RegisteredTool::new(
            domain_definition(
                "similarweb_v5_segments_list",
                "List custom segments available for the domain.",
            ),
            domain_only("segment-analysis/segments/describe"),
        ),
        RegisteredTool::new(
            ToolDef::new(
                MODULE,
                "similarweb_v5_segment_analysis",
                "Get traffic and engagement for a specific segment ID.",
                vec![
                    ParamDef::required("segment_id", "string"),
                    ParamDef::optional("start_date", "string", json!(null)),
                    ParamDef::optional("end_date", "string", json!(null)),
                    ParamDef::optional("country", "string", json!("world")),
                ],
            ),
            handler_segment_analysis,
        ),
    ]
}
