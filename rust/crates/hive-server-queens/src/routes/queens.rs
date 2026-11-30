//! Queen profile, persona, avatar, overview and model routes
//! (`/api/queen*`).
//!
//! Trace: SRV-04. Upstream: `framework/server/routes_queens.py`,
//! `framework/agents/queen/queen_profiles.py`.
//! Contract: `contracts/openapi.json` `/api/queen/*`.
//!
//! Reads and writes go through [`hive_queen`]'s profile store, so
//! materialization, catalog filtering, id validation and the title-retirement
//! cache match the ported runtime. Session creation and soul/tools routes need
//! the live runtime and answer `503` (see [`super::UNIMPLEMENTED`]).

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use axum::Router;
use axum::body::Bytes;
use axum::extract::multipart::{Multipart, MultipartRejection};
use axum::extract::{Path as AxumPath, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, patch, post, put};
use hive_queen::{
    BehaviorTrigger, HiddenBackground, Portrait, ProfileKind, PsychologicalProfile, QueenError,
    QueenProfile, WorldLore, create_queen_profile, current_title, list_queens, load_queen_profile,
    materialize_default_queen, removed_queen_ids, set_queen_removed,
};
use serde_json::{Map, Value, json};

use crate::GroupState;
use std::sync::Arc;

use hive_server::ApiError;

use crate::util::{
    bad_request, conflict, created, internal_with, invalid_json, not_found, ok, parse_json,
    parse_json_or_empty, parse_object, py_str, str_field, truthy, unavailable, validate_queen_id,
};

const MAX_AVATAR_BYTES: usize = 2 * 1024 * 1024;
const AVATAR_TYPES: [(&str, &str); 2] = [("image/jpeg", "jpg"), ("image/png", "png")];

/// Register the queen group.
pub fn routes() -> Router<GroupState> {
    Router::new()
        .route("/api/queen/profiles", get(list_profiles))
        .route("/api/queen/removed", get(list_removed))
        .route("/api/queen/create", post(create_queen))
        .route(
            "/api/queen/initialize-preferences",
            post(initialize_preferences),
        )
        .route("/api/queen/{queen_id}/profile", get(get_profile))
        .merge(Router::new().route("/api/queen/{queen_id}/profile", patch(update_profile)))
        .route("/api/queen/{queen_id}/persona", get(get_persona))
        .merge(Router::new().route("/api/queen/{queen_id}/persona", put(put_persona)))
        .route("/api/queen/{queen_id}/overview", get(get_overview))
        .route("/api/queen/{queen_id}/remove", post(remove_queen))
        .route("/api/queen/{queen_id}/restore", post(restore_queen))
        .route("/api/queen/{queen_id}/avatar", get(get_avatar))
        .merge(Router::new().route("/api/queen/{queen_id}/avatar", post(upload_avatar)))
        .merge(Router::new().route("/api/queen/{queen_id}/avatar", delete(delete_avatar)))
        .route("/api/queen/{queen_id}/llm", get(get_queen_llm))
        .merge(Router::new().route("/api/queen/{queen_id}/llm", put(put_queen_llm)))
        .route("/api/queen/{queen_id}/session", post(queen_session))
        .route(
            "/api/queen/{queen_id}/session/select",
            post(select_queen_session),
        )
        .route("/api/queen/{queen_id}/session/new", post(new_queen_session))
        .route("/api/queen/{queen_id}/soul", get(queen_runtime_stub))
        .merge(Router::new().route("/api/queen/{queen_id}/soul", put(queen_runtime_stub)))
        .route(
            "/api/queen/{queen_id}/soul/reflect",
            post(queen_runtime_stub),
        )
        .route(
            "/api/queen/{queen_id}/soul/rollback",
            post(queen_runtime_stub),
        )
        .route(
            "/api/queen/{queen_id}/soul/proposals/{proposal_id}/decide",
            post(queen_runtime_stub),
        )
        .route(
            "/api/queen/{queen_id}/soul/proposals/{proposal_id}/probe",
            post(queen_runtime_stub),
        )
        .route("/api/queen/{queen_id}/tools", get(queen_runtime_stub))
        .merge(Router::new().route("/api/queen/{queen_id}/tools", patch(queen_runtime_stub)))
        .merge(Router::new().route("/api/queen/{queen_id}/tools", delete(queen_runtime_stub)))
}

async fn queen_runtime_stub() -> Response {
    unavailable("the operation needs the live queen runtime; not available in this build")
}

fn queen_not_found(queen_id: &str) -> Response {
    not_found(format!("Queen '{queen_id}' not found"))
}

fn invalid_queen() -> Response {
    // Parity-exempt: upstream joins the raw id to QUEENS_DIR; refusing a
    // traversal id is a security requirement (R-016).
    bad_request("Invalid queen_id")
}

fn has_avatar(queen_dir: &Path) -> bool {
    let Ok(entries) = fs::read_dir(queen_dir) else {
        return false;
    };
    entries.flatten().any(|entry| {
        entry
            .file_name()
            .to_str()
            .is_some_and(|name| name.starts_with("avatar."))
    })
}

