//! News search across NewsData.io and Finlight.me.
//!
//! Trace: TOOL-03. Upstream:
//! `tools/src/aden_tools/tools/news_tool/news_tool.py` (7 actions).
//! Credentials: `tools/src/aden_tools/credentials/news.py`
//! (`newsdata` → `NEWSDATA_API_KEY`, `finlight` → `FINLIGHT_API_KEY`).
//! Contract: `contracts/integration-tools.json` module `news_tool`.
//!
//! Parity: NewsData is the primary provider (the archive endpoint is used when
//! either date is supplied) and Finlight is the fallback; both keep the upstream
//! query/body construction, 30 s timeout, three 429 retries with `2**attempt`
//! second sleeps, result projection, appended metadata keys, and the exact
//! error dictionaries. Finlight sentiment scores are normalised to `[-1, 1]`.
//!
//! Known differences: transport failures carry the Rust error text after the
//! upstream `Network error: ` prefix (a timeout uses `timed out`), and a
//! JSON-decode failure, which upstream leaves uncaught, becomes the
//! `Request failed: <message>` object so the tool never panics (R-021). The
//! Finlight JSON body is serialised compactly; only its whitespace differs.

use std::time::Duration;

use chrono::{Days, Local};
use serde_json::{Map, Value, json};

use crate::catalog::{ParamDef, RegisteredTool, ToolContext, ToolDef, error_object, optional_i64};
use crate::http::{HttpError, HttpRequest, HttpResponse};
use crate::tools::ToolFuture;

/// Upstream module name.
pub const MODULE: &str = "news_tool";
/// NewsData latest/search endpoint.
pub const NEWSDATA_URL: &str = "https://newsdata.io/api/1/news";
/// NewsData archive endpoint (used when a date range is supplied).
pub const NEWSDATA_ARCHIVE_URL: &str = "https://newsdata.io/api/1/archive";
/// Finlight articles endpoint.
pub const FINLIGHT_URL: &str = "https://api.finlight.me/v2/articles";
/// Upstream request timeout (`httpx.get(..., timeout=30.0)`).
pub const TIMEOUT: Duration = Duration::from_secs(30);
/// Upstream retry budget (`max_retries = 3`).
const MAX_RETRIES: u32 = 3;

/// Provider selection inputs shared by every search action.
#[derive(Clone, Default)]
struct SearchParams {
    query: Option<String>,
    from_date: Option<String>,
    to_date: Option<String>,
    language: Option<String>,
    limit: i64,
    sources: Option<String>,
    category: Option<String>,
    country: Option<String>,
}

/// Transport/decode failure inside one provider.
enum ProviderError {
    Timeout,
    Transport(String),
    Decode(String),
}

fn credential(ctx: &ToolContext, name: &str, env_var: &str) -> Option<String> {
    ctx.credentials
        .get(name)
        .or_else(|| std::env::var(env_var).ok())
        .filter(|value| !value.is_empty())
}

fn credentials(ctx: &ToolContext) -> (Option<String>, Option<String>) {
    (
        credential(ctx, "newsdata", "NEWSDATA_API_KEY"),
        credential(ctx, "finlight", "FINLIGHT_API_KEY"),
    )
}

fn no_credentials() -> Value {
    json!({
        "error": "No news credentials configured",
        "help": "Set NEWSDATA_API_KEY or FINLIGHT_API_KEY environment variable",
    })
}

/// Python truthiness for an optional string (`None` and `""` are falsy).
fn truthy(value: Option<&String>) -> bool {
    value.is_some_and(|text| !text.is_empty())
}

/// Read an optional string; an explicit JSON `null` stays `None`.
fn option_string(args: &Map<String, Value>, name: &str) -> Option<String> {
    match args.get(name) {
        None | Some(Value::Null) => None,
        Some(Value::String(text)) => Some(text.clone()),
        Some(other) => Some(other.to_string()),
    }
}

/// Optional string with a default, except that an explicit `null` stays `None`.
fn defaulted_string(args: &Map<String, Value>, name: &str, default: &str) -> Option<String> {
    match args.get(name) {
        None => Some(default.to_string()),
        Some(value) => match value {
            Value::Null => None,
            Value::String(text) => Some(text.clone()),
            other => Some(other.to_string()),
        },
    }
}

