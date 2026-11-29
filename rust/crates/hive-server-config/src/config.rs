//! LLM, feature-flag, memory, rate-limit, slot and provider-library routes.
//!
//! Trace: SRV-05. Upstream: `framework/server/routes_config.py`.
//! Reference: `go_hive/go-hive/internal/server/routes_config.go`,
//! `config_features.go`, `config_memory.go`, `llm_config.go`. Contracts:
//! `contracts/openapi.json` (`/api/config/*`), `contracts/config-keys.json`.
//!
//! The handlers keep the upstream status codes, JSON field names/defaults and
//! the `{"error": ...}` envelope. Capabilities the Rust port does not own
//! (live sessions, queen profiles, provider health checks) enter through
//! [`RuntimeHooks`](crate::state::RuntimeHooks); when absent they degrade to
//! the upstream "nothing to apply"/`valid: null` answer, never a fabricated
//! success (R-021).

use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::Response;
use hive_llm::key_check::{
    KeyCheckRequest, KeyCheckResponse, KeyCheckTransport, KeyCheckTransportError, ValidateResult,
};
use hive_ratelimit::limits::{LimitPolicy, Overrides, Window};
use serde_json::{Map, Value, json};

use crate::py;
use crate::responses::{bad_request, internal, json as json_response, parse_json};
use crate::state::{GroupState, PROVIDER_ENV_VARS, provider_env_var};

/// One subscription preset, mirroring `_SUBSCRIPTION_DEFINITIONS`.
///
/// Parity: `framework/server/routes_config.py::_SUBSCRIPTION_DEFINITIONS`.
const SUBSCRIPTION_DEFINITIONS: &[(&str, &str, &str, &str)] = &[
    (
        "claude_code",
        "Claude Code Subscription",
        "Use your Claude Max/Pro plan",
        "use_claude_code_subscription",
    ),
    (
        "zai_code",
        "ZAI Code Subscription",
        "Use your ZAI Code plan",
        "use_zai_code_subscription",
    ),
    (
        "codex",
        "OpenAI Codex Subscription",
        "Use your Codex/ChatGPT Plus plan",
        "use_codex_subscription",
    ),
    (
        "minimax_code",
        "MiniMax Coding Key",
        "Use your MiniMax coding key",
        "use_minimax_code_subscription",
    ),
    (
        "kimi_code",
        "Kimi Code Subscription",
        "Use your Kimi Code plan",
        "use_kimi_code_subscription",
    ),
    (
        "hive_llm",
        "Hive LLM",
        "Use your Hive API key",
        "use_hive_llm_subscription",
    ),
    (
        "antigravity",
        "Antigravity Subscription",
        "Use your Google/Gemini plan",
        "use_antigravity_subscription",
    ),
];

/// Global feature-flag keys the features endpoint may write.
pub const FEATURE_KEYS: &[&str] = &[
    "adaptive_tool_budget",
    "email_senders",
    "memory_timeline",
    "stall_check",
];

/// Provider-slot roles the editor may write.
pub const ROLE_SECTIONS: &[&str] = &["llm", "worker_llm", "vision_fallback", "judge"];

/// Prompt-library sort keys.
const PROMPT_SORT_KEYS: &[&str] = &["date", "name", "popular"];

/// Request field → (`configuration.json` section, key in it), in Settings order.
const MEMORY_SETTINGS: &[(&str, &str, &str)] = &[
    ("recall_mode", "memory_recall", "mode"),
    ("reflection_model", "memory_reflection", "model"),
];

/// One resolved subscription row.
#[derive(Clone, Debug)]
pub struct SubscriptionRow {
    pub id: String,
    pub name: String,
    pub description: String,
    pub provider: String,
    pub flag: String,
    pub default_model: String,
    pub api_base: Option<String>,
}

impl SubscriptionRow {
    /// The `/api/config/llm` row shape (`api_base` omitted when absent).
    pub fn to_json(&self) -> Value {
        let mut map = Map::new();
        map.insert("id".into(), Value::String(self.id.clone()));
        map.insert("name".into(), Value::String(self.name.clone()));
        map.insert(
            "description".into(),
            Value::String(self.description.clone()),
        );
        map.insert("provider".into(), Value::String(self.provider.clone()));
        map.insert("flag".into(), Value::String(self.flag.clone()));
        map.insert(
            "default_model".into(),
            Value::String(self.default_model.clone()),
        );
        if let Some(api_base) = &self.api_base {
            map.insert("api_base".into(), Value::String(api_base.clone()));
        }
        Value::Object(map)
    }
}

/// The subscription flag for an id.
pub fn subscription_flag(id: &str) -> Option<&'static str> {
    SUBSCRIPTION_DEFINITIONS
        .iter()
        .find(|(sub_id, ..)| *sub_id == id)
        .map(|(_, _, _, flag)| *flag)
}

/// Every subscription, resolved through the shared model catalogue.
///
/// Parity: `framework/server/routes_config.py::_build_subscriptions`.
#[allow(clippy::result_large_err)] // `Response` is the route error type; no extra failure-path allocation.
pub fn subscriptions() -> Result<Vec<SubscriptionRow>, Response> {
    let mut rows = Vec::with_capacity(SUBSCRIPTION_DEFINITIONS.len());
    for (id, name, description, flag) in SUBSCRIPTION_DEFINITIONS {
        let preset = hive_llm::catalog::get_preset(id).map_err(|_| internal())?;
        let Some(preset) = preset else {
            // Upstream raises RuntimeError at import time when a preset is
            // missing; the route then cannot answer.
            return Err(internal());
        };
        rows.push(SubscriptionRow {
            id: (*id).to_string(),
            name: (*name).to_string(),
            description: (*description).to_string(),
            provider: preset.provider.clone(),
            flag: (*flag).to_string(),
            default_model: preset.model.clone().unwrap_or_default(),
            api_base: preset.api_base.clone().filter(|base| !base.is_empty()),
        });
    }
    Ok(rows)
}