fn load_profile(state: &GroupState, queen_id: &str) -> Result<QueenProfile, Response> {
    if !validate_queen_id(queen_id) {
        return Err(invalid_queen());
    }
    match load_queen_profile(state.home(), state.defaults(), queen_id) {
        Ok(profile) => Ok(profile),
        Err(QueenError::NotFound(_)) => Err(queen_not_found(queen_id)),
        Err(_) => Err(internal_with("Internal server error")),
    }
}

fn write_profile(
    state: &GroupState,
    queen_id: &str,
    profile: &QueenProfile,
) -> Result<(), Response> {
    let text = profile
        .to_yaml_string()
        .map_err(|_| internal_with("Internal server error"))?;
    hive_foundation::atomicfs::write_file(
        &state.home().queen_profile_path(queen_id),
        text.as_bytes(),
        None,
    )
    .map_err(|_| internal_with("Internal server error"))
}

/// `_transform_profile_for_api`.
fn transform_profile(profile: &QueenProfile) -> Map<String, Value> {
    let mut result = Map::new();
    result.insert("name".into(), Value::String(profile.name.clone()));
    result.insert("title".into(), Value::String(profile.title.clone()));

    let mut summary_parts: Vec<String> = Vec::new();
    if !profile.core_traits.is_empty() {
        summary_parts.push(profile.core_traits.clone());
    }
    if let Some(psychological) = &profile.psychological_profile
        && let Some(anti_stereotype) = &psychological.anti_stereotype
        && !anti_stereotype.is_empty()
    {
        summary_parts.push(anti_stereotype.clone());
    }
    if !summary_parts.is_empty() {
        result.insert("summary".into(), Value::String(summary_parts.join("\n\n")));
    }

    let mut details: Vec<String> = Vec::new();
    if let Some(hidden) = &profile.hidden_background {
        if let Some(value) = &hidden.past_wound
            && !value.is_empty()
        {
            details.push(format!("Background: {value}"));
        }
        if let Some(value) = &hidden.deep_motive
            && !value.is_empty()
        {
            details.push(format!("Drive: {value}"));
        }
        if let Some(value) = &hidden.behavioral_mapping
            && !value.is_empty()
        {
            details.push(format!("Approach: {value}"));
        }
    }
    if !details.is_empty() {
        let role = if profile.title.is_empty() {
            "Executive Advisor"
        } else {
            profile.title.as_str()
        };
        result.insert(
            "experience".into(),
            json!([{ "role": role, "details": details }]),
        );
    }

    if !profile.skills.is_empty() {
        result.insert("skills".into(), Value::String(profile.skills.clone()));
    }

    if let Some(world_lore) = &profile.world_lore
        && let Some(habitat) = &world_lore.habitat
        && !habitat.is_empty()
    {
        let lexicon = world_lore.lexicon.as_deref().unwrap_or("");
        let text = format!("{habitat}. {lexicon}").trim().to_string();
        result.insert("signature_achievement".into(), Value::String(text));
    }

    if let Some(portrait) = &profile.portrait
        && let Ok(value) = serde_json::to_value(portrait)
    {
        result.insert("portrait".into(), value);
    }

    result
}

/// `_persona_view`: only the fields the profile actually carries.
fn persona_view(profile: &QueenProfile) -> Map<String, Value> {
    let mut view = Map::new();
    view.insert("name".into(), Value::String(profile.name.clone()));
    view.insert("title".into(), Value::String(profile.title.clone()));
    if !profile.core_traits.is_empty() {
        view.insert(
            "core_traits".into(),
            Value::String(profile.core_traits.clone()),
        );
    }
    if !profile.skills.is_empty() {
        view.insert("skills".into(), Value::String(profile.skills.clone()));
    }
    if let Some(value) = &profile.hidden_background
        && let Ok(value) = serde_json::to_value(value)
    {
        view.insert("hidden_background".into(), value);
    }
    if let Some(value) = &profile.psychological_profile
        && let Ok(value) = serde_json::to_value(value)
    {
        view.insert("psychological_profile".into(), value);
    }
    if let Some(value) = &profile.world_lore
        && let Ok(value) = serde_json::to_value(value)
    {
        view.insert("world_lore".into(), value);
    }
    if !profile.behavior_triggers.is_empty() {
        view.insert(
            "behavior_triggers".into(),
            serde_json::to_value(&profile.behavior_triggers).unwrap_or(Value::Null),
        );
    }
    view
}

fn profile_payload(state: &GroupState, queen_id: &str, profile: &QueenProfile) -> Value {
    let mut payload = Map::new();
    payload.insert("id".into(), Value::String(queen_id.to_string()));
    payload.insert(
        "has_avatar".into(),
        Value::Bool(has_avatar(&state.home().queen_dir(queen_id))),
    );
    for (key, value) in transform_profile(profile) {
        payload.insert(key, value);
    }
    Value::Object(payload)
}

