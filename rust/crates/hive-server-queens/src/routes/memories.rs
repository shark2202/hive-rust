//! Memory-file routes (`/api/memories*`).
//!
//! Trace: SRV-06. Upstream: `framework/server/routes_memories.py`,
//! `framework/agents/queen/memory_log.py`,
//! `framework/agents/queen/queen_memory_v2.py`.
//! Contract: `contracts/openapi.json` `/api/memories`,
//! `/api/memories/file`, `/api/memories/history`, `/api/memories/restore`,
//! `/api/memories/retired`.
//!
//! The single path bottleneck is [`resolve_safe_path`]: it refuses absolute
//! paths, `.`/`..` segments, separators smuggled into a segment, and anything
//! that does not end in `.md` (R-016). Every handler goes through it.

use std::fs;
use std::path::{Path, PathBuf};

use axum::Router;
use axum::body::Bytes;
use axum::extract::{Query, State};
use axum::response::Response;
use axum::routing::{delete, get, post, put};
use serde_json::{Map, Value, json};

use hive_memory::log::{self, HistoryEntry, WriteOptions};
use hive_memory::memory::{self, MemoryFile};

use crate::GroupState;
use crate::util::{
    QueryMap, bad_request, internal_with, invalid_json, non_empty_str, not_found, ok, parse_json,
};

/// Register the memory group.
pub fn routes() -> Router<GroupState> {
    Router::new()
        .route("/api/memories", get(list_memories))
        .route("/api/memories/file", get(get_memory))
        .merge(Router::new().route("/api/memories/file", post(create_memory)))
        .merge(Router::new().route("/api/memories/file", put(update_memory)))
        .merge(Router::new().route("/api/memories/file", delete(delete_memory)))
        .route("/api/memories/history", get(memory_history))
        .route("/api/memories/restore", post(restore_memory))
        .route("/api/memories/retired", get(retired_memories))
}

/// Resolve `rel` under `HIVE_HOME/memories`, refusing traversal/non-`.md`.
///
/// Parity: `routes_memories.py::_resolve_safe_path`. The lexical segment
/// check runs before any filesystem call; an existing target is additionally
/// canonicalized and must stay under the memories root (symlink escape).
pub(crate) fn resolve_safe_path(root: &Path, rel: &str) -> Option<PathBuf> {
    if rel.is_empty() || rel.starts_with('/') || rel.starts_with('\\') {
        return None;
    }
    let normalized = rel.replace('\\', "/");
    let parts: Vec<&str> = normalized.split('/').collect();
    if parts
        .iter()
        .any(|part| part.is_empty() || *part == "." || *part == ".." || part.contains('\0'))
    {
        return None;
    }
    let target = parts
        .iter()
        .fold(root.to_path_buf(), |path, part| path.join(part));
    let is_md = target
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("md"));
    if !is_md {
        return None;
    }
    if let Ok(base) = root.canonicalize()
        && let Ok(canonical) = target.canonicalize()
        && !canonical.starts_with(&base)
    {
        return None;
    }
    Some(target)
}

/// `_scope_for_rel`: derive the UI scope label from the relative path parts.
pub(crate) fn scope_for_rel(rel: &str) -> (String, String) {
    let parts: Vec<&str> = rel.split('/').collect();
    let parent = &parts[..parts.len().saturating_sub(1)];
    if parent.is_empty() {
        return ("root".to_string(), String::new());
    }
    if parent[0] == "global" {
        return ("global".to_string(), String::new());
    }
    if parent.len() >= 3 && parent[0] == "agents" && parent[1] == "queens" {
        return ("queen".to_string(), parent[2].to_string());
    }
    if parent[0] == "colonies" && parent.len() >= 2 {
        return ("colony".to_string(), parent[1].to_string());
    }
    if parent[0] == "agents" && parent.len() >= 2 {
        return ("agent".to_string(), parent[1].to_string());
    }
    (parent.join("/"), String::new())
}

