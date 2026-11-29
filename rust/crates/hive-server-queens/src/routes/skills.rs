//! Skill library and per-queen skill reads (`/api/skills*`,
//! `/api/queen/{id}/skills*`).
//!
//! Trace: SRV-06. Upstream: `framework/server/routes_skills.py`.
//! Contract: `contracts/openapi.json` `/api/skills`, `/api/skills/scopes`,
//! `/api/skills/{skill_name}`, and the `/api/queen/{queen_id}/skills*`
//! operations.
//!
//! Discovery, provenance inference and the `enabled` computation mirror the
//! upstream handlers. Mutations (`POST`, `PATCH`, `PUT`, `DELETE`, rename,
//! reload, upload) reload every live queen's cached catalog and therefore
//! answer `503` here (R-021); they are listed in [`super::UNIMPLEMENTED`].

use std::fs;
use std::path::Path;

use axum::Router;
use axum::extract::{Path as AxumPath, State};
use axum::response::Response;
use axum::routing::{delete, get, patch, post, put};
use hive_skills::discovery::{DiscoveryConfig, ExtraScope, SkillDiscovery};
use hive_skills::models::ParsedSkill;
use hive_skills::overrides::{OverrideEntry, Provenance, SkillOverrideStore};
use hive_skills::skill_writer::validate_skill_name;
use serde_json::{Value, json};

use crate::GroupState;
use crate::util::{bad_request, internal_with, not_found, ok, unavailable, validate_queen_id};

const MUTATION_UNAVAILABLE: &str =
    "skill mutation requires the live skills runtime (reload of running queens); not available";

/// Register the skills group.
pub fn routes() -> Router<GroupState> {
    Router::new()
        .route("/api/skills", get(list_all))
        .route("/api/skills/scopes", get(list_scopes))
        .route("/api/skills/reload", post(mutation_stub))
        .route("/api/skills/upload", post(mutation_stub))
        .route("/api/skills/{skill_name}", get(detail))
        .route("/api/queen/{queen_id}/skills", get(list_queen_skills))
        .merge(Router::new().route("/api/queen/{queen_id}/skills", post(mutation_stub)))
        .route("/api/queen/{queen_id}/skills/reload", post(mutation_stub))
        .route(
            "/api/queen/{queen_id}/skills/{skill_name}",
            patch(mutation_stub),
        )
        .merge(Router::new().route(
            "/api/queen/{queen_id}/skills/{skill_name}",
            delete(mutation_stub),
        ))
        .route(
            "/api/queen/{queen_id}/skills/{skill_name}/body",
            get(get_queen_body),
        )
        .merge(Router::new().route(
            "/api/queen/{queen_id}/skills/{skill_name}/body",
            put(mutation_stub),
        ))
        .route(
            "/api/queen/{queen_id}/skills/{skill_name}/rename",
            post(mutation_stub),
        )
}

async fn mutation_stub() -> Response {
    unavailable(MUTATION_UNAVAILABLE)
}

fn queen_ids(state: &GroupState) -> Vec<String> {
    let mut ids: Vec<String> = Vec::new();
    let Ok(entries) = fs::read_dir(state.home().queens_dir()) else {
        return ids;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() && path.join("profile.yaml").is_file() {
            ids.push(entry.file_name().to_string_lossy().into_owned());
        }
    }
    ids.sort();
    ids
}

fn colony_ids(state: &GroupState) -> Vec<String> {
    let mut ids: Vec<String> = Vec::new();
    let Ok(entries) = fs::read_dir(state.home().colonies_dir()) else {
        return ids;
    };
    for entry in entries.flatten() {
        if entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false) {
            ids.push(entry.file_name().to_string_lossy().into_owned());
        }
    }
    ids.sort();
    ids
}

fn all_scope_extras(state: &GroupState) -> Vec<ExtraScope> {
    let mut extras = Vec::new();
    for queen_id in queen_ids(state) {
        extras.push(ExtraScope::new(
            state.home().queen_skills_dir(&queen_id),
            "queen_ui",
        ));
    }
    for colony_id in colony_ids(state) {
        extras.push(ExtraScope::new(
            state.home().colony_skills_dir(&colony_id),
            "colony_ui",
        ));
        extras.push(ExtraScope::new(
            state
                .home()
                .colony_dir(&colony_id)
                .join(".hive")
                .join("skills"),
            "colony_ui",
        ));
    }
    extras
}

