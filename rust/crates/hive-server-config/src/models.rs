//! Models-page routes: slots, endpoints, and the overview.
//!
//! Trace: SRV-05. Upstream: `framework/server/routes_models.py`.
//! Reference: `go_hive/go-hive/internal/server/routes_models.go`.
//! Contract: `contracts/openapi.json` (`/api/models*`).
//!
//! Endpoint model listing/probing goes through the injectable
//! [`EndpointTransport`](hive_llm::endpoints::EndpointTransport); with no
//! transport wired, probes report `false` and listing returns the upstream
//! "Can't reach ..." failure (502), never a fabricated list (R-021).

use std::collections::BTreeMap;

use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::Response;
use hive_llm::LlmError;
use hive_llm::catalog::ModelEntry;
use hive_llm::endpoints::{Endpoint, MAGPIE, MAGPIE_API_BASE, valid_name};
use serde_json::{Map, Value, json};

use crate::config::subscriptions;
use crate::py;
use crate::responses::{bad_request, internal, json as json_response, not_found, parse_json};
use crate::state::GroupState;

const ROLE_SLOTS: &[&str] = &["llm", "worker_llm", "vision_fallback"];
const QUEEN_PREFIX: &str = "queen:";

#[allow(clippy::result_large_err)] // `Response` is the route error type; no extra failure-path allocation.
fn catalogue_map() -> Result<Vec<(String, Vec<ModelEntry>)>, Response> {
    hive_llm::catalog::get_models_catalogue().map_err(|_| internal())
}

fn catalogue_has_provider(catalogue: &[(String, Vec<ModelEntry>)], provider: &Value) -> bool {
    let Some(provider) = provider.as_str() else {
        return false;
    };
    catalogue.iter().any(|(name, _)| name == provider)
}

#[allow(clippy::result_large_err)] // `Response` is the route error type; no extra failure-path allocation.
fn find_model_info(provider: &str, model: &str) -> Result<Option<ModelEntry>, Response> {
    hive_llm::catalog::find_model(provider, model).map_err(|_| internal())
}

fn value_or_null(value: Option<&Value>) -> Value {
    value.cloned().unwrap_or(Value::Null)
}

/// `body[key] or ""`, preserving the value's Python `str()` form.
fn body_truthy_string(body: &Map<String, Value>, key: &str) -> Value {
    match body.get(key) {
        Some(value) if py::truthy(value) => value.clone(),
        _ => Value::String(String::new()),
    }
}

/// `section_model`: `provider/model`, stripping OpenRouter's redundant prefix.
fn section_full_model(section: &Map<String, Value>) -> String {
    let provider = py::str_or_empty(section.get("provider"));
    let mut model = py::trimmed_str(section.get("model"));
    if provider.eq_ignore_ascii_case("openrouter")
        && model.to_lowercase().starts_with("openrouter/")
    {
        model = model["openrouter/".len()..].to_string();
    }
    format!("{provider}/{model}")
}

fn section_api_base(section: &Map<String, Value>) -> Option<String> {
    if let Some(base) = section.get("api_base").and_then(Value::as_str)
        && !base.trim().is_empty()
    {
        return Some(base.trim().to_string());
    }
    if section
        .get("provider")
        .and_then(Value::as_str)
        .is_some_and(|provider| provider.eq_ignore_ascii_case("openrouter"))
    {
        return Some(hive_conf::OPENROUTER_API_BASE.to_string());
    }
    None
}

fn section_api_key(state: &GroupState, section: &Map<String, Value>) -> Option<String> {
    if let Some(endpoint) = section.get("endpoint").and_then(Value::as_str)
        && !endpoint.is_empty()
        && let Some(key) = state.endpoint_stored_key(endpoint)
    {
        return Some(key);
    }
    if let Some(key) = section.get("api_key").and_then(Value::as_str)
        && !key.is_empty()
    {
        return Some(key.to_string());
    }
    if let Some(env_var) = section.get("api_key_env_var").and_then(Value::as_str)
        && !env_var.is_empty()
        && let Some(value) = state.env().get(env_var)
        && !value.is_empty()
    {
        return Some(value);
    }
    section
        .get("provider")
        .and_then(Value::as_str)
        .filter(|provider| !provider.is_empty())
        .and_then(|provider| state.resolve_api_key(provider))
        .filter(|key| !key.is_empty())
}