fn catalog_entry_value(state: &GroupState, queen_id: &str) -> Value {
    let mut entry = Map::new();
    entry.insert("id".into(), Value::String(queen_id.to_string()));
    // `_known_queens`: on-disk profile wins; otherwise the shipped default.
    // Neither branch materializes (unlike the profile-loading routes).
    let profile_path = state.home().queen_profile_path(queen_id);
    let profile = QueenProfile::from_yaml_file(&profile_path, ProfileKind::Persona)
        .ok()
        .or_else(|| state.defaults().get(queen_id).cloned());
    let (name, title, portrait) = profile
        .as_ref()
        .map(|profile| {
            (
                profile.name.clone(),
                current_title(queen_id, &profile.title, state.defaults()),
                profile
                    .portrait
                    .as_ref()
                    .and_then(|portrait| serde_json::to_value(portrait).ok()),
            )
        })
        .unwrap_or_else(|| (String::new(), String::new(), None));
    entry.insert("name".into(), Value::String(name));
    entry.insert("title".into(), Value::String(title));
    entry.insert(
        "has_avatar".into(),
        Value::Bool(has_avatar(&state.home().queen_dir(queen_id))),
    );
    if let Some(portrait) = portrait {
        entry.insert("portrait".into(), portrait);
    }
    if !state.defaults().contains(queen_id) {
        entry.insert("custom".into(), Value::Bool(true));
    }
    Value::Object(entry)
}

async fn list_profiles(State(state): State<GroupState>) -> Response {
    match list_queens(state.home(), state.defaults()) {
        Ok(entries) => {
            let queens: Vec<Value> = entries
                .into_iter()
                .map(|entry| serde_json::to_value(entry).unwrap_or(Value::Null))
                .collect();
            ok(json!({ "queens": queens }))
        }
        Err(_) => internal_with("Internal server error"),
    }
}

async fn list_removed(State(state): State<GroupState>) -> Response {
    let removed: BTreeSet<String> = removed_queen_ids(state.home());
    let mut queens: Vec<Value> = Vec::new();
    for queen_id in &removed {
        if state.defaults().contains(queen_id) || state.home().queen_profile_path(queen_id).exists()
        {
            queens.push(catalog_entry_value(&state, queen_id));
        }
    }
    queens.sort_by(|left, right| {
        left.get("id")
            .and_then(Value::as_str)
            .cmp(&right.get("id").and_then(Value::as_str))
    });
    ok(json!({ "queens": queens }))
}

async fn get_profile(
    State(state): State<GroupState>,
    AxumPath(queen_id): AxumPath<String>,
) -> Response {
    match load_profile(&state, &queen_id) {
        Ok(profile) => ok(profile_payload(&state, &queen_id, &profile)),
        Err(response) => response,
    }
}

/// `_reverse_transform_for_yaml`: apply API-shaped updates to the typed
/// profile. Returns whether anything changed.
fn apply_api_updates(profile: &mut QueenProfile, body: &Map<String, Value>) -> bool {
    let mut changed = false;
    if let Some(value) = body.get("name").and_then(Value::as_str) {
        profile.name = value.to_string();
        changed = true;
    }
    if let Some(value) = body.get("title").and_then(Value::as_str) {
        profile.title = value.to_string();
        changed = true;
    }
    if let Some(value) = body.get("summary").and_then(Value::as_str) {
        profile.core_traits = value.to_string();
        changed = true;
    }
    if let Some(value) = body.get("skills").and_then(Value::as_str) {
        profile.skills = value.to_string();
        changed = true;
    }
    if let Some(value) = body.get("signature_achievement").and_then(Value::as_str) {
        let world_lore = profile.world_lore.get_or_insert_with(WorldLore::default);
        world_lore.habitat = Some(value.to_string());
        changed = true;
    }
    if let Some(value) = body.get("portrait")
        && let Ok(portrait) = serde_json::from_value::<Portrait>(value.clone())
    {
        profile.portrait = Some(portrait);
        changed = true;
    }
    changed
}

async fn update_profile(
    State(state): State<GroupState>,
    AxumPath(queen_id): AxumPath<String>,
    body: Bytes,
) -> Response {
    let Ok(value) = parse_json(&body) else {
        return invalid_json();
    };
    let Value::Object(body) = value else {
        return bad_request("Body must be a JSON object");
    };
    let mut profile = match load_profile(&state, &queen_id) {
        Ok(profile) => profile,
        Err(response) => return response,
    };
    if !apply_api_updates(&mut profile, &body) {
        return bad_request("No valid fields to update");
    }
    if let Err(response) = write_profile(&state, &queen_id, &profile) {
        return response;
    }
    ok(profile_payload(&state, &queen_id, &profile))
}