fn subscriptions_value(rows: &[SubscriptionRow]) -> Value {
    Value::Array(rows.iter().map(SubscriptionRow::to_json).collect())
}

/// The `llm` section (an empty object when absent or non-object).
fn llm_section(config: &Map<String, Value>) -> Map<String, Value> {
    py::section_object(config, "llm")
}

/// `find_model` with the upstream error mapping.
#[allow(clippy::result_large_err)] // `Response` is the route error type; no extra failure-path allocation.
fn find_model_info(
    provider: &str,
    model: &str,
) -> Result<Option<hive_llm::catalog::ModelEntry>, Response> {
    hive_llm::catalog::find_model(provider, model).map_err(|_| internal())
}

/// A key-check transport with no network: every known provider check fails,
/// which upstream reports as `valid: null` ("Validation error: ...").
struct UnavailableKeyCheck;

impl KeyCheckTransport for UnavailableKeyCheck {
    fn send(&self, _request: &KeyCheckRequest) -> Result<KeyCheckResponse, KeyCheckTransportError> {
        Err(KeyCheckTransportError(
            "key validation transport not configured".to_string(),
        ))
    }
}

/// Validate a key through the runtime hook, else the pure check with no
/// transport (unknown providers still answer `valid: true` — upstream's
/// "No health check for X").
pub async fn validate_provider_key(
    state: &GroupState,
    provider: &str,
    api_key: &str,
    api_base: Option<&str>,
    model: Option<&str>,
) -> ValidateResult {
    if let Some(result) = state
        .runtime()
        .validate_key(provider, api_key, api_base, model)
        .await
    {
        return result;
    }
    match hive_llm::key_check::check_key(
        &UnavailableKeyCheck,
        &provider.to_lowercase(),
        api_key,
        api_base,
        model,
    ) {
        Ok(result) => result.into(),
        Err(error) => ValidateResult {
            valid: None,
            message: format!("Validation error: {error}"),
            model: None,
        },
    }
}

fn validation_message(result: &ValidateResult) -> String {
    result.message.clone()
}

fn hot_swap(
    state: &GroupState,
    full_model: &str,
    api_key: Option<&str>,
    api_base: Option<&str>,
    extra_body: Option<&Value>,
) -> usize {
    state
        .runtime()
        .hot_swap_sessions(full_model, api_key, api_base, extra_body)
}

fn value_or_null(value: Option<&Value>) -> Value {
    value.cloned().unwrap_or(Value::Null)
}

/// POST/PUT bodies: a malformed body is `400 Invalid JSON body`, a valid
/// non-object follows the upstream `body.get` failure (500).
#[allow(clippy::result_large_err)] // `Response` is the route error type; no extra failure-path allocation.
fn decode_object(bytes: &[u8]) -> Result<Map<String, Value>, Response> {
    match parse_json(bytes) {
        None => Err(bad_request("Invalid JSON body")),
        Some(Value::Object(map)) => Ok(map),
        Some(_) => Err(internal()),
    }
}

// ---------------------------------------------------------------------------
// GET /api/config/models
// ---------------------------------------------------------------------------

/// Parity: `handle_get_models`.
pub async fn get_models(State(_state): State<GroupState>) -> Response {
    let catalogue = match hive_llm::catalog::get_models_catalogue() {
        Ok(catalogue) => catalogue,
        Err(_) => return internal(),
    };
    let mut models = Map::new();
    for (provider, entries) in catalogue {
        models.insert(
            provider,
            Value::Array(entries.iter().map(|entry| entry.to_json()).collect()),
        );
    }
    json_response(StatusCode::OK, json!({"models": models}))
}

// ---------------------------------------------------------------------------
// GET/PUT /api/config/llm
// ---------------------------------------------------------------------------

/// Parity: `handle_get_llm_config`.
pub async fn get_llm(State(state): State<GroupState>) -> Response {
    let config = state.config();
    // Python does `config.get("llm", {})` then `.get`, so a present non-object
    // raises AttributeError and becomes the generic 500.
    if config.get("llm").is_some_and(|value| !value.is_object()) {
        return internal();
    }
    let llm = llm_section(&config);
    // `llm.get("provider", "")`: missing keys read as the empty string.
    let provider = llm
        .get("provider")
        .cloned()
        .unwrap_or_else(|| Value::String(String::new()));
    let model = llm
        .get("model")
        .cloned()
        .unwrap_or_else(|| Value::String(String::new()));
    if !provider.is_null() && !provider.is_string() {
        // `_resolve_api_key` calls `provider.lower()` upstream.
        return internal();
    }

    let mut has_key = state.configured_api_key_present(&config);
    if !has_key {
        let provider_name = provider.as_str().unwrap_or_default();
        has_key = state.resolve_api_key(provider_name).is_some();
    }

    let mut connected = Vec::new();
    for (pid, _) in PROVIDER_ENV_VARS {
        if *pid == "google" || *pid == "together_ai" {
            continue;
        }
        if state.resolve_api_key(pid).is_some() {
            connected.push(Value::String((*pid).to_string()));
        }
    }

    let rows = match subscriptions() {
        Ok(rows) => rows,
        Err(response) => return response,
    };

    let active_subscription = rows
        .iter()
        .find(|row| llm.get(&row.flag).is_some_and(py::truthy))
        .map(|row| Value::String(row.id.clone()))
        .unwrap_or(Value::Null);

    let detected: Vec<Value> = state
        .detected_subscriptions()
        .into_iter()
        .map(Value::String)
        .collect();

    json_response(
        StatusCode::OK,
        json!({
            "provider": provider,
            "model": model,
            "has_api_key": has_key,
            "max_tokens": value_or_null(llm.get("max_tokens")),
            "max_context_tokens": value_or_null(llm.get("max_context_tokens")),
            "connected_providers": connected,
            "active_subscription": active_subscription,
            "detected_subscriptions": detected,
            "subscriptions": subscriptions_value(&rows),
            "api_base": value_or_null(llm.get("api_base")),
            "api_key_env_var": value_or_null(llm.get("api_key_env_var")),
        }),
    )
}