fn model_summary(
    section: Option<&Value>,
    rows: &[crate::config::SubscriptionRow],
    catalogue: &[(String, Vec<ModelEntry>)],
) -> Option<Value> {
    let Some(Value::Object(section)) = section else {
        return None;
    };
    if !section.get("model").is_some_and(py::truthy) {
        return None;
    }
    let subscription = rows
        .iter()
        .find(|row| section.get(&row.flag).is_some_and(py::truthy))
        .map(|row| Value::String(row.id.clone()))
        .unwrap_or(Value::Null);
    let provider = value_or_null(section.get("provider"));
    let source = if section.get("endpoint").is_some_and(py::truthy) {
        "endpoint"
    } else if !subscription.is_null() {
        "subscription"
    } else if section.get("api_base").is_some_and(py::truthy)
        && !catalogue_has_provider(catalogue, &provider)
    {
        "custom"
    } else {
        "catalog"
    };
    Some(json!({
        "source": source,
        "provider": provider,
        "model": value_or_null(section.get("model")),
        "endpoint": value_or_null(section.get("endpoint")),
        "subscription": subscription,
        "api_base": value_or_null(section.get("api_base")),
        "max_context_tokens": value_or_null(section.get("max_context_tokens")),
        "has_extra_body": section.get("extra_body").is_some_and(py::truthy),
    }))
}

fn model_slot_problem(state: &GroupState, slot: &str) -> Option<(String, StatusCode)> {
    if ROLE_SLOTS.contains(&slot) {
        return None;
    }
    if let Some(queen_id) = slot.strip_prefix(QUEEN_PREFIX) {
        if state.runtime().queen_exists(queen_id) {
            return None;
        }
        return Some((
            format!("There's no queen {}", py::py_repr_str(queen_id)),
            StatusCode::NOT_FOUND,
        ));
    }
    Some((
        format!(
            "There's no slot {}: it is one of {}, or queen:<id>",
            py::py_repr_str(slot),
            ROLE_SLOTS.join(", ")
        ),
        StatusCode::BAD_REQUEST,
    ))
}

fn model_section_of(config: &Map<String, Value>, slot: &str) -> Option<Map<String, Value>> {
    if let Some(queen_id) = slot.strip_prefix(QUEEN_PREFIX) {
        return config
            .get("queen_llm")?
            .as_object()?
            .get(queen_id)?
            .as_object()
            .cloned();
    }
    config.get(slot)?.as_object().cloned()
}

fn slots_using(config: &Map<String, Value>, name: &str) -> Vec<(String, Map<String, Value>)> {
    let mut found = Vec::new();
    for role in ROLE_SLOTS {
        if let Some(section) = config.get(*role).and_then(Value::as_object)
            && py::str_or_empty(section.get("endpoint")) == name
        {
            found.push(((*role).to_string(), section.clone()));
        }
    }
    if let Some(queens) = config.get("queen_llm").and_then(Value::as_object) {
        for (queen_id, value) in queens {
            if let Some(section) = value.as_object()
                && py::str_or_empty(section.get("endpoint")) == name
            {
                found.push((format!("{QUEEN_PREFIX}{queen_id}"), section.clone()));
            }
        }
    }
    found
}

