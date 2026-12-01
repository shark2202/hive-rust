//! Behaviour parity for the web scrape module (TOOL-03).
//!
//! Every test drives the ported tool through `MockHttpClient`; no test touches
//! the public network (R-020). The tests cover the full response object, the
//! regex HTML→text cleaning (including link inlining), selector handling,
//! structured data, page-type heuristics, robots.txt, SSRF blocking, artifact
//! writing and every upstream error dictionary. Each request is checked for
//! URL, headers, timeout and redirect policy.

use std::sync::Arc;
use std::time::Duration;

use serde_json::{Map, Value, json};

use hive_integrations::catalog::ToolContext;
use hive_integrations::credentials::NoCredentials;
use hive_integrations::http::{HttpMethod, MockHttpClient};
use hive_integrations::tools::web_scrape::{BROWSER_USER_AGENT, ROBOTS_TIMEOUT, TIMEOUT, scrape};

fn context(mock: impl Into<Arc<MockHttpClient>>) -> ToolContext {
    ToolContext::new(mock.into(), Arc::new(NoCredentials))
}

fn args(pairs: &[(&str, Value)]) -> Map<String, Value> {
    pairs
        .iter()
        .map(|(name, value)| ((*name).to_string(), value.clone()))
        .collect()
}

fn headers(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    pairs
        .iter()
        .map(|(name, value)| ((*name).to_string(), (*value).to_string()))
        .collect()
}

fn expected_headers() -> Vec<(String, String)> {
    headers(&[("User-Agent", BROWSER_USER_AGENT)])
}

fn html_headers() -> Vec<(String, String)> {
    headers(&[("content-type", "text/html; charset=utf-8")])
}

fn page_html() -> String {
    r#"<html><head><title> Test &amp; Page </title>
<meta name="description" content="A description">
<meta property="og:title" content="OG Title">
<meta property="og:description" content="OG Desc">
<script type="application/ld+json">{"@type":"Article","name":"X"}</script>
</head>
<body>
<header><h1>Header Nav</h1></header>
<main>
<h1>Main Title</h1>
<p>Hello <b>world</b> &amp; <a href="/more">more</a>.</p>
<ul><li>One</li><li>Two</li></ul>
<script>noise()</script>
</main>
<footer>Footer</footer>
</body></html>"#
        .to_string()
}

fn link_page_html() -> String {
    r#"<html><body><main><p><a href="/root">root</a> <a href="next">next</a> <a href="https://other.example/x">abs</a></p></main></body></html>"#
        .to_string()
}

fn read_and_remove(saved_to: &str) -> String {
    let content = std::fs::read_to_string(saved_to).expect("artifact file readable");
    std::fs::remove_file(saved_to).expect("artifact file removable");
    content
}

#[test]
fn module_registers_the_single_action_with_the_contract_schema() {
    let tools = hive_integrations::tools::web_scrape::tools();
    assert_eq!(tools.len(), 1);
    let definition = &tools[0].definition;
    assert_eq!(definition.module, "web_scrape_tool");
    assert_eq!(definition.name, "web_scrape");
    assert_eq!(
        definition.description,
        "Scrape and extract text content from a webpage."
    );
    let shape = definition.contract_shape();
    assert_eq!(
        shape["params"],
        json!([
            {"name": "url", "type": "string", "required": true, "default": null},
            {"name": "selector", "type": "string", "required": false, "default": null},
            {"name": "include_links", "type": "boolean", "required": false, "default": false},
            {"name": "respect_robots_txt", "type": "boolean", "required": false, "default": false},
        ])
    );
}

#[tokio::test]
async fn scrapes_metadata_and_writes_the_cleaned_body() {
    const URL: &str = "https://example.com/page";
    let mock = Arc::new(MockHttpClient::new().with_response_headers(
        HttpMethod::Get,
        URL,
        200,
        html_headers(),
        page_html(),
    ));
    let ctx = context(mock.clone());

    let value = scrape(&args(&[("url", json!(URL))]), &ctx).await;

    let saved_to = value["saved_to"].as_str().expect("saved_to path");
    assert!(
        saved_to.contains("/web_scrape_") && saved_to.ends_with("_example.com.txt"),
        "unexpected artifact path: {saved_to}"
    );
    let expected_text = "Main Title\n\nHello world & more .\n\nOne\n\nTwo";
    assert_eq!(read_and_remove(saved_to), expected_text);
    assert_eq!(
        value["total_length"].as_u64(),
        Some(expected_text.chars().count() as u64)
    );

    let mut expected = json!({
        "url": URL,
        "final_url": URL,
        "title": "Test & Page",
        "description": "A description",
        "page_type": "article",
        "total_length": expected_text.chars().count(),
        "saved_to": Value::Null,
        "headings": [{"level": 1, "text": "Main Title"}],
        "structured_data": {
            "json_ld": [{"@type": "Article", "name": "X"}],
            "open_graph": {"title": "OG Title", "description": "OG Desc"},
        },
    });
    expected["saved_to"] = value["saved_to"].clone();
    assert_eq!(value, expected);

    let requests = mock.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].method, HttpMethod::Get);
    assert_eq!(requests[0].url, URL);
    assert!(requests[0].query.is_empty());
    assert_eq!(requests[0].headers, expected_headers());
    assert_eq!(requests[0].timeout, TIMEOUT);
    assert!(requests[0].follow_redirects);
}

