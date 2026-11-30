//! Web search tool (Google Custom Search and Brave Search).
//!
//! Trace: TOOL-03. Upstream:
//! `tools/src/aden_tools/tools/web_search_tool/web_search_tool.py::web_search`.
//! Credentials: `tools/src/aden_tools/credentials/search.py`
//! (`brave_search` → `BRAVE_SEARCH_API_KEY`, `google_search` → `GOOGLE_API_KEY`,
//! `google_cse` → `GOOGLE_CSE_ID`).
//!
//! Parity: `provider="auto"` prefers Brave (backward compatible) and falls back
//! to Google; the upstream `Query must be 1-500 characters` check; Google
//! Custom Search (`https://www.googleapis.com/customsearch/v1`, `num` clamped
//! to 10, `lr=lang_<language>`, `gl=country`) and Brave
//! (`https://api.search.brave.com/res/v1/web/search`, `count` clamped to 20),
//! both with a 30 s timeout; the upstream 429 retry (three extra tries with
//! `2**attempt` second sleeps); the result projections and every upstream error
//! dictionary. Credentials resolve through the injected adapter by upstream
//! credential name, with the documented environment variable as a fallback.
//!
//! Known differences: transport and JSON-decode failures carry the Rust error
//! text after the upstream prefix (`Network error: `, `Search failed: `) rather
//! than `httpx`'s message (ADR-003 does not treat library messages as a byte
//! contract).

use std::time::Duration;

use serde_json::{Map, Value, json};

use crate::catalog::{
    ParamDef, RegisteredTool, ToolContext, ToolDef, error_object, optional_i64, optional_str,
    required_str,
};
use crate::http::HttpError;
use crate::tools::ToolFuture;

/// Upstream module name.
pub const MODULE: &str = "web_search_tool";
/// Google Custom Search API endpoint.
pub const GOOGLE_URL: &str = "https://www.googleapis.com/customsearch/v1";
/// Brave Search API endpoint.
pub const BRAVE_URL: &str = "https://api.search.brave.com/res/v1/web/search";
/// Upstream request timeout (`httpx.get(..., timeout=30.0)`).
pub const TIMEOUT: Duration = Duration::from_secs(30);
/// Upstream retry budget (`max_retries = 3`).
const MAX_RETRIES: u32 = 3;
/// Google caps `num` at 10 per request.
const GOOGLE_MAX_RESULTS: i64 = 10;
/// Brave caps `count` at 20 per request.
const BRAVE_MAX_RESULTS: i64 = 20;

/// Resolve an upstream credential name, falling back to its environment
/// variable (`CredentialStoreAdapter` semantics).
fn credential(ctx: &ToolContext, name: &str, env_var: &str) -> Option<String> {
    ctx.credentials
        .get(name)
        .or_else(|| std::env::var(env_var).ok())
        .filter(|value| !value.is_empty())
}

/// Python `items[:count]` semantics (negative counts keep `len + count`).
fn python_take(len: usize, count: i64) -> usize {
    if count >= 0 {
        count.min(len as i64) as usize
    } else {
        (len as i64 + count).max(0) as usize
    }
}

/// Project provider results into the upstream `{title, url, snippet}` shape.
fn project(
    items: Option<&Value>,
    count: i64,
    title_key: &str,
    url_key: &str,
    snippet_key: &str,
) -> Vec<Value> {
    let Some(items) = items.and_then(Value::as_array) else {
        return Vec::new();
    };
    items
        .iter()
        .take(python_take(items.len(), count))
        .map(|item| {
            json!({
                "title": item.get(title_key).cloned().unwrap_or_else(|| json!("")),
                "url": item.get(url_key).cloned().unwrap_or_else(|| json!("")),
                "snippet": item.get(snippet_key).cloned().unwrap_or_else(|| json!("")),
            })
        })
        .collect()
}

async fn search_google(
    ctx: &ToolContext,
    query: &str,
    num_results: i64,
    country: &str,
    language: &str,
    api_key: String,
    cse_id: String,
) -> Value {
    let count = num_results.min(GOOGLE_MAX_RESULTS);
    let mut attempt: u32 = 0;
    let response = loop {
        let response = match ctx
            .http
            .get(
                GOOGLE_URL,
                &[
                    ("key", api_key.clone()),
                    ("cx", cse_id.clone()),
                    ("q", query.to_string()),
                    ("num", count.to_string()),
                    ("lr", format!("lang_{language}")),
                    ("gl", country.to_string()),
                ],
                &[],
                TIMEOUT,
            )
            .await
        {
            Ok(response) => response,
            Err(HttpError::Timeout) => return error_object("Search request timed out"),
            Err(HttpError::Network(message) | HttpError::Other(message)) => {
                return error_object(format!("Network error: {message}"));
            }
        };
        // Parity: retry 429 up to three times, then report the rate limit.
        if response.status == 429 && attempt < MAX_RETRIES {
            tokio::time::sleep(Duration::from_secs(1u64 << attempt)).await;
            attempt += 1;
            continue;
        }
        break response;
    };

    match response.status {
        401 => return error_object("Invalid Google API key"),
        403 => return error_object("Google API key not authorized or quota exceeded"),
        429 => return error_object("Google rate limit exceeded. Try again later."),
        200 => {}
        status => return error_object(format!("Google API request failed: HTTP {status}")),
    }

    let data: Value = match serde_json::from_str(&response.body) {
        Ok(data) => data,
        Err(error) => return error_object(format!("Search failed: {error}")),
    };
    let results = project(data.get("items"), count, "title", "link", "snippet");
    let total = results.len();
    json!({
        "query": query,
        "results": results,
        "total": total,
        "provider": "google",
    })
}