/// Parity: `handle_overview`.
pub async fn overview(State(state): State<GroupState>) -> Response {
    let config = state.config();
    let catalogue = match catalogue_map() {
        Ok(catalogue) => catalogue,
        Err(response) => return response,
    };
    let rows = match subscriptions() {
        Ok(rows) => rows,
        Err(response) => return response,
    };
    let endpoints = state.endpoints(&config);
    let client = state.endpoint_client(&config);
    // INFALLIBLE: the probe never panics; a missing transport is a clean
    // `false` (upstream's failed probe).
    let endpoint_rows: Vec<(Endpoint, bool, bool)> = endpoints
        .iter()
        .map(|endpoint| {
            let running = client.probe(&endpoint.name);
            let has_key = state.endpoint_stored_key(&endpoint.name).is_some();
            (endpoint.clone(), running, has_key)
        })
        .collect();
    let detected: std::collections::BTreeSet<String> =
        state.detected_subscriptions().into_iter().collect();

    let mut slots = Map::new();
    for role in ROLE_SLOTS {
        let summary = model_summary(config.get(*role), &rows, &catalogue);
        slots.insert((*role).to_string(), summary.unwrap_or(Value::Null));
    }

    let judge = config.get("judge").and_then(Value::as_object);
    let judge_value = json!({
        "configured": judge
            .and_then(|section| section.get("api_base"))
            .is_some_and(py::truthy)
            && judge
                .and_then(|section| section.get("api_key"))
                .is_some_and(py::truthy),
        "model": judge.map_or(Value::Null, |section| value_or_null(section.get("model"))),
        "api_base": judge.map_or(Value::Null, |section| value_or_null(section.get("api_base"))),
    });

    let mut queens = Vec::new();
    if let Some(sections) = config.get("queen_llm").and_then(Value::as_object) {
        for (queen_id, section) in sections {
            let Some(summary) = model_summary(Some(section), &rows, &catalogue) else {
                continue;
            };
            let name = state
                .runtime()
                .queen_name(queen_id)
                .unwrap_or_else(|| queen_id.clone());
            let mut entry = Map::new();
            entry.insert("id".into(), Value::String(queen_id.clone()));
            entry.insert("name".into(), Value::String(name));
            if let Value::Object(summary) = summary {
                for (key, value) in summary {
                    entry.insert(key, value);
                }
            }
            queens.push(Value::Object(entry));
        }
    }

    let mut providers = Vec::new();
    for (provider_id, models) in &catalogue {
        let model_rows: Vec<Value> = models
            .iter()
            .map(|model| {
                let label = if model.label.is_empty() {
                    model.id.clone()
                } else {
                    model.label.clone()
                };
                json!({
                    "id": model.id,
                    "label": label,
                    "recommended": model.recommended,
                    "max_context_tokens": model.max_context_tokens,
                    "supports_vision": model.supports_vision.unwrap_or(true),
                })
            })
            .collect();
        let connected = state
            .resolve_api_key(provider_id)
            .is_some_and(|key| !key.is_empty());
        providers.push(json!({
            "id": provider_id,
            "connected": connected,
            "models": model_rows,
        }));
    }

    let endpoint_values: Vec<Value> = endpoint_rows
        .iter()
        .map(|(endpoint, running, has_key)| {
            json!({
                "name": endpoint.name,
                "api_base": endpoint.api_base,
                "builtin": endpoint.builtin,
                "has_key": has_key,
                "running": running,
            })
        })
        .collect();

    let llm_section = config.get("llm").and_then(Value::as_object);
    let subscription_rows: Vec<Value> = rows
        .iter()
        .map(|row| {
            json!({
                "id": row.id,
                "name": row.name,
                "description": row.description,
                "model": row.default_model,
                "detected": detected.contains(&row.id),
                "active": llm_section
                    .and_then(|section| section.get(&row.flag))
                    .is_some_and(py::truthy),
                "own_risk": true,
            })
        })
        .collect();

    json_response(
        StatusCode::OK,
        json!({
            "slots": slots,
            "judge": judge_value,
            "queens": queens,
            "providers": providers,
            "endpoints": endpoint_values,
            "subscriptions": subscription_rows,
        }),
    )
}