/// Discover skills with the same scope set the handlers use.
fn discover(state: &GroupState, queen_id: Option<&str>, all_scopes: bool) -> Vec<ParsedSkill> {
    let mut config = DiscoveryConfig::new();
    config.skip_framework_scope = false;
    config.project_root = None;
    config.home_dir = state.user_home();
    config.hive_home = Some(state.home().root.clone());
    config.bundled_dirs = state.bundled_dirs();
    let mut extras = Vec::new();
    if let Some(queen_id) = queen_id {
        extras.push(ExtraScope::new(
            state.home().queen_skills_dir(queen_id),
            "queen_ui",
        ));
    }
    if all_scopes {
        extras.extend(all_scope_extras(state));
    }
    config.extra_scopes = extras;
    let mut discovery = SkillDiscovery::new(config);
    discovery.discover()
}

fn effective_enabled(skill: &ParsedSkill, store: Option<&SkillOverrideStore>) -> bool {
    if let Some(store) = store
        && let Some(entry) = store.get(&skill.name)
        && let Some(enabled) = entry.enabled
    {
        return enabled;
    }
    if skill.source_scope == "preset" {
        return false;
    }
    if let Some(store) = store
        && store.all_defaults_disabled
        && skill.source_scope == "framework"
    {
        return false;
    }
    true
}

fn editable(provenance: Provenance) -> bool {
    matches!(
        provenance,
        Provenance::UserUiCreated | Provenance::QueenCreated | Provenance::LearnedRuntime
    )
}

/// `_resolve_provenance`: a (non-`other`) override entry wins; otherwise infer
/// from the scope label.
fn resolve_provenance(
    skill: &ParsedSkill,
    store: Option<&SkillOverrideStore>,
) -> (Provenance, Option<OverrideEntry>) {
    let store_entry = store.and_then(|store| store.get(&skill.name).cloned());
    if let Some(entry) = &store_entry {
        let mut stamped = entry.provenance;
        if stamped == Provenance::Framework && skill.source_scope != "framework" {
            stamped = Provenance::Other;
        }
        if stamped != Provenance::Other {
            return (stamped, store_entry.clone());
        }
    }
    let inferred = match skill.source_scope.as_str() {
        "framework" => Provenance::Framework,
        "preset" => Provenance::Preset,
        "user" => Provenance::UserDropped,
        "queen_ui" => Provenance::UserUiCreated,
        "colony_ui" => Provenance::QueenCreated,
        _ => Provenance::ProjectDropped,
    };
    (inferred, store_entry)
}

fn visibility_value(skill: &ParsedSkill) -> Value {
    serde_json::to_value(&skill.visibility).unwrap_or(Value::Null)
}

/// `_serialize_skill`.
fn serialize_skill(skill: &ParsedSkill, store: Option<&SkillOverrideStore>) -> Value {
    let (provenance, entry) = resolve_provenance(skill, store);
    let is_editable = editable(provenance);
    let enabled = effective_enabled(skill, store);

    let entry_value = entry.as_ref().map(OverrideEntry::to_value);
    let created_at = entry_value
        .as_ref()
        .and_then(|value| value.get("created_at"))
        .cloned()
        .unwrap_or(Value::Null);
    json!({
        "name": skill.name,
        "description": skill.description,
        "source_scope": skill.source_scope,
        "provenance": provenance.as_str(),
        "enabled": enabled,
        "editable": is_editable,
        "deletable": is_editable,
        "location": skill.location,
        "base_dir": skill.base_dir,
        "visibility": visibility_value(skill),
        "trust": entry.as_ref().and_then(|entry| entry.trust.as_deref()).map(Value::from).unwrap_or(Value::Null),
        "created_at": created_at,
        "created_by": entry.as_ref().and_then(|entry| entry.created_by.as_deref()).map(Value::from).unwrap_or(Value::Null),
        "notes": entry.as_ref().and_then(|entry| entry.notes.as_deref()).map(Value::from).unwrap_or(Value::Null),
        "param_overrides": entry.as_ref().map(|entry| Value::Object(entry.param_overrides.clone())).unwrap_or_else(|| json!({})),
    })
}