fn persona_problem(fields: &Map<String, Value>) -> Option<String> {
    for (key, value) in fields {
        match key.as_str() {
            "name" | "title" | "core_traits" | "skills" => {
                let Some(text) = value.as_str() else {
                    return Some(format!("'{key}' must be text"));
                };
                if (key == "name" || key == "title") && text.trim().is_empty() {
                    return Some(format!("'{key}' can't be empty"));
                }
            }
            "hidden_background" | "psychological_profile" | "world_lore" => {
                if value.is_null() {
                    continue;
                }
                let Some(map) = value.as_object() else {
                    return Some(format!("'{key}' must map names to text"));
                };
                if !map.values().all(Value::is_string) {
                    return Some(format!("'{key}' must map names to text"));
                }
            }
            "behavior_triggers" => {
                if value.is_null() {
                    continue;
                }
                let Some(items) = value.as_array() else {
                    return Some(
                        "'behavior_triggers' must be a list of {trigger, reaction} texts"
                            .to_string(),
                    );
                };
                for item in items {
                    let valid = item.as_object().is_some_and(|item| {
                        item.get("trigger").is_some_and(Value::is_string)
                            && item.get("reaction").is_some_and(Value::is_string)
                    });
                    if !valid {
                        return Some(
                            "'behavior_triggers' must be a list of {trigger, reaction} texts"
                                .to_string(),
                        );
                    }
                }
            }
            other => return Some(format!("Unknown persona field '{other}'")),
        }
    }
    None
}

fn hidden_from(value: &Value) -> Option<HiddenBackground> {
    let map = value.as_object()?;
    let text = |key: &str| map.get(key).and_then(Value::as_str).map(str::to_string);
    Some(HiddenBackground {
        past_wound: text("past_wound"),
        deep_motive: text("deep_motive"),
        behavioral_mapping: text("behavioral_mapping"),
    })
}

fn psychological_from(value: &Value) -> Option<PsychologicalProfile> {
    let map = value.as_object()?;
    let text = |key: &str| map.get(key).and_then(Value::as_str).map(str::to_string);
    Some(PsychologicalProfile {
        social_masks: text("social_masks"),
        anti_stereotype: text("anti_stereotype"),
    })
}

fn world_lore_from(value: &Value) -> Option<WorldLore> {
    let map = value.as_object()?;
    let text = |key: &str| map.get(key).and_then(Value::as_str).map(str::to_string);
    Some(WorldLore {
        habitat: text("habitat"),
        lexicon: text("lexicon"),
    })
}

fn triggers_from(value: &Value) -> Vec<BehaviorTrigger> {
    let Some(items) = value.as_array() else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(|item| {
            let map = item.as_object()?;
            Some(BehaviorTrigger {
                trigger: map
                    .get("trigger")
                    .and_then(Value::as_str)
                    .map(str::to_string),
                reaction: map
                    .get("reaction")
                    .and_then(Value::as_str)
                    .map(str::to_string),
            })
        })
        .collect()
}

async fn get_persona(
    State(state): State<GroupState>,
    AxumPath(queen_id): AxumPath<String>,
) -> Response {
    match load_profile(&state, &queen_id) {
        Ok(profile) => ok(json!({
            "queen_id": queen_id,
            "persona": Value::Object(persona_view(&profile)),
        })),
        Err(response) => response,
    }
}

async fn put_persona(
    State(state): State<GroupState>,
    AxumPath(queen_id): AxumPath<String>,
    body: Bytes,
) -> Response {
    let Ok(value) = parse_json(&body) else {
        return invalid_json();
    };
    let Some(fields) = value
        .as_object()
        .and_then(|body| body.get("persona"))
        .and_then(Value::as_object)
    else {
        return bad_request("Body must be {'persona': {field: value}}");
    };
    if fields.is_empty() {
        return bad_request("Body must be {'persona': {field: value}}");
    }
    if let Some(problem) = persona_problem(fields) {
        return bad_request(problem);
    }
    let mut profile = match load_profile(&state, &queen_id) {
        Ok(profile) => profile,
        Err(response) => return response,
    };
    for (key, value) in fields {
        match key.as_str() {
            "name" => profile.name = py_str(value),
            "title" => profile.title = py_str(value),
            "core_traits" => profile.core_traits = py_str(value),
            "skills" => profile.skills = py_str(value),
            "hidden_background" => {
                profile.hidden_background = if value.is_null() {
                    None
                } else {
                    hidden_from(value)
                }
            }
            "psychological_profile" => {
                profile.psychological_profile = if value.is_null() {
                    None
                } else {
                    psychological_from(value)
                }
            }
            "world_lore" => {
                profile.world_lore = if value.is_null() {
                    None
                } else {
                    world_lore_from(value)
                }
            }
            "behavior_triggers" => {
                profile.behavior_triggers = if value.is_null() {
                    Vec::new()
                } else {
                    triggers_from(value)
                }
            }
            _ => {}
        }
    }
    if let Err(response) = write_profile(&state, &queen_id, &profile) {
        return response;
    }
    match load_profile(&state, &queen_id) {
        Ok(reloaded) => ok(json!({
            "queen_id": queen_id,
            "persona": Value::Object(persona_view(&reloaded)),
        })),
        Err(response) => response,
    }
}

fn started_date(name: &str) -> Option<String> {
    let bytes = name.as_bytes();
    if bytes.len() < 16 || !name.starts_with("session_") {
        return None;
    }
    let date = &bytes[8..16];
    if !date.iter().all(u8::is_ascii_digit) {
        return None;
    }
    let date = std::str::from_utf8(date).ok()?;
    Some(format!("{}-{}-{}", &date[0..4], &date[4..6], &date[6..8]))
}

