//! Dated timeline of what the user told the queen.
//!
//! Trace: DATA-08. Parity: `framework/agents/queen/timeline.py`; reference
//! `go_hive/go-hive/internal/memory/timeline.go`.
//!
//! Extraction reads only user messages from a session's `events.jsonl`, asks
//! the caller-supplied [`TimelineCompleter`] (the queen's own model in
//! production) for dated items, and appends them to
//! `<session>/timeline.jsonl`. `timeline_meta.json` records the user-turn
//! cursor so the next run only reads new messages.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use chrono::{Local, NaiveDate, NaiveDateTime};
use indexmap::IndexMap;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::{MemoryResult, sha256};

pub const TIMELINE_FILE: &str = "timeline.jsonl";
pub const META_FILE: &str = "timeline_meta.json";
pub const SCHEMA_VERSION: i64 = 1;
pub const KINDS: [&str; 3] = ["event", "fact", "plan"];
pub const BATCH_CHARS: usize = 12_000;
pub const MESSAGE_CHARS: usize = 2_000;

pub const TIMELINE_SYSTEM_PROMPT: &str = r#"You build a dated timeline of what a user has told an assistant about their life.

The input is one or more conversation sessions. Each has a label, the date it took place, and the user's messages, numbered.

Extract every concrete event, fact and plan the user states about themselves or the people and things in
their life: what they did, bought, sold, attended, visited, made, fixed, learned, received, spent, counted or
measured; facts about their situation (work, home, possessions, routines, health, relationships, pets,
preferences, quantities); and plans. One item per distinct occurrence: two separate weddings are two items.
Skip requests, questions and chit-chat that state nothing about the user.

For each item give:
- "session": the session label, e.g. "S2"
- "turn": the number of the message it came from
- "kind": "event" (it happened), "fact" (a state or preference as of that date) or "plan" (intended, future)
- "text": one self-contained sentence about "the user" (never "I") naming what, where, with whom, and any
  number, amount, price or duration exactly as stated
- "start", "end": the dates (YYYY-MM-DD) it happened or holds, resolved against the session date.
  "yesterday" is the day before; "last week" is the previous Monday to Sunday; "two weeks ago" is that week;
  "this month" is the 1st through the session date; "recently" or "just" is the 7 days up to the session date.
  With no time given, use the session date for both. For plans, use the intended date if stated, otherwise
  the session date.
- "aliases": 2 to 4 short rephrasings in different words (synonyms, the category it belongs to) so a keyword
  search finds it

Reply with JSON only: {"items": [...]}, or {"items": []} when there is nothing."#;

/// User messages of one session, numbered from 1 within the session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionText {
    pub session_id: String,
    pub started_at: NaiveDateTime,
    pub messages: Vec<(i64, String)>,
}

/// The model call timeline extraction needs. Tests use a fake; production
/// wires the queen's LLM client.
pub trait TimelineCompleter {
    fn complete(&self, prompt: &str, system: &str) -> MemoryResult<String>;
    fn model_name(&self) -> &str {
        ""
    }
}

/// One dated occurrence stored in `timeline.jsonl`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TimelineItem {
    pub turn: i64,
    pub kind: String,
    pub text: String,
    pub start: String,
    pub end: String,
    pub aliases: Vec<String>,
}

fn timeline_lock() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

fn session_started_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^session_([0-9]{8})_([0-9]{6})_").expect("valid session regex"))
}

fn timeline_fence_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?s)```(?:json)?\s*(.*?)```").expect("valid fence regex"))
}

/// The local start instant encoded in a `session_YYYYMMDD_HHMMSS_…` id.
///
/// Parity: `timeline.py::session_started_at`; reference
/// `go_hive/internal/memory/timeline.go::SessionStartedAt`.
pub fn session_started_at(session_id: &str) -> Option<NaiveDateTime> {
    let caps = session_started_re().captures(session_id)?;
    let stamp = format!("{}_{}", caps.get(1)?.as_str(), caps.get(2)?.as_str());
    NaiveDateTime::parse_from_str(&stamp, "%Y%m%d_%H%M%S").ok()
}

/// The user's messages in a session, in order, from `events.jsonl`. Blank
/// messages and malformed lines are skipped.
///
/// Parity: `timeline.py::user_messages`.
pub fn user_messages(session_dir: &Path) -> Vec<String> {
    let Ok(text) = fs::read_to_string(session_dir.join("events.jsonl")) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for line in text.lines() {
        if !line.contains("\"client_input_received\"") {
            continue;
        }
        let Ok(event) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if event.get("type").and_then(Value::as_str) != Some("client_input_received") {
            continue;
        }
        let content = event
            .get("data")
            .and_then(|data| data.get("content"))
            .and_then(Value::as_str);
        if let Some(content) = content
            && !content.trim().is_empty()
        {
            out.push(content.to_string());
        }
    }
    out
}

/// Read `timeline_meta.json`; missing or malformed reads as `{}`.
pub fn read_timeline_meta(session_dir: &Path) -> Map<String, Value> {
    fs::read_to_string(session_dir.join(META_FILE))
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .and_then(|value| value.as_object().cloned())
        .unwrap_or_default()
}