/// Parity: `handle_update_llm_config`.
pub async fn update_llm(State(state): State<GroupState>, body: Bytes) -> Response {
    let body = match decode_object(&body) {
        Ok(body) => body,
        Err(response) => return response,
    };
    if body.get("custom").is_some_and(py::truthy) {
        return update_llm_custom(&state, &body).await;
    }
    if body.get("subscription").is_some_and(py::truthy) {
        return update_llm_subscription(&state, body.get("subscription")).await;
    }
    update_llm_api_key(&state, &body).await
}

fn first_truthy(values: &[Option<&Value>]) -> Value {
    for value in values {
        if let Some(value) = value
            && py::truthy(value)
        {
            return (*value).clone();
        }
    }
    values
        .last()
        .and_then(|value| *value)
        .cloned()
        .unwrap_or(Value::Null)
}

/// Custom-endpoint mode.
///
/// Parity: `handle_update_llm_config` (`body.get("custom")` branch).
async fn update_llm_custom(state: &GroupState, body: &Map<String, Value>) -> Response {
    let selected_model = first_truthy(&[body.get("model"), Some(&Value::String(String::new()))]);
    let model = py::trimmed_str(Some(&selected_model));
    if model.is_empty() {
        return bad_request("'model' is required");
    }

    let existing = llm_section(&state.config());
    let selected_provider = first_truthy(&[
        body.get("provider"),
        existing.get("provider"),
        Some(&Value::String("openai".to_string())),
    ]);
    let provider = py::py_str(&selected_provider);
    let selected_base = first_truthy(&[
        body.get("api_base"),
        existing.get("api_base"),
        Some(&Value::String(String::new())),
    ]);
    let api_base = py::trimmed_str(Some(&selected_base));
    let selected_env = first_truthy(&[
        body.get("api_key_env_var"),
        existing.get("api_key_env_var"),
        Some(&Value::String(String::new())),
    ]);
    let env_var = py::trimmed_str(Some(&selected_env));

    let mut api_key = if env_var.is_empty() {
        None
    } else {
        state.env().get(&env_var)
    };
    if api_key.is_none() {
        api_key = state.resolve_api_key(&provider);
    }

    let exchange = state.mutate_config(|config| {
        let llm = config
            .entry("llm".to_string())
            .or_insert_with(|| Value::Object(Map::new()));
        if !llm.is_object() {
            return Err(Box::new(internal()));
        }
        let llm = llm.as_object_mut().ok_or_else(|| Box::new(internal()))?;
        llm.insert("provider".into(), Value::String(provider.clone()));
        llm.insert("model".into(), Value::String(model.clone()));
        if body.get("max_tokens").is_some_and(py::truthy) {
            let value = body
                .get("max_tokens")
                .and_then(py::python_int)
                .ok_or_else(|| Box::new(internal()))?;
            llm.insert("max_tokens".into(), Value::from(value));
        }
        if body.get("max_context_tokens").is_some_and(py::truthy) {
            let value = body
                .get("max_context_tokens")
                .and_then(py::python_int)
                .ok_or_else(|| Box::new(internal()))?;
            llm.insert("max_context_tokens".into(), Value::from(value));
        }
        if !env_var.is_empty() {
            llm.insert("api_key_env_var".into(), Value::String(env_var.clone()));
        }
        if !api_base.is_empty() {
            llm.insert("api_base".into(), Value::String(api_base.clone()));
        }
        for (_, _, _, flag) in SUBSCRIPTION_DEFINITIONS {
            llm.remove(*flag);
        }
        Ok((
            value_or_null(llm.get("max_tokens")),
            value_or_null(llm.get("max_context_tokens")),
        ))
    });
    let (max_tokens, max_context) = match exchange {
        Ok(values) => values,
        Err(response) => return *response,
    };

    let full_model = format!("{provider}/{model}");
    let swapped = hot_swap(
        state,
        &full_model,
        api_key.as_deref(),
        if api_base.is_empty() {
            None
        } else {
            Some(&api_base)
        },
        None,
    );

    json_response(
        StatusCode::OK,
        json!({
            "provider": provider,
            "model": model,
            "has_api_key": api_key.is_some(),
            "max_tokens": max_tokens,
            "max_context_tokens": max_context,
            "sessions_swapped": swapped,
            "active_subscription": Value::Null,
            "api_base": if api_base.is_empty() { Value::Null } else { Value::String(api_base) },
            "api_key_env_var": if env_var.is_empty() { Value::Null } else { Value::String(env_var) },
        }),
    )
}

