//! DuckDuckGo web, news and image search (no credentials).
//!
//! Trace: TOOL-03. Upstream:
//! `tools/src/aden_tools/tools/duckduckgo_tool/duckduckgo_tool.py`
//! (`duckduckgo_search`, `duckduckgo_news`, `duckduckgo_images`), which calls
//! the `duckduckgo_search.DDGS` library.
//!
//! Endpoint parity (approximate, as allowed by R-019 for a replaced dynamic
//! import):
//! - text search: `https://html.duckduckgo.com/html/` with the library's form
//!   fields as GET parameters (`q`, `b`, `kl`, `df`, `kp`);
//! - news: a `https://duckduckgo.com/` page (`q`, `iar=news`, `ia=news`,
//!   `kl`) supplies the `vqd` token, then `https://duckduckgo.com/news.js`
//!   (`l`, `o=json`, `noamp=1`, `q`, `vqd`, optional `df`);
//! - images: a `https://duckduckgo.com/` page (`q`, `iax=images`,
//!   `ia=images`, `kl`) supplies `vqd`, then `https://duckduckgo.com/i.js`
//!   (`l`, `o=json`, `q`, `vqd`, `p`, optional `f`).
//!
//! The HTML results and the `vqd` token are extracted with regular expressions
//! instead of the Python library's helpers; the JSON result shapes and the
//! tool dictionaries match upstream (`title`/`url`/`snippet`,
//! `title`/`url`/`source`/`date`/`snippet`, and
//! `title`/`image_url`/`thumbnail_url`/`source`/`width`/`height`).
//! `max_results` is clamped to `1..=50`; an empty query returns the upstream
//! `{"error": "query is required"}` object; transport/parse failures are
//! reported with the upstream `DuckDuckGo ... failed: <detail>` prefixes.
//! Tests are fully mocked (R-020).

use std::sync::OnceLock;
use std::time::Duration;

use regex::Regex;
use serde_json::{Map, Value, json};

use crate::catalog::{
    ParamDef, RegisteredTool, ToolContext, ToolDef, error_object, optional_i64, optional_str,
    required_str,
};
use crate::http::HttpError;
use crate::tools::ToolFuture;

/// Upstream module name.
pub const MODULE: &str = "duckduckgo_tool";
/// DuckDuckGo HTML results endpoint.
pub const HTML_ENDPOINT: &str = "https://html.duckduckgo.com/html/";
/// DuckDuckGo home page used to obtain the `vqd` token.
pub const HOME_ENDPOINT: &str = "https://duckduckgo.com/";
/// DuckDuckGo news JSON endpoint.
pub const NEWS_ENDPOINT: &str = "https://duckduckgo.com/news.js";
/// DuckDuckGo image JSON endpoint.
pub const IMAGES_ENDPOINT: &str = "https://duckduckgo.com/i.js";
/// `DDGS()` default request timeout.
pub const TIMEOUT: Duration = Duration::from_secs(10);
/// Deterministic browser User-Agent (the Python library picks a random one).
pub const USER_AGENT: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 \
     (KHTML, like Gecko) Chrome/124.0.0.0 Safari/537.36";
const HTML_ACCEPT: &str = "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8";
const JSON_ACCEPT: &str = "application/json, text/javascript, */*; q=0.01";

fn anchor_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    // INFALLIBLE: constant pattern covered by the HTML parsing tests.
    RE.get_or_init(|| Regex::new(r"(?is)<a\b([^>]*)>(.*?)</a>").expect("constant anchor regex"))
}

fn href_attr_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    // INFALLIBLE: constant pattern covered by the HTML parsing tests.
    RE.get_or_init(|| {
        Regex::new(r#"(?is)\bhref\s*=\s*(?:"([^"]*)"|'([^']*)')"#)
            .expect("constant href-attribute regex")
    })
}

fn class_attr_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    // INFALLIBLE: constant pattern covered by the HTML parsing tests.
    RE.get_or_init(|| {
        Regex::new(r#"(?is)\bclass\s*=\s*(?:"([^"]*)"|'([^']*)')"#)
            .expect("constant class-attribute regex")
    })
}

fn vqd_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    // INFALLIBLE: constant pattern covered by the `vqd` tests.
    RE.get_or_init(|| {
        Regex::new(r#"(?i)vqd\s*=\s*["']?([0-9A-Za-z_-]+)"#).expect("constant vqd regex")
    })
}

fn tag_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    // INFALLIBLE: constant pattern covered by the HTML parsing tests.
    RE.get_or_init(|| Regex::new(r"(?is)<[^>]*>").expect("constant tag regex"))
}

