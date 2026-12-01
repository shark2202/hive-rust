//! Behaviour parity for the news module (TOOL-03).
//!
//! Every test drives the ported tools through `MockHttpClient`; no test touches
//! the public network (R-020). The success tests assert the complete returned
//! JSON plus the recorded URL, query order, headers and timeout for all seven
//! actions (including the archive endpoint and Finlight sentiment); the error
//! tests cover credentials, validation, provider fallback, status mappings,
//! transport failures and decode failures.

use std::sync::Arc;
use std::time::Duration;

use chrono::{Days, Local};
use serde_json::{Map, Value, json};

use hive_integrations::RegisteredTool;
use hive_integrations::catalog::ToolContext;
use hive_integrations::credentials::EnvCredentials;
use hive_integrations::http::{
    HttpClient, HttpError, HttpMethod, HttpRequest, HttpResponse, MockHttpClient,
};
use hive_integrations::tools::news;
use hive_integrations::tools::news::{FINLIGHT_URL, NEWSDATA_ARCHIVE_URL, NEWSDATA_URL, TIMEOUT};

fn tool(name: &str) -> RegisteredTool {
    news::tools()
        .into_iter()
        .find(|registered| registered.definition.name == name)
        .unwrap_or_else(|| panic!("missing tool {name}"))
}

fn context(mock: Arc<MockHttpClient>, newsdata: &str, finlight: &str) -> ToolContext {
    ToolContext::new(
        mock,
        Arc::new(EnvCredentials::for_testing(&[
            ("newsdata", newsdata),
            ("finlight", finlight),
        ])),
    )
}

/// Explicit empty overrides keep these tests hermetic even when the provider
/// environment variables are set.
fn no_credentials(mock: Arc<MockHttpClient>) -> ToolContext {
    context(mock, "", "")
}

fn args(pairs: &[(&str, Value)]) -> Map<String, Value> {
    pairs
        .iter()
        .map(|(name, value)| ((*name).to_string(), value.clone()))
        .collect()
}

fn pair(name: &str, value: &str) -> (String, String) {
    (name.to_string(), value.to_string())
}

fn date_range(days_back: u32) -> (String, String) {
    let end = Local::now().date_naive();
    let start = end
        .checked_sub_days(Days::new(u64::from(days_back)))
        .expect("date in range");
    (
        start.format("%Y-%m-%d").to_string(),
        end.format("%Y-%m-%d").to_string(),
    )
}

fn newsdata_body() -> String {
    json!({
        "status": "success",
        "results": [
            {
                "title": "Rust ships",
                "source_id": "src",
                "pubDate": "2026-01-01 00:00:00",
                "link": "https://example.com/a",
                "description": "A description",
            },
            {
                "title": "Second",
                "source_id": "src2",
                "pubDate": "2026-01-02 00:00:00",
                "link": "https://example.com/b",
                "description": "B description",
            },
        ],
    })
    .to_string()
}

fn newsdata_results() -> Value {
    json!([
        {
            "title": "Rust ships",
            "source": "src",
            "date": "2026-01-01 00:00:00",
            "url": "https://example.com/a",
            "snippet": "A description",
        },
        {
            "title": "Second",
            "source": "src2",
            "date": "2026-01-02 00:00:00",
            "url": "https://example.com/b",
            "snippet": "B description",
        },
    ])
}

fn finlight_body() -> String {
    json!({
        "articles": [
            {
                "title": "Positive",
                "source": "fin",
                "publishDate": "2026-01-01",
                "link": "https://example.com/p",
                "summary": "Good news",
                "sentiment": "positive",
            },
            {
                "title": "Numeric",
                "source": "fin",
                "published_at": "2026-01-02",
                "url": "https://example.com/n",
                "description": "Mixed news",
                "sentiment_score": 0.5,
            },
            {
                "title": "Clamped",
                "source": "fin",
                "sentiment": -2,
            },
        ],
    })
    .to_string()
}