/// Subscription mode.
///
/// Parity: `handle_update_llm_config` (`subscription` branch).
async fn update_llm_subscription(state: &GroupState, id: Option<&Value>) -> Response {
    let rows = match subscriptions() {
        Ok(rows) => rows,
        Err(response) => return response,
    };
    let Some(id_value) = id else {
        return bad_request("Unknown subscription: None");
    };
    let Some(sub_id) = id_value.as_str() else {
        if matches!(id_value, Value::Array(_) | Value::Object(_)) {
            return internal();
        }
        return bad_request(format!("Unknown subscription: {}", py::py_str(id_value)));
    };
    let Some(sub) = rows.iter().find(|row| row.id == sub_id) else {
        return bad_request(format!("Unknown subscription: {sub_id}"));
    };

    let token = state.subscription_token(&sub.id);
    let Some(token) = token.filter(|token| !token.is_empty()) else {
        return bad_request(format!(
            "No credential found for {}. Please check your subscription or API key.",
            sub.name
        ));
    };

    let check = validate_provider_key(
        state,
        &sub.provider,
        &token,
        sub.api_base.as_deref(),
        Some(&sub.default_model),
    )
    .await;
    if check.valid == Some(false) {
        return bad_request(format!(
            "{} key validation failed: {}",
            sub.name,
            validation_message(&check)
        ));
    }

    let preset = hive_llm::catalog::get_preset(&sub.id).ok().flatten();
    let (max_tokens, max_context) = preset
        .as_ref()
        .map(|preset| (preset.max_tokens, preset.max_context_tokens))
        .unwrap_or((8192, 120_000));

    let write = state.mutate_config(|config| {
        let llm = config
            .entry("llm".to_string())
            .or_insert_with(|| Value::Object(Map::new()));
        if !llm.is_object() {
            return Err(Box::new(internal()));
        }
        let llm = llm.as_object_mut().ok_or_else(|| Box::new(internal()))?;
        llm.insert("provider".into(), Value::String(sub.provider.clone()));
        llm.insert("model".into(), Value::String(sub.default_model.clone()));
        llm.insert("max_tokens".into(), Value::from(max_tokens));
        llm.insert("max_context_tokens".into(), Value::from(max_context));
        for (_, _, _, flag) in SUBSCRIPTION_DEFINITIONS {
            llm.remove(*flag);
        }
        llm.insert(sub.flag.clone(), Value::Bool(true));
        llm.remove("api_key_env_var");
        match &sub.api_base {
            Some(api_base) => {
                llm.insert("api_base".into(), Value::String(api_base.clone()));
            }
            None => {
                llm.remove("api_base");
            }
        }
        Ok(())
    });
    if let Err(response) = write {
        return *response;
    }

    let full_model = format!("{}/{}", sub.provider, sub.default_model);
    let swapped = hot_swap(
        state,
        &full_model,
        Some(&token),
        sub.api_base.as_deref(),
        None,
    );

    json_response(
        StatusCode::OK,
        json!({
            "provider": sub.provider,
            "model": sub.default_model,
            "has_api_key": true,
            "max_tokens": max_tokens,
            "max_context_tokens": max_context,
            "sessions_swapped": swapped,
            "active_subscription": sub.id,
        }),
    )
}

/// API-key mode.
///
/// Parity: `handle_update_llm_config` (else branch).
async fn update_llm_api_key(state: &GroupState, body: &Map<String, Value>) -> Response {
    let provider_value = body.get("provider");
    let model_value = body.get("model");
    if !provider_value.is_some_and(py::truthy) || !model_value.is_some_and(py::truthy) {
        return bad_request("Both 'provider' and 'model' are required");
    }

    let (Some(provider), Some(model)) = (
        provider_value.and_then(Value::as_str),
        model_value.and_then(Value::as_str),
    ) else {
        return bad_request("Both 'provider' and 'model' are required");
    };

    let model_info = match find_model_info(provider, model) {
        Ok(Some(info)) => info,
        Ok(None) => {
            return bad_request(format!(
                "Model '{}' is not available for provider '{}'.",
                py::py_str(model_value.unwrap_or(&Value::Null)),
                py::py_str(provider_value.unwrap_or(&Value::Null))
            ));
        }
        Err(response) => return response,
    };

    let env_var = provider_env_var(provider).unwrap_or_default();
    let mut api_base = if provider.eq_ignore_ascii_case("openrouter") {
        Some(hive_conf::OPENROUTER_API_BASE.to_string())
    } else {
        None
    };
    if api_base.is_none() && provider.eq_ignore_ascii_case("hive") {
        api_base = llm_section(&state.config())
            .get("api_base")
            .and_then(Value::as_str)
            .map(str::to_string);
    }

    let api_key = state.resolve_api_key(provider);
    let Some(api_key) = api_key.filter(|key| !key.is_empty()) else {
        return bad_request(format!(
            "No API key found for {provider}. Please add one in Manage Keys."
        ));
    };

    let check =
        validate_provider_key(state, provider, &api_key, api_base.as_deref(), Some(model)).await;
    if check.valid == Some(false) {
        return bad_request(format!(
            "API key validation failed for {provider}: {}",
            validation_message(&check)
        ));
    }

    let write = state.mutate_config(|config| {
        let llm = config
            .entry("llm".to_string())
            .or_insert_with(|| Value::Object(Map::new()));
        if !llm.is_object() {
            return Err(Box::new(internal()));
        }
        let llm = llm.as_object_mut().ok_or_else(|| Box::new(internal()))?;
        llm.insert("provider".into(), Value::String(provider.to_string()));
        llm.insert("model".into(), Value::String(model.to_string()));
        llm.insert("max_tokens".into(), Value::from(model_info.max_tokens));
        llm.insert(
            "max_context_tokens".into(),
            Value::from(model_info.max_context_tokens),
        );
        if !env_var.is_empty() {
            llm.insert("api_key_env_var".into(), Value::String(env_var.to_string()));
        }
        match &api_base {
            Some(api_base) if !api_base.is_empty() => {
                llm.insert("api_base".into(), Value::String(api_base.clone()));
            }
            _ => {
                llm.remove("api_base");
            }
        }
        for (_, _, _, flag) in SUBSCRIPTION_DEFINITIONS {
            llm.remove(*flag);
        }
        Ok(())
    });
    if let Err(response) = write {
        return *response;
    }

    let full_model = format!("{provider}/{model}");
    let swapped = hot_swap(
        state,
        &full_model,
        Some(&api_key),
        api_base.as_deref(),
        None,
    );

    json_response(
        StatusCode::OK,
        json!({
            "provider": provider,
            "model": model,
            "has_api_key": true,
            "max_tokens": model_info.max_tokens,
            "max_context_tokens": model_info.max_context_tokens,
            "sessions_swapped": swapped,
            "active_subscription": Value::Null,
        }),
    )
}