/// Parity: `handle_put_slot`.
pub async fn put_slot(
    State(state): State<GroupState>,
    Path(slot): Path<String>,
    body: Bytes,
) -> Response {
    if let Some((message, status)) = model_slot_problem(&state, &slot) {
        return crate::responses::error(status, message);
    }
    let Some(value) = parse_json(&body) else {
        return bad_request("The body isn't JSON");
    };
    let Value::Object(body) = value else {
        return bad_request("The body must be a JSON object");
    };
    let model = {
        let selected = body_truthy_string(&body, "model");
        py::trimmed_str(Some(&selected))
    };
    if model.is_empty() {
        return bad_request("'model' is required");
    }

    let source = body
        .get("source")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let config = state.config();
    let section = match source {
        "catalog" => {
            let provider = {
                let selected = body_truthy_string(&body, "provider");
                py::str_or_empty(Some(&selected)).trim().to_string()
            };
            let info = match find_model_info(&provider, &model) {
                Ok(Some(info)) => info,
                Ok(None) => {
                    let label = if provider.is_empty() {
                        "?"
                    } else {
                        provider.as_str()
                    };
                    return bad_request(format!(
                        "{model} isn't one of {label}'s models in the catalog"
                    ));
                }
                Err(response) => return response,
            };
            let Some(api_key) = state
                .resolve_api_key(&provider)
                .filter(|key| !key.is_empty())
            else {
                return bad_request(format!(
                    "There's no API key for {provider}: add one on the Models page"
                ));
            };
            let api_base = provider
                .eq_ignore_ascii_case("openrouter")
                .then(|| hive_conf::OPENROUTER_API_BASE.to_string());
            let check = crate::config::validate_provider_key(
                &state,
                &provider,
                &api_key,
                api_base.as_deref(),
                Some(&model),
            )
            .await;
            if check.valid == Some(false) {
                return bad_request(format!("{provider} refused the key: {}", check.message));
            }
            let mut section = Map::new();
            section.insert("provider".into(), Value::String(provider.clone()));
            section.insert("model".into(), Value::String(model.clone()));
            section.insert("max_tokens".into(), Value::from(info.max_tokens));
            section.insert(
                "max_context_tokens".into(),
                Value::from(info.max_context_tokens),
            );
            if let Some(env_var) = crate::state::provider_env_var(&provider) {
                section.insert("api_key_env_var".into(), Value::String(env_var.to_string()));
            }
            if let Some(api_base) = api_base {
                section.insert("api_base".into(), Value::String(api_base));
            }
            section
        }
        "endpoint" => {
            let name = {
                let selected = body_truthy_string(&body, "endpoint");
                py::py_str(&selected)
            };
            let endpoints = state.endpoints(&config);
            let Some(endpoint) = endpoints.get(&name) else {
                return bad_request(format!("There's no endpoint {}", py::py_repr_str(&name)));
            };
            let client = state.endpoint_client(&config);
            let models = match client.list_models(&name, false) {
                Ok(models) => models,
                Err(LlmError::Endpoint(message)) => return bad_request(message),
                Err(_) => return internal(),
            };
            let Some(found) = models.iter().find(|entry| entry.id == model) else {
                return bad_request(format!("{name} has no model {}", py::py_repr_str(&model)));
            };
            let mut section = Map::new();
            section.insert("provider".into(), Value::String("openai".into()));
            section.insert("endpoint".into(), Value::String(name));
            section.insert("model".into(), Value::String(model.clone()));
            section.insert("api_base".into(), Value::String(endpoint.api_base.clone()));
            if let Some(context) = found.max_context_tokens
                && context != 0
            {
                section.insert("max_context_tokens".into(), Value::from(context));
            }
            section
        }
        _ => {
            return bad_request(
                "'source' must be \"catalog\" or \"endpoint\" (a subscription is switched with PUT /api/config/llm)",
            );
        }
    };

    let mut section = section;
    if let Some(previous) = model_section_of(&config, &slot)
        && previous.get("extra_body").is_some_and(py::truthy)
        && py::str_or_empty(previous.get("provider")) == py::str_or_empty(section.get("provider"))
        && py::str_or_empty(previous.get("endpoint")) == py::str_or_empty(section.get("endpoint"))
        && let Some(extra) = previous.get("extra_body")
    {
        section.insert("extra_body".into(), extra.clone());
    }
    let catalogue = match catalogue_map() {
        Ok(catalogue) => catalogue,
        Err(response) => return response,
    };
    write_slot(&state, &slot, Some(section), &catalogue).await
}

/// Parity: `handle_delete_slot`.
pub async fn delete_slot(State(state): State<GroupState>, Path(slot): Path<String>) -> Response {
    if let Some((message, status)) = model_slot_problem(&state, &slot) {
        return crate::responses::error(status, message);
    }
    if slot == "llm" {
        return bad_request("The main model can be changed, not removed");
    }
    let catalogue = match catalogue_map() {
        Ok(catalogue) => catalogue,
        Err(response) => return response,
    };
    write_slot(&state, &slot, None, &catalogue).await
}

