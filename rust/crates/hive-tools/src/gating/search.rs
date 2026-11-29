//! The `search_tools` tool: lazy-tier promotion and the live tool manifest.
//!
//! Trace: RT-07. Parity: `framework/tools/tool_tiers.py`
//! (`build_search_tools`, `_match_searchable_tools`, `_match_names`,
//! `_first_line`) and `go_hive/internal/tools/tiers.go`.
//!
//! Resolution is deterministic — no model in the loop:
//!
//! * `select:a,b,c` loads those exact names (those present in the tier).
//! * `inventory` reports loaded/searchable/disabled/unavailable without
//!   loading anything.
//! * Free text scores each searchable tool by token overlap over its name and
//!   description, returning the best `max_results` with at least one hit.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, PoisonError};

use regex::Regex;
use serde_json::{Value, json};

use crate::error::ToolError;
use crate::registry::ToolExecutor;
use crate::tool::{Tool, ToolResult};

/// Anything that can back `search_tools` (a tier state, or a queen phase
/// state implementing the same protocol).
pub trait SearchToolsProvider {
    /// Allowed-but-not-loaded tools.
    fn get_searchable_tools(&self) -> Vec<Tool>;
    /// Currently callable tools.
    fn get_current_tools(&self) -> Vec<Tool>;
    /// Allowlisted names that were never registered this session.
    fn unregistered_allowlisted_names(&self) -> BTreeSet<String>;
    /// Promote names into the loaded set; return the newly loaded ones.
    fn promote_searched_tools(&mut self, names: &[String]) -> Vec<String>;
    /// The live inventory for `query="inventory"`.
    fn tool_inventory(&self) -> BTreeMap<String, Vec<String>>;
}

fn non_alnum_re() -> &'static Regex {
    static RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    // INFALLIBLE: constant pattern.
    RE.get_or_init(|| Regex::new(r"[^a-z0-9]+").expect("constant token regex"))
}

/// Render a string the way Python's `repr` does for a simple quoted value.
///
/// Parity: `go_hive/internal/tools/coerce.go::pythonRepr` (single quotes,
/// escapes `\\`, `\'`, `\n`, `\r`, `\t`; other characters verbatim).
fn python_repr(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('\'');
    for ch in text.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '\'' => out.push_str("\\'"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            other => out.push(other),
        }
    }
    out.push('\'');
    out
}

/// First non-empty line, trimmed and bounded. The manifest only needs a
/// one-line summary.
///
/// Parity: `tool_tiers._first_line` (char-based, ellipsis is `…`).
pub fn first_line(text: &str, max_len: usize) -> String {
    let max_len = if max_len == 0 { 160 } else { max_len };
    for line in text.split('\n') {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        if line.chars().count() <= max_len {
            return line.to_string();
        }
        let kept: String = line.chars().take(max_len - 1).collect();
        return format!("{}…", kept.trim_end());
    }
    String::new()
}

fn tokenize(query: &str) -> Vec<String> {
    non_alnum_re()
        .split(&query.to_lowercase())
        .filter(|token| !token.is_empty())
        .map(str::to_string)
        .collect()
}

/// Resolve a search query against searchable tools.
///
/// Parity: `_match_searchable_tools` (select: preserves caller order and
/// dedupes; free text ranks by score then name).
pub fn match_searchable_tools(query: &str, searchable: &[Tool], limit: usize) -> Vec<String> {
    let limit = if limit == 0 { 5 } else { limit };
    let by_name: BTreeMap<&str, &Tool> = searchable
        .iter()
        .map(|tool| (tool.name.as_str(), tool))
        .collect();
    let trimmed = query.trim();
    if trimmed.to_lowercase().starts_with("select:") {
        let wanted = trimmed["select:".len()..]
            .split(',')
            .map(str::trim)
            .filter(|name| !name.is_empty());
        let mut seen = BTreeSet::new();
        return wanted
            .filter(|name| by_name.contains_key(name) && seen.insert((*name).to_string()))
            .map(str::to_string)
            .collect();
    }
    let tokens = tokenize(trimmed);
    if tokens.is_empty() {
        return Vec::new();
    }
    let mut scored: Vec<(usize, String)> = Vec::new();
    for tool in searchable {
        let haystack = format!("{} {}", tool.name, tool.description).to_lowercase();
        let score = tokens
            .iter()
            .filter(|token| haystack.contains(token.as_str()))
            .count();
        if score > 0 {
            scored.push((score, tool.name.clone()));
        }
    }
    scored.sort_by(|left, right| right.0.cmp(&left.0).then_with(|| left.1.cmp(&right.1)));
    scored.truncate(limit);
    scored.into_iter().map(|(_, name)| name).collect()
}