fn py_str(value: &Value) -> String {
    match value {
        Value::Null => "None".to_string(),
        Value::Bool(true) => "True".to_string(),
        Value::Bool(false) => "False".to_string(),
        Value::String(text) => text.clone(),
        Value::Number(number) => {
            if let Some(int) = number.as_i64() {
                int.to_string()
            } else if let Some(float) = number.as_f64() {
                py_float_repr(float)
            } else {
                number.to_string()
            }
        }
        other => other.to_string(),
    }
}

fn py_float_repr(value: f64) -> String {
    if value.is_nan() {
        return "nan".to_string();
    }
    if value.is_infinite() {
        return if value.is_sign_positive() {
            "inf"
        } else {
            "-inf"
        }
        .to_string();
    }
    let text = format!("{value}");
    if !text.contains(['.', 'e', 'E']) {
        format!("{text}.0")
    } else {
        text
    }
}

fn py_truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(flag) => *flag,
        Value::String(text) => !text.is_empty(),
        Value::Number(number) => number.as_f64().map(|n| n != 0.0).unwrap_or(false),
        Value::Array(items) => !items.is_empty(),
        Value::Object(map) => !map.is_empty(),
    }
}

fn py_int_or_fallback(value: Option<&Value>, fallback: i64) -> i64 {
    match value {
        None | Some(Value::Null) => fallback,
        Some(Value::Bool(flag)) => i64::from(*flag),
        Some(Value::Number(number)) => number
            .as_i64()
            .or_else(|| number.as_f64().map(|float| float.trunc() as i64))
            .unwrap_or(fallback),
        Some(Value::String(text)) => text
            .trim()
            .replace('_', "")
            .parse::<i64>()
            .unwrap_or(fallback),
        _ => fallback,
    }
}

fn meta_user_turns(meta: &Map<String, Value>) -> i64 {
    match meta.get("user_turns") {
        Some(value) if py_truthy(value) => py_int_or_fallback(Some(value), 0),
        _ => 0,
    }
}

fn py_json_string(value: &str) -> String {
    // INFALLIBLE: serialising a string into JSON cannot fail.
    serde_json::to_string(value).unwrap_or_else(|_| "\"\"".to_string())
}

fn render_item(item: &TimelineItem) -> String {
    let aliases = item
        .aliases
        .iter()
        .map(|alias| py_json_string(alias))
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "{{\"turn\": {}, \"kind\": {}, \"text\": {}, \"start\": {}, \"end\": {}, \"aliases\": [{}]}}",
        item.turn,
        py_json_string(&item.kind),
        py_json_string(&item.text),
        py_json_string(&item.start),
        py_json_string(&item.end),
        aliases
    )
}

/// Append items and move the `timeline_meta.json` user-turn cursor.
///
/// Parity: `timeline.py::_append_items` (the meta file is replaced
/// atomically, as upstream's `.tmp` + `replace`).
pub fn append_timeline_items(
    session_dir: &Path,
    items: &[TimelineItem],
    user_turns: usize,
    model: &str,
) -> MemoryResult<()> {
    if !items.is_empty() {
        fs::create_dir_all(session_dir)?;
        let mut file = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(session_dir.join(TIMELINE_FILE))?;
        for item in items {
            file.write_all(render_item(item).as_bytes())?;
            file.write_all(b"\n")?;
        }
    }
    let updated_at = Local::now().format("%Y-%m-%dT%H:%M:%S").to_string();
    let meta = format!(
        "{{\"version\": {}, \"user_turns\": {}, \"model\": {}, \"updated_at\": {}}}",
        SCHEMA_VERSION,
        user_turns,
        py_json_string(model),
        py_json_string(&updated_at)
    );
    hive_foundation::atomicfs::write_file(
        &session_dir.join(META_FILE),
        meta.as_bytes(),
        Some(0o644),
    )?;
    Ok(())
}

/// Record the session's current user messages as already extracted (for a
/// fork whose messages live in its parent's timeline).
///
/// Parity: `timeline.py::mark_extracted`.
pub fn mark_extracted(session_dir: &Path) -> MemoryResult<()> {
    append_timeline_items(session_dir, &[], user_messages(session_dir).len(), "")
}

fn char_len(text: &str) -> usize {
    text.chars().count()
}

fn truncate_chars(text: &str, limit: usize) -> String {
    text.chars().take(limit).collect()
}