fn queen_store(state: &GroupState, queen_id: &str) -> SkillOverrideStore {
    let path = state
        .home()
        .queen_dir(queen_id)
        .join("skills_overrides.json");
    SkillOverrideStore::load(&path, &format!("queen:{queen_id}"))
}

/// `_queen_scope`: the queen directory must already exist.
fn queen_dir_exists(state: &GroupState, queen_id: &str) -> bool {
    state.home().queen_dir(queen_id).is_dir()
}

async fn list_queen_skills(
    State(state): State<GroupState>,
    AxumPath(queen_id): AxumPath<String>,
) -> Response {
    if !validate_queen_id(&queen_id) {
        return bad_request("Invalid queen_id");
    }
    if !queen_dir_exists(&state, &queen_id) {
        return not_found(format!("queen '{queen_id}' not found"));
    }
    let store = queen_store(&state, &queen_id);
    let mut skills: Vec<Value> = discover(&state, Some(&queen_id), false)
        .iter()
        .map(|skill| serialize_skill(skill, Some(&store)))
        .collect();
    skills.sort_by(|left, right| {
        left.get("name")
            .and_then(Value::as_str)
            .cmp(&right.get("name").and_then(Value::as_str))
    });
    ok(json!({
        "queen_id": queen_id,
        "all_defaults_disabled": store.all_defaults_disabled,
        "skills": skills,
    }))
}

/// `_owner_for`: which queen/colony a `queen_ui`/`colony_ui` skill belongs to.
fn owner_for(skill: &ParsedSkill) -> Option<Value> {
    let parts: Vec<String> = Path::new(&skill.base_dir)
        .components()
        .map(|component| component.as_os_str().to_string_lossy().into_owned())
        .collect();
    if skill.source_scope == "queen_ui"
        && let Some(index) = parts.iter().position(|part| part == "queens")
        && let Some(id) = parts.get(index + 1)
    {
        return Some(json!({ "type": "queen", "id": id, "name": id }));
    }
    if skill.source_scope == "colony_ui"
        && let Some(index) = parts.iter().position(|part| part == "colonies")
        && let Some(id) = parts.get(index + 1)
    {
        return Some(json!({ "type": "colony", "id": id, "name": id }));
    }
    None
}

fn colony_queen_ids(state: &GroupState) -> Vec<(String, Option<String>)> {
    colony_ids(state)
        .into_iter()
        .map(|colony_id| {
            let metadata = hive_colony::load_colony_metadata(state.home(), &colony_id);
            let queen_id = metadata
                .get("queen_name")
                .and_then(Value::as_str)
                .filter(|text| !text.is_empty())
                .map(str::to_string);
            (colony_id, queen_id)
        })
        .collect()
}

