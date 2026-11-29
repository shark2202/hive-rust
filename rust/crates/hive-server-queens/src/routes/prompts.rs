//! Custom prompt CRUD (`/api/prompts*`).
//!
//! Trace: SRV-06. Upstream: `framework/server/routes_prompts.py`.
//! Contract: `contracts/openapi.json` `/api/prompts`,
//! `/api/prompts/{prompt_id}`.
//!
//! The store is `HIVE_HOME/custom_prompts.json`, a pretty JSON array written
//! with `ensure_ascii=False` and a trailing newline. Handlers are synchronous
//! upstream (small files), so this port reads/writes directly.

use std::fs;

use axum::Router;
use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::response::Response;
use axum::routing::{delete, get, patch, post};
use serde_json::{Map, Value, json};

use crate::GroupState;
use crate::util::{created, invalid_json, non_empty_str, now_millis, ok, parse_json};

const MAX_ITEMS: usize = 10;
const MAX_ITEM_LEN: usize = 64;

/// Register the prompt group.
///
/// Each `.route` names one method; multi-method paths are merged so the
/// source-level coverage scan (`scripts/check-route-coverage.py`) sees every
/// method. `merge` combines disjoint MethodRouters for the same path.
pub fn routes() -> Router<GroupState> {
    Router::new()
        .route("/api/prompts", get(list_prompts))
        .merge(Router::new().route("/api/prompts", post(create_prompt)))
        .route("/api/prompts/{prompt_id}", patch(update_prompt))
        .merge(Router::new().route("/api/prompts/{prompt_id}", delete(delete_prompt)))
}

fn store_path(state: &GroupState) -> std::path::PathBuf {
    state.home().root.join("custom_prompts.json")
}

/// `_load_custom_prompts`: missing/bad/non-array reads as `[]`.
fn load_prompts(state: &GroupState) -> Vec<Value> {
    let Ok(bytes) = fs::read(store_path(state)) else {
        return Vec::new();
    };
    match serde_json::from_slice::<Value>(&bytes) {
        Ok(Value::Array(items)) => items,
        _ => Vec::new(),
    }
}

/// `_save_custom_prompts`: pretty JSON, non-ASCII preserved, trailing newline.
fn save_prompts(state: &GroupState, prompts: &[Value]) -> std::io::Result<()> {
    let mut text = serde_json::to_string_pretty(&Value::Array(prompts.to_vec()))
        .map_err(std::io::Error::other)?;
    text.push('\n');
    hive_foundation::atomicfs::write_file(&store_path(state), text.as_bytes(), None)
}

/// `_normalize_str_list`: strings only, strip+lowercase, cap each at 64 chars,
/// first occurrence wins, at most 10 items.
fn normalize_str_list(raw: Option<&Value>) -> Vec<String> {
    let Some(Value::Array(items)) = raw else {
        return Vec::new();
    };
    let mut seen = std::collections::BTreeSet::new();
    let mut out = Vec::new();
    for item in items {
        let Some(text) = item.as_str() else {
            continue;
        };
        // Python slices characters, not bytes (R-013).
        let value: String = text
            .trim()
            .to_lowercase()
            .chars()
            .take(MAX_ITEM_LEN)
            .collect();
        if value.is_empty() || !seen.insert(value.clone()) {
            continue;
        }
        out.push(value);
        if out.len() >= MAX_ITEMS {
            break;
        }
    }
    out
}

async fn list_prompts(State(state): State<GroupState>) -> Response {
    ok(json!({ "prompts": load_prompts(&state) }))
}