/// Pack sessions into calls of at most [`BATCH_CHARS`] user text. A session
/// too big for one call is split, keeping its id and date.
///
/// Parity: `timeline.py::_batches`.
pub fn timeline_batches(sessions: &[SessionText]) -> Vec<Vec<SessionText>> {
    let mut batches = Vec::new();
    let mut current: Vec<SessionText> = Vec::new();
    let mut size = 0usize;
    for session in sessions {
        let mut part: Vec<(i64, String)> = Vec::new();
        let mut part_size = 0usize;
        for (turn, text) in &session.messages {
            let text = truncate_chars(text, MESSAGE_CHARS);
            let text_len = char_len(&text);
            if !part.is_empty() && size + part_size + text_len > BATCH_CHARS {
                current.push(SessionText {
                    session_id: session.session_id.clone(),
                    started_at: session.started_at,
                    messages: part,
                });
                batches.push(std::mem::take(&mut current));
                size = 0;
                part = Vec::new();
                part_size = 0;
            }
            part.push((*turn, text));
            part_size += text_len;
        }
        if !part.is_empty() {
            current.push(SessionText {
                session_id: session.session_id.clone(),
                started_at: session.started_at,
                messages: part,
            });
            size += part_size;
        }
        if size >= BATCH_CHARS {
            batches.push(std::mem::take(&mut current));
            size = 0;
        }
    }
    if !current.is_empty() {
        batches.push(current);
    }
    batches
}

/// Render the extraction prompt and the label→session map it uses.
///
/// Parity: `timeline.py::_prompt`.
pub fn timeline_prompt(batch: &[SessionText]) -> (String, IndexMap<String, SessionText>) {
    let mut labels: IndexMap<String, SessionText> = IndexMap::new();
    let mut blocks = Vec::new();
    for (index, session) in batch.iter().enumerate() {
        let label = format!("S{}", index + 1);
        labels.insert(label.clone(), session.clone());
        let mut lines = vec![format!(
            "Session {label}, {} ({})",
            session.started_at.format("%Y-%m-%d"),
            session.started_at.format("%A")
        )];
        for (turn, text) in &session.messages {
            let joined = text.split_whitespace().collect::<Vec<_>>().join(" ");
            lines.push(format!("[{turn}] {joined}"));
        }
        blocks.push(lines.join("\n"));
    }
    (blocks.join("\n\n"), labels)
}

/// Parse the model's JSON, tolerating markdown fences and preamble text.
///
/// Parity: `timeline.py::_parse_json`.
pub fn parse_timeline_json(text: &str) -> Map<String, Value> {
    let mut text = text.trim().to_string();
    if let Some(caps) = timeline_fence_re().captures(&text)
        && let Some(inner) = caps.get(1)
    {
        text = inner.as_str().to_string();
    }
    let start = text.find('{');
    let end = text.rfind('}');
    let (Some(start), Some(end)) = (start, end) else {
        return Map::new();
    };
    if end <= start {
        return Map::new();
    }
    match serde_json::from_str::<Value>(&text[start..=end]) {
        Ok(Value::Object(map)) => map,
        _ => Map::new(),
    }
}

fn parse_date_prefix(value: &str) -> Option<NaiveDate> {
    let clipped: String = value.trim().chars().take(10).collect();
    NaiveDate::parse_from_str(&clipped, "%Y-%m-%d")
        .or_else(|_| NaiveDate::parse_from_str(&clipped, "%Y%m%d"))
        .ok()
}

fn as_date(value: Option<&Value>, fallback: NaiveDate) -> NaiveDate {
    value
        .and_then(Value::as_str)
        .and_then(parse_date_prefix)
        .unwrap_or(fallback)
}

fn timeline_kind_valid(kind: &str) -> bool {
    KINDS.contains(&kind)
}

/// Validate one model item → `(session id, stored item)`, or `None`.
///
/// Parity: `timeline.py::_clean`.
pub fn clean_timeline_item(
    raw: &Value,
    labels: &IndexMap<String, SessionText>,
) -> Option<(String, TimelineItem)> {
    let object = raw.as_object()?;
    let session_label = object.get("session").map(py_str).unwrap_or_default();
    let session = labels.get(session_label.trim())?;
    let text = object
        .get("text")
        .filter(|value| py_truthy(value))
        .map(py_str)
        .unwrap_or_default()
        .trim()
        .to_string();
    if text.is_empty() || session.messages.is_empty() {
        return None;
    }

    let said_on = session.started_at.date();
    let mut start = as_date(object.get("start"), said_on);
    let mut end = as_date(object.get("end"), start);
    if end < start {
        std::mem::swap(&mut start, &mut end);
    }

    let kind = object
        .get("kind")
        .filter(|value| py_truthy(value))
        .map(py_str)
        .unwrap_or_else(|| "event".to_string())
        .trim()
        .to_lowercase();
    let kind = if timeline_kind_valid(&kind) {
        kind
    } else {
        "event".to_string()
    };

    let turns: HashSet<i64> = session.messages.iter().map(|(turn, _)| *turn).collect();
    let min_turn = session.messages.iter().map(|(turn, _)| *turn).min()?;
    let mut turn = py_int_or_fallback(object.get("turn"), min_turn);
    if !turns.contains(&turn) {
        turn = min_turn;
    }

    let mut aliases = Vec::new();
    match object.get("aliases") {
        Some(Value::Array(items)) => {
            for item in items {
                let alias = py_str(item).trim().to_string();
                if !alias.is_empty() && aliases.len() < 4 {
                    aliases.push(alias);
                }
            }
        }
        Some(Value::String(text)) => {
            // Python iterates a string value character by character.
            for ch in text.chars() {
                let alias = ch.to_string();
                if !alias.trim().is_empty() && aliases.len() < 4 {
                    aliases.push(alias);
                }
            }
        }
        _ => {}
    }

    Some((
        session.session_id.clone(),
        TimelineItem {
            turn,
            kind,
            text,
            start: start.format("%Y-%m-%d").to_string(),
            end: end.format("%Y-%m-%d").to_string(),
            aliases,
        },
    ))
}