/// Parity: `_write_slot`.
async fn write_slot(
    state: &GroupState,
    slot: &str,
    section: Option<Map<String, Value>>,
    catalogue: &[(String, Vec<ModelEntry>)],
) -> Response {
    let is_queen = slot.starts_with(QUEEN_PREFIX);
    let write = state.mutate_config(|config| {
        if is_queen {
            let queen_id = &slot[QUEEN_PREFIX.len()..];
            let mut sections = match config.get("queen_llm") {
                Some(Value::Object(sections)) => sections.clone(),
                _ => Map::new(),
            };
            match &section {
                Some(section) => {
                    sections.insert(queen_id.to_string(), Value::Object(section.clone()));
                }
                None => {
                    sections.remove(queen_id);
                }
            }
            if sections.is_empty() {
                config.remove("queen_llm");
            } else {
                config.insert("queen_llm".into(), Value::Object(sections));
            }
            return Ok(());
        }
        match &section {
            Some(section) => {
                config.insert(slot.to_string(), Value::Object(section.clone()));
            }
            None => {
                config.remove(slot);
            }
        }
        Ok(())
    });
    if let Err(response) = write {
        return *response;
    }

    let switched = if is_queen {
        let queen_id = &slot[QUEEN_PREFIX.len()..];
        state
            .runtime()
            .apply_queen_model(queen_id, section.as_ref())
    } else if slot == "llm" && section.is_some() {
        swap_main_model(state, section.as_ref().unwrap_or(&Map::new()))
    } else {
        0
    };

    let rows = subscriptions().unwrap_or_default();
    let summary = section.as_ref().map_or(Value::Null, |section| {
        model_summary(Some(&Value::Object(section.clone())), &rows, catalogue)
            .unwrap_or(Value::Null)
    });

    json_response(
        StatusCode::OK,
        json!({"slot": slot, "summary": summary, "sessions_switched": switched}),
    )
}

/// Parity: `_swap_main_model` over the runtime hook.
fn swap_main_model(state: &GroupState, section: &Map<String, Value>) -> usize {
    let full_model = section_full_model(section);
    let api_key = section_api_key(state, section);
    let api_base = section_api_base(section);
    let extra_body = section.get("extra_body");
    state.runtime().hot_swap_sessions(
        &full_model,
        api_key.as_deref(),
        api_base.as_deref(),
        extra_body,
    )
}

/// Parity: `handle_endpoint_models`.
pub async fn endpoint_models(
    State(state): State<GroupState>,
    Path(name): Path<String>,
    Query(query): Query<BTreeMap<String, String>>,
) -> Response {
    let config = state.config();
    let endpoints = state.endpoints(&config);
    if endpoints.get(&name).is_none() {
        return not_found(format!("There's no endpoint {}", py::py_repr_str(&name)));
    }
    let client = state.endpoint_client(&config);
    let fresh = query.get("fresh").is_some_and(|value| value == "1");
    match client.list_models(&name, fresh) {
        Ok(models) => {
            let rows: Vec<Value> = models.iter().map(|model| model.to_json()).collect();
            json_response(StatusCode::OK, json!({"models": rows}))
        }
        Err(LlmError::Endpoint(message)) => {
            crate::responses::error(StatusCode::BAD_GATEWAY, message)
        }
        Err(_) => internal(),
    }
}