/// `_memory_to_dict`: the file's parsed fields plus its scope label.
fn memory_to_dict(file: &MemoryFile, rel: &str) -> Map<String, Value> {
    let mut entry = Map::new();
    entry.insert("path".into(), Value::String(rel.to_string()));
    entry.insert("filename".into(), Value::String(file.filename.clone()));
    entry.insert("name".into(), text_or_null(&file.name));
    entry.insert("type".into(), text_or_null(&file.mem_type));
    entry.insert("description".into(), text_or_null(&file.description));
    entry.insert("author".into(), text_or_null(&file.author));
    entry.insert("learned".into(), text_or_null(&file.learned));
    entry.insert("confirmed".into(), text_or_null(&file.confirmed));
    entry.insert(
        "mtime".into(),
        serde_json::Number::from_f64(file.mtime)
            .map(Value::Number)
            .unwrap_or(Value::Null),
    );
    let (scope, scope_name) = scope_for_rel(rel);
    entry.insert("scope".into(), Value::String(scope));
    entry.insert("scope_name".into(), Value::String(scope_name));
    entry
}

fn text_or_null(value: &Option<String>) -> Value {
    value
        .as_ref()
        .map(|text| Value::String(text.clone()))
        .unwrap_or(Value::Null)
}

/// Every `*.md` under `root`, recursively, skipping dotfiles.
fn collect_markdown(root: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let Ok(entries) = fs::read_dir(root) else {
        return out;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if kind.is_dir() {
            out.extend(collect_markdown(&path));
            continue;
        }
        if !kind.is_file() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') || !name.ends_with(".md") {
            continue;
        }
        out.push(path);
    }
    out
}

async fn list_memories(State(state): State<GroupState>) -> Response {
    let base = state.home().memories_dir();
    if !base.is_dir() {
        return ok(json!({ "memories": [] }));
    }
    let canonical_base = base.canonicalize().unwrap_or(base.clone());
    let mut entries: Vec<Map<String, Value>> = Vec::new();
    for path in collect_markdown(&base) {
        let Ok(rel_path) = path
            .strip_prefix(&canonical_base)
            .or_else(|_| path.strip_prefix(&base))
        else {
            continue;
        };
        let rel = rel_path.to_string_lossy().replace('\\', "/");
        entries.push(memory_to_dict(&MemoryFile::from_path(&path), &rel));
    }
    // Stable sort by scope, scope_name, then newest mtime first.
    entries.sort_by(|left, right| {
        let key = |entry: &Map<String, Value>, field: &str| {
            entry
                .get(field)
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string()
        };
        key(left, "scope")
            .cmp(&key(right, "scope"))
            .then_with(|| key(left, "scope_name").cmp(&key(right, "scope_name")))
            .then_with(|| {
                let lm = left.get("mtime").and_then(Value::as_f64).unwrap_or(0.0);
                let rm = right.get("mtime").and_then(Value::as_f64).unwrap_or(0.0);
                rm.partial_cmp(&lm).unwrap_or(std::cmp::Ordering::Equal)
            })
    });
    let entries: Vec<Value> = entries.into_iter().map(Value::Object).collect();
    ok(json!({ "memories": entries }))
}

fn query_path(query: &QueryMap) -> String {
    query.get("path").cloned().unwrap_or_default()
}

fn resolve_or_bad(state: &GroupState, rel: &str) -> Result<PathBuf, Response> {
    resolve_safe_path(&state.home().memories_dir(), rel).ok_or_else(|| bad_request("Invalid path"))
}

async fn get_memory(State(state): State<GroupState>, Query(query): Query<QueryMap>) -> Response {
    let rel = query_path(&query);
    let Ok(target) = resolve_or_bad(&state, &rel) else {
        return bad_request("Invalid path");
    };
    if !target.is_file() {
        return not_found("Memory not found");
    }
    let Ok(content) = fs::read_to_string(&target) else {
        return internal_with("Could not read memory");
    };
    let mut payload = memory_to_dict(&MemoryFile::from_path(&target), &rel);
    payload.insert("content".into(), Value::String(content));
    ok(Value::Object(payload))
}