fn extract_batch(
    completer: &dyn TimelineCompleter,
    batch: &[SessionText],
) -> MemoryResult<IndexMap<String, Vec<TimelineItem>>> {
    let (prompt, labels) = timeline_prompt(batch);
    let response = completer.complete(&prompt, TIMELINE_SYSTEM_PROMPT)?;
    let data = parse_timeline_json(&response);
    let mut out: IndexMap<String, Vec<TimelineItem>> = IndexMap::new();
    for session in batch {
        out.insert(session.session_id.clone(), Vec::new());
    }
    if let Some(Value::Array(items)) = data.get("items") {
        for raw in items {
            if let Some((session_id, item)) = clean_timeline_item(raw, &labels) {
                out.entry(session_id).or_default().push(item);
            }
        }
    }
    Ok(out)
}

/// Timeline items for each session (by id), batching calls by size.
///
/// Parity: `timeline.py::extract`. Upstream runs batches at up to
/// `concurrency` at once; extraction batches share no state, so the merged
/// result is identical in order (`batches` order, then item order).
pub fn extract(
    completer: &dyn TimelineCompleter,
    sessions: &[SessionText],
    _concurrency: usize,
) -> MemoryResult<IndexMap<String, Vec<TimelineItem>>> {
    let mut out: IndexMap<String, Vec<TimelineItem>> = IndexMap::new();
    for session in sessions {
        out.insert(session.session_id.clone(), Vec::new());
    }
    let batchable: Vec<SessionText> = sessions
        .iter()
        .filter(|session| !session.messages.is_empty())
        .cloned()
        .collect();
    for batch in timeline_batches(&batchable) {
        for (session_id, items) in extract_batch(completer, &batch)? {
            out.entry(session_id).or_default().extend(items);
        }
    }
    Ok(out)
}

/// Messages not yet extracted, and the session's total user turns.
///
/// Parity: `timeline.py::_pending` (negative cursors slice from the end, as
/// Python's `[done:]`).
pub fn timeline_pending(session_dir: &Path) -> (Option<SessionText>, usize) {
    let session_id = session_dir
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let started = session_started_at(&session_id);
    let messages = user_messages(session_dir);
    let done = meta_user_turns(&read_timeline_meta(session_dir));
    let total = messages.len();
    let Some(started) = started else {
        return (None, total);
    };
    if total as i64 <= done {
        return (None, total);
    }
    let mut start = done;
    if start < 0 {
        start += total as i64;
        if start < 0 {
            start = 0;
        }
    }
    let start = start as usize;
    let numbered = messages
        .iter()
        .enumerate()
        .skip(start)
        .map(|(index, text)| (index as i64 + 1, text.clone()))
        .collect();
    (
        Some(SessionText {
            session_id,
            started_at: started,
            messages: numbered,
        }),
        total,
    )
}

/// Extract the session's user messages added since the last run. Returns items
/// written.
///
/// Parity: `timeline.py::update_session_timeline`.
pub fn update_session_timeline(
    completer: &dyn TimelineCompleter,
    session_dir: &Path,
) -> MemoryResult<usize> {
    let _guard = timeline_lock()
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let (pending, total) = timeline_pending(session_dir);
    let Some(pending) = pending else {
        return Ok(0);
    };
    let session_id = pending.session_id.clone();
    let extracted = extract(completer, &[pending], 4)?;
    let items = extracted.get(&session_id).cloned().unwrap_or_default();
    append_timeline_items(session_dir, &items, total, completer.model_name())?;
    Ok(items.len())
}

/// Content key for a session's extraction: same messages + date + model →
/// same items.
///
/// Parity: `timeline.py::cache_key`.
pub fn cache_key(session: &SessionText, model: &str) -> String {
    let mut data = format!(
        "{SCHEMA_VERSION}|{model}|{}",
        session.started_at.format("%Y-%m-%dT%H:%M:%S")
    )
    .into_bytes();
    for (turn, text) in &session.messages {
        data.extend_from_slice(format!("\n{turn}\u{0}{text}").as_bytes());
    }
    sha256::hex_digest(&data)[..32].to_string()
}

/// Backfill options, mirroring `backfill_timelines` keyword arguments.
#[derive(Clone, Debug, Default)]
pub struct BackfillOptions {
    pub limit: Option<usize>,
    pub exclude: HashSet<String>,
    pub cache_dir: Option<PathBuf>,
    pub concurrency: usize,
}