// ---------------------------------------------------------------------------
// GET/PUT /api/config/sentinel
// ---------------------------------------------------------------------------

/// Parity: `handle_get_sentinel_config`.
pub async fn get_sentinel(State(state): State<GroupState>) -> Response {
    let block = match state.config().get("sentinel") {
        Some(value) if py::truthy(value) => value.clone(),
        _ => Value::Object(Map::new()),
    };
    json_response(StatusCode::OK, json!({"sentinel": block}))
}

/// Parity: `handle_update_sentinel_config`.
pub async fn update_sentinel(State(state): State<GroupState>, body: Bytes) -> Response {
    let body = match decode_object(&body) {
        Ok(body) => body,
        Err(response) => return response,
    };
    let block = body
        .get("sentinel")
        .cloned()
        .unwrap_or(Value::Object(body.clone()));
    if !block.is_object() {
        return bad_request("sentinel must be an object");
    }
    let write = state.mutate_config(|config| {
        if py::truthy(&block) {
            config.insert("sentinel".into(), block.clone());
        } else {
            config.remove("sentinel");
        }
        Ok(())
    });
    if let Err(response) = write {
        return *response;
    }
    state.runtime().refresh_sentinel_listeners();
    json_response(StatusCode::OK, json!({"sentinel": block}))
}

// ---------------------------------------------------------------------------
// GET/PUT /api/config/features
// ---------------------------------------------------------------------------

fn env_feature_flag(state: &GroupState, name: &str) -> Option<bool> {
    let raw = state.env().get(name)?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    Some(!matches!(
        trimmed.to_lowercase().as_str(),
        "0" | "false" | "no" | "off"
    ))
}

fn config_bool_flag(config: &Map<String, Value>, key: &str, fallback: bool) -> bool {
    match config.get(key) {
        Some(Value::Bool(flag)) => *flag,
        _ => fallback,
    }
}

/// Parity: `framework/config.py::get_adaptive_tool_budget_enabled`.
pub fn adaptive_tool_budget_enabled(state: &GroupState, config: &Map<String, Value>) -> bool {
    env_feature_flag(state, "HIVE_ADAPTIVE_TOOL_BUDGET")
        .unwrap_or_else(|| config_bool_flag(config, "adaptive_tool_budget", true))
}

/// Parity: `framework/config.py::get_email_senders_enabled`.
pub fn email_senders_enabled(state: &GroupState, config: &Map<String, Value>) -> bool {
    env_feature_flag(state, "HIVE_EMAIL_SENDERS")
        .unwrap_or_else(|| config_bool_flag(config, "email_senders", false))
}

/// Parity: `framework/config.py::get_memory_timeline_enabled`.
pub fn memory_timeline_enabled(state: &GroupState, config: &Map<String, Value>) -> bool {
    env_feature_flag(state, "HIVE_MEMORY_TIMELINE")
        .unwrap_or_else(|| config_bool_flag(config, "memory_timeline", false))
}

/// Parity: `framework/config.py::get_stall_check_enabled`.
pub fn stall_check_enabled(state: &GroupState, config: &Map<String, Value>) -> bool {
    env_feature_flag(state, "HIVE_STALL_CHECK")
        .unwrap_or_else(|| config_bool_flag(config, "stall_check", false))
}

fn features_block(state: &GroupState, config: &Map<String, Value>) -> Value {
    json!({
        "adaptive_tool_budget": adaptive_tool_budget_enabled(state, config),
        "email_senders": email_senders_enabled(state, config),
        "memory_timeline": memory_timeline_enabled(state, config),
        "stall_check": stall_check_enabled(state, config),
    })
}

/// Parity: `handle_get_features`.
pub async fn get_features(State(state): State<GroupState>) -> Response {
    let config = state.config();
    json_response(
        StatusCode::OK,
        json!({"features": features_block(&state, &config)}),
    )
}

