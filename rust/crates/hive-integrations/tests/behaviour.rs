//! Behaviour parity for the first integration batch (C2/C4): success,
//! validation and upstream-error paths, with a deterministic HTTP transport.

use std::sync::Arc;
use std::time::Duration;

use serde_json::{Map, Value, json};

use hive_integrations::catalog::ToolContext;
use hive_integrations::credentials::NoCredentials;
use hive_integrations::http::MockHttpClient;
use hive_integrations::tools::{openmeteo, wikipedia};

const WIKI_URL: &str = "https://en.wikipedia.org/w/rest.php/v1/search/page";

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
async fn wikipedia_success_projects_pages_and_strips_html() {
    let body = json!({
        "pages": [
            {
                "title": "Rust (programming language)",
                "key": "Rust_(programming_language)",
                "description": "",
                "excerpt": "<span class=\"searchmatch\">Rust</span> is a general-purpose language"
            },
            {
                "title": "Rust",
                "key": "Rust",
                "description": "Programming language",
                "excerpt": "A language"
            }
        ]
    })
    .to_string();
    let mock = MockHttpClient::new().with_response(WIKI_URL, 200, body);
    let ctx = context(Arc::new(mock));

    let value = wikipedia::search(&args(&[("query", json!("Rust"))]), &ctx).await;
    assert_eq!(
        value,
        json!({
            "query": "Rust",
            "lang": "en",
            "count": 2,
            "results": [
                {
                    "title": "Rust (programming language)",
                    "url": "https://en.wikipedia.org/wiki/Rust_(programming_language)",
                    "description": "No description available.",
                    "snippet": "Rust is a general-purpose language",
                },
                {
                    "title": "Rust",
                    "url": "https://en.wikipedia.org/wiki/Rust",
                    "description": "Programming language",
                    "snippet": "A language",
                }
            ]
        })
    );
}

