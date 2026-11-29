//! Cross-session message search and dated-timeline search.
//!
//! Trace: DATA-08. Parity: `tools/src/memory_tools` (`search_messages`,
//! `search_timeline`), `framework/agents/queen/timeline.py`; reference
//! `go_hive/go-hive/internal/memory/search.go`, `search_timeline.go`.
//!
//! `events.jsonl` is the source of truth. Only in-scope text is searchable:
//! `client_input_received.data.content` (user), the last
//! `client_output_delta.data.snapshot` of each assistant turn, and
//! `tool_call_completed.data.result` (or the spilled body it points at).
//! Tool names, arguments, reasoning and token counts never enter the haystack.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use chrono::{DateTime, FixedOffset, NaiveDate, NaiveDateTime};
use regex::Regex;
use serde::Serialize;
use serde_json::Value;

pub const SEARCH_DEFAULT_MAX_MATCHES: usize = 20;
pub const SEARCH_DEFAULT_TURN_CHAR_CAP: usize = 4_000;
pub const SEARCH_DEFAULT_PER_MESSAGE_CHARS: usize = 800;
pub const SEARCH_MAX_SPILL_COPY_RUNES: usize = 1 << 20;
pub const SEARCH_OMITTED_MARKER: &str = "…[{0} chars omitted]…";

pub const SEARCH_TIMELINE_DEFAULT_MAX_RESULTS: usize = 60;
pub const SEARCH_TIMELINE_MAX_RESULTS: usize = 300;

/// The owner namespace a memory search runs in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SearchScope {
    Queens,
    Colonies,
}

impl SearchScope {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Queens => "queens",
            Self::Colonies => "colonies",
        }
    }
}

/// One resolved `(scope, owner)` pair.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScopeRef {
    pub scope: SearchScope,
    pub owner: String,
}

/// The dict-shaped tool error: `{"error": code, ...}`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolError {
    pub code: String,
    pub message: String,
    pub feature: Option<String>,
    pub position: Option<usize>,
    pub available: Option<Vec<String>>,
}

impl ToolError {
    fn new(code: &str, message: impl Into<String>) -> Self {
        Self {
            code: code.to_string(),
            message: message.into(),
            feature: None,
            position: None,
            available: None,
        }
    }

    /// Render exactly as the MCP tool would.
    pub fn to_value(&self) -> Value {
        let mut map = serde_json::Map::new();
        map.insert("error".into(), Value::String(self.code.clone()));
        map.insert("message".into(), Value::String(self.message.clone()));
        if let Some(feature) = &self.feature {
            map.insert("feature".into(), Value::String(feature.clone()));
        }
        map.insert(
            "position".into(),
            self.position
                .map(|position| Value::from(position as u64))
                .unwrap_or(Value::Null),
        );
        if let Some(available) = &self.available {
            map.insert(
                "available".into(),
                Value::Array(available.iter().cloned().map(Value::String).collect()),
            );
        }
        Value::Object(map)
    }
}

fn search_quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', "\\'"))
}

/// `<home>/<scope>`.
pub fn search_scope_root(home_root: &Path, scope: SearchScope) -> PathBuf {
    home_root.join(scope.as_str())
}

/// `<home>/<scope>/<owner>`.
pub fn search_owner_dir(home_root: &Path, scope: SearchScope, owner: &str) -> PathBuf {
    search_scope_root(home_root, scope).join(owner)
}

/// Directories holding an owner's `session_*` directories. A queen has one; a
/// colony has one per queen that has overseen it.
pub fn search_session_roots(home_root: &Path, scope: SearchScope, owner: &str) -> Vec<PathBuf> {
    if scope == SearchScope::Queens {
        return vec![search_owner_dir(home_root, scope, owner).join("sessions")];
    }
    let queens = search_owner_dir(home_root, scope, owner).join("queens");
    let Ok(entries) = fs::read_dir(queens) else {
        return Vec::new();
    };
    let mut roots: Vec<PathBuf> = entries
        .flatten()
        .filter(|entry| entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false))
        .map(|entry| entry.path().join("sessions"))
        .filter(|root| root.is_dir())
        .collect();
    roots.sort();
    roots
}

/// Queen ids or colony names with at least one session.
pub fn search_list_owners(home_root: &Path, scope: SearchScope) -> Vec<String> {
    let Ok(entries) = fs::read_dir(search_scope_root(home_root, scope)) else {
        return Vec::new();
    };
    let mut out: Vec<String> = entries
        .flatten()
        .filter(|entry| entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false))
        .filter(|entry| !entry.file_name().to_string_lossy().starts_with("session_"))
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    out.sort();
    out
}

/// Session ids under an owner, optionally filtered by id and a
/// `[since, until)` start window.
pub fn search_list_sessions(
    home_root: &Path,
    reference: &ScopeRef,
    session_filter: &str,
    since: Option<NaiveDateTime>,
    until: Option<NaiveDateTime>,
) -> Vec<String> {
    let mut out = Vec::new();
    for root in search_session_roots(home_root, reference.scope, &reference.owner) {
        let Ok(entries) = fs::read_dir(root) else {
            continue;
        };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if !entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false)
                || !name.starts_with("session_")
            {
                continue;
            }
            if !session_filter.is_empty() && name != session_filter {
                continue;
            }
            if since.is_some() || until.is_some() {
                let Some(started) = session_started(&name) else {
                    continue;
                };
                if since.is_some_and(|since| started < since) {
                    continue;
                }
                if until.is_some_and(|until| started >= until) {
                    continue;
                }
            }
            out.push(name);
        }
    }
    out.sort();
    out
}

/// Resolve one session id to its directory (which may not exist).
pub fn search_session_dir(home_root: &Path, reference: &ScopeRef, session: &str) -> PathBuf {
    let roots = search_session_roots(home_root, reference.scope, &reference.owner);
    for root in &roots {
        let dir = root.join(session);
        if dir.is_dir() {
            return dir;
        }
    }
    if let Some(root) = roots.first() {
        return root.join(session);
    }
    search_owner_dir(home_root, reference.scope, &reference.owner)
        .join("sessions")
        .join(session)
}