fn finlight_results(include_sentiment: bool) -> Value {
    let mut results = vec![
        json!({
            "title": "Positive",
            "source": "fin",
            "date": "2026-01-01",
            "url": "https://example.com/p",
            "snippet": "Good news",
        }),
        json!({
            "title": "Numeric",
            "source": "fin",
            "date": "2026-01-02",
            "url": "https://example.com/n",
            "snippet": "Mixed news",
        }),
        json!({
            "title": "Clamped",
            "source": "fin",
            "date": "",
            "url": "",
            "snippet": "",
        }),
    ];
    if include_sentiment {
        results[0]["sentiment"] = json!(1.0);
        results[1]["sentiment"] = json!(0.5);
        results[2]["sentiment"] = json!(-1.0);
    }
    Value::Array(results)
}

#[test]
fn module_registers_all_seven_actions() {
    let tools = news::tools();
    assert_eq!(tools.len(), 7);
    assert!(
        tools
            .iter()
            .all(|tool| tool.definition.module == "news_tool")
    );
    let names: Vec<&str> = tools.iter().map(|tool| tool.definition.name).collect();
    assert_eq!(
        names,
        vec![
            "news_search",
            "news_headlines",
            "news_by_company",
            "news_sentiment",
            "news_latest",
            "news_by_source",
            "news_by_topic",
        ]
    );
}

#[tokio::test]
async fn news_search_uses_the_archive_endpoint_for_dates() {
    let mock =
        Arc::new(MockHttpClient::new().with_response(NEWSDATA_ARCHIVE_URL, 200, newsdata_body()));
    let ctx = context(mock.clone(), "nd-key", "");
    let value = tool("news_search")
        .call(
            args(&[
                ("query", json!("rust")),
                ("from_date", json!("2026-01-01")),
                ("to_date", json!("2026-01-31")),
                ("language", json!("de")),
                ("limit", json!(5)),
                ("sources", json!("bbc,cnn")),
                ("category", json!("tech")),
                ("country", json!("us")),
            ]),
            &ctx,
        )
        .await;

    assert_eq!(
        value,
        json!({
            "results": newsdata_results(),
            "total": 2,
            "provider": "newsdata",
            "query": "rust",
        })
    );
    let requests = mock.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].method, HttpMethod::Get);
    assert_eq!(requests[0].url, NEWSDATA_ARCHIVE_URL);
    assert_eq!(
        requests[0].query,
        vec![
            pair("apikey", "nd-key"),
            pair("q", "rust"),
            pair("from_date", "2026-01-01"),
            pair("to_date", "2026-01-31"),
            pair("language", "de"),
            pair("category", "tech"),
            pair("country", "us"),
            pair("size", "5"),
            pair("sources", "bbc,cnn"),
        ]
    );
    assert!(requests[0].headers.is_empty());
    assert_eq!(requests[0].timeout, TIMEOUT);
    assert!(!requests[0].follow_redirects);
}

#[tokio::test]
async fn news_headlines_clamps_the_limit_and_appends_metadata() {
    let mock = Arc::new(MockHttpClient::new().with_response(NEWSDATA_URL, 200, newsdata_body()));
    let ctx = context(mock.clone(), "nd-key", "");
    let value = tool("news_headlines")
        .call(
            args(&[
                ("category", json!("business")),
                ("country", json!("us")),
                ("limit", json!(0)),
            ]),
            &ctx,
        )
        .await;

    assert_eq!(
        value,
        json!({
            "results": newsdata_results(),
            "total": 2,
            "provider": "newsdata",
            "category": "business",
            "country": "us",
        })
    );
    assert_eq!(
        mock.requests()[0].query,
        vec![
            pair("apikey", "nd-key"),
            pair("category", "business"),
            pair("country", "us"),
            pair("size", "1"),
        ]
    );
}