/// Parity: `handle_update_features`.
pub async fn update_features(State(state): State<GroupState>, body: Bytes) -> Response {
    let body = match decode_object(&body) {
        Ok(body) => body,
        Err(response) => return response,
    };
    let block = body
        .get("features")
        .cloned()
        .unwrap_or_else(|| Value::Object(body.clone()));
    let Value::Object(features) = block else {
        return bad_request("features must be an object");
    };

    let mut updates = Map::new();
    for key in FEATURE_KEYS {
        let Some(value) = features.get(*key) else {
            continue;
        };
        let Value::Bool(flag) = value else {
            return bad_request(format!("{key} must be a boolean"));
        };
        updates.insert((*key).to_string(), Value::Bool(*flag));
    }
    if updates.is_empty() {
        return bad_request(format!(
            "No known feature keys. Supported: {}",
            FEATURE_KEYS.join(", ")
        ));
    }

    let write = state.mutate_config(|config| {
        for (key, value) in &updates {
            config.insert(key.clone(), value.clone());
        }
        Ok(())
    });
    if let Err(response) = write {
        return *response;
    }

    let mut colonies_applied = 0;
    if let Some(Value::Bool(enabled)) = updates.get("adaptive_tool_budget") {
        colonies_applied = state.runtime().apply_adaptive_tool_budget(*enabled);
    }
    if let Some(Value::Bool(enabled)) = updates.get("email_senders") {
        // Rust 2024 forbids `set_var`; the overlay keeps the server's view in
        // sync and the runtime hook republishes it to MCP children.
        state
            .env()
            .set("HIVE_EMAIL_SENDERS", if *enabled { "1" } else { "0" });
        state.runtime().sync_email_senders_env(*enabled);
    }

    json_response(
        StatusCode::OK,
        json!({"features": updates, "colonies_applied": colonies_applied}),
    )
}

// ---------------------------------------------------------------------------
// GET/PUT /api/config/memory
// ---------------------------------------------------------------------------

fn memory_settings(state: &GroupState) -> Value {
    let config = state.config();
    let recall_section = py::section_object(&config, "memory_recall");
    let env_mode = state
        .env()
        .get("HIVE_MEMORY_RECALL")
        .map(|raw| raw.trim().to_lowercase())
        .filter(|mode| hive_conf::memory::MEMORY_RECALL_MODES.contains(&mode.as_str()));
    let saved_mode = recall_section
        .get("mode")
        .and_then(Value::as_str)
        .map(str::to_string);
    let recall_mode = env_mode
        .clone()
        .or(saved_mode)
        .filter(|mode| hive_conf::memory::MEMORY_RECALL_MODES.contains(&mode.as_str()))
        .unwrap_or_else(|| hive_conf::memory::MEMORY_RECALL_MODES[0].to_string());
    let reflection_section = py::section_object(&config, "memory_reflection");
    let reflection_model = reflection_section
        .get("model")
        .and_then(Value::as_str)
        .filter(|model| hive_conf::memory::MEMORY_REFLECTION_MODELS.contains(model))
        .unwrap_or(hive_conf::memory::MEMORY_REFLECTION_MODELS[0])
        .to_string();
    json!({
        "recall_mode": recall_mode,
        "recall_modes": hive_conf::memory::MEMORY_RECALL_MODES,
        "recall_mode_env": env_mode,
        "reflection_model": reflection_model,
        "reflection_models": hive_conf::memory::MEMORY_REFLECTION_MODELS,
    })
}

/// Parity: `handle_get_memory_settings`.
pub async fn get_memory(State(state): State<GroupState>) -> Response {
    json_response(StatusCode::OK, json!({"memory": memory_settings(&state)}))
}

/// Parity: `handle_update_memory_settings`.
pub async fn update_memory(State(state): State<GroupState>, body: Bytes) -> Response {
    let value = match parse_json(&body) {
        None => return bad_request("Invalid JSON body"),
        Some(value) => value,
    };
    let Value::Object(body) = value else {
        return bad_request("memory must be an object");
    };
    let block = body
        .get("memory")
        .cloned()
        .unwrap_or(Value::Object(body.clone()));
    let Value::Object(memory) = block else {
        return bad_request("memory must be an object");
    };

    let mut updates: Vec<(&str, String, String, Value)> = Vec::new();
    for (field, section, key) in MEMORY_SETTINGS {
        if let Some(value) = memory.get(*field) {
            updates.push((
                field,
                (*section).to_string(),
                (*key).to_string(),
                value.clone(),
            ));
        }
    }
    if updates.is_empty() {
        let fields: Vec<&str> = MEMORY_SETTINGS.iter().map(|(field, ..)| *field).collect();
        return bad_request(format!(
            "No known memory settings. Supported: {}",
            fields.join(", ")
        ));
    }

    for (field, section, key, value) in &updates {
        let choices: &[&str] = match *field {
            "recall_mode" => hive_conf::memory::MEMORY_RECALL_MODES,
            _ => hive_conf::memory::MEMORY_REFLECTION_MODELS,
        };
        let valid = value.as_str().is_some_and(|text| choices.contains(&text));
        if !valid {
            return bad_request(format!("{field} must be one of: {}", choices.join(", ")));
        }
        let _ = (section, key);
    }

    let write = state.mutate_config(|config| {
        for (_, section, key, value) in &updates {
            let mut merged = match config.get(section) {
                Some(Value::Object(current)) => current.clone(),
                _ => Map::new(),
            };
            merged.insert(key.clone(), value.clone());
            config.insert(section.clone(), Value::Object(merged));
        }
        Ok(())
    });
    if let Err(response) = write {
        return *response;
    }

    json_response(StatusCode::OK, json!({"memory": memory_settings(&state)}))
}