async fn create_prompt(State(state): State<GroupState>, body: Bytes) -> Response {
    let Ok(value) = parse_json(&body) else {
        return invalid_json();
    };
    let Value::Object(body) = value else {
        return invalid_json();
    };

    let title = non_empty_str(body.get("title"))
        .map(str::trim)
        .unwrap_or("");
    let category = non_empty_str(body.get("category"))
        .map(str::trim)
        .unwrap_or("");
    let content = non_empty_str(body.get("content"))
        .map(str::trim)
        .unwrap_or("");
    if title.is_empty() || content.is_empty() {
        return crate::util::bad_request("Title and content are required");
    }

    let prompt = json!({
        "id": format!("custom_{}", now_millis()),
        "title": title,
        "category": if category.is_empty() { "custom" } else { category },
        "content": content,
        "skills": normalize_str_list(body.get("skills")),
        "tags": normalize_str_list(body.get("tags")),
        "custom": true,
    });

    let mut prompts = load_prompts(&state);
    prompts.push(prompt.clone());
    if save_prompts(&state, &prompts).is_err() {
        return crate::util::internal_with("Could not save prompts");
    }
    created(prompt)
}

async fn update_prompt(
    State(state): State<GroupState>,
    Path(prompt_id): Path<String>,
    body: Bytes,
) -> Response {
    let Ok(value) = parse_json(&body) else {
        return invalid_json();
    };
    let Value::Object(body) = value else {
        return invalid_json();
    };

    // Only user-editable fields; id/custom are immutable.
    let mut updates = Map::new();
    if body.contains_key("title") {
        let title = non_empty_str(body.get("title"))
            .map(str::trim)
            .unwrap_or("");
        if title.is_empty() {
            return crate::util::bad_request("Title cannot be empty");
        }
        updates.insert("title".into(), Value::String(title.to_string()));
    }
    if body.contains_key("category") {
        let category = non_empty_str(body.get("category"))
            .map(str::trim)
            .unwrap_or("");
        updates.insert(
            "category".into(),
            Value::String(
                if category.is_empty() {
                    "custom"
                } else {
                    category
                }
                .to_string(),
            ),
        );
    }
    if body.contains_key("content") {
        let content = non_empty_str(body.get("content"))
            .map(str::trim)
            .unwrap_or("");
        if content.is_empty() {
            return crate::util::bad_request("Content cannot be empty");
        }
        updates.insert("content".into(), Value::String(content.to_string()));
    }
    if body.contains_key("skills") {
        updates.insert(
            "skills".into(),
            Value::Array(
                normalize_str_list(body.get("skills"))
                    .into_iter()
                    .map(Value::String)
                    .collect(),
            ),
        );
    }
    if body.contains_key("tags") {
        updates.insert(
            "tags".into(),
            Value::Array(
                normalize_str_list(body.get("tags"))
                    .into_iter()
                    .map(Value::String)
                    .collect(),
            ),
        );
    }
    if updates.is_empty() {
        return crate::util::bad_request("No editable fields provided");
    }

    let mut prompts = load_prompts(&state);
    for prompt in &mut prompts {
        if prompt.get("id").and_then(Value::as_str) == Some(prompt_id.as_str()) {
            if let Some(object) = prompt.as_object_mut() {
                for (key, value) in &updates {
                    object.insert(key.clone(), value.clone());
                }
            }
            let updated = prompt.clone();
            if save_prompts(&state, &prompts).is_err() {
                return crate::util::internal_with("Could not save prompts");
            }
            return ok(updated);
        }
    }
    crate::util::not_found("Prompt not found")
}

async fn delete_prompt(State(state): State<GroupState>, Path(prompt_id): Path<String>) -> Response {
    let prompts = load_prompts(&state);
    let kept: Vec<Value> = prompts
        .iter()
        .filter(|prompt| prompt.get("id").and_then(Value::as_str) != Some(prompt_id.as_str()))
        .cloned()
        .collect();
    if kept.len() == prompts.len() {
        return crate::util::not_found("Prompt not found");
    }
    if save_prompts(&state, &kept).is_err() {
        return crate::util::internal_with("Could not save prompts");
    }
    ok(json!({ "deleted": prompt_id }))
}