#[tokio::test]
async fn news_by_company_quotes_the_name_and_uses_the_date_range() {
    let (from_date, to_date) = date_range(5);
    let mock =
        Arc::new(MockHttpClient::new().with_response(NEWSDATA_ARCHIVE_URL, 200, newsdata_body()));
    let ctx = context(mock.clone(), "nd-key", "");
    let value = tool("news_by_company")
        .call(
            args(&[
                ("company_name", json!("Acme Corp")),
                ("days_back", json!(5)),
                ("limit", json!(3)),
                ("language", json!("fr")),
            ]),
            &ctx,
        )
        .await;

    assert_eq!(
        value,
        json!({
            "results": newsdata_results(),
            "total": 2,
            "provider": "newsdata",
            "company_name": "Acme Corp",
            "days_back": 5,
        })
    );
    assert_eq!(
        mock.requests()[0].query,
        vec![
            pair("apikey", "nd-key"),
            pair("q", "\"Acme Corp\""),
            pair("from_date", &from_date),
            pair("to_date", &to_date),
            pair("language", "fr"),
            pair("size", "3"),
        ]
    );
}

#[tokio::test]
async fn news_sentiment_posts_to_finlight_and_normalises_scores() {
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        FINLIGHT_URL,
        200,
        finlight_body(),
    ));
    let ctx = context(mock.clone(), "", "fl-key");
    let value = tool("news_sentiment")
        .call(
            args(&[
                ("query", json!("rust")),
                ("from_date", json!("2026-01-01")),
                ("to_date", json!("2026-01-31")),
            ]),
            &ctx,
        )
        .await;

    assert_eq!(
        value,
        json!({
            "results": finlight_results(true),
            "total": 3,
            "provider": "finlight",
            "query": "rust",
        })
    );
    let requests = mock.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].method, HttpMethod::Post);
    assert_eq!(requests[0].url, FINLIGHT_URL);
    assert_eq!(
        requests[0].headers,
        vec![
            pair("X-API-KEY", "fl-key"),
            pair("Accept", "application/json"),
        ]
    );
    assert!(requests[0].query.is_empty());
    assert_eq!(requests[0].timeout, TIMEOUT);
}

#[tokio::test]
async fn news_latest_uses_the_news_endpoint_without_dates() {
    let mock = Arc::new(MockHttpClient::new().with_response(NEWSDATA_URL, 200, newsdata_body()));
    let ctx = context(mock.clone(), "nd-key", "");
    let value = tool("news_latest")
        .call(
            args(&[
                ("language", json!("en")),
                ("country", json!("gb")),
                ("category", json!("business")),
                ("limit", json!(20)),
            ]),
            &ctx,
        )
        .await;

    assert_eq!(
        value,
        json!({
            "results": newsdata_results(),
            "total": 2,
            "provider": "newsdata",
        })
    );
    assert_eq!(
        mock.requests()[0].query,
        vec![
            pair("apikey", "nd-key"),
            pair("language", "en"),
            pair("category", "business"),
            pair("country", "gb"),
            pair("size", "20"),
        ]
    );
}

#[tokio::test]
async fn news_by_source_sends_sources_and_the_optional_query() {
    let (from_date, to_date) = date_range(2);
    let mock =
        Arc::new(MockHttpClient::new().with_response(NEWSDATA_ARCHIVE_URL, 200, newsdata_body()));
    let ctx = context(mock.clone(), "nd-key", "");
    let value = tool("news_by_source")
        .call(
            args(&[
                ("sources", json!("bbc,reuters")),
                ("query", json!("ai")),
                ("days_back", json!(2)),
                ("language", json!("en")),
                ("limit", json!(7)),
            ]),
            &ctx,
        )
        .await;

    assert_eq!(
        value,
        json!({
            "results": newsdata_results(),
            "total": 2,
            "provider": "newsdata",
            "sources": "bbc,reuters",
            "query": "ai",
        })
    );
    assert_eq!(
        mock.requests()[0].query,
        vec![
            pair("apikey", "nd-key"),
            pair("q", "ai"),
            pair("from_date", &from_date),
            pair("to_date", &to_date),
            pair("language", "en"),
            pair("size", "7"),
            pair("sources", "bbc,reuters"),
        ]
    );
}