/// `_normalize_limit`: `max(limit, 1)` with a default of 10.
fn normalize_limit(args: &Map<String, Value>) -> i64 {
    optional_i64(args, "limit", 10).max(1)
}

/// `_build_date_range`: local `date.today()` and `today - days_back`.
fn date_range(days_back: i64) -> (String, String) {
    let end = Local::now().date_naive();
    let start = if days_back >= 0 {
        end.checked_sub_days(Days::new(days_back as u64))
    } else {
        end.checked_add_days(Days::new(days_back.unsigned_abs()))
    }
    .unwrap_or(end);
    (
        start.format("%Y-%m-%d").to_string(),
        end.format("%Y-%m-%d").to_string(),
    )
}

fn transport(error: HttpError) -> ProviderError {
    match error {
        HttpError::Timeout => ProviderError::Timeout,
        HttpError::Network(message) | HttpError::Other(message) => {
            ProviderError::Transport(message)
        }
    }
}

/// Map a provider failure onto the upstream `_try_provider` dictionary.
fn provider_error(error: ProviderError) -> Value {
    match error {
        ProviderError::Timeout => error_object("Network error: timed out"),
        ProviderError::Transport(message) => error_object(format!("Network error: {message}")),
        ProviderError::Decode(message) => error_object(format!("Request failed: {message}")),
    }
}

fn decode(body: &str) -> Result<Value, ProviderError> {
    serde_json::from_str(body).map_err(|error| ProviderError::Decode(error.to_string()))
}

/// `httpx.get` with the upstream 429 retry loop.
async fn get_with_retry(
    ctx: &ToolContext,
    url: &str,
    query: &[(&str, String)],
) -> Result<HttpResponse, ProviderError> {
    let mut attempt: u32 = 0;
    loop {
        let response = ctx
            .http
            .get(url, query, &[], TIMEOUT)
            .await
            .map_err(transport)?;
        if response.status == 429 && attempt < MAX_RETRIES {
            tokio::time::sleep(Duration::from_secs(1u64 << attempt)).await;
            attempt += 1;
            continue;
        }
        return Ok(response);
    }
}

/// `httpx.post` with the upstream 429 retry loop.
async fn post_with_retry(
    ctx: &ToolContext,
    url: &str,
    headers: &[(&str, String)],
    body: &str,
) -> Result<HttpResponse, ProviderError> {
    let mut attempt: u32 = 0;
    loop {
        let response = ctx
            .http
            .send(HttpRequest::post(url, headers, body.to_string(), TIMEOUT))
            .await
            .map_err(transport)?;
        if response.status == 429 && attempt < MAX_RETRIES {
            tokio::time::sleep(Duration::from_secs(1u64 << attempt)).await;
            attempt += 1;
            continue;
        }
        return Ok(response);
    }
}

/// `response.json()` followed by a `.get(...)` lookup that may fail.
fn nested_message(body: &str, outer: &str) -> String {
    let fallback = body.to_string();
    let Ok(value) = serde_json::from_str::<Value>(body) else {
        return fallback;
    };
    let Some(container) = value.get(outer).and_then(Value::as_object) else {
        return fallback;
    };
    match container.get("message") {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Null) => "None".to_string(),
        Some(other) => other.to_string(),
        None => fallback,
    }
}

fn top_message(body: &str) -> String {
    let fallback = body.to_string();
    let Ok(value) = serde_json::from_str::<Value>(body) else {
        return fallback;
    };
    let Some(container) = value.as_object() else {
        return fallback;
    };
    match container.get("message") {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Null) => "None".to_string(),
        Some(other) => other.to_string(),
        None => fallback,
    }
}

/// `_newsdata_error`.
fn newsdata_error(response: &HttpResponse) -> Value {
    match response.status {
        401 => error_object("Invalid NewsData API key"),
        429 => error_object("NewsData rate limit exceeded. Try again later."),
        422 => {
            let detail = nested_message(&response.body, "results");
            error_object(format!("Invalid NewsData parameters: {detail}"))
        }
        status => error_object(format!("NewsData request failed: HTTP {status}")),
    }
}

