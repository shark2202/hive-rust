//! Behaviour parity for the DuckDuckGo module (TOOL-03).
//!
//! Every test drives the ported tools through `MockHttpClient`; no test touches
//! the public network (R-020). Assertions compare the complete returned JSON
//! object and the recorded request URL, query order, headers and timeout.

use std::sync::Arc;
use std::time::Duration;

use serde_json::{Map, Value, json};

use hive_integrations::RegisteredTool;
use hive_integrations::catalog::ToolContext;
use hive_integrations::credentials::NoCredentials;
use hive_integrations::http::{HttpMethod, MockHttpClient};
use hive_integrations::tools::duckduckgo;

const HTML_ACCEPT: &str = "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8";
const JSON_ACCEPT: &str = "application/json, text/javascript, */*; q=0.01";

fn tool(name: &str) -> RegisteredTool {
    duckduckgo::tools()
        .into_iter()
        .find(|registered| registered.definition.name == name)
        .unwrap_or_else(|| panic!("missing tool {name}"))
}

fn context(mock: Arc<MockHttpClient>) -> ToolContext {
    ToolContext::new(mock, Arc::new(NoCredentials))
}

fn args(pairs: &[(&str, Value)]) -> Map<String, Value> {
    pairs
        .iter()
        .map(|(name, value)| ((*name).to_string(), value.clone()))
        .collect()
}

fn query(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    pairs
        .iter()
        .map(|(name, value)| ((*name).to_string(), (*value).to_string()))
        .collect()
}

fn html_headers() -> Vec<(String, String)> {
    vec![
        ("User-Agent".to_string(), duckduckgo::USER_AGENT.to_string()),
        ("Accept".to_string(), HTML_ACCEPT.to_string()),
        ("Accept-Language".to_string(), "en-US,en;q=0.5".to_string()),
    ]
}

fn json_headers() -> Vec<(String, String)> {
    vec![
        ("User-Agent".to_string(), duckduckgo::USER_AGENT.to_string()),
        ("Accept".to_string(), JSON_ACCEPT.to_string()),
        ("Accept-Language".to_string(), "en-US,en;q=0.5".to_string()),
    ]
}

const TEXT_HTML: &str = r#"<html><body>
<div class="result results_links results_links_deep web-result">
  <h2 class="result__title">
    <a rel="nofollow" class="result__a" href="//duckduckgo.com/l/?uddg=https%3A%2F%2Fpython.org%2F&amp;rut=abc">Python &amp; Friends</a>
  </h2>
  <a class="result__snippet" href="https://python.org/">The <b>official</b> Python site</a>
</div>
<div class="result results_links">
  <h2 class="result__title">
    <a rel="nofollow" class="result__a" href="//duckduckgo.com/l/?uddg=https%3A%2F%2Fdocs.python.org%2F3%2F&amp;rut=def">Docs</a>
  </h2>
  <a class="result__snippet" href="https://docs.python.org/3/">Learn &quot;Python&quot;</a>
</div>
</body></html>"#;

const NEWS_JSON: &str = r#"{
  "results": [
    {"title": "AI News", "url": "https://news.example/a", "source": "Example", "date": "2026-01-01", "body": "First body"},
    {"title": "Second", "url": "https://news.example/b", "source": "Other", "date": "2026-01-02", "body": "Second body"}
  ]
}"#;

const IMAGES_JSON: &str = r#"{
  "results": [
    {"title": "Sunset", "image": "https://img.example/sun.jpg", "thumbnail": "https://img.example/thumb.jpg", "source": "unsplash.com", "width": 1920, "height": 1080},
    {"title": "Missing size", "image": "https://img.example/two.jpg", "thumbnail": "https://img.example/two-thumb.jpg", "source": "example.com"}
  ]
}"#;

#[test]
fn module_registers_all_three_actions() {
    let tools = duckduckgo::tools();
    assert_eq!(tools.len(), 3);
    assert_eq!(
        tools
            .iter()
            .map(|tool| tool.definition.name)
            .collect::<Vec<_>>(),
        vec!["duckduckgo_search", "duckduckgo_news", "duckduckgo_images"]
    );
    assert!(
        tools
            .iter()
            .all(|tool| tool.definition.module == "duckduckgo_tool")
    );
}

