//! arXiv tool (paper search and PDF download).
//!
//! Trace: TOOL-03. Upstream:
//! `tools/src/aden_tools/tools/arxiv_tool/arxiv_tool.py` (`search_papers`,
//! `download_paper`). The upstream module delegates to `arxiv` 2.4.0, whose
//! feed client queries `https://export.arxiv.org/api/query` and parses the
//! Atom feed.
//!
//! Parity: the search query string (`search_query`, `id_list`, `sortBy`,
//! `sortOrder`, `start=0`, `max_results=100` — the shared client's page size),
//! the `arxiv.py/2.3.2` user agent, `max_results` capped at 100, the
//! `{success, query, id_list, results, total}` envelope and item projection
//! (`id` without the `/abs/` URL prefix, whitespace-normalised title, newlines
//! in the summary replaced by spaces, date-only `published`, author names and
//! category terms), plus `download_paper`'s PDF download with the
//! `Hive-Agent/1.0` user agent, 60 s timeout, `export.arxiv.org` host rewrite,
//! upstream filename sanitisation and the process-lifetime
//! `<temp>/arxiv_papers` directory.
//!
//! Approximations (no Python runtime):
//! - the Atom feed is parsed with regular expressions instead of `feedparser`;
//!   common XML entities are decoded, but exotic feed constructs may differ;
//! - the port fetches only the first page and truncates to `max_results`
//!   (upstream may paginate when a page carries fewer than `total_results`
//!   entries; `max_results <= 100` makes one page sufficient in practice);
//! - the metadata request uses a fixed 30 s timeout (upstream `requests.get`
//!   has no timeout) and does not reproduce the 3 s inter-request delay;
//! - transport/HTTP-status messages keep the upstream prefixes but carry Rust
//!   or synthesised detail (ADR-003 does not treat library messages as bytes).

use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Duration;

use regex::Regex;
use serde_json::{Map, Value, json};

use crate::catalog::{
    ParamDef, RegisteredTool, ToolContext, ToolDef, optional_i64, optional_str, required_str,
};
use crate::http::HttpError;
use crate::tools::ToolFuture;

/// Upstream module name.
pub const MODULE: &str = "arxiv_tool";
/// arXiv Atom query endpoint (the upstream client's shared page URL).
pub const API_URL: &str = "https://export.arxiv.org/api/query";
/// Upstream shared client page size (`Client(page_size=100, ...)`).
pub const PAGE_SIZE: i64 = 100;
/// Metadata request user agent (`arxiv.py/2.3.2`).
pub const ARXIV_USER_AGENT: &str = "arxiv.py/2.3.2";
/// PDF download user agent.
pub const DOWNLOAD_USER_AGENT: &str = "Hive-Agent/1.0 (https://github.com/adenhq/hive)";
/// Metadata request bound. Upstream `requests.get` has no timeout.
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
/// PDF download timeout (`requests.get(..., timeout=60, ...)`).
pub const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(60);
/// Upstream client retry budget (`num_retries=3`).
pub const MAX_RETRIES: u32 = 3;
/// Upstream `delay_seconds=3` between attempts.
pub const RETRY_DELAY: Duration = Duration::from_secs(3);
/// Process-lifetime download directory under `std::env::temp_dir()`.
pub const DOWNLOAD_DIR: &str = "arxiv_papers";

/// Compiled feed patterns, built once per process.
struct Patterns {
    entry: Regex,
    id: Regex,
    title: Regex,
    summary: Regex,
    published: Regex,
    author: Regex,
    link: Regex,
    pdf_title: Regex,
    href: Regex,
    category: Regex,
    whitespace: Regex,
    title_clean: Regex,
    id_clean: Regex,
    numeric_entity: Regex,
}