async fn create_memory(
    State(state): State<GroupState>,
    Query(query): Query<QueryMap>,
    body: Bytes,
) -> Response {
    let rel = query_path(&query);
    let Ok(target) = resolve_or_bad(&state, &rel) else {
        return bad_request("Invalid path");
    };
    let Ok(value) = parse_json(&body) else {
        return invalid_json();
    };
    let Value::Object(body) = value else {
        return invalid_json();
    };

    let Some(name) = non_empty_str(body.get("name")).map(str::trim) else {
        return bad_request("name must be a non-empty string");
    };
    if name.is_empty() {
        return bad_request("name must be a non-empty string");
    }
    let Some(mem_body) = non_empty_str(body.get("body")).map(str::trim) else {
        return bad_request("body must be a non-empty string");
    };
    if mem_body.is_empty() {
        return bad_request("body must be a non-empty string");
    }
    let description = body
        .get("description")
        .and_then(Value::as_str)
        .unwrap_or("");
    let mem_type = body
        .get("type")
        .and_then(Value::as_str)
        .filter(|text| !text.trim().is_empty())
        .unwrap_or("profile");

    // Idempotent seed: never overwrite an existing memory here.
    if target.exists() {
        return ok(json!({ "created": false, "path": rel }));
    }

    let content = memory::build_memory_document(name, description, mem_type, mem_body);
    if content.len() > memory::MAX_FILE_SIZE_BYTES {
        return bad_request(format!(
            "Memory exceeds the {}-byte limit",
            memory::MAX_FILE_SIZE_BYTES
        ));
    }
    let Some(parent) = target.parent() else {
        return bad_request("Invalid path");
    };
    let Some(filename) = target.file_name().and_then(|name| name.to_str()) else {
        return bad_request("Invalid path");
    };
    let options = WriteOptions {
        author: log::AUTHOR_OWNER.to_string(),
        reason: "seeded".to_string(),
        keep_author: true,
        ..WriteOptions::default()
    };
    let written = match log::write(parent, filename, &content, &options) {
        Ok(text) => text,
        Err(error) if error.is_too_large() => return bad_request(error.to_string()),
        Err(_) => return internal_with("Could not create memory"),
    };

    let mut payload = memory_to_dict(&MemoryFile::from_path(&target), &rel);
    payload.insert("content".into(), Value::String(written));
    payload.insert("created".into(), Value::Bool(true));
    ok(Value::Object(payload))
}

async fn update_memory(
    State(state): State<GroupState>,
    Query(query): Query<QueryMap>,
    body: Bytes,
) -> Response {
    let rel = query_path(&query);
    let Ok(target) = resolve_or_bad(&state, &rel) else {
        return bad_request("Invalid path");
    };
    if !target.is_file() {
        return not_found("Memory not found");
    }
    let Ok(value) = parse_json(&body) else {
        return invalid_json();
    };
    let Value::Object(body) = value else {
        return invalid_json();
    };
    let Some(content) = non_empty_str(body.get("content")) else {
        return bad_request("Content must be a non-empty string");
    };
    if content.trim().is_empty() {
        return bad_request("Content must be a non-empty string");
    }
    if content.len() > memory::MAX_FILE_SIZE_BYTES {
        return bad_request(format!(
            "Memory exceeds the {}-byte limit",
            memory::MAX_FILE_SIZE_BYTES
        ));
    }
    let Some(parent) = target.parent() else {
        return bad_request("Invalid path");
    };
    let Some(filename) = target.file_name().and_then(|name| name.to_str()) else {
        return bad_request("Invalid path");
    };
    let options = WriteOptions::new(log::AUTHOR_OWNER).with_reason("edited on the Memory page");
    let written = match log::write(parent, filename, content, &options) {
        Ok(text) => text,
        Err(error) if error.is_too_large() => return bad_request(error.to_string()),
        Err(_) => return internal_with("Could not write memory"),
    };
    let mut payload = memory_to_dict(&MemoryFile::from_path(&target), &rel);
    payload.insert("content".into(), Value::String(written));
    ok(Value::Object(payload))
}

async fn delete_memory(State(state): State<GroupState>, Query(query): Query<QueryMap>) -> Response {
    let rel = query_path(&query);
    let Ok(target) = resolve_or_bad(&state, &rel) else {
        return bad_request("Invalid path");
    };
    if !target.is_file() {
        return not_found("Memory not found");
    }
    let Some(parent) = target.parent() else {
        return bad_request("Invalid path");
    };
    let Some(filename) = target.file_name().and_then(|name| name.to_str()) else {
        return bad_request("Invalid path");
    };
    if log::retire(
        parent,
        filename,
        log::AUTHOR_OWNER,
        "deleted on the Memory page",
        None,
    )
    .is_err()
    {
        return internal_with("Could not delete memory");
    }
    ok(json!({ "deleted": rel }))
}