async fn get_overview(
    State(state): State<GroupState>,
    AxumPath(queen_id): AxumPath<String>,
) -> Response {
    if let Err(response) = load_profile(&state, &queen_id) {
        return response;
    }
    let memory_dir = state
        .home()
        .memories_dir()
        .join("agents")
        .join("queens")
        .join(&queen_id);
    let memories = hive_memory::memory::scan_memory_files(&memory_dir);
    let mut by_type: Map<String, Value> = Map::new();
    for entry in &memories {
        let label = entry
            .mem_type
            .clone()
            .unwrap_or_else(|| "other".to_string());
        let count = by_type.get(&label).and_then(Value::as_u64).unwrap_or(0);
        by_type.insert(label, Value::from(count + 1));
    }

    let sessions_root = state.home().queen_sessions_dir(&queen_id);
    let mut session_count = 0u64;
    let mut started: Vec<String> = Vec::new();
    let mut active: Vec<f64> = Vec::new();
    if let Ok(entries) = fs::read_dir(&sessions_root) {
        for entry in entries.flatten() {
            if !entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false) {
                continue;
            }
            session_count += 1;
            if let Some(date) = started_date(&entry.file_name().to_string_lossy()) {
                started.push(date);
            }
            let events = entry.path().join("events.jsonl");
            if events.is_file()
                && let Ok(meta) = fs::metadata(&events)
                && let Ok(modified) = meta.modified()
                && let Ok(duration) = modified.duration_since(std::time::UNIX_EPOCH)
            {
                active.push(duration.as_nanos() as f64 / 1_000_000_000.0);
            }
        }
    }
    started.sort();

    let first = started.first().cloned();
    let last_active = active
        .into_iter()
        .fold(None::<f64>, |max, value| {
            Some(max.map_or(value, |max| max.max(value)))
        })
        .map(|seconds| {
            let time = std::time::UNIX_EPOCH + std::time::Duration::from_secs_f64(seconds.max(0.0));
            chrono::DateTime::<chrono::Utc>::from(time)
                .with_timezone(&chrono::Local)
                .format("%Y-%m-%dT%H:%M%:z")
                .to_string()
        });

    ok(json!({
        "queen_id": queen_id,
        "memory": {
            "count": memories.len(),
            "limit": hive_memory::memory::MAX_FILES,
            "by_type": by_type,
        },
        "sessions": {
            "count": session_count,
            "first": first,
            "last_active": last_active,
        },
    }))
}

fn set_removed_response(state: &GroupState, queen_id: &str, removed: bool) -> Response {
    if !validate_queen_id(queen_id) {
        return invalid_queen();
    }
    match set_queen_removed(state.home(), state.defaults(), queen_id, removed) {
        Ok(()) => ok(json!({ "queen_id": queen_id, "removed": removed })),
        Err(QueenError::NotFound(_)) => queen_not_found(queen_id),
        Err(_) => internal_with("Internal server error"),
    }
}

async fn remove_queen(
    State(state): State<GroupState>,
    AxumPath(queen_id): AxumPath<String>,
) -> Response {
    set_removed_response(&state, &queen_id, true)
}

async fn restore_queen(
    State(state): State<GroupState>,
    AxumPath(queen_id): AxumPath<String>,
) -> Response {
    set_removed_response(&state, &queen_id, false)
}

async fn create_queen(State(state): State<GroupState>, body: Bytes) -> Response {
    let body = match parse_object(&body, "Body must be an object") {
        Ok(body) => body,
        Err(response) => return response,
    };
    let name = body.get("name").map(py_str).unwrap_or_default();
    let title = body.get("title").map(py_str).unwrap_or_default();
    let persona = body.get("persona").map(py_str).unwrap_or_default();
    let queen_id = body.get("queen_id").map(py_str).unwrap_or_default();
    match create_queen_profile(
        state.home(),
        state.defaults(),
        &name,
        &title,
        &persona,
        &queen_id,
    ) {
        Ok(entry) => created(json!({ "queen": entry })),
        Err(QueenError::AlreadyExists(id)) => conflict(format!("queen id already exists: {id}")),
        Err(QueenError::InvalidProfile(message))
        | Err(QueenError::InvalidArgument(message))
        | Err(QueenError::Message(message)) => bad_request(message),
        Err(_) => internal_with("Internal server error"),
    }
}