fn patterns() -> &'static Patterns {
    static PATTERNS: OnceLock<Patterns> = OnceLock::new();
    PATTERNS.get_or_init(|| Patterns {
        entry: Regex::new(r"(?s)<entry\b[^>]*>(.*?)</entry>").expect("constant entry regex"),
        id: Regex::new(r"(?s)<id\b[^>]*>(.*?)</id>").expect("constant id regex"),
        title: Regex::new(r"(?s)<title\b[^>]*>(.*?)</title>").expect("constant title regex"),
        summary: Regex::new(r"(?s)<summary\b[^>]*>(.*?)</summary>")
            .expect("constant summary regex"),
        published: Regex::new(r"(?s)<published\b[^>]*>(.*?)</published>")
            .expect("constant published regex"),
        author: Regex::new(r"(?s)<author\b[^>]*>\s*<name\b[^>]*>(.*?)</name>")
            .expect("constant author regex"),
        link: Regex::new(r"(?s)<link\b[^>]*>").expect("constant link regex"),
        pdf_title: Regex::new(r#"\btitle\s*=\s*"pdf""#).expect("constant pdf title regex"),
        href: Regex::new(r#"\bhref\s*=\s*"([^"]*)""#).expect("constant href regex"),
        category: Regex::new(r#"(?s)<category\b[^>]*\bterm\s*=\s*"([^"]*)""#)
            .expect("constant category regex"),
        whitespace: Regex::new(r"\s+").expect("constant whitespace regex"),
        title_clean: Regex::new(r"[^\w\s-]").expect("constant title-clean regex"),
        id_clean: Regex::new(r"[^\w\s-]").expect("constant id-clean regex"),
        numeric_entity: Regex::new(r"&#(x[0-9A-Fa-f]+|[0-9]+);")
            .expect("constant numeric-entity regex"),
    })
}

/// One parsed Atom entry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    /// Short id (`/abs/` prefix removed).
    pub id: String,
    /// Whitespace-normalised title.
    pub title: String,
    /// Summary with line breaks replaced by spaces.
    pub summary: String,
    /// Publication date (`YYYY-MM-DD`).
    pub published: String,
    /// Author names.
    pub authors: Vec<String>,
    /// The `title="pdf"` link, when present.
    pub pdf_url: Option<String>,
    /// Category terms.
    pub categories: Vec<String>,
}

/// Decode the XML entities `feedparser` resolves (named + numeric).
fn decode_entities(text: &str) -> String {
    let replaced = text
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&");
    patterns()
        .numeric_entity
        .replace_all(&replaced, |caps: &regex::Captures<'_>| {
            let body = caps.get(1).map(|m| m.as_str()).unwrap_or_default();
            let code = body
                .strip_prefix('x')
                .and_then(|hex| u32::from_str_radix(hex, 16).ok())
                .or_else(|| body.parse::<u32>().ok());
            match code.and_then(char::from_u32) {
                Some(character) => character.to_string(),
                None => caps
                    .get(0)
                    .map(|m| m.as_str().to_string())
                    .unwrap_or_default(),
            }
        })
        .into_owned()
}

fn capture(regex: &Regex, text: &str) -> String {
    regex
        .captures(text)
        .and_then(|caps| caps.get(1))
        .map(|m| m.as_str().to_string())
        .unwrap_or_default()
}

/// `Result.get_short_id()`: everything after `/abs/` (or the whole id).
fn short_id(raw: &str) -> String {
    raw.trim()
        .rsplit("/abs/")
        .next()
        .unwrap_or_default()
        .to_string()
}

/// Upstream result title normalisation (`re.sub(r"\s+", " ", title)`).
fn normalize_title(raw: &str) -> String {
    let decoded = decode_entities(raw);
    patterns()
        .whitespace
        .replace_all(&decoded, " ")
        .trim()
        .to_string()
}

/// Upstream `summary.replace("\n", " ")`, with CRLF handled too.
fn normalize_summary(raw: &str) -> String {
    decode_entities(raw).trim().replace(['\r', '\n'], " ")
}

/// `str(result.published.date())`.
fn date_only(raw: &str) -> String {
    raw.trim().split('T').next().unwrap_or_default().to_string()
}

/// The `title="pdf"` link target, if any.
fn pdf_url(block: &str) -> Option<String> {
    let patterns = patterns();
    for tag in patterns.link.find_iter(block) {
        let tag = tag.as_str();
        if !patterns.pdf_title.is_match(tag) {
            continue;
        }
        if let Some(caps) = patterns.href.captures(tag) {
            return caps.get(1).map(|m| decode_entities(m.as_str()));
        }
    }
    None
}

/// Category terms (`<category term="..."/>`).
fn categories(block: &str) -> Vec<String> {
    patterns()
        .category
        .captures_iter(block)
        .filter_map(|caps| caps.get(1))
        .map(|m| decode_entities(m.as_str()))
        .collect()
}