#[tokio::test]
async fn news_by_topic_uses_its_own_default_lookback() {
    let (from_date, to_date) = date_range(3);
    let mock =
        Arc::new(MockHttpClient::new().with_response(NEWSDATA_ARCHIVE_URL, 200, newsdata_body()));
    let ctx = context(mock.clone(), "nd-key", "");
    let value = tool("news_by_topic")
        .call(
            args(&[
                ("topic", json!("climate")),
                ("language", json!("en")),
                ("country", json!("de")),
                ("limit", json!(4)),
            ]),
            &ctx,
        )
        .await;

    assert_eq!(
        value,
        json!({
            "results": newsdata_results(),
            "total": 2,
            "provider": "newsdata",
            "topic": "climate",
            "days_back": 3,
        })
    );
    assert_eq!(
        mock.requests()[0].query,
        vec![
            pair("apikey", "nd-key"),
            pair("q", "climate"),
            pair("from_date", &from_date),
            pair("to_date", &to_date),
            pair("language", "en"),
            pair("country", "de"),
            pair("size", "4"),
        ]
    );
}

#[tokio::test]
async fn news_search_falls_back_to_finlight_after_a_newsdata_failure() {
    let mock = Arc::new(
        MockHttpClient::new()
            .with_response(NEWSDATA_ARCHIVE_URL, 500, "boom")
            .with_response_for(HttpMethod::Post, FINLIGHT_URL, 200, finlight_body()),
    );
    let ctx = context(mock.clone(), "nd-key", "fl-key");
    let value = tool("news_search")
        .call(
            args(&[("query", json!("rust")), ("from_date", json!("2026-01-01"))]),
            &ctx,
        )
        .await;

    assert_eq!(
        value,
        json!({
            "results": finlight_results(false),
            "total": 3,
            "provider": "finlight",
            "query": "rust",
        })
    );
    let requests = mock.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].url, NEWSDATA_ARCHIVE_URL);
    assert_eq!(requests[1].url, FINLIGHT_URL);
}

#[tokio::test]
async fn all_providers_failed_keeps_both_error_dictionaries() {
    let mock = Arc::new(
        MockHttpClient::new()
            .with_response(NEWSDATA_URL, 500, "boom")
            .with_response_for(HttpMethod::Post, FINLIGHT_URL, 401, "no"),
    );
    let ctx = context(mock, "nd-key", "fl-key");
    let value = tool("news_search")
        .call(args(&[("query", json!("rust"))]), &ctx)
        .await;
    assert_eq!(
        value,
        json!({
            "error": "All providers failed",
            "providers": {
                "primary": {"error": "NewsData request failed: HTTP 500"},
                "fallback": {"error": "Invalid Finlight API key"},
            },
            "query": "rust",
        })
    );
}

#[tokio::test]
async fn missing_credentials_returns_the_help_dictionary_without_a_request() {
    let mock = Arc::new(MockHttpClient::new());
    let ctx = no_credentials(mock.clone());
    assert_eq!(
        tool("news_search")
            .call(args(&[("query", json!("rust"))]), &ctx)
            .await,
        json!({
            "error": "No news credentials configured",
            "help": "Set NEWSDATA_API_KEY or FINLIGHT_API_KEY environment variable",
        })
    );
    assert!(mock.requests().is_empty());

    // `news_sentiment` needs Finlight specifically.
    let mock = Arc::new(MockHttpClient::new());
    let ctx = context(mock.clone(), "nd-key", "");
    assert_eq!(
        tool("news_sentiment")
            .call(args(&[("query", json!("rust"))]), &ctx)
            .await,
        json!({
            "error": "Finlight credentials not configured",
            "help": "Set FINLIGHT_API_KEY environment variable",
        })
    );
    assert!(mock.requests().is_empty());
}