fn html_headers() -> Vec<(&'static str, String)> {
    vec![
        ("User-Agent", USER_AGENT.to_string()),
        ("Accept", HTML_ACCEPT.to_string()),
        ("Accept-Language", "en-US,en;q=0.5".to_string()),
    ]
}

fn json_headers() -> Vec<(&'static str, String)> {
    vec![
        ("User-Agent", USER_AGENT.to_string()),
        ("Accept", JSON_ACCEPT.to_string()),
        ("Accept-Language", "en-US,en;q=0.5".to_string()),
    ]
}

/// Upstream `max(1, min(max_results, 50))`.
fn clamped_max_results(args: &Map<String, Value>) -> usize {
    optional_i64(args, "max_results", 10).clamp(1, 50) as usize
}

/// Upstream `SAFESEARCH` table (`on`/`moderate`/`off` → `1`/`-1`/`-2`).
fn safesearch_code(value: &str) -> &'static str {
    match value {
        "on" => "1",
        "off" => "-2",
        _ => "-1",
    }
}

fn transport_error(prefix: &str, error: HttpError) -> Value {
    let detail = match error {
        // Parity: `requests`/`httpx` timeouts surface as a timeout message.
        HttpError::Timeout => "timed out".to_string(),
        HttpError::Network(message) | HttpError::Other(message) => message,
    };
    error_object(format!("{prefix}: {detail}"))
}

fn status_error(prefix: &str, status: u16, body: &str) -> Value {
    error_object(format!("{prefix}: HTTP error {status}: {body}"))
}

/// Decode one HTML entity (named, decimal or hexadecimal).
fn decode_entity(entity: &str) -> Option<char> {
    match entity {
        "amp" => Some('&'),
        "lt" => Some('<'),
        "gt" => Some('>'),
        "quot" => Some('"'),
        "apos" => Some('\''),
        "nbsp" => Some('\u{a0}'),
        _ => {
            let code = if let Some(hex) = entity
                .strip_prefix("#x")
                .or_else(|| entity.strip_prefix("#X"))
            {
                u32::from_str_radix(hex, 16).ok()?
            } else {
                let decimal = entity.strip_prefix('#')?;
                decimal.parse::<u32>().ok()?
            };
            char::from_u32(code)
        }
    }
}

/// Minimal `html.unescape` equivalent for the entities DuckDuckGo emits.
pub fn html_unescape(text: &str) -> String {
    let mut output = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(position) = rest.find('&') {
        output.push_str(&rest[..position]);
        let after = &rest[position + 1..];
        if let Some(semicolon) = after.find(';')
            && semicolon <= 12
            && let Some(character) = decode_entity(&after[..semicolon])
        {
            output.push(character);
            rest = &after[semicolon + 1..];
            continue;
        }
        output.push('&');
        rest = after;
    }
    output.push_str(rest);
    output
}

/// Percent-decode a URL component (`%XX`); `+` is left untouched like
/// `urllib.parse.unquote`.
fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut output = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%'
            && index + 2 < bytes.len()
            && let (Some(high), Some(low)) =
                (hex_value(bytes[index + 1]), hex_value(bytes[index + 2]))
        {
            output.push(high * 16 + low);
            index += 3;
            continue;
        }
        output.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&output).into_owned()
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// Look up one query parameter in a relative or absolute URL.
fn query_param<'a>(url: &'a str, name: &str) -> Option<&'a str> {
    let query = url.split_once('?')?.1;
    query.split('&').find_map(|pair| {
        let (key, value) = pair.split_once('=')?;
        (key == name).then_some(value)
    })
}

/// Resolve DuckDuckGo's `/l/?uddg=...` redirect URL.
fn result_url(href: &str) -> String {
    let decoded = html_unescape(href);
    if let Some(target) = query_param(&decoded, "uddg") {
        return percent_decode(target);
    }
    if decoded.starts_with("//") {
        format!("https:{decoded}")
    } else {
        decoded
    }
}

/// Strip every HTML tag and decode entities (approximates the library's text
/// extraction).
pub fn clean_html_text(text: &str) -> String {
    let stripped = tag_re().replace_all(text, "");
    html_unescape(&html_unescape(&stripped)).trim().to_string()
}

fn attribute(attrs: &str, regex: &Regex) -> Option<String> {
    regex
        .captures(attrs)
        .and_then(|captures| captures.get(1).or_else(|| captures.get(2)))
        .map(|capture| capture.as_str().to_string())
}