/// Parse every `<entry>` in an Atom feed.
pub fn parse_entries(xml: &str) -> Vec<Entry> {
    let patterns = patterns();
    patterns
        .entry
        .captures_iter(xml)
        .map(|caps| {
            let block = caps.get(1).map(|m| m.as_str()).unwrap_or_default();
            Entry {
                id: short_id(&capture(&patterns.id, block)),
                title: normalize_title(&capture(&patterns.title, block)),
                summary: normalize_summary(&capture(&patterns.summary, block)),
                published: date_only(&capture(&patterns.published, block)),
                authors: patterns
                    .author
                    .captures_iter(block)
                    .filter_map(|caps| caps.get(1))
                    .map(|m| decode_entities(m.as_str()))
                    .collect(),
                pdf_url: pdf_url(block),
                categories: categories(block),
            }
        })
        .collect()
}

/// Map an upstream sort label onto the client's enum value (default relevance).
fn sort_value(value: &str) -> &'static str {
    match value {
        "lastUpdatedDate" => "lastUpdatedDate",
        "submittedDate" => "submittedDate",
        _ => "relevance",
    }
}

/// Map an upstream sort-order label (default descending).
fn order_value(value: &str) -> &'static str {
    match value {
        "ascending" => "ascending",
        _ => "descending",
    }
}

/// The upstream client's first-page query parameters, in wire order.
fn query_params(
    query: &str,
    id_list: &[String],
    sort_by: &str,
    sort_order: &str,
) -> Vec<(&'static str, String)> {
    vec![
        ("search_query", query.to_string()),
        ("id_list", id_list.join(",")),
        ("sortBy", sort_value(sort_by).to_string()),
        ("sortOrder", order_value(sort_order).to_string()),
        ("start", "0".to_string()),
        ("max_results", PAGE_SIZE.to_string()),
    ]
}

/// Parse the optional `id_list` argument.
fn parse_id_list(value: Option<&Value>) -> Vec<String> {
    match value {
        Some(Value::Array(items)) => items
            .iter()
            .map(|item| match item.as_str() {
                Some(text) => text.to_string(),
                None => item.to_string(),
            })
            .collect(),
        _ => Vec::new(),
    }
}

/// Upstream `islice` semantics: negative is empty, zero means "no limit".
fn select_entries(entries: Vec<Entry>, max_results: i64) -> Vec<Entry> {
    if max_results < 0 {
        return Vec::new();
    }
    let take = if max_results == 0 {
        entries.len()
    } else {
        (max_results as usize).min(entries.len())
    };
    entries.into_iter().take(take).collect()
}

fn entry_json(entry: &Entry) -> Value {
    json!({
        "id": entry.id,
        "title": entry.title,
        "summary": entry.summary,
        "published": entry.published,
        "authors": entry.authors,
        "pdf_url": entry.pdf_url,
        "categories": entry.categories,
    })
}

fn definition(name: &'static str, description: &'static str, params: Vec<ParamDef>) -> ToolDef {
    ToolDef::new(MODULE, name, description, params)
}

fn handler_search(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move { search(&args, &ctx).await })
}

fn handler_download(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move { download(&args, &ctx).await })
}

/// Implementation behind `search_papers` (public for the parity tests).
pub async fn search(args: &Map<String, Value>, ctx: &ToolContext) -> Value {
    search_with(args, ctx, RETRY_DELAY).await
}