/// Parity: `handle_put_endpoint`.
pub async fn put_endpoint(
    State(state): State<GroupState>,
    Path(name): Path<String>,
    body: Bytes,
) -> Response {
    if !valid_name(&name) {
        return bad_request("An endpoint's name is lowercase letters, digits, '_' and '-'");
    }
    let Some(value) = parse_json(&body) else {
        return bad_request("The body isn't JSON");
    };
    let Value::Object(body) = value else {
        return bad_request("The body must be a JSON object");
    };

    let config = state.config();
    let endpoints = state.endpoints(&config);
    let existing = endpoints.get(&name);
    let api_base = if body.get("api_base").is_some_and(py::truthy) {
        body.get("api_base")
            .map(py::py_str)
            .unwrap_or_default()
            .trim()
            .to_string()
    } else {
        existing
            .map(|endpoint| endpoint.api_base.clone())
            .unwrap_or_default()
    };
    let api_base = api_base.trim_end_matches('/').to_string();
    if !(api_base.starts_with("http://") || api_base.starts_with("https://")) {
        return bad_request("'api_base' must be an http:// or https:// address");
    }

    if let Some(key) = body.get("api_key")
        && let Err(response) = store_endpoint_key(&state, &name, key)
    {
        return *response;
    }

    let mut moved_main = false;
    let write = state.mutate_config(|config| {
        let mut entries = match config.get("model_endpoints") {
            Some(Value::Object(entries)) => entries.clone(),
            _ => Map::new(),
        };
        if name == MAGPIE && api_base == MAGPIE_API_BASE {
            entries.remove(&name);
        } else {
            let mut entry = Map::new();
            entry.insert("api_base".into(), Value::String(api_base.clone()));
            entries.insert(name.clone(), Value::Object(entry));
        }
        if entries.is_empty() {
            config.remove("model_endpoints");
        } else {
            config.insert("model_endpoints".into(), Value::Object(entries));
        }
        for (slot, mut section) in slots_using(config, &name) {
            if py::str_or_empty(section.get("api_base")).trim() != api_base.as_str()
                && slot == "llm"
            {
                moved_main = true;
            }
            section.insert("api_base".into(), Value::String(api_base.clone()));
            if let Some(queen_id) = slot.strip_prefix(QUEEN_PREFIX) {
                let mut sections = match config.get("queen_llm") {
                    Some(Value::Object(sections)) => sections.clone(),
                    _ => Map::new(),
                };
                sections.insert(queen_id.to_string(), Value::Object(section));
                config.insert("queen_llm".into(), Value::Object(sections));
            } else {
                config.insert(slot, Value::Object(section));
            }
        }
        Ok(())
    });
    if let Err(response) = write {
        return *response;
    }
    state.endpoint_client(&state.config()).forget(&name);

    if moved_main && let Some(Value::Object(section)) = state.config().get("llm") {
        swap_main_model(&state, section);
    }

    json_response(
        StatusCode::OK,
        json!({
            "name": name,
            "api_base": api_base,
            "builtin": name == MAGPIE,
            "has_key": state.endpoint_stored_key(&name).is_some(),
        }),
    )
}

/// Parity: `_store_key`. A failure is a 503 with the upstream reason.
fn store_endpoint_key(state: &GroupState, name: &str, key: &Value) -> Result<(), Box<Response>> {
    let Some(store) = state.credentials() else {
        return Err(Box::new(crate::responses::service_unavailable(
            "The credential store isn't available, so the key can't be kept",
        )));
    };
    let credential_id = hive_llm::endpoints::credential_id(name);
    let result = match key.as_str().map(str::trim).filter(|text| !text.is_empty()) {
        Some(text) => {
            let mut credential = hive_credentials::CredentialObject::new(credential_id.clone());
            credential.set_key("api_key", text.to_string(), None, None);
            store.save_credential(&credential)
        }
        None => store.delete_credential(&credential_id).map(|_| ()),
    };
    match result {
        Ok(()) => Ok(()),
        Err(hive_credentials::CredentialError::ReadOnly(_)) => {
            Err(Box::new(crate::responses::service_unavailable(
                "The credential store is read-only here (is HIVE_CREDENTIAL_KEY set?), so the key can't be kept",
            )))
        }
        Err(_) => Err(Box::new(internal())),
    }
}

/// Parity: `handle_delete_endpoint`.
pub async fn delete_endpoint(
    State(state): State<GroupState>,
    Path(name): Path<String>,
) -> Response {
    let config = state.config();
    let endpoints = state.endpoints(&config);
    if endpoints.get(&name).is_none() {
        return not_found(format!("There's no endpoint {}", py::py_repr_str(&name)));
    }
    let users: Vec<String> = slots_using(&config, &name)
        .into_iter()
        .map(|(slot, _)| slot)
        .collect();
    if !users.is_empty() {
        return crate::responses::error(
            StatusCode::CONFLICT,
            format!(
                "{name} serves {}: pick another model there first",
                users.join(", ")
            ),
        );
    }
    let write = state.mutate_config(|config| {
        if let Some(Value::Object(mut entries)) = config.get("model_endpoints").cloned() {
            entries.remove(&name);
            if entries.is_empty() {
                config.remove("model_endpoints");
            } else {
                config.insert("model_endpoints".into(), Value::Object(entries));
            }
        }
        Ok(())
    });
    if let Err(response) = write {
        return *response;
    }
    let _ = store_endpoint_key(&state, &name, &Value::Null);
    state.endpoint_client(&state.config()).forget(&name);
    json_response(StatusCode::OK, json!({"deleted": name}))
}