async fn initialize_preferences(State(state): State<GroupState>, body: Bytes) -> Response {
    let Ok(value) = parse_json(&body) else {
        return invalid_json();
    };
    let Value::Object(body) = value else {
        return bad_request("Body must be a JSON object");
    };
    let Some(queens) = body.get("queens").and_then(Value::as_object) else {
        return bad_request("Body must include 'queens' map");
    };

    let mut initialized: Vec<String> = Vec::new();
    let mut skipped: Vec<String> = Vec::new();
    for (queen_id, override_value) in queens {
        let Some(override_map) = override_value.as_object() else {
            continue;
        };
        let Some(name) = override_map
            .get("n")
            .and_then(Value::as_str)
            .filter(|n| !n.is_empty())
        else {
            continue;
        };
        if !state.defaults().contains(queen_id) {
            skipped.push(queen_id.clone());
            continue;
        }
        let profile_path = state.home().queen_profile_path(queen_id);
        if profile_path.exists() {
            // A materialized default (equal to the shipped persona) is still
            // the user's to override; any real edit is preserved untouched.
            let same_as_default =
                match QueenProfile::from_yaml_file(&profile_path, ProfileKind::Persona) {
                    Ok(on_disk) => state
                        .defaults()
                        .default_profile_persona(queen_id)
                        .is_some_and(|default| default == on_disk),
                    Err(_) => false,
                };
            if !same_as_default {
                skipped.push(queen_id.clone());
                continue;
            }
        }
        if materialize_default_queen(state.home(), state.defaults(), queen_id)
            .ok()
            .flatten()
            .is_none()
        {
            skipped.push(queen_id.clone());
            continue;
        }
        let mut profile = match load_profile(&state, queen_id) {
            Ok(profile) => profile,
            Err(_) => {
                skipped.push(queen_id.clone());
                continue;
            }
        };
        profile.name = name.to_string();
        if let Some(bio) = override_map.get("bio").and_then(Value::as_str)
            && !bio.is_empty()
        {
            profile.core_traits = bio.to_string();
        }
        if let Some(portrait) = override_map.get("p")
            && let Ok(portrait) = serde_json::from_value::<Portrait>(portrait.clone())
        {
            profile.portrait = Some(portrait);
        }
        match write_profile(&state, queen_id, &profile) {
            Ok(()) => initialized.push(queen_id.clone()),
            Err(_) => skipped.push(queen_id.clone()),
        }
    }
    ok(json!({ "initialized": initialized, "skipped": skipped }))
}

async fn get_queen_llm(
    State(state): State<GroupState>,
    AxumPath(queen_id): AxumPath<String>,
) -> Response {
    if let Err(response) = load_profile(&state, &queen_id) {
        return response;
    }
    let section = hive_conf::section(state.home(), "queen_llm")
        .and_then(|sections| sections.get(&queen_id).cloned())
        .filter(Value::is_object)
        .unwrap_or(Value::Null);
    ok(json!({
        "queen_id": queen_id,
        "section": section,
        "default_model": hive_conf::preferred_model(state.home()),
    }))
}

async fn put_queen_llm(
    State(state): State<GroupState>,
    AxumPath(queen_id): AxumPath<String>,
    body: Bytes,
) -> Response {
    if let Err(response) = load_profile(&state, &queen_id) {
        return response;
    }
    let Ok(value) = parse_json(&body) else {
        return invalid_json();
    };
    let Some(body) = value.as_object() else {
        return invalid_json();
    };
    let section_value = body.get("section").cloned().unwrap_or(Value::Null);
    let section = if section_value.is_null() {
        None
    } else if let Some(section) = section_value.as_object() {
        Some(section.clone())
    } else {
        return bad_request("'section' must be a JSON object or null");
    };

    if let Some(section) = &section {
        let provider = section
            .get("provider")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        let model = section
            .get("model")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        if provider.is_empty() || model.is_empty() {
            return bad_request("'provider' and 'model' are required");
        }
        let mut api_key = section
            .get("api_key")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        if api_key.is_empty()
            && let Some(env_name) = section.get("api_key_env_var").and_then(Value::as_str)
            && !env_name.is_empty()
        {
            api_key = std::env::var(env_name).unwrap_or_default();
        }
        let api_base = section
            .get("api_base")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        let validate = body.get("validate").map(truthy).unwrap_or(true);
        if validate && !api_key.is_empty() && !api_base.is_empty() {
            // Upstream makes a provider network call here; it cannot be
            // served without the live transport (R-021).
            return unavailable(super::provider_check_unavailable());
        }
    }

    let mut config = hive_conf::load(state.home());
    let mut sections = config
        .remove("queen_llm")
        .and_then(|value| value.as_object().cloned())
        .unwrap_or_default();
    match &section {
        Some(section) => {
            sections.insert(queen_id.clone(), Value::Object(section.clone()));
        }
        None => {
            sections.remove(&queen_id);
        }
    }
    if !sections.is_empty() {
        config.insert("queen_llm".into(), Value::Object(sections));
    }
    if hive_foundation::atomicfs::write_json(
        &state.home().configuration_file(),
        &Value::Object(config),
        None,
    )
    .is_err()
    {
        return internal_with("Internal server error");
    }
    // No session manager is wired here; zero live sessions can switch.
    ok(json!({
        "queen_id": queen_id,
        "section": section.map(Value::Object).unwrap_or(Value::Null),
        "sessions_switched": 0,
    }))
}

fn queen_exists(state: &GroupState, queen_id: &str) -> Result<(), Response> {
    match load_queen_profile(state.home(), state.defaults(), queen_id) {
        Ok(_) => Ok(()),
        Err(QueenError::NotFound(_)) => Err(not_found(format!("Queen '{queen_id}' not found"))),
        Err(QueenError::InvalidArgument(message)) | Err(QueenError::Message(message)) => {
            Err(bad_request(message))
        }
        Err(_) => Err(internal_with("Internal server error")),
    }
}