/// Extract timelines for sessions under `sessions_dir` that are behind.
/// Newest first, at most `limit`. A content-addressed cache makes re-runs
/// free. Returns the number of sessions brought up to date.
///
/// Parity: `timeline.py::backfill_timelines`.
pub fn backfill_timelines(
    completer: &dyn TimelineCompleter,
    sessions_dir: &Path,
    options: &BackfillOptions,
) -> MemoryResult<usize> {
    if !sessions_dir.is_dir() {
        return Ok(0);
    }
    let mut entries: Vec<PathBuf> = fs::read_dir(sessions_dir)?
        .flatten()
        .filter(|entry| entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false))
        .map(|entry| entry.path())
        .collect();
    entries.sort_by(|left, right| right.file_name().cmp(&left.file_name()));

    struct Todo {
        dir: PathBuf,
        pending: SessionText,
        total: usize,
    }
    let mut todo: Vec<Todo> = Vec::new();
    for dir in entries {
        let name = dir
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        if options.exclude.contains(&name) {
            continue;
        }
        let (pending, total) = timeline_pending(&dir);
        if let Some(pending) = pending {
            todo.push(Todo {
                dir,
                pending,
                total,
            });
        }
        if options.limit.is_some_and(|limit| todo.len() >= limit) {
            break;
        }
    }
    if todo.is_empty() {
        return Ok(0);
    }

    let model = completer.model_name();
    let mut results: HashMap<String, Vec<TimelineItem>> = HashMap::new();
    let mut uncached: Vec<SessionText> = Vec::new();
    for entry in &todo {
        let cached_path = options
            .cache_dir
            .as_ref()
            .map(|dir| dir.join(format!("{}.json", cache_key(&entry.pending, model))));
        if let Some(path) = cached_path
            && let Ok(text) = fs::read_to_string(path)
            && let Ok(items) = serde_json::from_str::<Vec<TimelineItem>>(&text)
        {
            results.insert(entry.pending.session_id.clone(), items);
            continue;
        }
        uncached.push(entry.pending.clone());
    }
    if !uncached.is_empty() {
        let fresh = extract(
            completer,
            &uncached,
            if options.concurrency == 0 {
                4
            } else {
                options.concurrency
            },
        )?;
        for pending in &uncached {
            let items = fresh.get(&pending.session_id).cloned().unwrap_or_default();
            if let Some(cache_dir) = &options.cache_dir {
                fs::create_dir_all(cache_dir)?;
                let data = serde_json::to_vec(&items)?;
                fs::write(
                    cache_dir.join(format!("{}.json", cache_key(pending, model))),
                    data,
                )?;
            }
            results.insert(pending.session_id.clone(), items);
        }
    }

    for entry in &todo {
        let items = results
            .get(&entry.pending.session_id)
            .cloned()
            .unwrap_or_default();
        append_timeline_items(&entry.dir, &items, entry.total, model)?;
    }
    Ok(todo.len())
}

/// `HIVE_MEMORY_TIMELINE` / `configuration.json::memory_timeline`.
///
/// Parity: `framework/config.py::get_memory_timeline_enabled`; reference
/// `go_hive/internal/memory/timeline.go::MemoryTimelineEnabled`.
pub fn memory_timeline_enabled(home: &hive_home::Home) -> bool {
    if let Ok(raw) = std::env::var("HIVE_MEMORY_TIMELINE") {
        let raw = raw.trim().to_string();
        if !raw.is_empty() {
            return !matches!(raw.to_lowercase().as_str(), "0" | "false" | "no" | "off");
        }
    }
    hive_conf::load(home)
        .get("memory_timeline")
        .and_then(Value::as_bool)
        .unwrap_or(false)
}

fn env_int(name: &str, fallback: i64) -> i64 {
    std::env::var(name)
        .ok()
        .map(|raw| raw.trim().to_string())
        .and_then(|raw| raw.parse::<i64>().ok())
        .unwrap_or(fallback)
}

fn env_float(name: &str, fallback: f64) -> f64 {
    std::env::var(name)
        .ok()
        .map(|raw| raw.trim().to_string())
        .and_then(|raw| raw.parse::<f64>().ok())
        .unwrap_or(fallback)
}

/// New user messages that trigger a live extraction call.
pub fn live_batch_messages() -> i64 {
    env_int("HIVE_TIMELINE_BATCH", 3)
}

/// The live extraction cooldown after fewer than `live_batch_messages` piled up.
pub fn live_cooldown() -> Duration {
    Duration::from_secs_f64(env_float("HIVE_TIMELINE_COOLDOWN", 300.0).max(0.0))
}

/// Whether a live extraction should run for this pending backlog.
///
/// Parity: `timeline.py::subscribe_timeline_triggers::on_turn_complete`.
pub fn should_extract_live(
    pending_messages: usize,
    waited: Duration,
    min_batch_messages: usize,
    cooldown: Duration,
) -> bool {
    pending_messages >= min_batch_messages || waited >= cooldown
}

/// Pure state machine behind `subscribe_timeline_triggers`: a live extraction
/// runs after a completed queen turn once enough messages are waiting, or
/// after the cooldown; tool-use stops never trigger.
#[derive(Clone, Debug)]
pub struct TimelineTrigger {
    pub min_batch_messages: usize,
    pub cooldown: Duration,
    last_run: Option<Instant>,
}