fn history_value(entry: &HistoryEntry) -> Value {
    json!({
        "n": entry.n,
        "at": entry.at,
        "op": entry.op,
        "file": entry.file,
        "author": entry.author,
        "reason": entry.reason,
        "sources": entry.sources,
        "before": entry.before,
        "after": entry.after,
    })
}

async fn memory_history(
    State(state): State<GroupState>,
    Query(query): Query<QueryMap>,
) -> Response {
    let rel = query_path(&query);
    let Ok(target) = resolve_or_bad(&state, &rel) else {
        return bad_request("Invalid path");
    };
    let Some(parent) = target.parent() else {
        return bad_request("Invalid path");
    };
    let Some(filename) = target.file_name().and_then(|name| name.to_str()) else {
        return bad_request("Invalid path");
    };
    let changes: Vec<Value> = log::history(parent, Some(filename))
        .iter()
        .map(history_value)
        .collect();
    ok(json!({ "path": rel, "changes": changes }))
}

async fn restore_memory(
    State(state): State<GroupState>,
    Query(query): Query<QueryMap>,
    body: Bytes,
) -> Response {
    let rel = query_path(&query);
    let Ok(target) = resolve_or_bad(&state, &rel) else {
        return bad_request("Invalid path");
    };
    let Ok(value) = parse_json(&body) else {
        return invalid_json();
    };
    let Value::Object(body) = value else {
        return invalid_json();
    };
    let Some(n) = body
        .get("n")
        .filter(|value| !value.is_boolean())
        .and_then(Value::as_u64)
    else {
        return bad_request("n must be the number of a change in the file's history");
    };
    let Some(parent) = target.parent() else {
        return bad_request("Invalid path");
    };
    let Some(filename) = target.file_name().and_then(|name| name.to_str()) else {
        return bad_request("Invalid path");
    };
    let content = match log::restore(parent, filename, n as usize, None) {
        Ok(text) => text,
        Err(error) if matches!(error, hive_memory::MemoryError::NoChange(_)) => {
            return not_found(error.to_string());
        }
        Err(_) => return internal_with("Internal server error"),
    };
    let mut payload = memory_to_dict(&MemoryFile::from_path(&target), &rel);
    payload.insert("content".into(), Value::String(content));
    ok(Value::Object(payload))
}

/// Every directory under `root` that holds a `log.jsonl`.
fn collect_log_dirs(root: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let Ok(entries) = fs::read_dir(root) else {
        return out;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false) {
            if path.join(log::LOG_FILE).is_file() {
                out.push(path.clone());
            }
            out.extend(collect_log_dirs(&path));
        }
    }
    out
}

async fn retired_memories(State(state): State<GroupState>) -> Response {
    let base = state.home().memories_dir();
    if !base.is_dir() {
        return ok(json!({ "retired": [] }));
    }
    let canonical_base = base.canonicalize().unwrap_or(base.clone());
    let mut entries: Vec<Value> = Vec::new();
    for directory in collect_log_dirs(&base) {
        for entry in log::retired(&directory) {
            let full = directory.join(&entry.file);
            let Ok(rel_path) = full
                .strip_prefix(&canonical_base)
                .or_else(|_| full.strip_prefix(&base))
            else {
                continue;
            };
            let rel = rel_path.to_string_lossy().replace('\\', "/");
            let (scope, scope_name) = scope_for_rel(&rel);
            entries.push(json!({
                "path": rel,
                "filename": entry.file,
                "n": entry.n,
                "at": entry.at,
                "author": entry.author,
                "reason": entry.reason,
                "scope": scope,
                "scope_name": scope_name,
            }));
        }
    }
    entries.sort_by(|left, right| {
        let left = left.get("at").and_then(Value::as_str).unwrap_or("");
        let right = right.get("at").and_then(Value::as_str).unwrap_or("");
        right.cmp(left)
    });
    ok(json!({ "retired": entries }))
}