fn session_started(session_id: &str) -> Option<NaiveDateTime> {
    crate::timeline::session_started_at(session_id)
}

/// Read the host-injected scope binding. Exactly one of `HIVE_QUEEN_ID` /
/// `HIVE_COLONY_NAME` must be set; empty is treated as unset.
///
/// Parity: `memory_tools.paths.resolve_injected_scope`.
pub fn resolve_injected_scope(
    env: &HashMap<String, String>,
    home_root: &Path,
) -> Result<ScopeRef, ToolError> {
    let queen = env
        .get("HIVE_QUEEN_ID")
        .map(|value| value.trim())
        .unwrap_or("");
    let colony = env
        .get("HIVE_COLONY_NAME")
        .map(|value| value.trim())
        .unwrap_or("");
    if !queen.is_empty() && !colony.is_empty() {
        return Err(ToolError::new(
            "scope_unbound",
            "both HIVE_QUEEN_ID and HIVE_COLONY_NAME are set; the framework must inject exactly one",
        ));
    }
    if queen.is_empty() && colony.is_empty() {
        return Err(ToolError::new(
            "scope_unbound",
            "no scope bound — framework must set HIVE_QUEEN_ID or HIVE_COLONY_NAME in the memory-tools subprocess env",
        ));
    }
    let reference = if !queen.is_empty() {
        ScopeRef {
            scope: SearchScope::Queens,
            owner: queen.to_string(),
        }
    } else {
        ScopeRef {
            scope: SearchScope::Colonies,
            owner: colony.to_string(),
        }
    };
    if !search_owner_dir(home_root, reference.scope, &reference.owner).is_dir() {
        // Upstream builds the noun with `scope[:-1]`, yielding "colonie" for
        // colonies; kept verbatim for observable-text parity.
        let noun = reference
            .scope
            .as_str()
            .strip_suffix('s')
            .unwrap_or(reference.scope.as_str());
        return Err(ToolError {
            code: "scope_not_found".into(),
            message: format!(
                "{noun} {} not found on disk",
                search_quote(&reference.owner)
            ),
            feature: None,
            position: None,
            available: Some(search_list_owners(home_root, reference.scope)),
        });
    }
    Ok(reference)
}

fn forbidden_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\(\?[=!]|\(\?<[=!]|\\[1-9]").expect("valid regex"))
}

/// Reject the constructs the public contract excludes, with the same error
/// codes and features the Python tool reports.
pub fn validate_search_pattern(pattern: &str) -> Result<(), ToolError> {
    if pattern.is_empty() {
        return Err(ToolError::new("regex_invalid", "pattern is empty"));
    }
    if let Some(found) = forbidden_re().find(pattern) {
        let feature = found.as_str();
        let kind = if feature.starts_with("(?=") {
            "lookahead"
        } else if feature.starts_with("(?!") {
            "negative_lookahead"
        } else if feature.starts_with("(?<=") {
            "lookbehind"
        } else if feature.starts_with("(?<!") {
            "negative_lookbehind"
        } else {
            "backreference"
        };
        return Err(ToolError {
            code: "regex_unsupported".into(),
            message: format!("{kind} not supported (Rust-style regex / RE2 subset)"),
            feature: Some(kind.into()),
            position: Some(found.start()),
            available: None,
        });
    }
    regex::Regex::new(pattern)
        .map(|_| ())
        .map_err(|error| ToolError::new("regex_invalid", error.to_string()))
}

/// Accept a date or datetime, mirroring `_parse_iso`.
pub fn parse_search_iso_time(value: &str) -> Option<NaiveDateTime> {
    let value = value.trim();
    if value.contains(['T', ' ']) {
        let trimmed = value.replace('Z', "");
        let naive_layouts = [
            "%Y-%m-%dT%H:%M:%S%.f",
            "%Y-%m-%dT%H:%M",
            "%Y-%m-%d %H:%M:%S%.f",
            "%Y-%m-%d %H:%M",
        ];
        for layout in naive_layouts {
            if let Ok(parsed) = NaiveDateTime::parse_from_str(&trimmed, layout) {
                return Some(parsed);
            }
        }
        for layout in ["%Y-%m-%dT%H:%M:%S%.f%:z", "%Y-%m-%dT%H:%M%:z"] {
            if let Ok(parsed) = DateTime::<FixedOffset>::parse_from_str(&trimmed, layout) {
                return Some(parsed.naive_local());
            }
        }
        return None;
    }
    NaiveDate::parse_from_str(value, "%Y-%m-%d")
        .ok()
        .map(|date| date.and_hms_opt(0, 0, 0).expect("valid midnight"))
}

fn search_filter_error(field: &str, value: &str) -> ToolError {
    ToolError::new(
        "filter_invalid",
        format!(
            "{field}={} is not a valid ISO date or datetime",
            search_quote(value)
        ),
    )
}

/// One in-scope message of a session, in cache order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MemoryMessage {
    pub ordinal: usize,
    pub role: String,
    pub content: String,
}