// ---------------------------------------------------------------------------
// GET/PUT /api/config/rate-limits
// ---------------------------------------------------------------------------

fn limit_policy(state: &GroupState) -> LimitPolicy {
    let env: Arc<dyn hive_ratelimit::Env> = state.env().clone();
    let home = state.home().clone();
    LimitPolicy::with_sources(env, Arc::new(move || Overrides::from_home(&home)))
}

/// Parity: `handle_get_rate_limits`.
pub async fn get_rate_limits(State(state): State<GroupState>) -> Response {
    let limits = limit_policy(&state).all_limits();
    json_response(StatusCode::OK, json!({"limits": limits}))
}

fn window_from_name(name: &str) -> Option<Window> {
    match name {
        "hourly" => Some(Window::Hourly),
        "daily" => Some(Window::Daily),
        "weekly" => Some(Window::Weekly),
        _ => None,
    }
}

/// Parity: `handle_update_rate_limits`.
pub async fn update_rate_limits(State(state): State<GroupState>, body: Bytes) -> Response {
    let body = match decode_object(&body) {
        Ok(body) => body,
        Err(response) => return response,
    };
    let Some(Value::Object(incoming)) = body.get("limits") else {
        return bad_request("limits must be an object");
    };

    let mut cleaned = Map::new();
    let mut warnings = Vec::new();
    for (key, value) in incoming {
        let parts: Vec<&str> = key.split('.').collect();
        if parts.len() != 3 {
            continue;
        }
        let (platform, action, window_name) = (parts[0], parts[1], parts[2]);
        let Some(window) = window_from_name(window_name) else {
            continue;
        };
        let Some(entry) = hive_ratelimit::lookup(platform, action) else {
            continue;
        };
        let ceiling = entry.window_max(window);
        let Some(mut value) = py::python_int(value) else {
            continue;
        };
        if value < 1 {
            value = 1;
        }
        if let Some(ceiling) = ceiling
            && value > ceiling
        {
            warnings.push(format!(
                "{platform}.{action}.{window_name}={value} exceeds recommended max of {ceiling}. High values increase the risk of account bans."
            ));
        }
        cleaned.insert(key.clone(), Value::from(value));
    }

    let write = state.mutate_config(|config| {
        let existing = config.get("rate_limits").cloned();
        let mut merged = match existing {
            Some(Value::Object(map)) => map,
            _ => Map::new(),
        };
        for (key, value) in &cleaned {
            merged.insert(key.clone(), value.clone());
        }
        config.insert("rate_limits".into(), Value::Object(merged));
        Ok(())
    });
    if let Err(response) = write {
        return *response;
    }

    let limits = limit_policy(&state).all_limits();
    let mut response = Map::new();
    response.insert(
        "limits".into(),
        serde_json::to_value(limits).unwrap_or(Value::Array(Vec::new())),
    );
    if !warnings.is_empty() {
        response.insert(
            "warnings".into(),
            Value::Array(warnings.into_iter().map(Value::String).collect()),
        );
    }
    json_response(StatusCode::OK, Value::Object(response))
}

// ---------------------------------------------------------------------------
// GET/PUT /api/config/llm-sections
// ---------------------------------------------------------------------------

/// Parity: `handle_get_llm_sections`.
pub async fn get_llm_sections(State(state): State<GroupState>) -> Response {
    let config = state.config();
    let mut out = Map::new();
    for role in ROLE_SECTIONS {
        let value = match config.get(*role) {
            Some(value) if py::truthy(value) => value.clone(),
            _ => Value::Null,
        };
        out.insert((*role).to_string(), value);
    }
    json_response(StatusCode::OK, Value::Object(out))
}

/// Parity: `handle_put_llm_section`.
pub async fn put_llm_section(State(state): State<GroupState>, body: Bytes) -> Response {
    let body = match decode_object(&body) {
        Ok(body) => body,
        Err(response) => return response,
    };
    let role = body.get("role").map(py::py_str).unwrap_or_default();
    if !ROLE_SECTIONS.contains(&role.as_str()) {
        return bad_request("'role' must be llm | worker_llm | vision_fallback | judge");
    }
    let section = body.get("section").cloned().unwrap_or(Value::Null);
    if section.is_null() {
        if role == "llm" {
            return bad_request(
                "The llm slot cannot be cleared - the runtime always needs a main model.",
            );
        }
        if !state.config().contains_key(role.as_str()) {
            // Upstream only writes when the section exists.
            return json_response(
                StatusCode::OK,
                json!({"role": role, "section": Value::Null}),
            );
        }
        let write = state.mutate_config(|config| {
            config.remove(&role);
            Ok(())
        });
        if let Err(response) = write {
            return *response;
        }
        return json_response(
            StatusCode::OK,
            json!({"role": role, "section": Value::Null}),
        );
    }
    let Value::Object(section) = section else {
        return bad_request("'section' must be a JSON object or null");
    };
    let validate = body.get("validate").map(py::truthy).unwrap_or(true);
    write_role_section(&state, &role, &section, validate).await
}