impl Default for TimelineTrigger {
    fn default() -> Self {
        Self {
            min_batch_messages: live_batch_messages().max(0) as usize,
            cooldown: live_cooldown(),
            last_run: None,
        }
    }
}

impl TimelineTrigger {
    pub fn new(min_batch_messages: usize, cooldown: Duration) -> Self {
        Self {
            min_batch_messages,
            cooldown,
            last_run: None,
        }
    }

    /// Decide for one completed turn. `now` is the caller's clock, so tests
    /// are deterministic. Returns true when extraction should run.
    pub fn on_turn_complete(
        &mut self,
        stream_id: &str,
        stop_reason: &str,
        pending_messages: usize,
        now: Instant,
    ) -> bool {
        if stream_id != "queen" || pending_messages == 0 {
            return false;
        }
        if stop_reason == "tool_use" || stop_reason == "tool_calls" {
            return false;
        }
        let waited = self
            .last_run
            .map(|last| now.saturating_duration_since(last))
            .unwrap_or(self.cooldown);
        if !should_extract_live(
            pending_messages,
            waited,
            self.min_batch_messages,
            self.cooldown,
        ) {
            return false;
        }
        self.last_run = Some(now);
        true
    }
}

/// Format an ISO date the way the prompt and file format expect.
pub fn iso_date(value: NaiveDate) -> String {
    value.format("%Y-%m-%d").to_string()
}

