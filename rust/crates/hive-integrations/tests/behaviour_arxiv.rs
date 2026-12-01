//! Behaviour parity for the arXiv module (TOOL-03): Atom feed parsing,
//! search query construction, `max_results` boundaries, the error dictionaries
//! and the binary PDF download (host rewrite, filename sanitisation, content
//! type check, `Content-Type`/status handling).
//!
//! Every test drives the ported tool through `MockHttpClient`; no test touches
//! the public network (R-020). Assertions compare the complete returned JSON
//! object and the recorded request URL, query, headers and timeout.

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Map, Value, json};

use hive_integrations::RegisteredTool;
use hive_integrations::catalog::ToolContext;
use hive_integrations::credentials::NoCredentials;
use hive_integrations::http::{
    HttpClient, HttpError, HttpMethod, HttpRequest, HttpResponse, MockHttpClient,
};
use hive_integrations::tools::arxiv;
use hive_integrations::tools::arxiv::{API_URL, DOWNLOAD_TIMEOUT, REQUEST_TIMEOUT};

const FEED: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<feed xmlns="http://www.w3.org/2005/Atom" xmlns:arxiv="http://arxiv.org/schemas/atom">
  <title type="html">ArXiv Query</title>
  <id>http://arxiv.org/api/query</id>
  <updated>2021-07-12T00:00:00Z</updated>
  <entry>
    <id>http://arxiv.org/abs/1706.03762v7</id>
    <updated>2021-07-12T00:00:00Z</updated>
    <published>2017-06-12T17:57:34Z</published>
    <title>Attention Is All
      You Need</title>
    <summary>Line one.
Line two.</summary>
    <author><name>Ashish Vaswani</name></author>
    <author><name>Noam Shazeer</name></author>
    <link href="http://arxiv.org/abs/1706.03762v7" rel="alternate" type="text/html"/>
    <link title="pdf" href="http://arxiv.org/pdf/1706.03762v7" rel="related" type="application/pdf"/>
    <arxiv:primary_category xmlns:arxiv="http://arxiv.org/schemas/atom" term="cs.CL" scheme="http://arxiv.org/schemas/atom"/>
    <category term="cs.CL" scheme="http://arxiv.org/schemas/atom"/>
    <category term="cs.AI" scheme="http://arxiv.org/schemas/atom"/>
  </entry>
  <entry>
    <id>https://arxiv.org/abs/2107.05580v1</id>
    <updated>2021-07-12T00:00:00Z</updated>
    <published>2021-07-12T00:00:00Z</published>
    <title>A Second Paper</title>
    <summary>Single line.</summary>
    <author><name>Jane Doe</name></author>
    <link title="pdf" href="https://arxiv.org/pdf/2107.05580v1" rel="related" type="application/pdf"/>
    <category term="cs.LG" scheme="http://arxiv.org/schemas/atom"/>
  </entry>
</feed>"#;

const FEED_RETRY: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<feed xmlns="http://www.w3.org/2005/Atom">
  <entry>
    <id>http://arxiv.org/abs/9999.00001v1</id>
    <published>2026-01-01T00:00:00Z</published>
    <title>Retry Paper</title>
    <summary>s</summary>
    <author><name>A</name></author>
    <category term="cs.AI" scheme="http://arxiv.org/schemas/atom"/>
    <link title="pdf" href="http://arxiv.org/pdf/9999.00001v1" rel="related" type="application/pdf"/>
  </entry>
</feed>"#;

const FEED_DOWNLOAD: &str = r#"<?xml version="1.0"?>
<feed xmlns="http://www.w3.org/2005/Atom" xmlns:arxiv="http://arxiv.org/schemas/atom">
  <entry>
    <id>http://arxiv.org/abs/2207.13219v4</id>
    <published>2022-07-26T00:00:00Z</published>
    <title>A Great Paper</title>
    <summary>Abstract.</summary>
    <author><name>Alice</name></author>
    <link title="pdf" href="http://arxiv.org/pdf/2207.13219v4" rel="related" type="application/pdf"/>
    <category term="cs.AI" scheme="http://arxiv.org/schemas/atom"/>
  </entry>
</feed>"#;

