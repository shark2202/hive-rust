//! Behaviour parity for the scanner batch (C2/C4): subdomain enumeration,
//! open-meteo error paths and query encoding, and the risk scorer pipeline.

use std::sync::Arc;
use std::time::Duration;

use serde_json::{Map, Value, json};

use hive_integrations::catalog::ToolContext;
use hive_integrations::credentials::NoCredentials;
use hive_integrations::http::MockHttpClient;
use hive_integrations::tools::{openmeteo, risk_scorer, subdomain};

fn context(mock: impl Into<Arc<MockHttpClient>>) -> ToolContext {
    ToolContext::new(mock.into(), Arc::new(NoCredentials))
}

fn args(pairs: &[(&str, Value)]) -> Map<String, Value> {
    pairs
        .iter()
        .map(|(name, value)| ((*name).to_string(), value.clone()))
        .collect()
}

#[tokio::test]
async fn subdomain_enumerate_filters_sorts_and_flags_interesting() {
    let body = json!([
        {"name_value": "api.example.com\nwww.example.com"},
        {"name_value": "*.example.com"},
        {"name_value": "other.com"},
        {"name_value": "DEV.example.com"},
        {"name_value": "example.com"}
    ])
    .to_string();
    let mock = Arc::new(MockHttpClient::new().with_response(subdomain::CRT_SH_URL, 200, body));
    let ctx = context(mock.clone());

    let value =
        subdomain::enumerate(&args(&[("domain", json!("https://example.com/"))]), &ctx).await;
    assert_eq!(
        value,
        json!({
            "domain": "example.com",
            "source": "crt.sh (Certificate Transparency)",
            "total_found": 4,
            "subdomains": ["api.example.com", "dev.example.com", "example.com", "www.example.com"],
            "interesting": [
                {
                    "subdomain": "api.example.com",
                    "reason": "API subdomain discovered — potential attack surface",
                    "severity": "low",
                    "remediation": "Ensure API is properly authenticated and rate-limited.",
                },
                {
                    "subdomain": "dev.example.com",
                    "reason": "Development environment exposed publicly",
                    "severity": "medium",
                    "remediation": "Restrict development servers to internal access only.",
                }
            ],
            "grade_input": {
                "no_dev_staging_exposed": false,
                "no_admin_exposed": true,
                "reasonable_surface_area": true,
            },
        })
    );

    let requests = mock.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(
        requests[0].query,
        vec![
            ("q".to_string(), "%.example.com".to_string()),
            ("output".to_string(), "json".to_string()),
        ]
    );
    assert_eq!(requests[0].timeout, Duration::from_secs(30));
}

#[tokio::test]
async fn subdomain_enumerate_truncates_to_max_results() {
    let body = json!([
        {"name_value": "a.example.com"},
        {"name_value": "b.example.com"},
        {"name_value": "c.example.com"}
    ])
    .to_string();
    let ctx = context(MockHttpClient::new().with_response(subdomain::CRT_SH_URL, 200, body));
    let value = subdomain::enumerate(
        &args(&[("domain", json!("example.com")), ("max_results", json!(2))]),
        &ctx,
    )
    .await;
    assert_eq!(
        value["subdomains"],
        json!(["a.example.com", "b.example.com"])
    );
    assert_eq!(value["total_found"], 2);
}

#[tokio::test]
async fn subdomain_enumerate_error_paths_match_upstream() {
    let ctx_500 = context(MockHttpClient::new().with_response(subdomain::CRT_SH_URL, 500, "boom"));
    assert_eq!(
        subdomain::enumerate(&args(&[("domain", json!("example.com"))]), &ctx_500).await,
        json!({"error": "crt.sh returned HTTP 500", "domain": "example.com"})
    );

    let ctx_timeout = context(MockHttpClient::new().with_timeout(subdomain::CRT_SH_URL));
    assert_eq!(
        subdomain::enumerate(&args(&[("domain", json!("example.com"))]), &ctx_timeout).await,
        json!({
            "error": "crt.sh request timed out (try again later)",
            "domain": "example.com",
        })
    );

    let ctx_network =
        context(MockHttpClient::new().with_network_error(subdomain::CRT_SH_URL, "dns failure"));
    assert_eq!(
        subdomain::enumerate(&args(&[("domain", json!("example.com"))]), &ctx_network).await,
        json!({"error": "CT log query failed: dns failure", "domain": "example.com"})
    );
}