/// Parse a session-local timestamp (used by tests and callers that store
/// unix seconds).
pub fn local_timestamp(seconds: i64, nanos: u32) -> Option<NaiveDateTime> {
    let moment = chrono::DateTime::from_timestamp(seconds, nanos)?;
    Some(moment.with_timezone(&Local).naive_local())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::MemoryError;
    use chrono::Datelike;

    fn session(id: &str, started: &str, messages: &[(i64, &str)]) -> SessionText {
        SessionText {
            session_id: id.to_string(),
            started_at: NaiveDateTime::parse_from_str(started, "%Y-%m-%dT%H:%M:%S").unwrap(),
            messages: messages
                .iter()
                .map(|(turn, text)| (*turn, text.to_string()))
                .collect(),
        }
    }

    struct FakeCompleter {
        response: String,
    }

    impl TimelineCompleter for FakeCompleter {
        fn complete(&self, _prompt: &str, _system: &str) -> MemoryResult<String> {
            Ok(self.response.clone())
        }

        fn model_name(&self) -> &str {
            "fake-model"
        }
    }

    fn write_events(dir: &Path, contents: &[&str]) {
        fs::create_dir_all(dir).unwrap();
        fs::write(dir.join("events.jsonl"), contents.join("\n") + "\n").unwrap();
    }

    #[test]
    fn session_ids_carry_a_local_start() {
        let started = session_started_at("session_20260501_090000_abcd1234").unwrap();
        assert_eq!(
            started,
            NaiveDateTime::parse_from_str("2026-05-01T09:00:00", "%Y-%m-%dT%H:%M:%S").unwrap()
        );
        assert_eq!(started.weekday(), chrono::Weekday::Fri);
        assert!(session_started_at("not-a-session").is_none());
        assert!(session_started_at("session_20260501_0900_x").is_none());
    }

    #[test]
    fn user_messages_skip_malformed_and_non_user_events() {
        let dir = tempfile::tempdir().unwrap();
        write_events(
            dir.path(),
            &[
                r#"{"type":"client_input_received","data":{"content":"I bought a kayak."}}"#,
                r#"{"type":"client_output_delta","data":{"snapshot":"hi"}}"#,
                "{not json",
                r#"{"type":"client_input_received","data":{"content":"   "}}"#,
                r#"{"type":"client_input_received","data":{"content":"数据库迁移"}}"#,
            ],
        );
        assert_eq!(
            user_messages(dir.path()),
            vec!["I bought a kayak.", "数据库迁移"]
        );
        assert!(user_messages(&dir.path().join("missing")).is_empty());
    }

    #[test]
    fn batches_split_by_character_budget_and_keep_session_labels() {
        let text = "x".repeat(2_000);
        let owned: Vec<(i64, String)> = (1..=7).map(|turn| (turn, text.clone())).collect();
        let sessions = vec![
            SessionText {
                session_id: "s1".into(),
                started_at: NaiveDateTime::parse_from_str(
                    "2026-05-01T09:00:00",
                    "%Y-%m-%dT%H:%M:%S",
                )
                .unwrap(),
                messages: owned,
            },
            session("s2", "2026-05-02T09:00:00", &[(1, "small")]),
        ];
        let batches = timeline_batches(&sessions);
        assert_eq!(batches.len(), 2);
        assert_eq!(batches[0].len(), 1);
        assert_eq!(batches[0][0].session_id, "s1");
        assert_eq!(batches[0][0].messages.len(), 6);
        assert_eq!(batches[0][0].messages[0].0, 1);
        assert_eq!(batches[1].len(), 2);
        assert_eq!(batches[1][0].session_id, "s1");
        assert_eq!(batches[1][0].messages[0].0, 7);
        assert_eq!(batches[1][1].session_id, "s2");
        assert_eq!(batches[1][1].messages[0], (1, "small".to_string()));
    }

    #[test]
    fn prompt_numbers_sessions_and_collapses_whitespace() {
        let batch = vec![session(
            "s1",
            "2026-05-01T09:00:00",
            &[(1, "I  bought\na kayak."), (2, "数据库迁移")],
        )];
        let (prompt, labels) = timeline_prompt(&batch);
        assert_eq!(
            prompt,
            "Session S1, 2026-05-01 (Friday)\n[1] I bought a kayak.\n[2] 数据库迁移"
        );
        assert_eq!(labels.get("S1").unwrap().session_id, "s1");
    }

    #[test]
    fn json_parsing_tolerates_fences_and_preamble() {
        assert_eq!(
            parse_timeline_json("```json\n{\"items\": []}\n```")
                .get("items")
                .and_then(Value::as_array)
                .map(Vec::len),
            Some(0)
        );
        assert_eq!(
            parse_timeline_json("Here: {\"items\": [1], \"x\": 2} thanks")
                .get("x")
                .and_then(Value::as_i64),
            Some(2)
        );
        assert!(parse_timeline_json("no json").is_empty());
        assert!(parse_timeline_json("{broken").is_empty());
    }

    #[test]
    fn clean_item_validates_dates_kind_turn_and_aliases() {
        let batch = vec![session("s1", "2026-05-01T09:00:00", &[(1, "a"), (2, "b")])];
        let (_, labels) = timeline_prompt(&batch);
        let raw: Value = serde_json::from_str(
            r#"{"session":" S1 ","turn":"7","kind":"PLAN","text":"  User plans to move.  ","start":"2026-06-01","end":"2026-05-01","aliases":["moved","relocation","new home","kickoff","extra"]}"#,
        )
        .unwrap();
        let (session_id, item) = clean_timeline_item(&raw, &labels).unwrap();
        assert_eq!(session_id, "s1");
        assert_eq!(item.turn, 1, "an unknown turn falls back to the first");
        assert_eq!(item.kind, "plan");
        assert_eq!(item.text, "User plans to move.");
        assert_eq!(item.start, "2026-05-01");
        assert_eq!(item.end, "2026-06-01");
        assert_eq!(
            item.aliases,
            vec!["moved", "relocation", "new home", "kickoff"]
        );

        let unknown_session: Value =
            serde_json::from_str(r#"{"session":"S9","text":"x"}"#).unwrap();
        assert!(clean_timeline_item(&unknown_session, &labels).is_none());
        let no_text: Value = serde_json::from_str(r#"{"session":"S1","text":"  "}"#).unwrap();
        assert!(clean_timeline_item(&no_text, &labels).is_none());
    }

    #[test]
    fn clean_item_accepts_non_ascii_and_derives_defaults() {
        let batch = vec![session("s1", "2026-05-01T09:00:00", &[(3, "数据库迁移")])];
        let (_, labels) = timeline_prompt(&batch);
        let raw: Value = serde_json::from_str(
            r#"{"session":"S1","text":"用户计划迁移数据库。","aliases":["数据库","迁移"]}"#,
        )
        .unwrap();
        let (_, item) = clean_timeline_item(&raw, &labels).unwrap();
        assert_eq!(item.kind, "event");
        assert_eq!(item.turn, 3);
        assert_eq!(item.start, "2026-05-01");
        assert_eq!(item.end, "2026-05-01");
        assert_eq!(item.text, "用户计划迁移数据库。");
    }

    #[test]
    fn pending_cursor_and_extraction_write_items_and_meta() {
        let dir = tempfile::tempdir().unwrap();
        let session_dir = dir.path().join("session_20260501_090000_aaaa1111");
        write_events(
            &session_dir,
            &[
                r#"{"type":"client_input_received","data":{"content":"I bought a kayak."}}"#,
                r#"{"type":"client_input_received","data":{"content":"数据库迁移"}}"#,
            ],
        );
        let (pending, total) = timeline_pending(&session_dir);
        assert_eq!(total, 2);
        let pending = pending.unwrap();
        assert_eq!(pending.messages.len(), 2);
        assert_eq!(pending.messages[0].0, 1);

        let completer = FakeCompleter {
            response: r#"{"items":[{"session":"S1","turn":1,"kind":"event","text":"用户买了一艘皮划艇。","start":"2026-05-01","end":"2026-05-01","aliases":["kayak"]}]}"#.into(),
        };
        assert_eq!(
            update_session_timeline(&completer, &session_dir).unwrap(),
            1
        );
        let written = fs::read_to_string(session_dir.join(TIMELINE_FILE)).unwrap();
        assert!(written.contains("\"text\": \"用户买了一艘皮划艇。\""));
        let meta = read_timeline_meta(&session_dir);
        assert_eq!(meta.get("user_turns").and_then(Value::as_i64), Some(2));
        assert_eq!(
            meta.get("model").and_then(Value::as_str),
            Some("fake-model")
        );

        let (pending, _) = timeline_pending(&session_dir);
        assert!(pending.is_none());
        assert_eq!(
            update_session_timeline(&completer, &session_dir).unwrap(),
            0
        );
    }

    #[test]
    fn mark_extracted_moves_the_cursor_without_items() {
        let dir = tempfile::tempdir().unwrap();
        let session_dir = dir.path().join("session_20260501_090000_aaaa1111");
        compose_events(&session_dir);
        mark_extracted(&session_dir).unwrap();
        assert!(!session_dir.join(TIMELINE_FILE).exists());
        assert!(timeline_pending(&session_dir).0.is_none());
    }

    fn compose_events(session_dir: &Path) {
        write_events(
            session_dir,
            &[r#"{"type":"client_input_received","data":{"content":"hello"}}"#],
        );
    }

    #[test]
    fn cache_keys_are_stable_and_content_sensitive() {
        let first = session("s1", "2026-05-01T09:00:00", &[(1, "hello")]);
        let same = first.clone();
        let different = session("s1", "2026-05-01T09:00:00", &[(1, "hello!")]);
        assert_eq!(cache_key(&first, "m"), cache_key(&same, "m"));
        assert_ne!(cache_key(&first, "m"), cache_key(&different, "m"));
        assert_ne!(cache_key(&first, "m"), cache_key(&first, "other"));
        assert_eq!(cache_key(&first, "m").len(), 32);
    }

    #[test]
    fn backfill_extracts_newest_first_with_a_content_cache() {
        let dir = tempfile::tempdir().unwrap();
        let first = dir.path().join("session_20260501_090000_aaaa1111");
        let second = dir.path().join("session_20260502_090000_bbbb2222");
        compose_events(&first);
        compose_events(&second);
        let cache = dir.path().join("cache");
        let completer = FakeCompleter {
            response: r#"{"items":[{"session":"S1","turn":1,"text":"User said hello.","start":"2026-05-01"},{"session":"S2","turn":1,"text":"User said hello again.","start":"2026-05-02"}]}"#.into(),
        };
        let options = BackfillOptions {
            cache_dir: Some(cache.clone()),
            ..BackfillOptions::default()
        };
        assert_eq!(
            backfill_timelines(&completer, dir.path(), &options).unwrap(),
            2
        );
        assert!(first.join(TIMELINE_FILE).exists());
        assert!(second.join(TIMELINE_FILE).exists());
        assert_eq!(fs::read_dir(&cache).unwrap().count(), 2);

        // Mark both extracted by un-writing the cursor? A fresh second run has
        // nothing pending, so it reports zero sessions.
        assert_eq!(
            backfill_timelines(&completer, dir.path(), &options).unwrap(),
            0
        );
    }

    #[test]
    fn extraction_errors_propagate_without_writing_meta() {
        struct Failing;
        impl TimelineCompleter for Failing {
            fn complete(&self, _prompt: &str, _system: &str) -> MemoryResult<String> {
                Err(MemoryError::message("model down"))
            }
        }
        let dir = tempfile::tempdir().unwrap();
        let session_dir = dir.path().join("session_20260501_090000_aaaa1111");
        compose_events(&session_dir);
        assert!(update_session_timeline(&Failing, &session_dir).is_err());
        assert!(!session_dir.join(META_FILE).exists());
    }

    #[test]
    fn live_trigger_honours_batch_size_cooldown_and_tool_stops() {
        let start = Instant::now();
        let mut trigger = TimelineTrigger::new(3, Duration::from_secs(300));
        assert!(!trigger.on_turn_complete("colony", "end", 5, start));
        assert!(!trigger.on_turn_complete("queen", "tool_use", 5, start));
        assert!(!trigger.on_turn_complete("queen", "tool_calls", 5, start));
        assert!(!trigger.on_turn_complete("queen", "end", 0, start));
        assert!(trigger.on_turn_complete("queen", "end", 3, start));
        // Below the batch size and inside the cooldown: skip.
        assert!(!trigger.on_turn_complete("queen", "end", 2, start + Duration::from_secs(10)));
        // Cooldown elapsed: run even for one message.
        assert!(trigger.on_turn_complete("queen", "end", 1, start + Duration::from_secs(301)));
    }

    #[test]
    fn timeline_enabled_reads_the_config_bool() {
        let dir = tempfile::tempdir().unwrap();
        let home = hive_home::Home::new(dir.path().join("home"));
        fs::create_dir_all(&home.root).unwrap();
        fs::write(home.configuration_file(), r#"{"memory_timeline": true}"#).unwrap();
        assert!(memory_timeline_enabled(&home));
        fs::write(home.configuration_file(), r#"{"memory_timeline": false}"#).unwrap();
        assert!(!memory_timeline_enabled(&home));
        fs::write(home.configuration_file(), r#"{"memory_timeline": "yes"}"#).unwrap();
        assert!(!memory_timeline_enabled(&home));
    }
}