/// `search` with an injectable retry delay (zero in tests).
///
/// Parity: the upstream client is built with `num_retries=3` and
/// `delay_seconds=3`, retrying HTTP and connection errors — at most four
/// requests in total. An empty first page is a successful empty result.
pub async fn search_with(
    args: &Map<String, Value>,
    ctx: &ToolContext,
    retry_delay: Duration,
) -> Value {
    let query = optional_str(args, "query", "");
    let id_list = parse_id_list(args.get("id_list"));
    if query.is_empty() && id_list.is_empty() {
        return json!({
            "success": false,
            "error": "Invalid Request: You must provide either a 'query' or an 'id_list'.",
        });
    }

    // Parity: `max_results = min(max_results, 100)`.
    let max_results = optional_i64(args, "max_results", 10).min(PAGE_SIZE);
    let sort_by = optional_str(args, "sort_by", "relevance");
    let sort_order = optional_str(args, "sort_order", "descending");
    let params = query_params(&query, &id_list, &sort_by, &sort_order);

    let mut last_error = json!({"success": false, "error": "arXiv search failed"});
    for attempt in 0..=MAX_RETRIES {
        if attempt > 0 && !retry_delay.is_zero() {
            tokio::time::sleep(retry_delay).await;
        }
        match ctx
            .http
            .get(
                API_URL,
                &params,
                &[("user-agent", ARXIV_USER_AGENT.to_string())],
                REQUEST_TIMEOUT,
            )
            .await
        {
            Ok(response) if response.status == 200 => {
                let entries = select_entries(parse_entries(&response.body), max_results);
                // Parity: the shared client returns an empty first page as an
                // empty success (no retry); only non-first pages raise
                // `UnexpectedEmptyPageError` upstream.
                let results: Vec<Value> = entries.iter().map(entry_json).collect();
                let total = results.len();
                return json!({
                    "success": true,
                    "query": query,
                    "id_list": id_list,
                    "results": results,
                    "total": total,
                });
            }
            Ok(response) => {
                last_error = json!({
                    "success": false,
                    "error": format!("arXiv specific error: HTTP error {}", response.status),
                });
            }
            Err(HttpError::Timeout) => {
                last_error = json!({
                    "success": false,
                    "error": "arXiv search failed: request timed out",
                });
            }
            Err(HttpError::Network(message) | HttpError::Other(message)) => {
                last_error = json!({
                    "success": false,
                    "error": format!("arXiv search failed: {message}"),
                });
            }
        }
    }
    last_error
}

/// Process-lifetime PDF directory (`tempfile.TemporaryDirectory(prefix=...)`).
pub fn papers_dir() -> PathBuf {
    // Parity: upstream uses a per-process `TemporaryDirectory`; the pid keeps
    // concurrent test binaries (and repeated runs) from sharing files.
    std::env::temp_dir().join(format!("{DOWNLOAD_DIR}_{}", std::process::id()))
}

/// Upstream filename: clean title (first 50 chars), clean id, trailing `_`.
pub fn filename_for(title: &str, paper_id: &str) -> String {
    let patterns = patterns();
    let clean_title = patterns.title_clean.replace_all(title, "");
    let clean_title = clean_title.trim().replace(' ', "_");
    let clean_title: String = clean_title.chars().take(50).collect();
    let clean_id = patterns.id_clean.replace_all(paper_id, "_");
    format!("{clean_title}_{clean_id}_.pdf")
}

/// `urlparse(pdf_url)._replace(netloc="export.arxiv.org")`.
fn rewrite_host(url: &str, host: &str) -> String {
    match url.split_once("://") {
        Some((scheme, rest)) => {
            let path = rest.find('/').map_or("", |index| &rest[index..]);
            format!("{scheme}://{host}{path}")
        }
        None => url.to_string(),
    }
}

fn remove_file(path: &Path) {
    if path.exists() {
        let _ = std::fs::remove_file(path);
    }
}

/// Implementation behind `download_paper` (public for the parity tests).
pub async fn download(args: &Map<String, Value>, ctx: &ToolContext) -> Value {
    download_with(args, ctx, RETRY_DELAY).await
}