/// `_finlight_error`.
fn finlight_error(response: &HttpResponse) -> Value {
    match response.status {
        401 => error_object("Invalid Finlight API key"),
        429 => error_object("Finlight rate limit exceeded. Try again later."),
        422 => {
            let detail = top_message(&response.body);
            error_object(format!("Invalid Finlight parameters: {detail}"))
        }
        status => error_object(format!("Finlight request failed: HTTP {status}")),
    }
}

/// Python `mapping.get(name, "")`.
fn field(item: &Value, name: &str) -> Value {
    item.get(name).cloned().unwrap_or_else(|| json!(""))
}

fn is_truthy_value(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(flag) => *flag,
        Value::Number(number) => number.as_f64().is_some_and(|value| value != 0.0),
        Value::String(text) => !text.is_empty(),
        Value::Array(items) => !items.is_empty(),
        Value::Object(map) => !map.is_empty(),
    }
}

/// Python `a or b or c` over JSON values, falling back to `""`.
fn first_truthy(values: &[Option<&Value>]) -> Value {
    values
        .iter()
        .flatten()
        .find(|value| is_truthy_value(value))
        .map_or_else(|| json!(""), |value| (*value).clone())
}

/// `_format_article`.
fn format_article(
    title: Value,
    source: Value,
    date: Value,
    url: Value,
    snippet: Value,
    sentiment: Option<Value>,
) -> Value {
    let mut article = Map::new();
    article.insert("title".into(), title);
    article.insert("source".into(), source);
    article.insert("date".into(), date);
    article.insert("url".into(), url);
    article.insert("snippet".into(), snippet);
    if let Some(sentiment) = sentiment {
        article.insert("sentiment".into(), sentiment);
    }
    Value::Object(article)
}

/// `_parse_newsdata_results`.
fn parse_newsdata(data: &Value) -> Vec<Value> {
    data.get("results")
        .and_then(Value::as_array)
        .map_or_else(Vec::new, |items| {
            items
                .iter()
                .map(|item| {
                    format_article(
                        field(item, "title"),
                        field(item, "source_id"),
                        field(item, "pubDate"),
                        field(item, "link"),
                        field(item, "description"),
                        None,
                    )
                })
                .collect()
        })
}

/// `_normalize_sentiment`.
fn normalize_sentiment(raw: &Value) -> Option<Value> {
    match raw {
        Value::Null => None,
        Value::Number(number) => {
            let value = number.as_f64()?;
            serde_json::Number::from_f64(value.clamp(-1.0, 1.0)).map(Value::Number)
        }
        // Python treats `bool` as an `int` (`float(True) == 1.0`).
        Value::Bool(flag) => {
            serde_json::Number::from_f64(if *flag { 1.0 } else { 0.0 }).map(Value::Number)
        }
        Value::String(text) => match text.trim().to_lowercase().as_str() {
            "positive" => serde_json::Number::from_f64(1.0).map(Value::Number),
            "negative" => serde_json::Number::from_f64(-1.0).map(Value::Number),
            "neutral" => serde_json::Number::from_f64(0.0).map(Value::Number),
            _ => None,
        },
        _ => None,
    }
}

/// `_parse_finlight_results`.
fn parse_finlight(data: &Value, include_sentiment: bool) -> Vec<Value> {
    let raw = ["articles", "data", "results"]
        .iter()
        .filter_map(|key| data.get(*key))
        .find(|value| is_truthy_value(value));
    let Some(items) = raw.and_then(Value::as_array) else {
        return Vec::new();
    };
    items
        .iter()
        .map(|item| {
            let sentiment = if include_sentiment {
                normalize_sentiment(&first_truthy(&[
                    item.get("sentiment"),
                    item.get("sentiment_score"),
                ]))
            } else {
                None
            };
            format_article(
                field(item, "title"),
                field(item, "source"),
                first_truthy(&[item.get("publishDate"), item.get("published_at")]),
                first_truthy(&[item.get("link"), item.get("url")]),
                first_truthy(&[item.get("summary"), item.get("description")]),
                sentiment,
            )
        })
        .collect()
}