/// Parse the text-search HTML page into the upstream result objects.
pub fn parse_text_results(body: &str) -> Vec<Value> {
    let mut links: Vec<(String, String)> = Vec::new();
    let mut snippets: Vec<String> = Vec::new();
    for captures in anchor_re().captures_iter(body) {
        let Some(attrs) = captures.get(1) else {
            continue;
        };
        let Some(inner) = captures.get(2) else {
            continue;
        };
        let Some(class) = attribute(attrs.as_str(), class_attr_re()) else {
            continue;
        };
        let Some(href) = attribute(attrs.as_str(), href_attr_re()) else {
            continue;
        };
        if class.split_whitespace().any(|name| name == "result__a") {
            links.push((result_url(&href), clean_html_text(inner.as_str())));
        } else if class
            .split_whitespace()
            .any(|name| name == "result__snippet")
        {
            snippets.push(clean_html_text(inner.as_str()));
        }
    }
    links
        .into_iter()
        .enumerate()
        .map(|(index, (url, title))| {
            let snippet = snippets.get(index).cloned().unwrap_or_default();
            json!({"title": title, "url": url, "snippet": snippet})
        })
        .collect()
}

/// Extract the `vqd` token from a DuckDuckGo page.
fn extract_vqd(body: &str) -> Option<String> {
    vqd_re()
        .captures(body)
        .and_then(|captures| captures.get(1))
        .map(|capture| capture.as_str().to_string())
}

async fn fetch_vqd(
    ctx: &ToolContext,
    query: &str,
    region: &str,
    mode: &str,
    prefix: &str,
) -> Result<String, Value> {
    let params = match mode {
        "news" => vec![
            ("q", query.to_string()),
            ("iar", "news".to_string()),
            ("ia", "news".to_string()),
            ("kl", region.to_string()),
        ],
        _ => vec![
            ("q", query.to_string()),
            ("iax", "images".to_string()),
            ("ia", "images".to_string()),
            ("kl", region.to_string()),
        ],
    };
    let response = match ctx
        .http
        .get(HOME_ENDPOINT, &params, &html_headers(), TIMEOUT)
        .await
    {
        Ok(response) => response,
        Err(error) => return Err(transport_error(prefix, error)),
    };
    if response.status != 200 {
        return Err(status_error(prefix, response.status, &response.body));
    }
    extract_vqd(&response.body)
        .ok_or_else(|| error_object(format!("{prefix}: could not extract vqd token")))
}

fn value_or(item: &Value, name: &str, default: Value) -> Value {
    item.get(name).cloned().unwrap_or(default)
}

fn definition(name: &'static str, description: &'static str, params: Vec<ParamDef>) -> ToolDef {
    ToolDef::new(MODULE, name, description, params)
}

fn handler_search(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move { search(&args, &ctx).await })
}

fn handler_news(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move { news(&args, &ctx).await })
}

fn handler_images(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move { images(&args, &ctx).await })
}

/// Implementation behind `duckduckgo_search` (public for parity tests).
pub async fn search(args: &Map<String, Value>, ctx: &ToolContext) -> Value {
    let Ok(query) = required_str(args, "query") else {
        return error_object("query is required");
    };
    if query.is_empty() {
        return error_object("query is required");
    }
    let max_results = clamped_max_results(args);
    let region = optional_str(args, "region", "us-en");
    let safesearch = optional_str(args, "safesearch", "moderate");
    let timelimit = optional_str(args, "timelimit", "");
    let params = vec![
        ("q", query.clone()),
        ("b", String::new()),
        ("kl", region),
        ("df", timelimit),
        ("kp", safesearch_code(&safesearch).to_string()),
    ];
    let response = match ctx
        .http
        .get(HTML_ENDPOINT, &params, &html_headers(), TIMEOUT)
        .await
    {
        Ok(response) => response,
        Err(error) => return transport_error("DuckDuckGo search failed", error),
    };
    if response.status != 200 {
        return status_error("DuckDuckGo search failed", response.status, &response.body);
    }
    let results: Vec<Value> = parse_text_results(&response.body)
        .into_iter()
        .take(max_results)
        .collect();
    json!({"query": query, "results": results, "count": results.len()})
}