#[tokio::test]
async fn include_links_inlines_absolute_urls_and_returns_the_link_list() {
    const URL: &str = "https://links.example.com/page";
    let mock = Arc::new(MockHttpClient::new().with_response_headers(
        HttpMethod::Get,
        URL,
        200,
        html_headers(),
        link_page_html(),
    ));
    let ctx = context(mock.clone());
    let value = scrape(
        &args(&[("url", json!(URL)), ("include_links", json!(true))]),
        &ctx,
    )
    .await;

    let expected_text = "[root](https://links.example.com/root) [next](https://links.example.com/next) [abs](https://other.example/x)";
    let saved_to = value["saved_to"].as_str().expect("saved_to path");
    assert_eq!(read_and_remove(saved_to), expected_text);
    assert_eq!(
        value["links"],
        json!([
            {"text": "root", "href": "https://links.example.com/root"},
            {"text": "next", "href": "https://links.example.com/next"},
            {"text": "abs", "href": "https://other.example/x"},
        ])
    );
    assert_eq!(
        value["total_length"].as_u64(),
        Some(expected_text.chars().count() as u64)
    );
    assert_eq!(value["page_type"], "article");
    assert_eq!(mock.requests().len(), 1);
}

#[tokio::test]
async fn selector_restricts_the_body_and_missing_selectors_error() {
    const URL: &str = "https://selector.example.com/page";
    let html = r#"<html><body><div class="content"><p>Selected &amp; text</p></div><p>Outside</p></body></html>"#;
    let mock = Arc::new(MockHttpClient::new().with_response_headers(
        HttpMethod::Get,
        URL,
        200,
        html_headers(),
        html,
    ));
    let ctx = context(mock.clone());
    let value = scrape(
        &args(&[("url", json!(URL)), ("selector", json!(".content"))]),
        &ctx,
    )
    .await;

    let saved_to = value["saved_to"].as_str().expect("saved_to path");
    assert_eq!(read_and_remove(saved_to), "Selected & text");
    assert_eq!(value["page_type"], "page");
    assert_eq!(value["title"], "");
    assert_eq!(value["description"], "");
    assert_eq!(value["headings"], json!([]));
    assert!(value.get("structured_data").is_none());
    assert!(value.get("links").is_none());

    let mock = Arc::new(MockHttpClient::new().with_response_headers(
        HttpMethod::Get,
        URL,
        200,
        html_headers(),
        html,
    ));
    let ctx = context(mock.clone());
    assert_eq!(
        scrape(
            &args(&[("url", json!(URL)), ("selector", json!(".missing"))]),
            &ctx,
        )
        .await,
        json!({
            "error": "No elements found matching selector: .missing",
            "url": URL,
            "hint": "Try a broader selector or omit selector to use auto-detection.",
        })
    );
    assert_eq!(mock.requests().len(), 1);
}

#[tokio::test]
async fn page_type_detects_listing_pages() {
    const URL: &str = "https://listing.example.com/";
    let html = r#"<html><body><article><h2>One</h2></article><article><h2>Two</h2></article><article><h2>Three</h2></article></body></html>"#;
    let mock = Arc::new(MockHttpClient::new().with_response_headers(
        HttpMethod::Get,
        URL,
        200,
        html_headers(),
        html,
    ));
    let ctx = context(mock);
    let value = scrape(&args(&[("url", json!(URL))]), &ctx).await;
    assert_eq!(value["page_type"], "listing");
    assert_eq!(
        value["headings"],
        json!([
            {"level": 2, "text": "One"},
            {"level": 2, "text": "Two"},
            {"level": 2, "text": "Three"},
        ])
    );
    let saved_to = value["saved_to"].as_str().expect("saved_to path");
    read_and_remove(saved_to);
}

#[tokio::test]
async fn normalises_scheme_less_urls_before_requesting() {
    const INPUT: &str = "plain.example.com/page";
    const URL: &str = "https://plain.example.com/page";
    let mock = Arc::new(MockHttpClient::new().with_response_headers(
        HttpMethod::Get,
        URL,
        200,
        html_headers(),
        "<html><body><main><p>Hi</p></main></body></html>",
    ));
    let ctx = context(mock.clone());
    let value = scrape(&args(&[("url", json!(INPUT))]), &ctx).await;
    assert_eq!(value["url"], URL);
    assert_eq!(value["final_url"], URL);
    assert_eq!(mock.requests()[0].url, URL);
    let saved_to = value["saved_to"].as_str().expect("saved_to path");
    assert!(saved_to.ends_with("_plain.example.com.txt"));
    read_and_remove(saved_to);
}