/// Resolve a query against a bare set of names (no descriptions).
///
/// Parity: `_match_names`.
pub fn match_names(query: &str, names: &BTreeSet<String>) -> Vec<String> {
    let trimmed = query.trim();
    if trimmed.is_empty() || names.is_empty() {
        return Vec::new();
    }
    if trimmed.to_lowercase().starts_with("select:") {
        return trimmed["select:".len()..]
            .split(',')
            .map(str::trim)
            .filter(|name| !name.is_empty() && names.contains(*name))
            .map(str::to_string)
            .collect();
    }
    let tokens = tokenize(trimmed);
    if tokens.is_empty() {
        return Vec::new();
    }
    names
        .iter()
        .filter(|name| {
            let lower = name.to_lowercase();
            tokens.iter().any(|token| lower.contains(token.as_str()))
        })
        .cloned()
        .collect()
}

const INVENTORY_NOTE: &str = "Current session configuration only. Loaded tools are callable; searchable tools need loading; \
disabled tools are excluded by the allowlist; unavailable tools are configured but not registered. \
This does not verify credentials or service connectivity.";

const LOADED_NOTE: &str = "Loaded. These tools are callable from your next step and stay loaded for the rest of this session.";

/// Run the `search_tools` handler.
///
/// Parity: `build_search_tools`'s inner `search_tools` coroutine (the returned
/// JSON is the model-visible string).
pub fn run_search_tools(
    provider: &mut dyn SearchToolsProvider,
    query: &str,
    max_results: Option<i64>,
) -> Result<String, ToolError> {
    if query.trim().eq_ignore_ascii_case("inventory") {
        let mut payload = serde_json::Map::new();
        payload.insert("note".into(), Value::String(INVENTORY_NOTE.to_string()));
        for (key, value) in provider.tool_inventory() {
            payload.insert(
                key,
                Value::Array(value.into_iter().map(Value::String).collect()),
            );
        }
        return Ok(Value::Object(payload).to_string());
    }

    let searchable = provider.get_searchable_tools();
    let unavailable = match_names(query, &provider.unregistered_allowlisted_names());
    let current: BTreeSet<String> = provider
        .get_current_tools()
        .into_iter()
        .map(|tool| tool.name)
        .collect();
    let already_loaded = match_names(query, &current);
    let already_loaded_note = format!(
        "{} is already loaded and callable right now — invoke it directly on your next step. No search_tools call is needed.",
        already_loaded.join(", ")
    );

    if searchable.is_empty() {
        if !already_loaded.is_empty() {
            return Ok(json!({
                "loaded": [],
                "already_loaded": already_loaded,
                "note": already_loaded_note,
            })
            .to_string());
        }
        if !unavailable.is_empty() {
            return Ok(json!({
                "loaded": [],
                "unavailable": unavailable,
                "note": format!(
                    "{} is configured but unavailable: it was not registered in this session. Check runtime configuration, credentials, and server status. Every other allowed tool is already loaded.",
                    unavailable.join(", ")
                ),
            })
            .to_string());
        }
        return Ok(json!({
            "loaded": [],
            "note": "Nothing to load — every tool you are allowed to use is already loaded.",
        })
        .to_string());
    }

    let limit = max_results.unwrap_or(5).max(1) as usize;
    let matches = match_searchable_tools(query, &searchable, limit);
    if matches.is_empty() {
        let mut all_names: Vec<String> = searchable.iter().map(|tool| tool.name.clone()).collect();
        all_names.sort();
        let available = all_names.join(", ");
        if !already_loaded.is_empty() {
            return Ok(json!({
                "loaded": [],
                "already_loaded": already_loaded,
                "note": already_loaded_note,
            })
            .to_string());
        }
        if !unavailable.is_empty() {
            return Ok(json!({
                "loaded": [],
                "unavailable": unavailable,
                "note": format!(
                    "{} is configured but unavailable: it was not registered in this session. Check runtime configuration, credentials, and server status. Other searchable tools: {}.",
                    unavailable.join(", "),
                    available
                ),
            })
            .to_string());
        }
        return Ok(json!({
            "loaded": [],
            "note": format!(
                "No searchable tool matched {}. Searchable tools: {available}. Retry with different keywords or search_tools(query=\"select:exact_name\").",
                python_repr(query)
            ),
        })
        .to_string());
    }

    let by_name: BTreeMap<&str, &Tool> = searchable
        .iter()
        .map(|tool| (tool.name.as_str(), tool))
        .collect();
    let loaded = provider.promote_searched_tools(&matches);
    let already: Vec<String> = matches
        .iter()
        .filter(|name| !loaded.iter().any(|loaded_name| loaded_name == *name))
        .cloned()
        .collect();
    let tools: Vec<Value> = matches
        .iter()
        .map(|name| {
            let description = by_name
                .get(name.as_str())
                .map(|tool| first_line(&tool.description, 160))
                .unwrap_or_default();
            json!({"name": name, "description": description})
        })
        .collect();

    Ok(json!({
        "loaded": loaded,
        "already_loaded": already,
        "tools": tools,
        "note": LOADED_NOTE,
    })
    .to_string())
}