const FEED_NO_PDF: &str = r#"<?xml version="1.0"?>
<feed xmlns="http://www.w3.org/2005/Atom">
  <entry>
    <id>http://arxiv.org/abs/1234.5678v1</id>
    <published>2020-01-01T00:00:00Z</published>
    <title>No PDF</title>
    <summary>Abstract.</summary>
    <author><name>Bob</name></author>
    <category term="cs.AI" scheme="http://arxiv.org/schemas/atom"/>
  </entry>
</feed>"#;

const FEED_EMPTY: &str = r#"<?xml version="1.0"?>
<feed xmlns="http://www.w3.org/2005/Atom"></feed>"#;

fn tool(name: &str) -> RegisteredTool {
    arxiv::tools()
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

fn pair(name: &str, value: &str) -> (String, String) {
    (name.to_string(), value.to_string())
}

fn search_query(
    query: &str,
    id_list: &str,
    sort_by: &str,
    sort_order: &str,
) -> Vec<(String, String)> {
    vec![
        pair("search_query", query),
        pair("id_list", id_list),
        pair("sortBy", sort_by),
        pair("sortOrder", sort_order),
        pair("start", "0"),
        pair("max_results", "100"),
    ]
}

fn user_agent() -> Vec<(String, String)> {
    vec![pair("user-agent", "arxiv.py/2.3.2")]
}

fn content_type(value: &str) -> Vec<(String, String)> {
    vec![pair("Content-Type", value)]
}

#[tokio::test]
async fn search_parses_atom_entries_and_sends_upstream_query() {
    let mock = Arc::new(MockHttpClient::new().with_response(API_URL, 200, FEED));
    let ctx = context(mock.clone());

    let value = tool("search_papers")
        .call(
            args(&[
                ("query", json!("multi-agent systems")),
                ("max_results", json!(10)),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(
        value,
        json!({
            "success": true,
            "query": "multi-agent systems",
            "id_list": [],
            "results": [
                {
                    "id": "1706.03762v7",
                    "title": "Attention Is All You Need",
                    "summary": "Line one. Line two.",
                    "published": "2017-06-12",
                    "authors": ["Ashish Vaswani", "Noam Shazeer"],
                    "pdf_url": "http://arxiv.org/pdf/1706.03762v7",
                    "categories": ["cs.CL", "cs.AI"],
                },
                {
                    "id": "2107.05580v1",
                    "title": "A Second Paper",
                    "summary": "Single line.",
                    "published": "2021-07-12",
                    "authors": ["Jane Doe"],
                    "pdf_url": "https://arxiv.org/pdf/2107.05580v1",
                    "categories": ["cs.LG"],
                },
            ],
            "total": 2,
        })
    );

    let requests = mock.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].method, HttpMethod::Get);
    assert_eq!(requests[0].url, API_URL);
    assert_eq!(
        requests[0].query,
        search_query("multi-agent systems", "", "relevance", "descending")
    );
    assert_eq!(requests[0].headers, user_agent());
    assert_eq!(requests[0].timeout, REQUEST_TIMEOUT);
}

#[tokio::test]
async fn search_accepts_id_list_only_and_truncates_results() {
    let mock = Arc::new(MockHttpClient::new().with_response(API_URL, 200, FEED));
    let ctx = context(mock.clone());

    let value = tool("search_papers")
        .call(
            args(&[
                ("query", json!("")),
                ("id_list", json!(["1706.03762", "2107.05580"])),
                ("max_results", json!(1)),
                ("sort_by", json!("submittedDate")),
                ("sort_order", json!("ascending")),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(value["success"], true);
    assert_eq!(value["query"], "");
    assert_eq!(value["id_list"], json!(["1706.03762", "2107.05580"]));
    assert_eq!(value["total"], 1);
    assert_eq!(value["results"][0]["id"], "1706.03762v7");
    assert_eq!(
        mock.requests()[0].query,
        search_query("", "1706.03762,2107.05580", "submittedDate", "ascending")
    );
}

#[tokio::test]
async fn search_requires_query_or_id_list() {
    let mock = Arc::new(MockHttpClient::new());
    let ctx = context(mock.clone());
    assert_eq!(
        tool("search_papers").call(args(&[]), &ctx).await,
        json!({
            "success": false,
            "error": "Invalid Request: You must provide either a 'query' or an 'id_list'.",
        })
    );
    assert!(mock.requests().is_empty());
}

#[tokio::test]
async fn search_handles_max_results_boundaries() {
    // max_results == 0 is falsy upstream, so `islice` applies no limit.
    let mock = Arc::new(MockHttpClient::new().with_response(API_URL, 200, FEED));
    let ctx = context(mock);
    let value = tool("search_papers")
        .call(
            args(&[("query", json!("q")), ("max_results", json!(0))]),
            &ctx,
        )
        .await;
    assert_eq!(value["total"], 2);

    // Negative limits yield an empty iterator upstream.
    let mock = Arc::new(MockHttpClient::new().with_response(API_URL, 200, FEED));
    let ctx = context(mock);
    let value = tool("search_papers")
        .call(
            args(&[("query", json!("q")), ("max_results", json!(-1))]),
            &ctx,
        )
        .await;
    assert_eq!(
        value,
        json!({"success": true, "query": "q", "id_list": [], "results": [], "total": 0})
    );
}

#[tokio::test]
async fn search_decodes_xml_entities() {
    let feed = r#"<?xml version="1.0"?>
<feed xmlns="http://www.w3.org/2005/Atom">
  <entry>
    <id>http://arxiv.org/abs/2501.00001v1</id>
    <published>2025-01-01T00:00:00Z</published>
    <title>A &amp; B &#x26; C</title>
    <summary>x &lt; y &gt; z</summary>
    <author><name>Q &amp; A</name></author>
    <category term="cs.AI" scheme="http://arxiv.org/schemas/atom"/>
  </entry>
</feed>"#;
    let mock = Arc::new(MockHttpClient::new().with_response(API_URL, 200, feed));
    let ctx = context(mock);
    let value = tool("search_papers")
        .call(args(&[("query", json!("q"))]), &ctx)
        .await;
    assert_eq!(value["results"][0]["title"], "A & B & C");
    assert_eq!(value["results"][0]["summary"], "x < y > z");
    assert_eq!(value["results"][0]["authors"], json!(["Q & A"]));
}

#[tokio::test]
async fn search_maps_http_and_transport_errors_after_retries() {
    // Persistently failing responses are retried four times (num_retries=3).
    let mock = Arc::new(MockHttpClient::new().with_response(API_URL, 500, "boom"));
    let ctx = context(mock.clone());
    assert_eq!(
        arxiv::search_with(&args(&[("query", json!("q"))]), &ctx, Duration::ZERO).await,
        json!({
            "success": false,
            "error": "arXiv specific error: HTTP error 500",
        })
    );
    assert_eq!(mock.requests().len(), 4);

    let mock = Arc::new(MockHttpClient::new().with_network_error(API_URL, "offline"));
    let ctx = context(mock.clone());
    assert_eq!(
        arxiv::search_with(&args(&[("query", json!("q"))]), &ctx, Duration::ZERO).await,
        json!({"success": false, "error": "arXiv search failed: offline"})
    );
    assert_eq!(mock.requests().len(), 4);

    let mock = Arc::new(MockHttpClient::new().with_timeout(API_URL));
    let ctx = context(mock.clone());
    assert_eq!(
        arxiv::search_with(&args(&[("query", json!("q"))]), &ctx, Duration::ZERO).await,
        json!({
            "success": false,
            "error": "arXiv search failed: request timed out",
        })
    );
    assert_eq!(mock.requests().len(), 4);
}

struct SequenceClient {
    responses: std::sync::Mutex<VecDeque<Result<HttpResponse, HttpError>>>,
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
async fn search_retries_transient_failures_and_empty_pages() {
    // 500, 500, 200 → third attempt succeeds.
    let client = Arc::new(SequenceClient::new(vec![
        Ok(HttpResponse::new(500, "boom")),
        Ok(HttpResponse::new(500, "boom")),
        Ok(HttpResponse::new(200, FEED)),
    ]));
    let ctx = ToolContext::new(client.clone(), Arc::new(NoCredentials));
    let value = arxiv::search_with(&args(&[("query", json!("q"))]), &ctx, Duration::ZERO).await;
    assert_eq!(value["success"], true);
    assert_eq!(value["total"], 2);
    assert_eq!(client.calls(), 3);

    // An empty first page is a successful empty result on the first call
    // (upstream `_results` only raises for non-first empty pages).
    let empty = r#"<?xml version="1.0"?><feed xmlns="http://www.w3.org/2005/Atom"></feed>"#;
    let client = Arc::new(SequenceClient::new(vec![Ok(HttpResponse::new(200, empty))]));
    let ctx = ToolContext::new(client.clone(), Arc::new(NoCredentials));
    let value = arxiv::search_with(&args(&[("query", json!("q"))]), &ctx, Duration::ZERO).await;
    assert_eq!(value["success"], true);
    assert_eq!(value["total"], 0);
    assert_eq!(client.calls(), 1);
}

#[tokio::test]
async fn download_retries_transient_metadata_failures() {
    let pdf = HttpResponse::new(200, "%PDF-1.4 hello").with_headers(vec![(
        "content-type".to_string(),
        "application/pdf".to_string(),
    )]);
    let client = Arc::new(SequenceClient::new(vec![
        Ok(HttpResponse::new(500, "boom")),
        Ok(HttpResponse::new(500, "boom")),
        Ok(HttpResponse::new(200, FEED_RETRY)),
        Ok(pdf),
    ]));
    let ctx = ToolContext::new(client.clone(), Arc::new(NoCredentials));
    let value = arxiv::download_with(
        &args(&[("paper_id", json!("9999.00001v1"))]),
        &ctx,
        Duration::ZERO,
    )
    .await;
    assert_eq!(value["success"], true, "{value}");
    assert_eq!(client.calls(), 4);
    // The retry test uses its own paper so it cannot race the success test
    // over the same file name (REG-107).
    assert!(
        arxiv::papers_dir()
            .join(arxiv::filename_for("Retry Paper", "9999.00001v1"))
            .exists()
    );
}

#[tokio::test]
async fn download_writes_pdf_to_the_managed_temp_directory() {
    let download_url = "http://export.arxiv.org/pdf/2207.13219v4";
    let mock = Arc::new(
        MockHttpClient::new()
            .with_response(API_URL, 200, FEED_DOWNLOAD)
            .with_bytes_response(
                download_url,
                200,
                content_type("application/pdf"),
                b"%PDF-1.4 hello".to_vec(),
            ),
    );
    let ctx = context(mock.clone());

    let value = tool("download_paper")
        .call(args(&[("paper_id", json!("2207.13219v4"))]), &ctx)
        .await;

    let expected_path =
        arxiv::papers_dir().join(arxiv::filename_for("A Great Paper", "2207.13219v4"));
    assert_eq!(
        value,
        json!({
            "success": true,
            "file_path": expected_path.to_string_lossy().into_owned(),
            "paper_id": "2207.13219v4",
        })
    );
    assert_eq!(
        std::fs::read(&expected_path).expect("downloaded PDF is written"),
        b"%PDF-1.4 hello"
    );
    let _ = std::fs::remove_file(&expected_path);

    let requests = mock.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].url, API_URL);
    assert_eq!(
        requests[0].query,
        search_query("", "2207.13219v4", "relevance", "descending")
    );
    assert_eq!(requests[0].headers, user_agent());
    assert_eq!(requests[0].timeout, REQUEST_TIMEOUT);
    assert!(!requests[0].follow_redirects);

    assert_eq!(requests[1].method, HttpMethod::Get);
    assert_eq!(requests[1].url, download_url);
    assert!(requests[1].query.is_empty());
    assert_eq!(
        requests[1].headers,
        vec![pair(
            "User-Agent",
            "Hive-Agent/1.0 (https://github.com/adenhq/hive)"
        )]
    );
    assert_eq!(requests[1].timeout, DOWNLOAD_TIMEOUT);
    assert_eq!(requests[1].timeout, Duration::from_secs(60));
    assert!(requests[1].follow_redirects);
}

#[tokio::test]
async fn download_reports_missing_paper_and_missing_pdf_url() {
    let mock = Arc::new(MockHttpClient::new().with_response(API_URL, 200, FEED_EMPTY));
    let ctx = context(mock.clone());
    assert_eq!(
        tool("download_paper")
            .call(args(&[("paper_id", json!("1234.5678v1"))]), &ctx)
            .await,
        json!({
            "success": false,
            "error": "No paper found with ID: 1234.5678v1",
        })
    );
    assert_eq!(mock.requests().len(), 1);

    let mock = Arc::new(MockHttpClient::new().with_response(API_URL, 200, FEED_NO_PDF));
    let ctx = context(mock.clone());
    assert_eq!(
        tool("download_paper")
            .call(args(&[("paper_id", json!("1234.5678v1"))]), &ctx)
            .await,
        json!({
            "success": false,
            "error": "PDF URL not available for this paper.",
        })
    );
    assert_eq!(mock.requests().len(), 1);
}

#[tokio::test]
async fn download_rejects_non_pdf_content_type() {
    let download_url = "http://export.arxiv.org/pdf/2207.13219v4";
    let mock = Arc::new(
        MockHttpClient::new()
            .with_response(API_URL, 200, FEED_DOWNLOAD)
            .with_bytes_response(
                download_url,
                200,
                content_type("text/html"),
                b"<html>error</html>".to_vec(),
            ),
    );
    let ctx = context(mock);
    let value = tool("download_paper")
        .call(args(&[("paper_id", json!("1111.22222v1"))]), &ctx)
        .await;
    assert_eq!(
        value,
        json!({
            "success": false,
            "error": "Failed during download or write: Expected PDF content but got 'text/html'. arXiv may have returned an error page.",
        })
    );
    let path = arxiv::papers_dir().join(arxiv::filename_for("A Great Paper", "1111.22222v1"));
    assert!(!path.exists());
}

#[tokio::test]
async fn download_maps_pdf_status_and_transport_errors() {
    let download_url = "http://export.arxiv.org/pdf/2207.13219v4";

    let mock = Arc::new(
        MockHttpClient::new()
            .with_response(API_URL, 200, FEED_DOWNLOAD)
            .with_bytes_response(
                download_url,
                404,
                content_type("application/pdf"),
                b"missing".to_vec(),
            ),
    );
    let ctx = context(mock);
    assert_eq!(
        tool("download_paper")
            .call(args(&[("paper_id", json!("3333.44444v1"))]), &ctx)
            .await,
        json!({
            "success": false,
            "error": format!("Failed during download or write: HTTP 404 for url: {download_url}"),
        })
    );

    let mock = Arc::new(
        MockHttpClient::new()
            .with_response(API_URL, 200, FEED_DOWNLOAD)
            .with_network_error(download_url, "connection reset"),
    );
    let ctx = context(mock);
    assert_eq!(
        tool("download_paper")
            .call(args(&[("paper_id", json!("5555.66666v1"))]), &ctx)
            .await,
        json!({
            "success": false,
            "error": "Failed during download or write: connection reset",
        })
    );

    let mock = Arc::new(
        MockHttpClient::new()
            .with_response(API_URL, 200, FEED_DOWNLOAD)
            .with_timeout(download_url),
    );
    let ctx = context(mock);
    assert_eq!(
        tool("download_paper")
            .call(args(&[("paper_id", json!("7777.88888v1"))]), &ctx)
            .await,
        json!({
            "success": false,
            "error": "Failed during download or write: request timed out",
        })
    );
}

#[tokio::test]
async fn download_maps_metadata_errors_and_requires_paper_id() {
    let mock = Arc::new(MockHttpClient::new().with_response(API_URL, 500, "boom"));
    let ctx = context(mock);
    assert_eq!(
        tool("download_paper")
            .call(args(&[("paper_id", json!("2207.13219v4"))]), &ctx)
            .await,
        json!({
            "success": false,
            "error": "arXiv library error: HTTP error 500",
        })
    );

    let mock = Arc::new(MockHttpClient::new());
    let ctx = context(mock.clone());
    assert_eq!(
        tool("download_paper").call(args(&[]), &ctx).await,
        json!({"success": false, "error": "paper_id is required"})
    );
    assert!(mock.requests().is_empty());
}

#[test]
fn filename_sanitisation_matches_upstream_rules() {
    // `re.sub(r"[^\w\s-]", "", title)`, spaces → "_", first 50 chars; id keeps
    // word chars and replaces the rest with "_".
    assert_eq!(
        arxiv::filename_for("A Great Paper!", "2207.13219v4"),
        "A_Great_Paper_2207_13219v4_.pdf"
    );
    assert_eq!(
        arxiv::filename_for(&"x".repeat(80), "1706.03762"),
        format!("{}_1706_03762_.pdf", "x".repeat(50))
    );
}