async fn list_all(State(state): State<GroupState>) -> Response {
    let queens = queen_ids(&state);
    let colonies = colony_queen_ids(&state);
    let queen_stores: Vec<(String, SkillOverrideStore)> = queens
        .iter()
        .map(|queen_id| (queen_id.clone(), queen_store(&state, queen_id)))
        .collect();

    let mut discovered = discover(&state, None, true);
    discovered.sort_by(|left, right| left.name.cmp(&right.name));

    let mut rows: Vec<Value> = Vec::new();
    for skill in &discovered {
        let mut visible_queens: Vec<String> = Vec::new();
        for (queen_id, store) in &queen_stores {
            if effective_enabled(skill, Some(store)) {
                visible_queens.push(queen_id.clone());
            }
        }
        let mut visible_colonies: Vec<String> = Vec::new();
        for (colony_id, queen_id) in &colonies {
            let store = queen_id
                .as_ref()
                .and_then(|queen_id| queen_stores.iter().find(|(id, _)| id == queen_id))
                .map(|(_, store)| store);
            if effective_enabled(skill, store) {
                visible_colonies.push(colony_id.clone());
            }
        }

        let owner = owner_for(skill);
        let provenance_store = owner
            .as_ref()
            .filter(|owner| owner.get("type").and_then(Value::as_str) == Some("queen"))
            .and_then(|owner| owner.get("id").and_then(Value::as_str))
            .and_then(|id| queen_stores.iter().find(|(queen_id, _)| queen_id == id))
            .map(|(_, store)| store);
        let (provenance, _entry) = resolve_provenance(skill, provenance_store);
        let is_editable = editable(provenance);

        rows.push(json!({
            "name": skill.name,
            "description": skill.description,
            "source_scope": skill.source_scope,
            "provenance": provenance.as_str(),
            "owner": owner.unwrap_or(Value::Null),
            "visible_to": {
                "queens": visible_queens,
                "colonies": visible_colonies,
            },
            "enabled_by_default": true,
            "editable": is_editable,
            "deletable": is_editable,
            "location": skill.location,
            "visibility": visibility_value(skill),
        }));
    }

    let queens_json: Vec<Value> = queens
        .iter()
        .map(|queen_id| json!({ "id": queen_id, "name": queen_id }))
        .collect();
    let colonies_json: Vec<Value> = colonies
        .iter()
        .map(|(colony_id, queen_id)| {
            json!({
                "name": colony_id,
                "queen_id": queen_id.clone().map(Value::String).unwrap_or(Value::Null),
            })
        })
        .collect();

    ok(json!({
        "skills": rows,
        "queens": queens_json,
        "colonies": colonies_json,
    }))
}

async fn list_scopes(State(state): State<GroupState>) -> Response {
    let queens: Vec<Value> = queen_ids(&state)
        .iter()
        .map(|queen_id| json!({ "id": queen_id, "name": queen_id }))
        .collect();
    let colonies: Vec<Value> = colony_queen_ids(&state)
        .iter()
        .map(|(colony_id, queen_id)| {
            json!({
                "name": colony_id,
                "queen_id": queen_id.clone().map(Value::String).unwrap_or(Value::Null),
            })
        })
        .collect();
    ok(json!({ "queens": queens, "colonies": colonies }))
}

async fn detail(
    State(state): State<GroupState>,
    AxumPath(skill_name): AxumPath<String>,
) -> Response {
    let name = match validate_skill_name(&skill_name) {
        Ok(name) => name,
        Err(message) => return bad_request(message),
    };
    for skill in discover(&state, None, true) {
        if skill.name != name {
            continue;
        }
        // Re-read the body so the freshest content is returned.
        let body = match fs::read_to_string(&skill.location) {
            Ok(body) => body,
            Err(error) => {
                return internal_with(format!("failed to read {}: {error}", skill.location));
            }
        };
        return ok(json!({
            "name": skill.name,
            "description": skill.description,
            "source_scope": skill.source_scope,
            "location": skill.location,
            "base_dir": skill.base_dir,
            "body": body,
            "visibility": visibility_value(&skill),
        }));
    }
    not_found(format!("skill '{name}' not found"))
}

async fn get_queen_body(
    State(state): State<GroupState>,
    AxumPath((queen_id, skill_name)): AxumPath<(String, String)>,
) -> Response {
    if !validate_queen_id(&queen_id) {
        return bad_request("Invalid queen_id");
    }
    if !queen_dir_exists(&state, &queen_id) {
        return not_found(format!("queen '{queen_id}' not found"));
    }
    let name = match validate_skill_name(&skill_name) {
        Ok(name) => name,
        Err(message) => return bad_request(message),
    };
    let store = queen_store(&state, &queen_id);
    for skill in discover(&state, Some(&queen_id), false) {
        if skill.name != name {
            continue;
        }
        let (provenance, _entry) = resolve_provenance(&skill, Some(&store));
        return ok(json!({
            "name": skill.name,
            "description": skill.description,
            "source_scope": skill.source_scope,
            "location": skill.location,
            "base_dir": skill.base_dir,
            "body": skill.body,
            "visibility": visibility_value(&skill),
            "editable": editable(provenance),
        }));
    }
    not_found(format!("skill '{name}' not found"))
}