#[tokio::test]
async fn openmeteo_timeout_returns_upstream_text() {
    let ctx = context(MockHttpClient::new().with_timeout(openmeteo::URL));
    assert_eq!(
        openmeteo::current_weather(
            &args(&[("latitude", json!(52.52)), ("longitude", json!(13.41))]),
            &ctx
        )
        .await,
        json!({"error": "timed out"})
    );
}

#[tokio::test]
async fn openmeteo_encodes_integral_floats_like_python() {
    let mock = Arc::new(MockHttpClient::new().with_response(
        openmeteo::URL,
        200,
        r#"{"current_weather": {}}"#,
    ));
    let ctx = context(mock.clone());
    let _ = openmeteo::current_weather(
        &args(&[("latitude", json!(52.0)), ("longitude", json!(-74.01))]),
        &ctx,
    )
    .await;
    let requests = mock.requests();
    assert_eq!(
        requests[0].query,
        vec![
            ("latitude".to_string(), "52.0".to_string()),
            ("longitude".to_string(), "-74.01".to_string()),
            ("current_weather".to_string(), "true".to_string()),
        ]
    );
}

#[tokio::test]
async fn openmeteo_forecast_day_boundaries() {
    let mock = Arc::new(MockHttpClient::new().with_response(openmeteo::URL, 200, "{}"));
    for days in [1i64, 16] {
        let ctx = context(mock.clone());
        let value = openmeteo::forecast(
            &args(&[
                ("latitude", json!(1.0)),
                ("longitude", json!(2.0)),
                ("days", json!(days)),
            ]),
            &ctx,
        )
        .await;
        assert!(
            value.get("error").is_none(),
            "days={days} rejected: {value}"
        );
    }
    for days in [0i64, 17] {
        let ctx = context(MockHttpClient::new());
        let value = openmeteo::forecast(
            &args(&[
                ("latitude", json!(1.0)),
                ("longitude", json!(2.0)),
                ("days", json!(days)),
            ]),
            &ctx,
        )
        .await;
        assert_eq!(
            value,
            json!({"error": "days must be between 1 and 16"}),
            "days={days}"
        );
    }
}

#[test]
fn risk_score_pipeline_from_scan_outputs() {
    let ssl = json!({
        "grade_input": {
            "tls_version_ok": true,
            "cert_valid": true,
            "cert_expiring_soon": false,
            "strong_cipher": true,
            "self_signed": false
        }
    })
    .to_string();
    let headers = json!({
        "grade_input": {
            "hsts": false,
            "csp": false,
            "x_frame_options": true,
            "x_content_type_options": true,
            "referrer_policy": true,
            "permissions_policy": true,
            "no_leaky_headers": true
        }
    })
    .to_string();
    let subdomains = json!({
        "grade_input": {
            "no_dev_staging_exposed": true,
            "no_admin_exposed": true,
            "reasonable_surface_area": true
        }
    })
    .to_string();

    let value = risk_scorer::score(&args(&[
        ("ssl_results", json!(ssl)),
        ("headers_results", json!(headers)),
        ("subdomain_results", json!(subdomains)),
    ]));
    // ssl=100, headers=100-(20+20)=60, attack_surface=100; dns/network/tech skipped.
    // weighted = (100*0.20 + 60*0.20 + 100*0.15) / 0.55 = 47/0.55 = 85.45… → 85
    assert_eq!(value["categories"]["ssl_tls"]["score"], 100);
    assert_eq!(value["categories"]["http_headers"]["score"], 60);
    assert_eq!(value["categories"]["dns_security"]["skipped"], true);
    assert_eq!(value["overall_score"], 85);
    assert_eq!(value["overall_grade"], "B");
    let risks = value["top_risks"].as_array().expect("top_risks");
    assert_eq!(risks.len(), 2);
    assert_eq!(
        risks[0],
        json!("Missing Strict-Transport-Security header (Http Headers: C)")
    );
    assert_eq!(
        risks[1],
        json!("Missing Content-Security-Policy header (Http Headers: C)")
    );
}