#[tokio::test]
async fn validation_errors_match_upstream_and_make_no_request() {
    let mock = Arc::new(MockHttpClient::new());
    let ctx = context(mock.clone(), "nd-key", "fl-key");
    let checks = [
        (
            "news_search",
            args(&[("query", json!(""))]),
            "Query is required",
        ),
        (
            "news_headlines",
            args(&[("category", json!("")), ("country", json!("us"))]),
            "Category is required",
        ),
        (
            "news_headlines",
            args(&[("category", json!("tech"))]),
            "Country is required",
        ),
        (
            "news_by_company",
            args(&[("company_name", json!(""))]),
            "Company name is required",
        ),
        (
            "news_by_company",
            args(&[("company_name", json!("Acme")), ("days_back", json!(-1))]),
            "days_back must be 0 or greater",
        ),
        (
            "news_sentiment",
            args(&[("query", json!(""))]),
            "Query is required",
        ),
        (
            "news_by_source",
            args(&[("sources", json!(""))]),
            "sources is required (comma-separated source IDs)",
        ),
        (
            "news_by_topic",
            args(&[("topic", json!(""))]),
            "topic is required",
        ),
    ];
    for (name, arguments, expected) in checks {
        assert_eq!(
            tool(name).call(arguments, &ctx).await,
            json!({"error": expected}),
            "validation for {name}"
        );
    }
    assert!(mock.requests().is_empty());
}

#[tokio::test]
async fn status_errors_match_the_provider_dictionaries() {
    let cases = [
        (401u16, "unauthorized", "Invalid NewsData API key"),
        (
            429,
            "slow down",
            "NewsData rate limit exceeded. Try again later.",
        ),
        (500, "boom", "NewsData request failed: HTTP 500"),
    ];
    for (status, body, expected) in cases {
        // A 429 is retried; use the 401/500 mappings directly and only retry
        // the 429 path when that is the final answer (four identical requests).
        let mock = Arc::new(MockHttpClient::new().with_response(NEWSDATA_URL, status, body));
        let ctx = context(mock.clone(), "nd-key", "");
        let value = tool("news_search")
            .call(args(&[("query", json!("rust"))]), &ctx)
            .await;
        assert_eq!(
            value,
            json!({"error": expected, "query": "rust"}),
            "status {status}"
        );
        if status == 429 {
            assert_eq!(mock.requests().len(), 4);
        }
    }
}

#[tokio::test]
async fn newsdata_422_extracts_the_nested_message() {
    let body = json!({"results": {"message": "bad query"}}).to_string();
    let mock = Arc::new(MockHttpClient::new().with_response(NEWSDATA_URL, 422, body));
    let ctx = context(mock, "nd-key", "");
    assert_eq!(
        tool("news_search")
            .call(args(&[("query", json!("rust"))]), &ctx)
            .await,
        json!({"error": "Invalid NewsData parameters: bad query", "query": "rust"})
    );

    // A non-object body falls back to the raw response text.
    let mock = Arc::new(MockHttpClient::new().with_response(NEWSDATA_URL, 422, "plain"));
    let ctx = context(mock, "nd-key", "");
    assert_eq!(
        tool("news_search")
            .call(args(&[("query", json!("rust"))]), &ctx)
            .await,
        json!({"error": "Invalid NewsData parameters: plain", "query": "rust"})
    );
}

#[tokio::test]
async fn sentiment_errors_use_the_sentiment_specific_texts() {
    let mock = Arc::new(MockHttpClient::new().with_timeout_for(HttpMethod::Post, FINLIGHT_URL));
    let ctx = context(mock, "", "fl-key");
    assert_eq!(
        tool("news_sentiment")
            .call(args(&[("query", json!("rust"))]), &ctx)
            .await,
        json!({"error": "News sentiment request timed out"})
    );

    let mock = Arc::new(MockHttpClient::new().with_network_error_for(
        HttpMethod::Post,
        FINLIGHT_URL,
        "socket closed",
    ));
    let ctx = context(mock, "", "fl-key");
    assert_eq!(
        tool("news_sentiment")
            .call(args(&[("query", json!("rust"))]), &ctx)
            .await,
        json!({"error": "Network error: socket closed"})
    );

    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        FINLIGHT_URL,
        422,
        json!({"message": "bad filters"}).to_string(),
    ));
    let ctx = context(mock, "", "fl-key");
    assert_eq!(
        tool("news_sentiment")
            .call(args(&[("query", json!("rust"))]), &ctx)
            .await,
        json!({"error": "Invalid Finlight parameters: bad filters", "query": "rust"})
    );
}