fn spill_header_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^Tool `[^`]+` returned [\d,]+ characters").expect("valid regex"))
}

fn spill_path_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"Full result saved at:\s*(\S+)").expect("valid regex"))
}

struct PendingAssistant {
    iteration: Value,
    inner_turn: Value,
    snapshot: String,
    dirty: bool,
}

fn scalar_equal(left: &Value, right: Option<&Value>) -> bool {
    match (left, right) {
        (Value::Number(a), Some(Value::Number(b))) => a.as_f64() == b.as_f64(),
        (a, Some(b)) => a == b,
        (_, None) => false,
    }
}

/// Rebuild a session's in-scope messages from `events.jsonl`, with the
/// ordinals the Python indexer assigns (write order).
pub fn search_session_messages(session_dir: &Path) -> Vec<MemoryMessage> {
    let Ok(text) = fs::read_to_string(session_dir.join("events.jsonl")) else {
        return Vec::new();
    };
    let mut messages: Vec<MemoryMessage> = Vec::new();
    let mut pending: Option<PendingAssistant> = None;
    let mut next_ordinal = 0usize;

    let append = |messages: &mut Vec<MemoryMessage>,
                  next_ordinal: &mut usize,
                  role: &str,
                  content: String| {
        messages.push(MemoryMessage {
            ordinal: *next_ordinal,
            role: role.to_string(),
            content,
        });
        *next_ordinal += 1;
    };

    fn finalize(
        pending: &mut Option<PendingAssistant>,
        messages: &mut Vec<MemoryMessage>,
        next: &mut usize,
    ) {
        if let Some(current) = pending.take()
            && current.dirty
            && !current.snapshot.is_empty()
        {
            messages.push(MemoryMessage {
                ordinal: *next,
                role: "assistant".to_string(),
                content: current.snapshot,
            });
            *next += 1;
        }
    }

    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let Ok(event) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let empty = serde_json::Map::new();
        let data = event
            .get("data")
            .and_then(Value::as_object)
            .unwrap_or(&empty);
        match event.get("type").and_then(Value::as_str) {
            Some("client_input_received") => {
                finalize(&mut pending, &mut messages, &mut next_ordinal);
                if let Some(content) = data.get("content").and_then(Value::as_str)
                    && !content.is_empty()
                {
                    append(
                        &mut messages,
                        &mut next_ordinal,
                        "user",
                        content.to_string(),
                    );
                }
            }
            Some("client_output_delta") => {
                let snapshot = data
                    .get("snapshot")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let same_turn = pending.as_ref().is_some_and(|current| {
                    scalar_equal(&current.iteration, data.get("iteration"))
                        && scalar_equal(&current.inner_turn, data.get("inner_turn"))
                });
                if same_turn {
                    if let Some(current) = pending.as_mut() {
                        // Snapshots are cumulative; last write wins.
                        current.snapshot = snapshot;
                        current.dirty = true;
                    }
                } else {
                    finalize(&mut pending, &mut messages, &mut next_ordinal);
                    pending = Some(PendingAssistant {
                        iteration: data.get("iteration").cloned().unwrap_or(Value::Null),
                        inner_turn: data.get("inner_turn").cloned().unwrap_or(Value::Null),
                        snapshot,
                        dirty: true,
                    });
                }
            }
            Some("tool_call_completed") => {
                finalize(&mut pending, &mut messages, &mut next_ordinal);
                let body = search_tool_result_body(data.get("result"));
                append(&mut messages, &mut next_ordinal, "tool", body);
            }
            _ => {}
        }
    }
    finalize(&mut pending, &mut messages, &mut next_ordinal);
    messages
}

fn search_tool_result_body(result: Option<&Value>) -> String {
    let text = match result {
        None | Some(Value::Null) => return String::new(),
        Some(Value::String(text)) => text.clone(),
        Some(other) => other.to_string(),
    };
    resolve_spill(&text, SEARCH_MAX_SPILL_COPY_RUNES)
}

fn resolve_spill(result_text: &str, max_chars: usize) -> String {
    if result_text.is_empty() || !spill_header_re().is_match(result_text) {
        return result_text.to_string();
    }
    let Some(caps) = spill_path_re().captures(result_text) else {
        return result_text.to_string();
    };
    let path = caps.get(1).map(|m| m.as_str()).unwrap_or_default();
    let Ok(text) = fs::read_to_string(path) else {
        return result_text.to_string();
    };
    let chars: Vec<char> = text.chars().collect();
    if chars.len() <= max_chars {
        return text;
    }
    let body: String = chars[..max_chars].iter().collect();
    format!("{body}\n\n…[truncated to {max_chars} bytes — full body at {path}]…\n")
}

/// Search parameters, mirroring the tool's options.
#[derive(Clone, Debug, Default)]
pub struct SearchMessagesOptions {
    pub pattern: String,
    pub session: String,
    pub role: String,
    pub match_source: String,
    pub since: String,
    pub until: String,
    pub max_matches: usize,
    pub context: String,
    pub turn_char_cap: usize,
    pub per_message_char_cap: usize,
}

/// One element of a returned turn window.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct SearchTurnMessage {
    pub role: String,
    pub content: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub is_hit: Option<bool>,
}

/// One matching message plus its turn window.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct SearchMessageMatch {
    pub session: String,
    pub session_started_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub turn: Option<Vec<SearchTurnMessage>>,
}

/// The tool's success envelope.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct SearchMessagesResult {
    pub matches: Vec<SearchMessageMatch>,
    pub total_matches: usize,
}

struct Hit {
    session: String,
    ordinal: usize,
    role: String,
    span: (usize, usize),
    messages: Vec<MemoryMessage>,
}

/// Search every session in scope.
///
/// Parity: `memory_tools.search_messages`.
pub fn search_messages(
    home_root: &Path,
    reference: &ScopeRef,
    options: &SearchMessagesOptions,
) -> Result<SearchMessagesResult, ToolError> {
    validate_search_pattern(&options.pattern)?;
    let role = if options.role.is_empty() {
        "all"
    } else {
        options.role.as_str()
    };
    if !matches!(role, "all" | "user" | "assistant" | "tool") {
        return Err(ToolError::new(
            "filter_invalid",
            format!(
                "role={} must be user, assistant, tool or all",
                search_quote(role)
            ),
        ));
    }
    let match_source = if options.match_source.is_empty() {
        "all"
    } else {
        options.match_source.as_str()
    };
    if !matches!(match_source, "all" | "events" | "data") {
        return Err(ToolError::new(
            "filter_invalid",
            format!(
                "match_source={} must be events, data or all",
                search_quote(match_source)
            ),
        ));
    }
    let since = if options.since.is_empty() {
        None
    } else {
        Some(
            parse_search_iso_time(&options.since)
                .ok_or_else(|| search_filter_error("since", &options.since))?,
        )
    };
    let until = if options.until.is_empty() {
        None
    } else {
        Some(
            parse_search_iso_time(&options.until)
                .ok_or_else(|| search_filter_error("until", &options.until))?,
        )
    };
    let regex = Regex::new(&options.pattern)
        .map_err(|error| ToolError::new("regex_invalid", error.to_string()))?;

    let max_matches = if options.max_matches == 0 {
        SEARCH_DEFAULT_MAX_MATCHES
    } else {
        options.max_matches
    };
    let context = if options.context.is_empty() {
        "turn"
    } else {
        options.context.as_str()
    };
    if !matches!(context, "none" | "narrow" | "turn") {
        return Err(ToolError::new(
            "filter_invalid",
            format!(
                "context={} must be none, narrow or turn",
                search_quote(context)
            ),
        ));
    }
    let turn_cap = if options.turn_char_cap == 0 {
        SEARCH_DEFAULT_TURN_CHAR_CAP
    } else {
        options.turn_char_cap
    };
    let per_message_cap = if options.per_message_char_cap == 0 {
        SEARCH_DEFAULT_PER_MESSAGE_CHARS
    } else {
        options.per_message_char_cap
    };

    let sessions = search_list_sessions(home_root, reference, &options.session, since, until);
    let mut started_at: HashMap<String, NaiveDateTime> = HashMap::new();
    let mut hits: Vec<Hit> = Vec::new();
    for session in &sessions {
        if let Some(started) = session_started(session) {
            started_at.insert(session.clone(), started);
        }
        let messages = search_session_messages(&search_session_dir(home_root, reference, session));
        if messages.is_empty() {
            continue;
        }
        for message in &messages {
            if role != "all" && message.role != role {
                continue;
            }
            let Some(found) = regex.find(&message.content) else {
                continue;
            };
            let span = rune_span(&message.content, found.start(), found.end());
            hits.push(Hit {
                session: session.clone(),
                ordinal: message.ordinal,
                role: message.role.clone(),
                span,
                messages: messages.clone(),
            });
        }
    }

    // Most-recent session first, then ordinal ascending.
    hits.sort_by(|left, right| {
        let left_start = started_at.get(&left.session);
        let right_start = started_at.get(&right.session);
        match (left_start, right_start) {
            (Some(a), Some(b)) if a != b => b.cmp(a),
            _ => left.ordinal.cmp(&right.ordinal),
        }
    });

    let total = hits.len();
    let end = max_matches.min(total);
    let mut matches = Vec::with_capacity(end);
    for hit in &hits[..end] {
        let session_started_at = started_at
            .get(&hit.session)
            .map(|started| started.format("%Y-%m-%dT%H:%M:%S").to_string());
        let turn = if context == "none" {
            None
        } else {
            Some(enrich_hit(hit, context, turn_cap, per_message_cap))
        };
        matches.push(SearchMessageMatch {
            session: hit.session.clone(),
            session_started_at,
            turn,
        });
    }

    Ok(SearchMessagesResult {
        matches,
        total_matches: total,
    })
}

fn rune_span(text: &str, start_byte: usize, end_byte: usize) -> (usize, usize) {
    let start = text[..start_byte].chars().count();
    let end = start + text[start_byte..end_byte].chars().count();
    (start, end)
}

fn enrich_hit(
    hit: &Hit,
    mode: &str,
    turn_cap: usize,
    per_message_cap: usize,
) -> Vec<SearchTurnMessage> {
    let hit_text = hit
        .messages
        .iter()
        .find(|message| message.ordinal == hit.ordinal)
        .map(|message| message.content.as_str())
        .unwrap_or("");
    let (trimmed, mut span) = trim_around_match(hit_text, hit.span, per_message_cap);

    if mode == "narrow" {
        return vec![SearchTurnMessage {
            role: hit.role.clone(),
            content: trimmed,
            is_hit: Some(true),
        }];
    }

    let (start, end) = turn_bounds(&hit.messages, hit.ordinal);
    let mut window = Vec::with_capacity(end - start);
    for message in &hit.messages[start..end] {
        if message.ordinal == hit.ordinal {
            window.push(SearchTurnMessage {
                role: message.role.clone(),
                content: trimmed.clone(),
                is_hit: Some(true),
            });
            continue;
        }
        let body = if char_count(&message.content) > per_message_cap {
            middle_trim(&message.content, per_message_cap)
        } else {
            message.content.clone()
        };
        window.push(SearchTurnMessage {
            role: message.role.clone(),
            content: body,
            is_hit: None,
        });
    }

    let mut total: usize = window
        .iter()
        .map(|message| char_count(&message.content))
        .sum();
    if total > turn_cap {
        // First pass: shrink non-hit messages by their proportional share.
        let overflow = total - turn_cap;
        let non_hit_total: usize = window
            .iter()
            .filter(|message| message.is_hit.is_none())
            .map(|message| char_count(&message.content))
            .sum();
        let non_hit_total = non_hit_total.max(1);
        for message in &mut window {
            if message.is_hit.is_some() {
                continue;
            }
            let length = char_count(&message.content);
            let share = (overflow as f64 * (length as f64 / non_hit_total as f64)).round_ties_even()
                as usize;
            let new_cap = (length.saturating_sub(share)).max(160);
            if length > new_cap {
                message.content = middle_trim(&message.content, new_cap);
            }
        }
        total = window
            .iter()
            .map(|message| char_count(&message.content))
            .sum();
    }

    if total > turn_cap {
        // Final pass: tighten the hit message, never across the match.
        for message in &mut window {
            if message.is_hit.is_none() {
                continue;
            }
            let length = char_count(&message.content);
            let new_cap = length.saturating_sub(total - turn_cap);
            let min_cap = span.1 - span.0 + 64;
            let new_cap = new_cap.max(min_cap);
            let (tighter, new_span) = trim_around_match(&trimmed, span, new_cap);
            message.content = tighter;
            span = new_span;
        }
    }
    window
}

fn turn_bounds(messages: &[MemoryMessage], hit_ordinal: usize) -> (usize, usize) {
    let Some(hit_index) = messages
        .iter()
        .position(|message| message.ordinal == hit_ordinal)
    else {
        return (0, 0);
    };
    let mut start = hit_index;
    while start > 0 && messages[start].role != "user" {
        start -= 1;
    }
    let mut end = hit_index + 1;
    while end < messages.len() && messages[end].role != "user" {
        end += 1;
    }
    (start, end)
}

fn char_count(text: &str) -> usize {
    text.chars().count()
}

fn middle_trim(text: &str, cap: usize) -> String {
    let runes: Vec<char> = text.chars().collect();
    if runes.len() <= cap {
        return text.to_string();
    }
    let omitted = runes.len() - cap;
    let marker = SEARCH_OMITTED_MARKER.replace("{0}", &omitted.to_string());
    let marker_len = marker.chars().count();
    let keep = cap.saturating_sub(marker_len);
    let head = keep / 2;
    let tail = keep - head;
    if tail == 0 {
        return format!("{}{marker}", runes[..head].iter().collect::<String>());
    }
    format!(
        "{}{marker}{}",
        runes[..head].iter().collect::<String>(),
        runes[runes.len() - tail..].iter().collect::<String>()
    )
}

fn trim_around_match(text: &str, span: (usize, usize), cap: usize) -> (String, (usize, usize)) {
    let runes: Vec<char> = text.chars().collect();
    let start = span.0.min(runes.len());
    let end = span.1.min(runes.len()).max(start);
    let match_len = end - start;

    if runes.len() <= cap || match_len >= cap {
        if match_len >= cap {
            return (runes[start..end].iter().collect(), (0, match_len));
        }
        return (text.to_string(), (start, end));
    }

    let budget = cap - match_len;
    let want_before = budget / 2;
    let want_after = budget - want_before;
    let avail_before = start;
    let avail_after = runes.len() - end;

    let mut take_before = want_before.min(avail_before);
    let mut take_after = want_after.min(avail_after);
    let mut leftover = budget - take_before - take_after;
    if leftover > 0 && avail_before > take_before {
        let extra = leftover.min(avail_before - take_before);
        take_before += extra;
        leftover -= extra;
    }
    if leftover > 0 && avail_after > take_after {
        let extra = leftover.min(avail_after - take_after);
        take_after += extra;
    }

    let head_omitted = start - take_before;
    let tail_omitted = avail_after - take_after;

    let mut out = String::new();
    let mut new_start = 0;
    if head_omitted > 0 {
        let marker = SEARCH_OMITTED_MARKER.replace("{0}", &head_omitted.to_string());
        new_start += marker.chars().count();
        out.push_str(&marker);
    }
    out.extend(runes[start - take_before..start].iter());
    new_start += take_before;
    let new_end = new_start + match_len;
    out.extend(runes[start..end].iter());
    out.extend(runes[end..end + take_after].iter());
    if tail_omitted > 0 {
        out.push_str(&SEARCH_OMITTED_MARKER.replace("{0}", &tail_omitted.to_string()));
    }
    (out, (new_start, new_end))
}

/// Tool-facing wrapper: resolve the scope from env and always return a dict.
pub fn search_messages_envelope(
    env: &HashMap<String, String>,
    home_root: &Path,
    options: &SearchMessagesOptions,
) -> Value {
    let reference = match resolve_injected_scope(env, home_root) {
        Ok(reference) => reference,
        Err(error) => return error.to_value(),
    };
    match search_messages(home_root, &reference, options) {
        Ok(result) => serde_json::json!({
            "matches": result.matches,
            "total_matches": result.total_matches,
        }),
        Err(error) => error.to_value(),
    }
}

// ── Search timeline ─────────────────────────────────────────────────

/// Search parameters for the dated timeline.
#[derive(Clone, Debug, Default)]
pub struct SearchTimelineOptions {
    pub pattern: String,
    pub since: String,
    pub until: String,
    pub kind: String,
    pub max_results: usize,
}

/// One dated occurrence.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct SearchTimelineItem {
    pub when: String,
    pub kind: String,
    pub text: String,
    pub said_on: Option<String>,
    pub session: String,
    pub turn: Value,
}

/// The timeline search envelope.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct SearchTimelineResult {
    pub items: Vec<SearchTimelineItem>,
    pub total: usize,
    pub truncated: bool,
    pub sessions_with_timeline: usize,
}

struct TimelineRecord {
    item: SearchTimelineItem,
    order: Vec<String>,
}

/// Find matching timeline items across the owner's sessions, oldest first.
pub fn search_timeline(
    home_root: &Path,
    reference: &ScopeRef,
    options: &SearchTimelineOptions,
) -> Result<SearchTimelineResult, ToolError> {
    let kind = if options.kind.is_empty() {
        "all"
    } else {
        options.kind.as_str()
    };
    if !matches!(kind, "all" | "event" | "fact" | "plan") {
        return Err(ToolError::new(
            "filter_invalid",
            format!(
                "kind={} must be event, fact, plan or all",
                search_quote(kind)
            ),
        ));
    }
    let since = if options.since.is_empty() {
        None
    } else {
        Some(
            parse_search_iso_time(&options.since)
                .ok_or_else(|| search_filter_error("since", &options.since))?
                .date(),
        )
    };
    let until = if options.until.is_empty() {
        None
    } else {
        Some(
            parse_search_iso_time(&options.until)
                .ok_or_else(|| search_filter_error("until", &options.until))?
                .date(),
        )
    };
    let regex = Regex::new(&format!("(?i){}", options.pattern))
        .map_err(|error| ToolError::new("pattern_invalid", error.to_string()))?;

    let mut items = Vec::new();
    let mut sessions_with_timeline = 0usize;
    for root in search_session_roots(home_root, reference.scope, &reference.owner) {
        let Ok(entries) = fs::read_dir(&root) else {
            continue;
        };
        for entry in entries.flatten() {
            if !entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false) {
                continue;
            }
            let session = entry.file_name().to_string_lossy().into_owned();
            let path = entry.path().join(crate::timeline::TIMELINE_FILE);
            if !path.is_file() {
                continue;
            }
            sessions_with_timeline += 1;
            let said_on =
                session_started(&session).map(|started| started.format("%Y-%m-%d").to_string());
            let Ok(text) = fs::read_to_string(&path) else {
                continue;
            };
            for line in text.lines() {
                let line = line.trim();
                if line.is_empty() {
                    continue;
                }
                if let Some(record) = timeline_record_for(
                    line,
                    &session,
                    said_on.as_deref(),
                    &regex,
                    kind,
                    since,
                    until,
                ) {
                    items.push(record);
                }
            }
        }
    }

    items.sort_by(|left, right| left.order.cmp(&right.order));
    let mut out: Vec<SearchTimelineItem> = items.into_iter().map(|record| record.item).collect();
    let total = out.len();
    let truncated = options.max_results > 0 && total > options.max_results;
    if truncated {
        out.truncate(options.max_results);
    }
    Ok(SearchTimelineResult {
        items: out,
        total,
        truncated,
        sessions_with_timeline,
    })
}

#[allow(clippy::too_many_arguments)]
fn timeline_record_for(
    line: &str,
    session: &str,
    said_on: Option<&str>,
    regex: &Regex,
    kind: &str,
    since: Option<NaiveDate>,
    until: Option<NaiveDate>,
) -> Option<TimelineRecord> {
    let raw: Value = serde_json::from_str(line).ok()?;
    if kind != "all" && raw.get("kind").and_then(Value::as_str) != Some(kind) {
        return None;
    }
    let text = raw.get("text").and_then(Value::as_str).unwrap_or("");
    let mut haystack = text.to_string();
    if let Some(Value::Array(aliases)) = raw.get("aliases") {
        for alias in aliases {
            if let Some(alias) = alias.as_str() {
                haystack.push_str(" | ");
                haystack.push_str(alias);
            }
        }
    }
    if !regex.is_match(&haystack) {
        return None;
    }
    let start_text = raw.get("start").and_then(Value::as_str).unwrap_or("");
    let end_text = raw.get("end").and_then(Value::as_str).unwrap_or("");
    let mut start = NaiveDate::parse_from_str(start_text, "%Y-%m-%d").ok()?;
    let mut end = NaiveDate::parse_from_str(end_text, "%Y-%m-%d").unwrap_or(start);
    if end < start {
        std::mem::swap(&mut start, &mut end);
    }
    if since.is_some_and(|since| end < since) {
        return None;
    }
    if until.is_some_and(|until| start >= until) {
        return None;
    }
    let when = if start_text == end_text {
        start_text.to_string()
    } else {
        format!("{start_text}..{end_text}")
    };
    let turn = raw.get("turn").cloned().unwrap_or(Value::Null);
    let order = vec![
        when.clone(),
        said_on.unwrap_or("").to_string(),
        session.to_string(),
        turn_digits(&turn),
    ];
    Some(TimelineRecord {
        item: SearchTimelineItem {
            when,
            kind: raw
                .get("kind")
                .and_then(Value::as_str)
                .filter(|kind| !kind.is_empty())
                .unwrap_or("event")
                .to_string(),
            text: text.to_string(),
            said_on: said_on.map(str::to_string),
            session: session.to_string(),
            turn,
        },
        order,
    })
}

fn turn_digits(value: &Value) -> String {
    match value {
        Value::Number(number) => {
            let Some(int) = number.as_i64() else {
                return "0".to_string();
            };
            if int < 0 {
                return "0".to_string();
            }
            format!("{int:010}")
        }
        Value::String(text) => text.clone(),
        _ => "0".to_string(),
    }
}

/// Tool-facing timeline wrapper: resolves scope, validates, clamps
/// `max_results`, and always returns a dict.
pub fn search_timeline_envelope(
    env: &HashMap<String, String>,
    home_root: &Path,
    options: &SearchTimelineOptions,
) -> Value {
    let reference = match resolve_injected_scope(env, home_root) {
        Ok(reference) => reference,
        Err(error) => return error.to_value(),
    };
    if Regex::new(&options.pattern).is_err() {
        let error = Regex::new(&options.pattern)
            .err()
            .map(|error| error.to_string())
            .unwrap_or_default();
        return serde_json::json!({"error": "pattern_invalid", "message": error});
    }
    let max_results = if options.max_results == 0 {
        SEARCH_TIMELINE_DEFAULT_MAX_RESULTS
    } else {
        options.max_results
    }
    .clamp(1, SEARCH_TIMELINE_MAX_RESULTS);
    let options = SearchTimelineOptions {
        max_results,
        ..options.clone()
    };
    match search_timeline(home_root, &reference, &options) {
        Ok(result) => serde_json::json!({
            "items": result.items,
            "total": result.total,
            "truncated": result.truncated,
            "sessions_with_timeline": result.sessions_with_timeline,
        }),
        Err(error) => error.to_value(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::NaiveDate;

    fn write_events(dir: &Path, lines: &[&str]) {
        fs::create_dir_all(dir).unwrap();
        fs::write(dir.join("events.jsonl"), lines.join("\n") + "\n").unwrap();
    }

    fn queen_ref(owner: &str) -> ScopeRef {
        ScopeRef {
            scope: SearchScope::Queens,
            owner: owner.to_string(),
        }
    }

    #[test]
    fn sessions_and_scope_roots_follow_the_hive_layout() {
        let home = tempfile::tempdir().unwrap();
        let queen_session = home
            .path()
            .join("queens")
            .join("ada")
            .join("sessions")
            .join("session_20260501_090000_aa");
        fs::create_dir_all(&queen_session).unwrap();
        let colony_session = home
            .path()
            .join("colonies")
            .join("alpha")
            .join("queens")
            .join("ada")
            .join("sessions")
            .join("session_20260502_090000_bb");
        fs::create_dir_all(&colony_session).unwrap();
        fs::create_dir_all(home.path().join("queens").join("other")).unwrap();

        let reference = queen_ref("ada");
        assert_eq!(
            search_list_sessions(home.path(), &reference, "", None, None),
            vec!["session_20260501_090000_aa"]
        );
        assert_eq!(
            search_list_owners(home.path(), SearchScope::Queens),
            vec!["ada", "other"]
        );

        let colony = ScopeRef {
            scope: SearchScope::Colonies,
            owner: "alpha".into(),
        };
        assert_eq!(
            search_list_sessions(home.path(), &colony, "", None, None),
            vec!["session_20260502_090000_bb"]
        );
        assert_eq!(
            search_session_dir(home.path(), &colony, "session_20260502_090000_bb"),
            colony_session
        );

        let since = NaiveDate::from_ymd_opt(2026, 5, 2)
            .unwrap()
            .and_hms_opt(0, 0, 0)
            .unwrap();
        assert!(search_list_sessions(home.path(), &reference, "", Some(since), None).is_empty());
    }

    #[test]
    fn injected_scope_requires_exactly_one_binding_that_exists() {
        let home = tempfile::tempdir().unwrap();
        fs::create_dir_all(home.path().join("queens").join("ada")).unwrap();
        let empty = HashMap::new();
        assert_eq!(
            resolve_injected_scope(&empty, home.path())
                .unwrap_err()
                .code,
            "scope_unbound"
        );
        let mut both = HashMap::new();
        both.insert("HIVE_QUEEN_ID".into(), "ada".into());
        both.insert("HIVE_COLONY_NAME".into(), "alpha".into());
        assert_eq!(
            resolve_injected_scope(&both, home.path()).unwrap_err().code,
            "scope_unbound"
        );

        let mut queen = HashMap::new();
        queen.insert("HIVE_QUEEN_ID".into(), " ada ".into());
        assert_eq!(
            resolve_injected_scope(&queen, home.path()).unwrap(),
            queen_ref("ada")
        );

        let mut missing = HashMap::new();
        missing.insert("HIVE_COLONY_NAME".into(), "ghost".into());
        let error = resolve_injected_scope(&missing, home.path()).unwrap_err();
        assert_eq!(error.code, "scope_not_found");
        assert!(error.message.contains("colonie 'ghost' not found on disk"));
        assert_eq!(error.available, Some(Vec::new()));
    }

    #[test]
    fn session_messages_keep_user_assistant_tool_order_and_last_snapshot() {
        let dir = tempfile::tempdir().unwrap();
        write_events(
            dir.path(),
            &[
                r#"{"type":"client_input_received","data":{"content":"I bought a kayak."}}"#,
                r#"{"type":"client_output_delta","data":{"iteration":1,"inner_turn":1,"snapshot":"I"}}"#,
                r#"{"type":"client_output_delta","data":{"iteration":1,"inner_turn":1,"snapshot":"I see."}}"#,
                r#"{"type":"tool_call_completed","data":{"result":"tool says hi"}}"#,
                r#"{"type":"client_output_delta","data":{"iteration":2,"inner_turn":1,"snapshot":"Done."}}"#,
                r#"{"type":"client_input_received","data":{"content":"数据库迁移"}}"#,
                r#"{"type":"reasoning_delta","data":{"text":"hidden"}}"#,
            ],
        );
        let messages = search_session_messages(dir.path());
        assert_eq!(
            messages
                .iter()
                .map(|message| (
                    message.ordinal,
                    message.role.as_str(),
                    message.content.as_str()
                ))
                .collect::<Vec<_>>(),
            vec![
                (0, "user", "I bought a kayak."),
                (1, "assistant", "I see."),
                (2, "tool", "tool says hi"),
                (3, "assistant", "Done."),
                (4, "user", "数据库迁移"),
            ]
        );
    }

    #[test]
    fn search_orders_recent_sessions_and_offsets_matches() {
        let home = tempfile::tempdir().unwrap();
        let root = home.path().join("queens").join("ada").join("sessions");
        let older = root.join("session_20260501_090000_aa");
        let newer = root.join("session_20260502_090000_bb");
        write_events(
            &older,
            &[r#"{"type":"client_input_received","data":{"content":"buy kayak and kayak"}}"#],
        );
        write_events(
            &newer,
            &[
                r#"{"type":"client_input_received","data":{"content":"what is a kayak?"}}"#,
                r#"{"type":"client_output_delta","data":{"iteration":1,"inner_turn":1,"snapshot":"A kayak is a boat."}}"#,
            ],
        );
        let reference = queen_ref("ada");
        let found = search_messages(
            home.path(),
            &reference,
            &SearchMessagesOptions {
                pattern: "kayak".into(),
                max_matches: 10,
                ..SearchMessagesOptions::default()
            },
        )
        .unwrap();
        assert_eq!(found.total_matches, 3);
        assert_eq!(found.matches[0].session, "session_20260502_090000_bb");
        assert_eq!(
            found.matches[0].session_started_at.as_deref(),
            Some("2026-05-02T09:00:00")
        );
        assert_eq!(found.matches[1].session, "session_20260502_090000_bb");
        assert_eq!(found.matches[2].session, "session_20260501_090000_aa");
        assert_eq!(
            found.matches[2].turn.as_ref().unwrap()[0].is_hit,
            Some(true)
        );

        let capped = search_messages(
            home.path(),
            &reference,
            &SearchMessagesOptions {
                pattern: "kayak".into(),
                max_matches: 1,
                context: "none".into(),
                ..SearchMessagesOptions::default()
            },
        )
        .unwrap();
        assert_eq!(capped.total_matches, 3);
        assert_eq!(capped.matches.len(), 1);
        assert!(capped.matches[0].turn.is_none());

        let by_role = search_messages(
            home.path(),
            &reference,
            &SearchMessagesOptions {
                pattern: "kayak".into(),
                role: "assistant".into(),
                ..SearchMessagesOptions::default()
            },
        )
        .unwrap();
        assert_eq!(by_role.total_matches, 1);
        let hit = by_role.matches[0]
            .turn
            .as_ref()
            .unwrap()
            .iter()
            .find(|message| message.is_hit == Some(true))
            .unwrap();
        assert_eq!(hit.role, "assistant");
    }

    #[test]
    fn search_rejects_unsupported_regex_and_bad_filters() {
        assert_eq!(
            validate_search_pattern("(?=x)")
                .unwrap_err()
                .feature
                .as_deref(),
            Some("lookahead")
        );
        assert_eq!(
            validate_search_pattern("").unwrap_err().code,
            "regex_invalid"
        );
        let home = tempfile::tempdir().unwrap();
        fs::create_dir_all(home.path().join("queens").join("ada")).unwrap();
        let reference = queen_ref("ada");
        let error = search_messages(
            home.path(),
            &reference,
            &SearchMessagesOptions {
                pattern: "[".into(),
                ..SearchMessagesOptions::default()
            },
        )
        .unwrap_err();
        assert_eq!(error.code, "regex_invalid");
        let error = search_messages(
            home.path(),
            &reference,
            &SearchMessagesOptions {
                pattern: "x".into(),
                since: "not-a-date".into(),
                ..SearchMessagesOptions::default()
            },
        )
        .unwrap_err();
        assert_eq!(error.code, "filter_invalid");
        let error = search_messages(
            home.path(),
            &reference,
            &SearchMessagesOptions {
                pattern: "x".into(),
                role: "system".into(),
                ..SearchMessagesOptions::default()
            },
        )
        .unwrap_err();
        assert_eq!(error.code, "filter_invalid");
    }

    #[test]
    fn narrow_and_turn_context_trim_around_the_match_with_non_ascii() {
        let hit_messages = vec![
            MemoryMessage {
                ordinal: 0,
                role: "user".into(),
                content: "数据库迁移".into(),
            },
            MemoryMessage {
                ordinal: 1,
                role: "assistant".into(),
                content: format!("{}迁移{}", "前".repeat(200), "后".repeat(200)),
            },
        ];
        let hit = Hit {
            session: "s".into(),
            ordinal: 1,
            role: "assistant".into(),
            span: (200, 202),
            messages: hit_messages,
        };
        let narrow = enrich_hit(&hit, "narrow", 4_000, 100);
        assert_eq!(narrow.len(), 1);
        assert!(narrow[0].content.contains("迁移"));
        assert!(narrow[0].content.contains("chars omitted"));
        assert!(narrow[0].content.chars().count() < 400);
        let turn = enrich_hit(&hit, "turn", 4_000, 100);
        assert_eq!(turn.len(), 2);
        assert_eq!(turn[0].role, "user");
        assert_eq!(turn[1].is_hit, Some(true));
    }

    #[test]
    fn timeline_search_filters_kind_dates_and_is_case_insensitive() {
        let home = tempfile::tempdir().unwrap();
        let session = home
            .path()
            .join("queens")
            .join("ada")
            .join("sessions")
            .join("session_20260501_090000_aa");
        fs::create_dir_all(&session).unwrap();
        fs::write(
            session.join("timeline.jsonl"),
            concat!(
                "{\"turn\": 1, \"kind\": \"event\", \"text\": \"User bought a Kayak.\", \"start\": \"2026-05-01\", \"end\": \"2026-05-01\", \"aliases\": [\"boat\"]}\n",
                "{\"turn\": 2, \"kind\": \"plan\", \"text\": \"User plans a trip.\", \"start\": \"2026-06-01\", \"end\": \"2026-06-10\", \"aliases\": [\"kayak trip\"]}\n",
                "{\"turn\": 3, \"kind\": \"fact\", \"text\": \"User lives in Oslo.\", \"start\": \"2026-05-02\", \"end\": \"2026-05-02\", \"aliases\": []}\n"
            ),
        )
        .unwrap();
        let reference = queen_ref("ada");
        let result = search_timeline(
            home.path(),
            &reference,
            &SearchTimelineOptions {
                pattern: "kayak".into(),
                ..SearchTimelineOptions::default()
            },
        )
        .unwrap();
        assert_eq!(result.total, 2);
        assert_eq!(result.sessions_with_timeline, 1);
        assert_eq!(result.items[0].when, "2026-05-01");
        assert_eq!(result.items[1].when, "2026-06-01..2026-06-10");
        assert_eq!(result.items[0].said_on.as_deref(), Some("2026-05-01"));
        assert_eq!(result.items[0].turn, serde_json::json!(1));

        let plans = search_timeline(
            home.path(),
            &reference,
            &SearchTimelineOptions {
                pattern: ".".into(),
                kind: "plan".into(),
                since: "2026-06-01".into(),
                until: "2026-07-01".into(),
                ..SearchTimelineOptions::default()
            },
        )
        .unwrap();
        assert_eq!(plans.total, 1);
        assert_eq!(plans.items[0].kind, "plan");

        let truncated = search_timeline(
            home.path(),
            &reference,
            &SearchTimelineOptions {
                pattern: ".".into(),
                max_results: 1,
                ..SearchTimelineOptions::default()
            },
        )
        .unwrap();
        assert_eq!(truncated.total, 3);
        assert_eq!(truncated.items.len(), 1);
        assert!(truncated.truncated);
    }

    #[test]
    fn timeline_search_rejects_a_bad_kind() {
        let home = tempfile::tempdir().unwrap();
        fs::create_dir_all(home.path().join("queens").join("ada")).unwrap();
        let error = search_timeline(
            home.path(),
            &queen_ref("ada"),
            &SearchTimelineOptions {
                pattern: "x".into(),
                kind: "memory".into(),
                ..SearchTimelineOptions::default()
            },
        )
        .unwrap_err();
        assert_eq!(error.code, "filter_invalid");
    }

    #[test]
    fn envelopes_return_dicts_and_never_panic() {
        let home = tempfile::tempdir().unwrap();
        let empty = HashMap::new();
        let value = search_messages_envelope(
            &empty,
            home.path(),
            &SearchMessagesOptions {
                pattern: "x".into(),
                ..SearchMessagesOptions::default()
            },
        );
        assert_eq!(value["error"], "scope_unbound");

        fs::create_dir_all(home.path().join("queens").join("ada")).unwrap();
        let mut env = HashMap::new();
        env.insert("HIVE_QUEEN_ID".into(), "ada".into());
        let value = search_timeline_envelope(
            &env,
            home.path(),
            &SearchTimelineOptions {
                pattern: "[".into(),
                ..SearchTimelineOptions::default()
            },
        );
        assert_eq!(value["error"], "pattern_invalid");
    }
}