/// Shared slot writer for the direct editor and the library apply endpoint.
///
/// Parity: `_write_role_section`.
async fn write_role_section(
    state: &GroupState,
    role: &str,
    section: &Map<String, Value>,
    validate: bool,
) -> Response {
    if py::trimmed_str(section.get("model")).is_empty() {
        return bad_request("'model' is required");
    }

    let provider = py::str_or_empty(section.get("provider"));
    let provider = if provider.is_empty() {
        "openai".to_string()
    } else {
        provider
    };
    let api_base = {
        let trimmed = py::trimmed_str(section.get("api_base"));
        (!trimmed.is_empty()).then_some(trimmed)
    };
    let mut api_key = py::str_or_empty(section.get("api_key"));
    if api_key.is_empty()
        && let Some(env_var) = section.get("api_key_env_var")
        && py::truthy(env_var)
    {
        api_key = state.env().get(&py::py_str(env_var)).unwrap_or_default();
    }

    if validate
        && !api_key.is_empty()
        && let Some(api_base) = &api_base
        && role != "judge"
    {
        let check = validate_provider_key(
            state,
            &provider,
            &api_key,
            Some(api_base),
            Some(&py::py_str(section.get("model").unwrap_or(&Value::Null))),
        )
        .await;
        if check.valid == Some(false) {
            return bad_request(format!(
                "Key check failed against {api_base}: {}",
                validation_message(&check)
            ));
        }
    }

    let write = state.mutate_config(|config| {
        config.insert(role.to_string(), Value::Object(section.clone()));
        Ok(())
    });
    if let Err(response) = write {
        return *response;
    }

    let swapped = if role == "llm" {
        let model = py::py_str(section.get("model").unwrap_or(&Value::Null));
        let full_model = format!("{provider}/{model}");
        hot_swap(
            state,
            &full_model,
            if api_key.is_empty() {
                None
            } else {
                Some(&api_key)
            },
            api_base.as_deref(),
            None,
        )
    } else {
        0
    };

    json_response(
        StatusCode::OK,
        json!({"role": role, "section": section, "sessions_swapped": swapped}),
    )
}

// ---------------------------------------------------------------------------
// GET/PUT /api/config/provider-library, POST .../apply
// ---------------------------------------------------------------------------

fn provider_library(config: &Map<String, Value>) -> Map<String, Value> {
    match config.get("provider_library") {
        Some(Value::Object(library)) => library
            .iter()
            .filter(|(_, value)| value.is_object())
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect(),
        _ => Map::new(),
    }
}

/// Parity: `handle_get_provider_library`.
pub async fn get_provider_library(State(state): State<GroupState>) -> Response {
    let library = provider_library(&state.config());
    json_response(StatusCode::OK, json!({"library": library}))
}

/// Parity: `handle_put_provider_library`.
pub async fn put_provider_library(State(state): State<GroupState>, body: Bytes) -> Response {
    let body = match decode_object(&body) {
        Ok(body) => body,
        Err(response) => return response,
    };
    let name = py::trimmed_str(body.get("name"));
    if name.is_empty() {
        return bad_request("'name' is required");
    }
    let section = body.get("section").cloned().unwrap_or(Value::Null);

    if section.is_null() {
        let write = state.mutate_config(|config| {
            let mut library = match config.get("provider_library") {
                Some(Value::Object(library)) => library.clone(),
                _ => Map::new(),
            };
            library.remove(&name);
            if library.is_empty() {
                config.remove("provider_library");
            } else {
                config.insert("provider_library".into(), Value::Object(library));
            }
            Ok(())
        });
        if let Err(response) = write {
            return *response;
        }
        return json_response(
            StatusCode::OK,
            json!({"name": name, "section": Value::Null}),
        );
    }

    let Value::Object(section) = section else {
        return bad_request("'section' must be a JSON object or null");
    };
    if py::trimmed_str(section.get("model")).is_empty() {
        return bad_request("'model' is required");
    }

    let write = state.mutate_config(|config| {
        let mut library = match config.get("provider_library") {
            Some(Value::Object(library)) => library.clone(),
            _ => Map::new(),
        };
        library.insert(name.clone(), Value::Object(section.clone()));
        config.insert("provider_library".into(), Value::Object(library));
        Ok(())
    });
    if let Err(response) = write {
        return *response;
    }
    json_response(StatusCode::OK, json!({"name": name, "section": section}))
}

/// Parity: `handle_apply_provider_library`.
pub async fn apply_provider_library(State(state): State<GroupState>, body: Bytes) -> Response {
    let body = match decode_object(&body) {
        Ok(body) => body,
        Err(response) => return response,
    };
    let role = body.get("role").map(py::py_str).unwrap_or_default();
    if !ROLE_SECTIONS.contains(&role.as_str()) {
        return bad_request("'role' must be llm | worker_llm | vision_fallback | judge");
    }
    let name = py::trimmed_str(body.get("name"));
    let library = provider_library(&state.config());
    let Some(Value::Object(section)) = library.get(&name) else {
        return crate::responses::not_found(format!("No provider library entry named '{name}'"));
    };
    let validate = body.get("validate").map(py::truthy).unwrap_or(true);
    write_role_section(&state, &role, section, validate).await
}

// ---------------------------------------------------------------------------
// Prompt-library sort helpers shared with profile.rs
// ---------------------------------------------------------------------------

/// Coerce a stored `prompt_library_sort` blob into the partial dict the page
/// consumes, or `None` when nothing valid was saved.
///
/// Parity: `_normalize_prompt_sort`.
pub(crate) fn normalize_prompt_sort(raw: Option<&Value>) -> Option<Value> {
    let Some(Value::Object(raw)) = raw else {
        return None;
    };
    let mut out = Map::new();
    for key in ["my", "community"] {
        if let Some(Value::String(value)) = raw.get(key)
            && PROMPT_SORT_KEYS.contains(&value.as_str())
        {
            out.insert(key.to_string(), Value::String(value.clone()));
        }
    }
    (!out.is_empty()).then_some(Value::Object(out))
}