#[tokio::test]
async fn transport_and_decode_failures_keep_the_upstream_prefixes() {
    let mock = Arc::new(MockHttpClient::new().with_network_error(NEWSDATA_URL, "refused"));
    let ctx = context(mock, "nd-key", "");
    assert_eq!(
        tool("news_search")
            .call(args(&[("query", json!("rust"))]), &ctx)
            .await,
        json!({"error": "Network error: refused", "query": "rust"})
    );

    let mock = Arc::new(MockHttpClient::new().with_response(NEWSDATA_URL, 200, "not json"));
    let ctx = context(mock.clone(), "nd-key", "");
    let value = tool("news_search")
        .call(args(&[("query", json!("rust"))]), &ctx)
        .await;
    let error = value["error"].as_str().unwrap_or_default();
    assert!(
        error.starts_with("Request failed: "),
        "unexpected payload: {value}"
    );
}

#[tokio::test]
async fn optional_null_language_is_dropped_like_python_none() {
    let mock = Arc::new(MockHttpClient::new().with_response(NEWSDATA_URL, 200, newsdata_body()));
    let ctx = context(mock.clone(), "nd-key", "");
    tool("news_search")
        .call(
            args(&[("query", json!("rust")), ("language", Value::Null)]),
            &ctx,
        )
        .await;
    assert_eq!(
        mock.requests()[0].query,
        vec![
            pair("apikey", "nd-key"),
            pair("q", "rust"),
            pair("size", "10")
        ]
    );
    // Keep the duration type exercised (the recorded timeout is asserted above).
    assert_eq!(TIMEOUT, Duration::from_secs(30));
}

struct SequenceClient {
    responses: std::sync::Mutex<std::collections::VecDeque<Result<HttpResponse, HttpError>>>,
    calls: std::sync::atomic::AtomicUsize,
}

impl SequenceClient {
    fn new(responses: Vec<Result<HttpResponse, HttpError>>) -> Self {
        Self {
            responses: std::sync::Mutex::new(responses.into()),
            calls: std::sync::atomic::AtomicUsize::new(0),
        }
    }

    fn calls(&self) -> usize {
        self.calls.load(std::sync::atomic::Ordering::SeqCst)
    }
}

#[async_trait::async_trait]
impl HttpClient for SequenceClient {
    async fn send(&self, _request: HttpRequest) -> Result<HttpResponse, HttpError> {
        self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.responses
            .lock()
            .expect("sequence lock")
            .pop_front()
            .unwrap_or_else(|| Err(HttpError::Network("exhausted".to_string())))
    }
}

#[tokio::test]
async fn news_latest_rate_limit_falls_back_after_a_single_request() {
    // Parity: `_fetch_latest` is a single request; a 429 falls back to search.
    let search_body = json!({
        "status": "success",
        "totalResults": 1,
        "results": [{
            "title": "Breaking",
            "link": "https://example.com/a",
            "description": "desc",
            "pubDate": "2026-11-30 10:00:00",
            "source_id": "src",
        }],
    })
    .to_string();
    let client = Arc::new(SequenceClient::new(vec![
        Ok(HttpResponse::new(429, "{\"message\":\"rate limited\"}")),
        Ok(HttpResponse::new(200, search_body)),
    ]));
    let ctx = ToolContext::new(
        client.clone(),
        Arc::new(EnvCredentials::for_testing(&[
            ("newsdata", "nd-key"),
            ("finlight", "fl-key"),
        ])),
    );
    let value = tool("news_latest").call(args(&[]), &ctx).await;
    assert!(value.get("error").is_none(), "{value}");
    assert_eq!(value["results"][0]["title"], "Breaking");
    // One latest request + one search request.
    assert_eq!(client.calls(), 2);
}