fn push_non_empty(
    params: &mut Vec<(&'static str, String)>,
    name: &'static str,
    value: Option<&String>,
) {
    if let Some(value) = value.filter(|value| !value.is_empty()) {
        params.push((name, value.clone()));
    }
}

/// `_search_newsdata`.
async fn search_newsdata(
    ctx: &ToolContext,
    params: &SearchParams,
    api_key: &str,
) -> Result<Value, ProviderError> {
    let use_archive = truthy(params.from_date.as_ref()) || truthy(params.to_date.as_ref());
    let url = if use_archive {
        NEWSDATA_ARCHIVE_URL
    } else {
        NEWSDATA_URL
    };
    let mut query: Vec<(&str, String)> = vec![("apikey", api_key.to_string())];
    push_non_empty(&mut query, "q", params.query.as_ref());
    if use_archive {
        push_non_empty(&mut query, "from_date", params.from_date.as_ref());
        push_non_empty(&mut query, "to_date", params.to_date.as_ref());
    }
    push_non_empty(&mut query, "language", params.language.as_ref());
    push_non_empty(&mut query, "category", params.category.as_ref());
    push_non_empty(&mut query, "country", params.country.as_ref());
    query.push(("size", params.limit.max(1).to_string()));
    push_non_empty(&mut query, "sources", params.sources.as_ref());

    let response = get_with_retry(ctx, url, &query).await?;
    if response.status != 200 {
        return Ok(newsdata_error(&response));
    }
    let data = decode(&response.body)?;
    let results = parse_newsdata(&data);
    let total = results.len();
    Ok(json!({
        "results": results,
        "total": total,
        "provider": "newsdata",
    }))
}

/// `_search_finlight`.
async fn search_finlight(
    ctx: &ToolContext,
    params: &SearchParams,
    api_key: &str,
    include_sentiment: bool,
) -> Result<Value, ProviderError> {
    let query = if truthy(params.query.as_ref()) {
        params.query.clone()
    } else if truthy(params.category.as_ref()) {
        params.category.clone()
    } else {
        None
    };
    let mut body = Map::new();
    if truthy(query.as_ref()) {
        body.insert("query".into(), json!(query));
    }
    if truthy(params.from_date.as_ref()) {
        body.insert("from".into(), json!(params.from_date));
    }
    if truthy(params.to_date.as_ref()) {
        body.insert("to".into(), json!(params.to_date));
    }
    if truthy(params.language.as_ref()) {
        body.insert("language".into(), json!(params.language));
    }
    body.insert("pageSize".into(), json!(params.limit.max(1)));
    body.insert("page".into(), json!(1));
    if let Some(sources) = params.sources.as_ref().filter(|value| !value.is_empty()) {
        let list: Vec<Value> = sources
            .split(',')
            .map(str::trim)
            .filter(|source| !source.is_empty())
            .map(|source| json!(source))
            .collect();
        if !list.is_empty() {
            body.insert("sources".into(), Value::Array(list));
        }
    }
    if let Some(country) = params.country.as_ref().filter(|value| !value.is_empty()) {
        body.insert("countries".into(), json!([country.to_uppercase()]));
    }
    let headers = [
        ("X-API-KEY", api_key.to_string()),
        ("Accept", "application/json".to_string()),
    ];
    let payload = Value::Object(body).to_string();
    let response = post_with_retry(ctx, FINLIGHT_URL, &headers, &payload).await?;
    if response.status != 200 {
        return Ok(finlight_error(&response));
    }
    let data = decode(&response.body)?;
    let results = parse_finlight(&data, include_sentiment);
    let total = results.len();
    Ok(json!({
        "results": results,
        "total": total,
        "provider": "finlight",
    }))
}

fn has_error(value: &Value) -> bool {
    value.get("error").is_some()
}

/// `_search_with_fallback`.
async fn search_with_fallback(
    ctx: &ToolContext,
    newsdata_key: Option<String>,
    finlight_key: Option<String>,
    params: &SearchParams,
) -> Value {
    let primary = match newsdata_key {
        Some(key) => match search_newsdata(ctx, params, &key).await {
            Ok(value) => value,
            Err(error) => provider_error(error),
        },
        None => error_object("NewsData credentials not configured"),
    };
    if !has_error(&primary) {
        return primary;
    }
    let Some(finlight_key) = finlight_key else {
        return primary;
    };
    let fallback = match search_finlight(ctx, params, &finlight_key, false).await {
        Ok(value) => value,
        Err(error) => provider_error(error),
    };
    if !has_error(&fallback) {
        return fallback;
    }
    json!({
        "error": "All providers failed",
        "providers": {"primary": primary, "fallback": fallback},
    })
}

fn insert_field(value: &mut Value, name: &str, field: Value) {
    if let Value::Object(map) = value {
        map.insert(name.to_string(), field);
    }
}

fn handler_search(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let query = option_string(&args, "query");
        if !truthy(query.as_ref()) {
            return error_object("Query is required");
        }
        let (newsdata_key, finlight_key) = credentials(&ctx);
        if newsdata_key.is_none() && finlight_key.is_none() {
            return no_credentials();
        }
        let params = SearchParams {
            query,
            from_date: option_string(&args, "from_date"),
            to_date: option_string(&args, "to_date"),
            language: defaulted_string(&args, "language", "en"),
            limit: normalize_limit(&args),
            sources: option_string(&args, "sources"),
            category: option_string(&args, "category"),
            country: option_string(&args, "country"),
        };
        let query_text = params.query.clone().unwrap_or_default();
        let mut result = search_with_fallback(&ctx, newsdata_key, finlight_key, &params).await;
        insert_field(&mut result, "query", json!(query_text));
        result
    })
}