fn session_runtime(
    state: &GroupState,
) -> Result<&Arc<dyn crate::state::QueenSessionRuntime>, Response> {
    state.sessions().ok_or_else(|| {
        unavailable(
            "session manager is not wired in this build; the operation needs the live runtime",
        )
    })
}

fn session_status_error((status, message): (u16, String)) -> Response {
    match StatusCode::from_u16(status) {
        Ok(code) => ApiError::new(code, message).into_response(),
        Err(_) => internal_with("Internal server error"),
    }
}

/// `POST /api/queen/{queen_id}/session`: live DM, else newest cold resume, else create.
async fn queen_session(
    State(state): State<GroupState>,
    AxumPath(queen_id): AxumPath<String>,
    body: Bytes,
) -> Response {
    if let Err(response) = queen_exists(&state, &queen_id) {
        return response;
    }
    let runtime = match session_runtime(&state) {
        Ok(runtime) => runtime,
        Err(response) => return response,
    };
    let body = match parse_json_or_empty(&body) {
        Ok(Value::Object(body)) => body,
        Ok(_) => return bad_request("Request body must be a JSON object"),
        Err(response) => return response,
    };
    let initial_prompt = str_field(&body, "initial_prompt").map(str::to_string);
    let initial_phase = str_field(&body, "initial_phase").map(str::to_string);

    if let Some(latest) = runtime
        .live_sessions(&queen_id)
        .into_iter()
        .max_by(|a, b| a.loaded_at.total_cmp(&b.loaded_at))
    {
        return ok(json!({
            "session_id": latest.id,
            "queen_id": queen_id,
            "status": "live",
        }));
    }

    let mut resume_from = None;
    if let Ok(entries) = fs::read_dir(state.home().queen_sessions_dir(&queen_id)) {
        let mut candidates: Vec<_> = entries
            .flatten()
            .filter(|entry| entry.path().is_dir())
            .collect();
        candidates.sort_by_key(|entry| std::cmp::Reverse(entry.file_name()));
        for candidate in candidates {
            let meta = std::fs::read(candidate.path().join("meta.json"))
                .ok()
                .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
                .and_then(|value| value.as_object().cloned())
                .unwrap_or_default();
            if meta.get("colony_fork").is_some_and(crate::util::truthy)
                || meta.get("superseded_by").is_some_and(crate::util::truthy)
                || meta.get("colony_spawned").is_some_and(crate::util::truthy)
                || meta.get("channel").is_some_and(crate::util::truthy)
            {
                continue;
            }
            resume_from = Some(candidate.file_name().to_string_lossy().into_owned());
            break;
        }
    }
    let status = if resume_from.is_some() {
        "resumed"
    } else {
        "created"
    };
    match runtime
        .create_queen_session(&queen_id, initial_prompt, initial_phase, resume_from)
        .await
    {
        Ok(session) => ok(json!({
            "session_id": session.id,
            "queen_id": queen_id,
            "status": status,
        })),
        Err(error) => session_status_error(error),
    }
}

/// `POST /api/queen/{queen_id}/session/new`: always a fresh DM session.
async fn new_queen_session(
    State(state): State<GroupState>,
    AxumPath(queen_id): AxumPath<String>,
    body: Bytes,
) -> Response {
    if let Err(response) = queen_exists(&state, &queen_id) {
        return response;
    }
    let runtime = match session_runtime(&state) {
        Ok(runtime) => runtime,
        Err(response) => return response,
    };
    let body = match parse_json_or_empty(&body) {
        Ok(Value::Object(body)) => body,
        Ok(_) => return bad_request("Request body must be a JSON object"),
        Err(response) => return response,
    };
    let initial_prompt = str_field(&body, "initial_prompt").map(str::to_string);
    let phase = hive_queen::normalize_legacy_phase(str_field(&body, "initial_phase"))
        .unwrap_or_else(|| "independent".to_string());
    if !hive_queen::QUEEN_PHASES.contains(&phase.as_str()) {
        return bad_request(format!(
            "Invalid initial_phase '{phase}'; valid: {:?}",
            hive_queen::QUEEN_PHASES
        ));
    }
    match runtime
        .create_queen_session(&queen_id, initial_prompt, Some(phase), None)
        .await
    {
        Ok(session) => ok(json!({
            "session_id": session.id,
            "queen_id": queen_id,
            "status": "created",
        })),
        Err(error) => session_status_error(error),
    }
}