/// Parse `max_results` from a tool-input value the way Python's
/// `int(max_results)`/`max(1, ...)` does (invalid values fall back to 5).
fn parse_max_results(value: Option<&Value>) -> Option<i64> {
    let value = value?;
    match value {
        Value::Number(number) => number
            .as_i64()
            .or_else(|| number.as_u64().and_then(|n| i64::try_from(n).ok()))
            .or_else(|| number.as_f64().map(|n| n as i64)),
        Value::String(text) => text.trim().parse::<f64>().ok().map(|n| n as i64),
        _ => None,
    }
}

/// Build the `search_tools` definition (byte-compatible description and
/// schema with the Python registration).
pub fn search_tools_definition() -> Tool {
    Tool::new(
        "search_tools",
        "Loads tool schemas so you can call them. Tools in the <searchable_tools> block of your system prompt are listed by name only — \
their schemas are not loaded, so they cannot be called until you load them here. Once loaded, a tool is callable on your next step \
exactly like an always-on tool, and stays loaded for the rest of the session.\n\nQuery forms:\n\
- \"inventory\" — report loaded, searchable, disabled, and unavailable tools without loading anything. Use before describing your capabilities.\n\
- \"select:name_a,name_b\" — load these exact tools by name (no limit). Preferred: the <searchable_tools> list already gives you the names, \
so pass all the ones this task needs in a single call.\n\
- \"send gmail email\" — keyword search; loads up to max_results best matches.",
        json!({
            "type": "object",
            "properties": {
                "query": {
                    "type": "string",
                    "description": "\"select:name_a,name_b\" to load exact tools by name, or keywords to search.",
                },
                "max_results": {
                    "type": "number",
                    "description": "Max tools a keyword search loads (default 5). Ignored by select:, which loads every name you pass.",
                    "default": 5,
                },
            },
            "required": ["query"],
        }),
    )
}

/// Build an async executor over a shared tier state.
///
/// Register with `registry.register("search_tools", search_tools_definition(),
/// build_search_tools_executor(tier))`; promotion mutates the shared state, so
/// the next turn's request sees the loaded schema.
pub fn build_search_tools_executor(
    provider: Arc<Mutex<crate::gating::ToolTierState>>,
) -> ToolExecutor {
    Arc::new(move |inputs| {
        let provider = Arc::clone(&provider);
        Box::pin(async move {
            let query = inputs
                .get("query")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let limit = parse_max_results(inputs.get("max_results"));
            let mut guard = provider.lock().unwrap_or_else(PoisonError::into_inner);
            Ok(match run_search_tools(&mut *guard, &query, limit) {
                Ok(content) => ToolResult::text("", content),
                Err(error) => ToolResult::json_error("", error.to_string()),
            })
        })
    })
}

#[cfg(test)]
mod tests {
    // Parity: tool_tiers.py::build_search_tools / _match_searchable_tools /
    // _match_names / _first_line (go tiers_test.go).
    use super::*;
    use crate::gating::ToolTierState;
    use serde_json::json;

    fn tool(name: &str, description: &str) -> Tool {
        Tool::new(name, description, json!({"type": "object"}))
    }

    fn tier() -> ToolTierState {
        let mut state = ToolTierState::with_pool(vec![
            tool("browser_interact", "click the page"),
            tool("browser_upload", "upload a file"),
            tool("send_email", "send gmail email"),
            tool("task_update", "update a task"),
        ]);
        state.set_always_enabled_names(BTreeSet::from(["browser_interact".to_string()]));
        state.set_gateable_names(BTreeSet::from([
            "browser_upload".to_string(),
            "send_email".to_string(),
        ]));
        state
    }

    fn run(state: &mut ToolTierState, inputs: Value) -> Value {
        let query = inputs["query"].as_str().unwrap_or_default();
        let limit = parse_max_results(inputs.get("max_results"));
        let out = run_search_tools(state, query, limit).expect("search");
        serde_json::from_str(&out).expect("json")
    }