fn handler_headlines(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let category = option_string(&args, "category");
        if !truthy(category.as_ref()) {
            return error_object("Category is required");
        }
        let country = option_string(&args, "country");
        if !truthy(country.as_ref()) {
            return error_object("Country is required");
        }
        let (newsdata_key, finlight_key) = credentials(&ctx);
        if newsdata_key.is_none() && finlight_key.is_none() {
            return no_credentials();
        }
        let params = SearchParams {
            query: None,
            from_date: None,
            to_date: None,
            language: None,
            limit: normalize_limit(&args),
            sources: None,
            category: category.clone(),
            country: country.clone(),
        };
        let mut result = search_with_fallback(&ctx, newsdata_key, finlight_key, &params).await;
        insert_field(&mut result, "category", json!(category));
        insert_field(&mut result, "country", json!(country));
        result
    })
}

fn handler_by_company(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let company_name = option_string(&args, "company_name");
        if !truthy(company_name.as_ref()) {
            return error_object("Company name is required");
        }
        let days_back = optional_i64(&args, "days_back", 7);
        if days_back < 0 {
            return error_object("days_back must be 0 or greater");
        }
        let (from_date, to_date) = date_range(days_back);
        let (newsdata_key, finlight_key) = credentials(&ctx);
        if newsdata_key.is_none() && finlight_key.is_none() {
            return no_credentials();
        }
        let company_name = company_name.unwrap_or_default();
        let params = SearchParams {
            query: Some(format!("\"{company_name}\"")),
            from_date: Some(from_date),
            to_date: Some(to_date),
            language: defaulted_string(&args, "language", "en"),
            limit: normalize_limit(&args),
            sources: None,
            category: None,
            country: None,
        };
        let mut result = search_with_fallback(&ctx, newsdata_key, finlight_key, &params).await;
        insert_field(&mut result, "company_name", json!(company_name));
        insert_field(&mut result, "days_back", json!(days_back));
        result
    })
}