#[tokio::test]
async fn respects_robots_txt_before_fetching_the_page() {
    const URL: &str = "https://robots.example.com/private/page";
    let mock = Arc::new(
        MockHttpClient::new()
            .with_response(
                "https://robots.example.com/robots.txt",
                200,
                "User-agent: *\nDisallow: /private\n",
            )
            .with_response_headers(HttpMethod::Get, URL, 200, html_headers(), page_html()),
    );
    let ctx = context(mock.clone());
    assert_eq!(
        scrape(
            &args(&[("url", json!(URL)), ("respect_robots_txt", json!(true))]),
            &ctx,
        )
        .await,
        json!({
            "error": format!("Blocked by robots.txt: {URL}"),
            "url": URL,
            "skipped": true,
            "hint": "Pass respect_robots_txt=False if you have authorization to scrape this site.",
        })
    );
    let requests = mock.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].url, "https://robots.example.com/robots.txt");
    assert_eq!(requests[0].headers, expected_headers());
    assert_eq!(requests[0].timeout, ROBOTS_TIMEOUT);
    assert!(requests[0].follow_redirects);
}

#[tokio::test]
async fn allowed_robots_paths_proceed_to_the_page() {
    const URL: &str = "https://robots-ok.example.com/public/page";
    let mock = Arc::new(
        MockHttpClient::new()
            .with_response(
                "https://robots-ok.example.com/robots.txt",
                200,
                "User-agent: *\nDisallow: /private\n",
            )
            .with_response_headers(
                HttpMethod::Get,
                URL,
                200,
                html_headers(),
                "<html><body><main><p>Public</p></main></body></html>",
            ),
    );
    let ctx = context(mock.clone());
    let value = scrape(
        &args(&[("url", json!(URL)), ("respect_robots_txt", json!(true))]),
        &ctx,
    )
    .await;
    assert_eq!(value["title"], "");
    let requests = mock.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].url, "https://robots-ok.example.com/robots.txt");
    assert_eq!(requests[1].url, URL);
    assert_eq!(requests[1].timeout, TIMEOUT);
    let saved_to = value["saved_to"].as_str().expect("saved_to path");
    read_and_remove(saved_to);
}

#[tokio::test]
async fn blocks_internal_targets_before_any_request() {
    let cases = [
        (
            "http://127.0.0.1/secret",
            "Blocked: direct request to internal address (127.0.0.1)",
        ),
        (
            "https://localhost/secret",
            "Blocked: localhost resolves to internal address",
        ),
        (
            "https://[::1]/secret",
            "Blocked: direct request to internal address (::1)",
        ),
    ];
    for (url, expected) in cases {
        let mock = Arc::new(MockHttpClient::new());
        let ctx = context(mock.clone());
        assert_eq!(
            scrape(&args(&[("url", json!(url))]), &ctx).await,
            json!({
                "error": expected,
                "blocked_by_ssrf_protection": true,
                "url": url,
            }),
            "ssrf for {url}"
        );
        assert!(mock.requests().is_empty());
    }
}

#[tokio::test]
async fn status_and_content_type_errors_match_upstream() {
    const URL: &str = "https://status.example.com/page";
    let mock = Arc::new(MockHttpClient::new().with_response(URL, 403, "forbidden"));
    let ctx = context(mock);
    assert_eq!(
        scrape(&args(&[("url", json!(URL))]), &ctx).await,
        json!({
            "error": "HTTP 403: Failed to fetch URL",
            "url": URL,
            "status": 403,
            "hint": "Site likely requires auth, blocks bots, or is rate-limiting.",
        })
    );

    let mock = Arc::new(MockHttpClient::new().with_response(URL, 404, "missing"));
    let ctx = context(mock);
    assert_eq!(
        scrape(&args(&[("url", json!(URL))]), &ctx).await,
        json!({
            "error": "HTTP 404: Failed to fetch URL",
            "url": URL,
            "status": 404,
            "hint": "Resource may not exist or server may be down.",
        })
    );

    let mock = Arc::new(MockHttpClient::new().with_response_headers(
        HttpMethod::Get,
        URL,
        200,
        headers(&[("content-type", "application/json")]),
        "{}",
    ));
    let ctx = context(mock);
    assert_eq!(
        scrape(&args(&[("url", json!(URL))]), &ctx).await,
        json!({
            "error": "Skipping non-HTML content (Content-Type: application/json)",
            "url": URL,
            "skipped": true,
        })
    );
}

#[tokio::test]
async fn transport_errors_and_missing_url_match_upstream() {
    const URL: &str = "https://down.example.com/page";
    let mock = Arc::new(MockHttpClient::new().with_timeout(URL));
    let ctx = context(mock);
    assert_eq!(
        scrape(&args(&[("url", json!(URL))]), &ctx).await,
        json!({"error": "Request timed out"})
    );

    let mock = Arc::new(MockHttpClient::new().with_network_error(URL, "dns failure"));
    let ctx = context(mock);
    assert_eq!(
        scrape(&args(&[("url", json!(URL))]), &ctx).await,
        json!({"error": "Browser error: dns failure"})
    );

    let mock = Arc::new(MockHttpClient::new());
    let ctx = context(mock.clone());
    assert_eq!(
        scrape(&Map::new(), &ctx).await,
        json!({"error": "url is required"})
    );
    assert!(mock.requests().is_empty());
    assert_eq!(TIMEOUT, Duration::from_secs(30));
}