/// Implementation behind `duckduckgo_news` (public for parity tests).
pub async fn news(args: &Map<String, Value>, ctx: &ToolContext) -> Value {
    let Ok(query) = required_str(args, "query") else {
        return error_object("query is required");
    };
    if query.is_empty() {
        return error_object("query is required");
    }
    let max_results = clamped_max_results(args);
    let region = optional_str(args, "region", "us-en");
    let timelimit = optional_str(args, "timelimit", "");
    const PREFIX: &str = "DuckDuckGo news search failed";
    let vqd = match fetch_vqd(ctx, &query, &region, "news", PREFIX).await {
        Ok(vqd) => vqd,
        Err(error) => return error,
    };
    let mut params = vec![
        ("l", region),
        ("o", "json".to_string()),
        ("noamp", "1".to_string()),
        ("q", query.clone()),
        ("vqd", vqd),
    ];
    if !timelimit.is_empty() {
        params.push(("df", timelimit));
    }
    let response = match ctx
        .http
        .get(NEWS_ENDPOINT, &params, &json_headers(), TIMEOUT)
        .await
    {
        Ok(response) => response,
        Err(error) => return transport_error(PREFIX, error),
    };
    if response.status != 200 {
        return status_error(PREFIX, response.status, &response.body);
    }
    let data: Value = match serde_json::from_str(&response.body) {
        Ok(value) => value,
        Err(error) => return error_object(format!("{PREFIX}: {error}")),
    };
    let results: Vec<Value> = data
        .get("results")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .take(max_results)
                .map(|item| {
                    json!({
                        "title": value_or(item, "title", json!("")),
                        "url": value_or(item, "url", json!("")),
                        "source": value_or(item, "source", json!("")),
                        "date": value_or(item, "date", json!("")),
                        "snippet": value_or(item, "body", json!("")),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    json!({"query": query, "results": results, "count": results.len()})
}

/// Implementation behind `duckduckgo_images` (public for parity tests).
pub async fn images(args: &Map<String, Value>, ctx: &ToolContext) -> Value {
    let Ok(query) = required_str(args, "query") else {
        return error_object("query is required");
    };
    if query.is_empty() {
        return error_object("query is required");
    }
    let max_results = clamped_max_results(args);
    let region = optional_str(args, "region", "us-en");
    let safesearch = optional_str(args, "safesearch", "moderate");
    let size = optional_str(args, "size", "");
    const PREFIX: &str = "DuckDuckGo image search failed";
    let vqd = match fetch_vqd(ctx, &query, &region, "images", PREFIX).await {
        Ok(vqd) => vqd,
        Err(error) => return error,
    };
    let mut params = vec![
        ("l", region),
        ("o", "json".to_string()),
        ("q", query.clone()),
        ("vqd", vqd),
        ("p", safesearch_code(&safesearch).to_string()),
    ];
    if !size.is_empty() {
        params.push(("f", format!(",,,,{size},,,,")));
    }
    let response = match ctx
        .http
        .get(IMAGES_ENDPOINT, &params, &json_headers(), TIMEOUT)
        .await
    {
        Ok(response) => response,
        Err(error) => return transport_error(PREFIX, error),
    };
    if response.status != 200 {
        return status_error(PREFIX, response.status, &response.body);
    }
    let data: Value = match serde_json::from_str(&response.body) {
        Ok(value) => value,
        Err(error) => return error_object(format!("{PREFIX}: {error}")),
    };
    let results: Vec<Value> = data
        .get("results")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .take(max_results)
                .map(|item| {
                    json!({
                        "title": value_or(item, "title", json!("")),
                        "image_url": value_or(item, "image", json!("")),
                        "thumbnail_url": value_or(item, "thumbnail", json!("")),
                        "source": value_or(item, "source", json!("")),
                        "width": value_or(item, "width", json!(0)),
                        "height": value_or(item, "height", json!(0)),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    json!({"query": query, "results": results, "count": results.len()})
}

/// Every tool in this module, in upstream registration order.
pub fn tools() -> Vec<RegisteredTool> {
    vec![
        RegisteredTool::new(
            definition(
                "duckduckgo_search",
                "Search the web using DuckDuckGo.",
                vec![
                    ParamDef::required("query", "string"),
                    ParamDef::optional("max_results", "integer", json!(10)),
                    ParamDef::optional("region", "string", json!("us-en")),
                    ParamDef::optional("safesearch", "string", json!("moderate")),
                    ParamDef::optional("timelimit", "string", json!("")),
                ],
            ),
            handler_search,
        ),
        RegisteredTool::new(
            definition(
                "duckduckgo_news",
                "Search news using DuckDuckGo.",
                vec![
                    ParamDef::required("query", "string"),
                    ParamDef::optional("max_results", "integer", json!(10)),
                    ParamDef::optional("region", "string", json!("us-en")),
                    ParamDef::optional("timelimit", "string", json!("")),
                ],
            ),
            handler_news,
        ),
        RegisteredTool::new(
            definition(
                "duckduckgo_images",
                "Search images using DuckDuckGo.",
                vec![
                    ParamDef::required("query", "string"),
                    ParamDef::optional("max_results", "integer", json!(10)),
                    ParamDef::optional("region", "string", json!("us-en")),
                    ParamDef::optional("safesearch", "string", json!("moderate")),
                    ParamDef::optional("size", "string", json!("")),
                ],
            ),
            handler_images,
        ),
    ]
}