#[tokio::test]
async fn wikipedia_sends_upstream_query_headers_and_timeout() {
    let mock = Arc::new(MockHttpClient::new().with_response(WIKI_URL, 200, r#"{"pages": []}"#));
    let ctx = context(mock.clone());
    let _ = wikipedia::search(
        &args(&[
            ("query", json!("multi word")),
            ("lang", json!("de")),
            ("num_results", json!(50)),
        ]),
        &ctx,
    )
    .await;

    let requests = mock.requests();
    assert_eq!(requests.len(), 1);
    let request = &requests[0];
    assert_eq!(
        request.url,
        "https://de.wikipedia.org/w/rest.php/v1/search/page"
    );
    // num_results clamps to 10.
    assert_eq!(
        request.query,
        vec![
            ("q".to_string(), "multi word".to_string()),
            ("limit".to_string(), "10".to_string()),
        ]
    );
    assert_eq!(
        request.headers,
        vec![("User-Agent".to_string(), wikipedia::USER_AGENT.to_string())]
    );
    assert_eq!(request.timeout, Duration::from_secs(10));
}

#[tokio::test]
async fn wikipedia_error_paths_match_upstream() {
    let ctx_500 = context(MockHttpClient::new().with_response(WIKI_URL, 503, "oops"));
    assert_eq!(
        wikipedia::search(&args(&[("query", json!("x"))]), &ctx_500).await,
        json!({"error": "Wikipedia API error: 503", "query": "x"})
    );

    let ctx_network =
        context(MockHttpClient::new().with_network_error(WIKI_URL, "connection refused"));
    assert_eq!(
        wikipedia::search(&args(&[("query", json!("x"))]), &ctx_network).await,
        json!({"error": "Network error: connection refused"})
    );

    let mock = Arc::new(MockHttpClient::new());
    let ctx_empty = context(mock.clone());
    assert_eq!(
        wikipedia::search(&args(&[("query", json!(""))]), &ctx_empty).await,
        json!({"error": "Query cannot be empty"})
    );
    // No request is made for an empty query.
    assert!(mock.requests().is_empty());
}

#[tokio::test]
async fn wikipedia_invalid_json_returns_search_failed() {
    let ctx = context(MockHttpClient::new().with_response(WIKI_URL, 200, "not json"));
    let value = wikipedia::search(&args(&[("query", json!("x"))]), &ctx).await;
    let message = value["error"].as_str().expect("error string");
    assert!(
        message.starts_with("Search failed: "),
        "unexpected message: {message}"
    );
}

const OPENMETEO_URL: &str = "https://api.open-meteo.com/v1/forecast";

#[tokio::test]
async fn openmeteo_current_returns_upstream_object_verbatim() {
    let body = json!({
        "current_weather": {
            "temperature": 12.5,
            "windspeed": 3.1,
            "winddirection": 180.0,
            "weathercode": 3,
            "is_day": 1,
            "time": "2026-11-30T12:00"
        }
    })
    .to_string();
    let mock = MockHttpClient::new().with_response(OPENMETEO_URL, 200, body);
    let ctx = context(Arc::new(mock));

    let value = openmeteo::current_weather(
        &args(&[("latitude", json!(52.52)), ("longitude", json!(13.41))]),
        &ctx,
    )
    .await;
    assert_eq!(value["temperature"], json!(12.5));
    assert_eq!(value["weathercode"], json!(3));
    assert_eq!(value["time"], json!("2026-11-30T12:00"));
}

#[tokio::test]
async fn openmeteo_current_missing_object_and_status_errors() {
    let ctx_empty = context(MockHttpClient::new().with_response(OPENMETEO_URL, 200, "{}"));
    assert_eq!(
        openmeteo::current_weather(
            &args(&[("latitude", json!(1.0)), ("longitude", json!(2.0))]),
            &ctx_empty
        )
        .await,
        json!({"error": "No current weather data returned"})
    );

    let ctx_500 = context(MockHttpClient::new().with_response(OPENMETEO_URL, 500, "{}"));
    assert_eq!(
        openmeteo::current_weather(
            &args(&[("latitude", json!(1.0)), ("longitude", json!(2.0))]),
            &ctx_500
        )
        .await,
        json!({"error": "API request failed: 500"})
    );

    let ctx_network = context(MockHttpClient::new().with_network_error(OPENMETEO_URL, "dns"));
    assert_eq!(
        openmeteo::current_weather(
            &args(&[("latitude", json!(1.0)), ("longitude", json!(2.0))]),
            &ctx_network
        )
        .await,
        json!({"error": "dns"})
    );
}

#[tokio::test]
async fn openmeteo_forecast_projects_daily_arrays() {
    let body = json!({
        "daily": {
            "time": ["2026-11-30", "2026-12-01"],
            "temperature_2m_max": [10.0, 11.5],
            "temperature_2m_min": [1.0, 2.5],
            "precipitation_sum": [0.0, 3.2],
            "weathercode": [1, 61]
        }
    })
    .to_string();
    let mock = MockHttpClient::new().with_response(OPENMETEO_URL, 200, body);
    let ctx = context(Arc::new(mock));

    let value = openmeteo::forecast(
        &args(&[
            ("latitude", json!(52.52)),
            ("longitude", json!(13.41)),
            ("days", json!(2)),
        ]),
        &ctx,
    )
    .await;
    assert_eq!(
        value,
        json!({
            "dates": ["2026-11-30", "2026-12-01"],
            "temperature_max": [10.0, 11.5],
            "temperature_min": [1.0, 2.5],
            "precipitation": [0.0, 3.2],
            "weathercode": [1, 61],
        })
    );
}

#[tokio::test]
async fn openmeteo_forecast_missing_arrays_and_validation() {
    let ctx_empty = context(MockHttpClient::new().with_response(OPENMETEO_URL, 200, "{}"));
    assert_eq!(
        openmeteo::forecast(
            &args(&[("latitude", json!(1.0)), ("longitude", json!(2.0))]),
            &ctx_empty
        )
        .await,
        json!({
            "dates": [],
            "temperature_max": [],
            "temperature_min": [],
            "precipitation": [],
            "weathercode": [],
        })
    );

    let mock = Arc::new(MockHttpClient::new());
    let ctx_days = context(mock.clone());
    assert_eq!(
        openmeteo::forecast(
            &args(&[
                ("latitude", json!(1.0)),
                ("longitude", json!(2.0)),
                ("days", json!(17)),
            ]),
            &ctx_days
        )
        .await,
        json!({"error": "days must be between 1 and 16"})
    );
    assert!(mock.requests().is_empty());
}