fn handler_sentiment(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let query = option_string(&args, "query");
        if !truthy(query.as_ref()) {
            return error_object("Query is required");
        }
        let Some(finlight_key) = credential(&ctx, "finlight", "FINLIGHT_API_KEY") else {
            return json!({
                "error": "Finlight credentials not configured",
                "help": "Set FINLIGHT_API_KEY environment variable",
            });
        };
        let query_text = query.clone().unwrap_or_default();
        let params = SearchParams {
            query,
            from_date: option_string(&args, "from_date"),
            to_date: option_string(&args, "to_date"),
            language: None,
            limit: 10,
            sources: None,
            category: None,
            country: None,
        };
        let result = match search_finlight(&ctx, &params, &finlight_key, true).await {
            Ok(value) => value,
            Err(ProviderError::Timeout) => {
                return error_object("News sentiment request timed out");
            }
            Err(ProviderError::Transport(message)) => {
                return error_object(format!("Network error: {message}"));
            }
            Err(ProviderError::Decode(message)) => {
                return error_object(format!("News sentiment failed: {message}"));
            }
        };
        let mut result = result;
        insert_field(&mut result, "query", json!(query_text));
        result
    })
}

async fn fetch_latest(
    ctx: &ToolContext,
    params: &SearchParams,
    api_key: &str,
) -> Result<Value, ProviderError> {
    let mut query: Vec<(&str, String)> = vec![("apikey", api_key.to_string())];
    push_non_empty(&mut query, "language", params.language.as_ref());
    push_non_empty(&mut query, "category", params.category.as_ref());
    push_non_empty(&mut query, "country", params.country.as_ref());
    query.push(("size", params.limit.max(1).to_string()));

    // Parity: upstream `_fetch_latest` makes a single `httpx.get`; a 429 is
    // returned to the handler, which falls back to the search path.
    let response = ctx
        .http
        .get(NEWSDATA_URL, &query, &[], TIMEOUT)
        .await
        .map_err(transport)?;
    if response.status != 200 {
        return Ok(newsdata_error(&response));
    }
    let data = decode(&response.body)?;
    let results = parse_newsdata(&data);
    let total = results.len();
    Ok(json!({
        "results": results,
        "total": total,
        "provider": "newsdata",
    }))
}

fn handler_latest(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let (newsdata_key, finlight_key) = credentials(&ctx);
        if newsdata_key.is_none() && finlight_key.is_none() {
            return no_credentials();
        }
        let params = SearchParams {
            query: None,
            from_date: None,
            to_date: None,
            language: defaulted_string(&args, "language", "en"),
            limit: normalize_limit(&args),
            sources: None,
            category: option_string(&args, "category"),
            country: option_string(&args, "country"),
        };

        if let Some(key) = newsdata_key.as_ref() {
            let result = match fetch_latest(&ctx, &params, key).await {
                Ok(value) => value,
                Err(error) => provider_error(error),
            };
            if !has_error(&result) {
                return result;
            }
        }

        // Fallback to the search path with a broad query.
        let query = params
            .category
            .clone()
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| "breaking news".to_string());
        let fallback_params = SearchParams {
            query: Some(query),
            ..params
        };
        search_with_fallback(&ctx, newsdata_key, finlight_key, &fallback_params).await
    })
}

fn handler_by_source(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let sources = option_string(&args, "sources");
        if !truthy(sources.as_ref()) {
            return error_object("sources is required (comma-separated source IDs)");
        }
        let days_back = optional_i64(&args, "days_back", 7);
        let (from_date, to_date) = date_range(days_back);
        let (newsdata_key, finlight_key) = credentials(&ctx);
        if newsdata_key.is_none() && finlight_key.is_none() {
            return no_credentials();
        }
        let query = option_string(&args, "query");
        let params = SearchParams {
            query: query.clone(),
            from_date: Some(from_date),
            to_date: Some(to_date),
            language: defaulted_string(&args, "language", "en"),
            limit: normalize_limit(&args),
            sources: sources.clone(),
            category: None,
            country: None,
        };
        let mut result = search_with_fallback(&ctx, newsdata_key, finlight_key, &params).await;
        insert_field(&mut result, "sources", json!(sources));
        if truthy(query.as_ref()) {
            insert_field(&mut result, "query", json!(query));
        }
        result
    })
}