#[tokio::test]
async fn web_search_parses_html_and_sends_the_upstream_parameters() {
    let mock =
        Arc::new(MockHttpClient::new().with_response(duckduckgo::HTML_ENDPOINT, 200, TEXT_HTML));
    let ctx = context(mock.clone());
    let value = tool("duckduckgo_search")
        .call(args(&[("query", json!("python programming"))]), &ctx)
        .await;
    assert_eq!(
        value,
        json!({
            "query": "python programming",
            "results": [
                {"title": "Python & Friends", "url": "https://python.org/", "snippet": "The official Python site"},
                {"title": "Docs", "url": "https://docs.python.org/3/", "snippet": "Learn \"Python\""},
            ],
            "count": 2,
        })
    );

    let requests = mock.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].method, HttpMethod::Get);
    assert_eq!(requests[0].url, duckduckgo::HTML_ENDPOINT);
    assert_eq!(
        requests[0].query,
        query(&[
            ("q", "python programming"),
            ("b", ""),
            ("kl", "us-en"),
            ("df", ""),
            ("kp", "-1"),
        ])
    );
    assert_eq!(requests[0].headers, html_headers());
    assert_eq!(requests[0].timeout, Duration::from_secs(10));
    assert!(!requests[0].follow_redirects);
}

#[tokio::test]
async fn web_search_options_map_to_kl_df_and_kp() {
    let mock =
        Arc::new(MockHttpClient::new().with_response(duckduckgo::HTML_ENDPOINT, 200, TEXT_HTML));
    let ctx = context(mock.clone());
    let value = tool("duckduckgo_search")
        .call(
            args(&[
                ("query", json!("rust")),
                ("max_results", json!(1)),
                ("region", json!("uk-en")),
                ("safesearch", json!("off")),
                ("timelimit", json!("w")),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(value["count"], 1);
    assert_eq!(value["results"].as_array().map(Vec::len), Some(1));
    assert_eq!(
        mock.requests()[0].query,
        query(&[
            ("q", "rust"),
            ("b", ""),
            ("kl", "uk-en"),
            ("df", "w"),
            ("kp", "-2"),
        ])
    );
}

#[tokio::test]
async fn news_uses_the_vqd_token_and_maps_every_field() {
    let mock = Arc::new(
        MockHttpClient::new()
            .with_response(
                duckduckgo::HOME_ENDPOINT,
                200,
                r#"<script>var vqd="4-1234567890";</script>"#,
            )
            .with_response(duckduckgo::NEWS_ENDPOINT, 200, NEWS_JSON),
    );
    let ctx = context(mock.clone());
    let value = tool("duckduckgo_news")
        .call(
            args(&[("query", json!("ai")), ("timelimit", json!("w"))]),
            &ctx,
        )
        .await;
    assert_eq!(
        value,
        json!({
            "query": "ai",
            "results": [
                {
                    "title": "AI News",
                    "url": "https://news.example/a",
                    "source": "Example",
                    "date": "2026-01-01",
                    "snippet": "First body",
                },
                {
                    "title": "Second",
                    "url": "https://news.example/b",
                    "source": "Other",
                    "date": "2026-01-02",
                    "snippet": "Second body",
                },
            ],
            "count": 2,
        })
    );

    let requests = mock.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].url, duckduckgo::HOME_ENDPOINT);
    assert_eq!(
        requests[0].query,
        query(&[
            ("q", "ai"),
            ("iar", "news"),
            ("ia", "news"),
            ("kl", "us-en"),
        ])
    );
    assert_eq!(requests[0].headers, html_headers());
    assert_eq!(requests[0].timeout, Duration::from_secs(10));
    assert_eq!(requests[1].url, duckduckgo::NEWS_ENDPOINT);
    assert_eq!(
        requests[1].query,
        query(&[
            ("l", "us-en"),
            ("o", "json"),
            ("noamp", "1"),
            ("q", "ai"),
            ("vqd", "4-1234567890"),
            ("df", "w"),
        ])
    );
    assert_eq!(requests[1].headers, json_headers());
    assert_eq!(requests[1].timeout, Duration::from_secs(10));
}

#[tokio::test]
async fn images_use_vqd_and_apply_safesearch_and_size_filters() {
    let mock = Arc::new(
        MockHttpClient::new()
            .with_response(duckduckgo::HOME_ENDPOINT, 200, r#"vqd="4-abcdef_123""#)
            .with_response(duckduckgo::IMAGES_ENDPOINT, 200, IMAGES_JSON),
    );
    let ctx = context(mock.clone());
    let value = tool("duckduckgo_images")
        .call(
            args(&[
                ("query", json!("neural net")),
                ("size", json!("Large")),
                ("safesearch", json!("moderate")),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(
        value,
        json!({
            "query": "neural net",
            "results": [
                {
                    "title": "Sunset",
                    "image_url": "https://img.example/sun.jpg",
                    "thumbnail_url": "https://img.example/thumb.jpg",
                    "source": "unsplash.com",
                    "width": 1920,
                    "height": 1080,
                },
                {
                    "title": "Missing size",
                    "image_url": "https://img.example/two.jpg",
                    "thumbnail_url": "https://img.example/two-thumb.jpg",
                    "source": "example.com",
                    "width": 0,
                    "height": 0,
                },
            ],
            "count": 2,
        })
    );

    let requests = mock.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(
        requests[0].query,
        query(&[
            ("q", "neural net"),
            ("iax", "images"),
            ("ia", "images"),
            ("kl", "us-en"),
        ])
    );
    assert_eq!(
        requests[1].query,
        query(&[
            ("l", "us-en"),
            ("o", "json"),
            ("q", "neural net"),
            ("vqd", "4-abcdef_123"),
            ("p", "-1"),
            ("f", ",,,,Large,,,,"),
        ])
    );
    assert_eq!(requests[1].headers, json_headers());
    assert_eq!(requests[1].timeout, Duration::from_secs(10));
}

#[tokio::test]
async fn every_action_rejects_an_empty_query_without_a_request() {
    for name in ["duckduckgo_search", "duckduckgo_news", "duckduckgo_images"] {
        let mock = Arc::new(MockHttpClient::new());
        let ctx = context(mock.clone());
        let value = tool(name).call(args(&[("query", json!(""))]), &ctx).await;
        assert_eq!(value, json!({"error": "query is required"}), "{name}");
        assert!(mock.requests().is_empty(), "{name}");
    }
}

#[tokio::test]
async fn max_results_is_clamped_to_one() {
    let mock =
        Arc::new(MockHttpClient::new().with_response(duckduckgo::HTML_ENDPOINT, 200, TEXT_HTML));
    let ctx = context(mock);
    let value = tool("duckduckgo_search")
        .call(
            args(&[("query", json!("python")), ("max_results", json!(0))]),
            &ctx,
        )
        .await;
    assert_eq!(value["count"], 1);
    assert_eq!(value["results"].as_array().map(Vec::len), Some(1));
}

#[tokio::test]
async fn transport_failures_keep_the_upstream_prefixes() {
    let mock = Arc::new(MockHttpClient::new().with_timeout(duckduckgo::HTML_ENDPOINT));
    let ctx = context(mock);
    let value = tool("duckduckgo_search")
        .call(args(&[("query", json!("python"))]), &ctx)
        .await;
    assert_eq!(
        value,
        json!({"error": "DuckDuckGo search failed: timed out"})
    );

    let mock = Arc::new(
        MockHttpClient::new().with_network_error(duckduckgo::HOME_ENDPOINT, "connection refused"),
    );
    let ctx = context(mock);
    let value = tool("duckduckgo_news")
        .call(args(&[("query", json!("ai"))]), &ctx)
        .await;
    assert_eq!(
        value,
        json!({"error": "DuckDuckGo news search failed: connection refused"})
    );

    let mock = Arc::new(
        MockHttpClient::new().with_network_error(duckduckgo::HOME_ENDPOINT, "connection reset"),
    );
    let ctx = context(mock);
    let value = tool("duckduckgo_images")
        .call(args(&[("query", json!("sunset"))]), &ctx)
        .await;
    assert_eq!(
        value,
        json!({"error": "DuckDuckGo image search failed: connection reset"})
    );
}

#[tokio::test]
async fn http_and_json_failures_are_reported() {
    let mock = Arc::new(MockHttpClient::new().with_response(
        duckduckgo::HTML_ENDPOINT,
        503,
        "unavailable",
    ));
    let ctx = context(mock);
    let value = tool("duckduckgo_search")
        .call(args(&[("query", json!("python"))]), &ctx)
        .await;
    assert_eq!(
        value,
        json!({"error": "DuckDuckGo search failed: HTTP error 503: unavailable"})
    );

    let mock = Arc::new(
        MockHttpClient::new()
            .with_response(duckduckgo::HOME_ENDPOINT, 200, r#"vqd="4-1""#)
            .with_response(duckduckgo::NEWS_ENDPOINT, 200, "not json"),
    );
    let ctx = context(mock);
    let value = tool("duckduckgo_news")
        .call(args(&[("query", json!("ai"))]), &ctx)
        .await;
    let error = value["error"].as_str().unwrap_or_default();
    assert!(
        error.starts_with("DuckDuckGo news search failed: "),
        "unexpected payload: {value}"
    );

    let mock = Arc::new(
        MockHttpClient::new()
            .with_response(duckduckgo::HOME_ENDPOINT, 200, "<html>no token</html>")
            .with_response(duckduckgo::IMAGES_ENDPOINT, 200, IMAGES_JSON),
    );
    let ctx = context(mock.clone());
    let value = tool("duckduckgo_images")
        .call(args(&[("query", json!("sunset"))]), &ctx)
        .await;
    assert_eq!(
        value,
        json!({"error": "DuckDuckGo image search failed: could not extract vqd token"})
    );
    assert_eq!(mock.requests().len(), 1);
}

#[tokio::test]
async fn optional_filters_are_omitted_when_empty() {
    let mock = Arc::new(
        MockHttpClient::new()
            .with_response(duckduckgo::HOME_ENDPOINT, 200, r#"vqd="4-1""#)
            .with_response(duckduckgo::NEWS_ENDPOINT, 200, r#"{"results":[]}"#),
    );
    let ctx = context(mock.clone());
    let value = tool("duckduckgo_news")
        .call(args(&[("query", json!("ai"))]), &ctx)
        .await;
    assert_eq!(value, json!({"query": "ai", "results": [], "count": 0}));
    assert_eq!(
        mock.requests()[1].query,
        query(&[
            ("l", "us-en"),
            ("o", "json"),
            ("noamp", "1"),
            ("q", "ai"),
            ("vqd", "4-1"),
        ])
    );

    let mock = Arc::new(
        MockHttpClient::new()
            .with_response(duckduckgo::HOME_ENDPOINT, 200, r#"vqd="4-2""#)
            .with_response(duckduckgo::IMAGES_ENDPOINT, 200, r#"{"results":[]}"#),
    );
    let ctx = context(mock.clone());
    tool("duckduckgo_images")
        .call(
            args(&[("query", json!("cat")), ("safesearch", json!("on"))]),
            &ctx,
        )
        .await;
    assert_eq!(
        mock.requests()[1].query,
        query(&[
            ("l", "us-en"),
            ("o", "json"),
            ("q", "cat"),
            ("vqd", "4-2"),
            ("p", "1"),
        ])
    );
}

#[test]
fn html_helpers_decode_entities_and_redirects() {
    assert_eq!(duckduckgo::html_unescape("A &amp; B"), "A & B");
    assert_eq!(duckduckgo::html_unescape("&#39;x&#x27;"), "'x'");
    assert_eq!(
        duckduckgo::clean_html_text("<b>A</b> &lt;tag&gt;"),
        "A <tag>"
    );
    let results = duckduckgo::parse_text_results(TEXT_HTML);
    assert_eq!(results.len(), 2);
    assert_eq!(results[0]["url"], "https://python.org/");
}
