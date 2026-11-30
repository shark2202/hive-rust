//! Wikipedia search tool.
//!
//! Trace: TOOL-03. Upstream:
//! `tools/src/aden_tools/tools/wikipedia_tool/wikipedia_tool.py::search_wikipedia`.
//!
//! Parity: the REST search endpoint `https://<lang>.wikipedia.org/w/rest.php/
//! v1/search/page`, 10 s timeout, the upstream User-Agent, `num_results`
//! clamped to `1..=10`, HTML tags stripped from the excerpt, and the upstream
//! error dictionaries (`Wikipedia API error: <status>`, `Request timed out`,
//! `Network error: <e>`, `Search failed: <e>`).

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
pub const MODULE: &str = "wikipedia_tool";
/// Upstream User-Agent.
pub const USER_AGENT: &str = "AdenAgentFramework/1.0 (https://adenhq.com)";
/// Upstream request timeout (`httpx.get(..., timeout=10.0)`).
pub const TIMEOUT: Duration = Duration::from_secs(10);

fn html_tag_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    // INFALLIBLE: constant pattern covered by `strips_html_tags`.
    RE.get_or_init(|| Regex::new(r"<[^>]+>").expect("constant html-tag regex"))
}

/// Remove HTML tags (`re.sub(r"<[^>]+>", "", text)`).
pub fn strip_html(text: &str) -> String {
    html_tag_re().replace_all(text, "").into_owned()
}

fn definition() -> ToolDef {
    ToolDef::new(
        MODULE,
        "search_wikipedia",
        "Search Wikipedia for a given query and return summaries of top matching articles.",
        vec![
            ParamDef::required("query", "string"),
            ParamDef::optional("lang", "string", json!("en")),
            ParamDef::optional("num_results", "integer", json!(3)),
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
        return error_object("Query cannot be empty");
    };
    if query.is_empty() {
        return error_object("Query cannot be empty");
    }
    let lang = optional_str(args, "lang", "en");
    let num_results = optional_i64(args, "num_results", 3).clamp(1, 10);
    let url = format!("https://{lang}.wikipedia.org/w/rest.php/v1/search/page");

    let response = match ctx
        .http
        .get(
            &url,
            &[("q", query.clone()), ("limit", num_results.to_string())],
            &[("User-Agent", USER_AGENT.to_string())],
            TIMEOUT,
        )
        .await
    {
        Ok(response) => response,
        Err(HttpError::Timeout) => return error_object("Request timed out"),
        Err(HttpError::Network(message) | HttpError::Other(message)) => {
            return error_object(format!("Network error: {message}"));
        }
    };

    if response.status != 200 {
        return json!({
            "error": format!("Wikipedia API error: {}", response.status),
            "query": query,
        });
    }

    let data: Value = match serde_json::from_str(&response.body) {
        Ok(value) => value,
        Err(error) => return error_object(format!("Search failed: {error}")),
    };

    let mut results = Vec::new();
    if let Some(pages) = data.get("pages").and_then(Value::as_array) {
        for page in pages {
            let title = page
                .get("title")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let key = page
                .get("key")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let description = page
                .get("description")
                .and_then(Value::as_str)
                .filter(|text| !text.is_empty())
                .unwrap_or("No description available.")
                .to_string();
            let excerpt = page
                .get("excerpt")
                .and_then(Value::as_str)
                .unwrap_or_default();
            results.push(json!({
                "title": title,
                "url": format!("https://{lang}.wikipedia.org/wiki/{key}"),
                "description": description,
                "snippet": strip_html(excerpt),
            }));
        }
    }

    json!({
        "query": query,
        "lang": lang,
        "count": results.len(),
        "results": results,
    })
}

/// Every tool in this module.
pub fn tools() -> Vec<RegisteredTool> {
    vec![RegisteredTool::new(definition(), handler)]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_html_tags() {
        assert_eq!(
            strip_html(r#"A <span class="searchmatch">search</span> result"#),
            "A search result"
        );
        assert_eq!(strip_html(""), "");
    }
}