/// `download` with an injectable retry delay (zero in tests).
///
/// Parity: metadata lookups reuse the shared client (`num_retries=3`,
/// `delay_seconds=3`), so HTTP and connection errors are retried up to four
/// requests in total.
pub async fn download_with(
    args: &Map<String, Value>,
    ctx: &ToolContext,
    retry_delay: Duration,
) -> Value {
    let Ok(paper_id) = required_str(args, "paper_id") else {
        return json!({"success": false, "error": "paper_id is required"});
    };

    // Find the PDF link: the library runs `Search(id_list=[paper_id])`.
    let id_list = [paper_id.clone()];
    let params = query_params("", &id_list, "relevance", "descending");
    let mut last_error = json!({"success": false, "error": "Unexpected error"});
    let mut metadata = None;
    for attempt in 0..=MAX_RETRIES {
        if attempt > 0 && !retry_delay.is_zero() {
            tokio::time::sleep(retry_delay).await;
        }
        match ctx
            .http
            .get(
                API_URL,
                &params,
                &[("user-agent", ARXIV_USER_AGENT.to_string())],
                REQUEST_TIMEOUT,
            )
            .await
        {
            Ok(response) if response.status == 200 => {
                metadata = Some(response);
                break;
            }
            Ok(response) => {
                last_error = json!({
                    "success": false,
                    "error": format!("arXiv library error: HTTP error {}", response.status),
                });
            }
            Err(HttpError::Network(message)) => {
                last_error = json!({
                    "success": false,
                    "error": format!("Network error: {message}"),
                });
            }
            Err(HttpError::Timeout) => {
                last_error =
                    json!({"success": false, "error": "Unexpected error: request timed out"});
            }
            Err(HttpError::Other(message)) => {
                last_error = json!({
                    "success": false,
                    "error": format!("Unexpected error: {message}"),
                });
            }
        }
    }
    let Some(metadata) = metadata else {
        return last_error;
    };

    let Some(entry) = parse_entries(&metadata.body).into_iter().next() else {
        return json!({
            "success": false,
            "error": format!("No paper found with ID: {paper_id}"),
        });
    };
    let Some(pdf_url) = entry.pdf_url.clone().filter(|url| !url.is_empty()) else {
        return json!({
            "success": false,
            "error": "PDF URL not available for this paper.",
        });
    };

    let download_url = rewrite_host(&pdf_url, "export.arxiv.org");
    let filename = filename_for(&entry.title, &paper_id);
    let directory = papers_dir();
    if let Err(error) = std::fs::create_dir_all(&directory) {
        return json!({
            "success": false,
            "error": format!("Failed during download or write: {error}"),
        });
    }
    let local_path = directory.join(filename);

    let headers = [("User-Agent", DOWNLOAD_USER_AGENT.to_string())];
    let response = match ctx
        .http
        .get_bytes(&download_url, &headers, DOWNLOAD_TIMEOUT)
        .await
    {
        Ok(response) => response,
        Err(HttpError::Timeout) => {
            remove_file(&local_path);
            return json!({
                "success": false,
                "error": "Failed during download or write: request timed out",
            });
        }
        Err(HttpError::Network(message) | HttpError::Other(message)) => {
            remove_file(&local_path);
            return json!({
                "success": false,
                "error": format!("Failed during download or write: {message}"),
            });
        }
    };

    if !(200..300).contains(&response.status) {
        return json!({
            "success": false,
            "error": format!(
                "Failed during download or write: HTTP {} for url: {download_url}",
                response.status
            ),
        });
    }

    let content_type = response
        .headers
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case("content-type"))
        .map(|(_, value)| value.as_str())
        .unwrap_or_default();
    if !content_type.to_lowercase().contains("pdf") {
        return json!({
            "success": false,
            "error": format!(
                "Failed during download or write: Expected PDF content but got '{content_type}'. arXiv may have returned an error page."
            ),
        });
    }

    if let Err(error) = std::fs::write(&local_path, &response.body) {
        remove_file(&local_path);
        return json!({
            "success": false,
            "error": format!("Failed during download or write: {error}"),
        });
    }

    json!({
        "success": true,
        "file_path": local_path.to_string_lossy().into_owned(),
        "paper_id": paper_id,
    })
}

/// Every tool in this module.
pub fn tools() -> Vec<RegisteredTool> {
    vec![
        RegisteredTool::new(
            definition(
                "search_papers",
                "Searches arXiv for scientific papers using keywords or specific IDs.",
                vec![
                    ParamDef::optional("query", "string", json!("")),
                    ParamDef::optional("id_list", "array", json!(null)),
                    ParamDef::optional("max_results", "integer", json!(10)),
                    ParamDef::optional("sort_by", "string", json!("relevance")),
                    ParamDef::optional("sort_order", "string", json!("descending")),
                ],
            ),
            handler_search,
        ),
        RegisteredTool::new(
            definition(
                "download_paper",
                "Downloads a paper from arXiv by its ID and saves it to a managed temporary directory for the lifetime of the server process.",
                vec![ParamDef::required("paper_id", "string")],
            ),
            handler_download,
        ),
    ]
}