/// `POST /api/queen/{queen_id}/session/select`: resume a specific session.
async fn select_queen_session(
    State(state): State<GroupState>,
    AxumPath(queen_id): AxumPath<String>,
    body: Bytes,
) -> Response {
    if let Err(response) = queen_exists(&state, &queen_id) {
        return response;
    }
    let runtime = match session_runtime(&state) {
        Ok(runtime) => runtime,
        Err(response) => return response,
    };
    let body = match parse_json_or_empty(&body) {
        Ok(Value::Object(body)) => body,
        Ok(_) => return bad_request("Request body must be a JSON object"),
        Err(response) => return response,
    };
    let target = str_field(&body, "session_id")
        .unwrap_or("")
        .trim()
        .to_string();
    if target.is_empty() {
        return bad_request("session_id is required");
    }
    let dirs = hive_colony::iter_queen_session_dirs(state.home(), &target);
    if dirs.is_empty() {
        return not_found(format!(
            "Session '{target}' does not belong to queen '{queen_id}'"
        ));
    }
    let own_dir = state.home().queen_sessions_dir(&queen_id).join(&target);
    let belongs = dirs.iter().any(|dir| dir == &own_dir)
        || dirs.iter().any(|dir| {
            dir.components()
                .any(|part| part.as_os_str() == queen_id.as_str())
        });
    if !belongs {
        return not_found(format!(
            "Session '{target}' does not belong to queen '{queen_id}'"
        ));
    }
    if let Some(colony_id) = dirs
        .iter()
        .find_map(|dir| hive_colony::colony_id_for_session_dir(dir))
    {
        return ok(json!({
            "session_id": target,
            "queen_id": queen_id,
            "status": "colony",
            "colony_id": colony_id,
        }));
    }
    match runtime
        .create_queen_session(
            &queen_id,
            None,
            Some("independent".into()),
            Some(target.clone()),
        )
        .await
    {
        Ok(session) => ok(json!({
            "session_id": session.id,
            "queen_id": queen_id,
            "status": "resumed",
        })),
        Err(error) => session_status_error(error),
    }
}

fn avatar_path(state: &GroupState, queen_id: &str, ext: &str) -> PathBuf {
    state
        .home()
        .queen_dir(queen_id)
        .join(format!("avatar.{ext}"))
}

async fn get_avatar(
    State(state): State<GroupState>,
    AxumPath(queen_id): AxumPath<String>,
) -> Response {
    if !validate_queen_id(&queen_id) {
        return invalid_queen();
    }
    for (mime, ext) in AVATAR_TYPES {
        let path = avatar_path(&state, &queen_id, ext);
        if path.is_file()
            && let Ok(bytes) = fs::read(&path)
        {
            return (
                StatusCode::OK,
                [
                    (header::CONTENT_TYPE, mime),
                    (header::CACHE_CONTROL, "public, max-age=3600"),
                ],
                bytes,
            )
                .into_response();
        }
    }
    not_found("No avatar found")
}

async fn delete_avatar(
    State(state): State<GroupState>,
    AxumPath(queen_id): AxumPath<String>,
) -> Response {
    if !validate_queen_id(&queen_id) {
        return invalid_queen();
    }
    if let Ok(entries) = fs::read_dir(state.home().queen_dir(&queen_id)) {
        for entry in entries.flatten() {
            if entry
                .file_name()
                .to_str()
                .is_some_and(|name| name.starts_with("avatar."))
            {
                let _ = fs::remove_file(entry.path());
            }
        }
    }
    ok(json!({ "has_avatar": false }))
}

async fn upload_avatar(
    State(state): State<GroupState>,
    AxumPath(queen_id): AxumPath<String>,
    multipart: Result<Multipart, MultipartRejection>,
) -> Response {
    if !validate_queen_id(&queen_id) {
        return invalid_queen();
    }
    if !state.home().queen_profile_path(&queen_id).exists() {
        return queen_not_found(&queen_id);
    }
    let Ok(mut multipart) = multipart else {
        return bad_request("Expected a file field named 'avatar'");
    };
    let Ok(Some(mut field)) = multipart.next_field().await else {
        return bad_request("Expected a file field named 'avatar'");
    };
    if field.name() != Some("avatar") {
        return bad_request("Expected a file field named 'avatar'");
    }
    let content_type = field.content_type().unwrap_or("application/octet-stream");
    let Some(ext) = AVATAR_TYPES
        .iter()
        .find(|(mime, _)| *mime == content_type)
        .map(|(_, ext)| *ext)
    else {
        return bad_request(format!(
            "Unsupported image type: {content_type}. Use JPEG or PNG."
        ));
    };

    let mut data: Vec<u8> = Vec::new();
    loop {
        match field.chunk().await {
            Ok(Some(chunk)) => {
                data.extend_from_slice(&chunk);
                if data.len() > MAX_AVATAR_BYTES {
                    return bad_request(format!(
                        "Image too large. Maximum size is {} MB.",
                        MAX_AVATAR_BYTES / 1024 / 1024
                    ));
                }
            }
            Ok(None) => break,
            Err(_) => return bad_request("Expected a file field named 'avatar'"),
        }
    }
    if data.is_empty() {
        return bad_request("Empty file");
    }

    let queen_dir = state.home().queen_dir(&queen_id);
    if let Ok(entries) = fs::read_dir(&queen_dir) {
        for entry in entries.flatten() {
            if entry
                .file_name()
                .to_str()
                .is_some_and(|name| name.starts_with("avatar."))
            {
                let _ = fs::remove_file(entry.path());
            }
        }
    }
    if hive_foundation::atomicfs::write_file(&avatar_path(&state, &queen_id, ext), &data, None)
        .is_err()
    {
        return internal_with("Internal server error");
    }
    ok(json!({
        "avatar_url": format!("/api/queen/{queen_id}/avatar"),
        "has_avatar": true,
    }))
}