fn handler_by_topic(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let topic = option_string(&args, "topic");
        if !truthy(topic.as_ref()) {
            return error_object("topic is required");
        }
        let days_back = optional_i64(&args, "days_back", 3);
        let (from_date, to_date) = date_range(days_back);
        let (newsdata_key, finlight_key) = credentials(&ctx);
        if newsdata_key.is_none() && finlight_key.is_none() {
            return no_credentials();
        }
        let params = SearchParams {
            query: topic.clone(),
            from_date: Some(from_date),
            to_date: Some(to_date),
            language: defaulted_string(&args, "language", "en"),
            limit: normalize_limit(&args),
            sources: None,
            category: None,
            country: option_string(&args, "country"),
        };
        let mut result = search_with_fallback(&ctx, newsdata_key, finlight_key, &params).await;
        insert_field(&mut result, "topic", json!(topic));
        insert_field(&mut result, "days_back", json!(days_back));
        result
    })
}

/// Every tool in this module, in upstream registration order.
pub fn tools() -> Vec<RegisteredTool> {
    vec![
        RegisteredTool::new(
            ToolDef::new(
                MODULE,
                "news_search",
                "Search news articles with filters.",
                vec![
                    ParamDef::required("query", "string"),
                    ParamDef::optional("from_date", "string", json!(null)),
                    ParamDef::optional("to_date", "string", json!(null)),
                    ParamDef::optional("language", "string", json!("en")),
                    ParamDef::optional("limit", "integer", json!(10)),
                    ParamDef::optional("sources", "string", json!(null)),
                    ParamDef::optional("category", "string", json!(null)),
                    ParamDef::optional("country", "string", json!(null)),
                ],
            ),
            handler_search,
        ),
        RegisteredTool::new(
            ToolDef::new(
                MODULE,
                "news_headlines",
                "Get top news headlines by category and country.",
                vec![
                    ParamDef::required("category", "string"),
                    ParamDef::required("country", "string"),
                    ParamDef::optional("limit", "integer", json!(10)),
                ],
            ),
            handler_headlines,
        ),
        RegisteredTool::new(
            ToolDef::new(
                MODULE,
                "news_by_company",
                "Get news mentioning a specific company.",
                vec![
                    ParamDef::required("company_name", "string"),
                    ParamDef::optional("days_back", "integer", json!(7)),
                    ParamDef::optional("limit", "integer", json!(10)),
                    ParamDef::optional("language", "string", json!("en")),
                ],
            ),
            handler_by_company,
        ),
        RegisteredTool::new(
            ToolDef::new(
                MODULE,
                "news_sentiment",
                "Get news with sentiment analysis (Finlight provider).",
                vec![
                    ParamDef::required("query", "string"),
                    ParamDef::optional("from_date", "string", json!(null)),
                    ParamDef::optional("to_date", "string", json!(null)),
                ],
            ),
            handler_sentiment,
        ),
        RegisteredTool::new(
            ToolDef::new(
                MODULE,
                "news_latest",
                "Get the latest breaking news without a search query.",
                vec![
                    ParamDef::optional("language", "string", json!("en")),
                    ParamDef::optional("country", "string", json!(null)),
                    ParamDef::optional("category", "string", json!(null)),
                    ParamDef::optional("limit", "integer", json!(10)),
                ],
            ),
            handler_latest,
        ),
        RegisteredTool::new(
            ToolDef::new(
                MODULE,
                "news_by_source",
                "Get news from specific sources.",
                vec![
                    ParamDef::required("sources", "string"),
                    ParamDef::optional("query", "string", json!(null)),
                    ParamDef::optional("days_back", "integer", json!(7)),
                    ParamDef::optional("language", "string", json!("en")),
                    ParamDef::optional("limit", "integer", json!(10)),
                ],
            ),
            handler_by_source,
        ),
        RegisteredTool::new(
            ToolDef::new(
                MODULE,
                "news_by_topic",
                "Get news articles about a broad topic or industry.",
                vec![
                    ParamDef::required("topic", "string"),
                    ParamDef::optional("days_back", "integer", json!(3)),
                    ParamDef::optional("language", "string", json!("en")),
                    ParamDef::optional("country", "string", json!(null)),
                    ParamDef::optional("limit", "integer", json!(10)),
                ],
            ),
            handler_by_topic,
        ),
    ]
}