async fn search_brave(
    ctx: &ToolContext,
    query: &str,
    num_results: i64,
    country: &str,
    api_key: String,
) -> Value {
    let count = num_results.min(BRAVE_MAX_RESULTS);
    let mut attempt: u32 = 0;
    let response = loop {
        let response = match ctx
            .http
            .get(
                BRAVE_URL,
                &[
                    ("q", query.to_string()),
                    ("count", count.to_string()),
                    ("country", country.to_string()),
                ],
                &[
                    ("X-Subscription-Token", api_key.clone()),
                    ("Accept", "application/json".to_string()),
                ],
                TIMEOUT,
            )
            .await
        {
            Ok(response) => response,
            Err(HttpError::Timeout) => return error_object("Search request timed out"),
            Err(HttpError::Network(message) | HttpError::Other(message)) => {
                return error_object(format!("Network error: {message}"));
            }
        };
        if response.status == 429 && attempt < MAX_RETRIES {
            tokio::time::sleep(Duration::from_secs(1u64 << attempt)).await;
            attempt += 1;
            continue;
        }
        break response;
    };

    match response.status {
        401 => return error_object("Invalid Brave API key"),
        429 => return error_object("Brave rate limit exceeded. Try again later."),
        200 => {}
        status => return error_object(format!("Brave API request failed: HTTP {status}")),
    }

    let data: Value = match serde_json::from_str(&response.body) {
        Ok(data) => data,
        Err(error) => return error_object(format!("Search failed: {error}")),
    };
    let results = project(
        data.get("web").and_then(|web| web.get("results")),
        count,
        "title",
        "url",
        "description",
    );
    let total = results.len();
    json!({
        "query": query,
        "results": results,
        "total": total,
        "provider": "brave",
    })
}

fn definition() -> ToolDef {
    ToolDef::new(
        MODULE,
        "web_search",
        "Search the web for information.",
        vec![
            ParamDef::required("query", "string"),
            ParamDef::optional("num_results", "integer", json!(10)),
            ParamDef::optional("country", "string", json!("us")),
            ParamDef::optional("language", "string", json!("en")),
            ParamDef::optional("provider", "string", json!("auto")),
        ],
    )
}

fn handler(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move { search(&args, &ctx).await })
}

/// Implementation behind the handler (public for the parity tests).
pub async fn search(args: &Map<String, Value>, ctx: &ToolContext) -> Value {
    let Ok(query) = required_str(args, "query") else {
        return error_object("Query must be 1-500 characters");
    };
    if query.is_empty() || query.chars().count() > 500 {
        return error_object("Query must be 1-500 characters");
    }

    let num_results = optional_i64(args, "num_results", 10);
    let country = optional_str(args, "country", "us");
    let language = optional_str(args, "language", "en");
    let provider = optional_str(args, "provider", "auto");

    let google_api_key = credential(ctx, "google_search", "GOOGLE_API_KEY");
    let google_cse_id = credential(ctx, "google_cse", "GOOGLE_CSE_ID");
    let brave_api_key = credential(ctx, "brave_search", "BRAVE_SEARCH_API_KEY");

    match provider.as_str() {
        "google" => match (google_api_key, google_cse_id) {
            (Some(api_key), Some(cse_id)) => {
                search_google(
                    ctx,
                    &query,
                    num_results,
                    &country,
                    &language,
                    api_key,
                    cse_id,
                )
                .await
            }
            _ => json!({
                "error": "Google credentials not configured",
                "help": "Set GOOGLE_API_KEY and GOOGLE_CSE_ID environment variables",
            }),
        },
        "brave" => match brave_api_key {
            Some(api_key) => search_brave(ctx, &query, num_results, &country, api_key).await,
            None => json!({
                "error": "Brave credentials not configured",
                "help": "Set BRAVE_SEARCH_API_KEY environment variable",
            }),
        },
        // Parity: anything other than "google"/"brave" takes the auto path,
        // which prefers Brave and then falls back to Google.
        _ => {
            if let Some(api_key) = brave_api_key {
                search_brave(ctx, &query, num_results, &country, api_key).await
            } else if let (Some(api_key), Some(cse_id)) = (google_api_key, google_cse_id) {
                search_google(
                    ctx,
                    &query,
                    num_results,
                    &country,
                    &language,
                    api_key,
                    cse_id,
                )
                .await
            } else {
                json!({
                    "error": "No search credentials configured",
                    "help": "Set either GOOGLE_API_KEY+GOOGLE_CSE_ID or BRAVE_SEARCH_API_KEY",
                })
            }
        }
    }
}

/// Every tool in this module.
pub fn tools() -> Vec<RegisteredTool> {
    vec![RegisteredTool::new(definition(), handler)]
}