    #[test]
    fn keyword_search_promotes_matches() {
        let mut state = tier();
        let out = run(&mut state, json!({"query": "gmail email"}));
        assert_eq!(out["loaded"], json!(["send_email"]));
        assert_eq!(out["already_loaded"], json!([]));
        assert_eq!(out["tools"][0]["name"], "send_email");
        assert_eq!(out["tools"][0]["description"], "send gmail email");
        assert!(
            state
                .loaded_tool_names()
                .contains(&"send_email".to_string())
        );
        assert!(!state.searchable_names().contains("send_email"));
    }

    #[test]
    fn select_loads_exact_names_without_limit() {
        let mut state = tier();
        let out = run(
            &mut state,
            json!({"query": "select:browser_upload,send_email", "max_results": 1}),
        );
        assert_eq!(out["loaded"], json!(["browser_upload", "send_email"]));
    }

    #[test]
    fn already_loaded_tool_is_reported_instead_of_no_match() {
        let mut state = tier();
        // `select:` names only searchable or loaded tools; browser_interact is
        // already eager, so the handler reports it instead of "no match".
        let out = run(&mut state, json!({"query": "select:browser_interact"}));
        assert_eq!(out["loaded"], json!([]));
        assert_eq!(out["already_loaded"], json!(["browser_interact"]));
        assert!(
            out["note"]
                .as_str()
                .is_some_and(|note| note.contains("already loaded"))
        );
    }

    #[test]
    fn unavailable_allowlisted_tool_is_reported_honestly() {
        let mut state = tier();
        state.set_enabled_allowlist(Some(vec![
            "browser_upload".to_string(),
            "send_email".to_string(),
            "chart_render".to_string(),
        ]));
        let out = run(&mut state, json!({"query": "chart_render"}));
        assert_eq!(out["unavailable"], json!(["chart_render"]));
        assert!(
            out["note"]
                .as_str()
                .is_some_and(|note| note.contains("configured but unavailable"))
        );
    }

    #[test]
    fn no_match_lists_searchable_tools() {
        let mut state = tier();
        let out = run(&mut state, json!({"query": "zzzzz"}));
        assert_eq!(out["loaded"], json!([]));
        assert!(
            out["note"]
                .as_str()
                .is_some_and(|note| note.contains("Searchable tools: browser_upload, send_email"))
        );
    }

    #[test]
    fn inventory_reports_the_session_without_loading() {
        let mut state = tier();
        state.set_enabled_allowlist(Some(vec!["browser_upload".to_string()]));
        let before = state.loaded_tool_names().to_vec();
        let out = run(&mut state, json!({"query": "inventory"}));
        assert_eq!(out["loaded"], json!(["browser_interact", "task_update"]));
        assert!(
            out["note"]
                .as_str()
                .is_some_and(|note| note.contains("Current session configuration only"))
        );
        assert_eq!(state.loaded_tool_names(), before);
    }

    #[test]
    fn first_line_trims_and_ellipsizes_by_char() {
        assert_eq!(first_line("\n  hello  \nworld", 160), "hello");
        assert_eq!(first_line("执行工具描述", 4), "执行工…");
        assert_eq!(first_line("", 160), "");
    }

    #[test]
    fn select_dedupes_and_keeps_caller_order() {
        let tools = vec![tool("a", ""), tool("b", "")];
        assert_eq!(
            match_searchable_tools("select:b,a,b,missing", &tools, 5),
            vec!["b".to_string(), "a".to_string()]
        );
    }

    #[test]
    fn free_text_ranks_by_score_then_name() {
        let tools = vec![
            tool("mail_send", "send email"),
            tool("email_read", "read email"),
            tool("other", "nothing"),
        ];
        assert_eq!(
            match_searchable_tools("email send", &tools, 5),
            vec!["mail_send".to_string(), "email_read".to_string()]
        );
    }

    #[tokio::test]
    async fn executor_parses_inputs_and_promotes() {
        let state = Arc::new(Mutex::new(tier()));
        let executor = build_search_tools_executor(Arc::clone(&state));
        let mut inputs = serde_json::Map::new();
        inputs.insert("query".into(), json!("select:send_email"));
        let result = executor(inputs).await.expect("executor");
        assert!(!result.is_error);
        let parsed: Value = serde_json::from_str(&result.content).expect("json");
        assert_eq!(parsed["loaded"], json!(["send_email"]));
        assert!(
            state
                .lock()
                .expect("lock")
                .loaded_tool_names()
                .contains(&"send_email".to_string())
        );
    }

    #[test]
    fn definition_exposes_query_as_required() {
        let definition = search_tools_definition();
        assert_eq!(definition.name, "search_tools");
        assert_eq!(definition.input_schema()["required"], json!(["query"]));
        assert_eq!(
            definition.input_schema()["properties"]["max_results"]["default"],
            5
        );
    }
}
