//! Credential CRUD and credential-spec routes.
//!
//! Trace: SRV-05. Upstream: `framework/server/routes_credentials.py`.
//! Reference: `go_hive/go-hive/internal/server/routes_credentials*.go`.
//! Contract: `contracts/openapi.json` (`/api/credentials*`).
//!
//! **Secrets never leave.** List/get/spec responses expose credential ids,
//! types and key *names*; values are only read internally to answer
//! availability questions. Errors are static or upstream-shaped and never
//! include a key value (R-018).

use std::collections::BTreeMap;
use std::time::{SystemTime, UNIX_EPOCH};

use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::Response;
use hive_credentials::catalog::NamedSpec;
use hive_credentials::key_storage::{EnvVars, KeyStorage};
use hive_credentials::local::LocalCredentialRegistry;
use hive_credentials::storage::{CompositeStorage, EncryptedFileStorage, EnvSource, EnvVarStorage};
use hive_credentials::{CredentialError, CredentialObject, CredentialStore};
use serde_json::{Map, Value, json};

use crate::config::validate_provider_key;
use crate::py;
use crate::responses::{bad_request, internal, json as json_response, not_found, parse_json};
use crate::state::{ADEN_CREDENTIAL_ID, GroupState, PROVIDER_ENV_VARS};

fn credential_metadata(credential: &CredentialObject) -> Value {
    let key_names: Vec<Value> = credential
        .keys
        .names()
        .map(|name| Value::String(name.clone()))
        .collect();
    json!({
        "credential_id": credential.id,
        "credential_type": credential.credential_type.as_str(),
        "key_names": key_names,
        "created_at": hive_credentials::models::format_py_datetime(&credential.created_at),
        "updated_at": hive_credentials::models::format_py_datetime(&credential.updated_at),
    })
}

fn store_or_error(state: &GroupState) -> Result<&std::sync::Arc<CredentialStore>, Box<Response>> {
    state.credentials().ok_or_else(|| Box::new(internal()))
}

/// Parity: `handle_list_credentials`.
pub async fn list_credentials(State(state): State<GroupState>) -> Response {
    let store = match store_or_error(&state) {
        Ok(store) => store,
        Err(response) => return *response,
    };
    let ids = match store.list_credentials() {
        Ok(ids) => ids,
        Err(_) => return internal(),
    };
    let mut credentials = Vec::new();
    let mut unreadable = Vec::new();
    for id in ids {
        match store.get_credential(&id, false) {
            Ok(Some(credential)) => credentials.push(credential_metadata(&credential)),
            Ok(None) => {}
            Err(CredentialError::Decryption(_)) => unreadable.push(Value::String(id)),
            Err(_) => return internal(),
        }
    }
    json_response(
        StatusCode::OK,
        json!({"credentials": credentials, "unreadable_credentials": unreadable}),
    )
}

/// Parity: `handle_get_credential`.
pub async fn get_credential(
    State(state): State<GroupState>,
    Path(credential_id): Path<String>,
) -> Response {
    let store = match store_or_error(&state) {
        Ok(store) => store,
        Err(response) => return *response,
    };
    match store.get_credential(&credential_id, false) {
        Ok(Some(credential)) => json_response(StatusCode::OK, credential_metadata(&credential)),
        Ok(None) => not_found(format!("Credential '{credential_id}' not found")),
        Err(CredentialError::Decryption(_)) => crate::responses::json(
            StatusCode::CONFLICT,
            json!({
                "error": format!("Credential '{credential_id}' could not be decrypted"),
                "credential_id": credential_id,
                "recoverable": true,
            }),
        ),
        Err(_) => internal(),
    }
}

/// The provider an OAuth-bound credential belongs to (never a secret).
fn provider_for_credential(state: &GroupState, credential_id: &str) -> Option<String> {
    let specs = state.credential_specs()?;
    specs.iter().find_map(|named| {
        if named.spec.id_for(&named.name) == credential_id {
            let provider = named
                .spec
                .aden_provider_name
                .as_deref()
                .map(str::trim)
                .filter(|name| !name.is_empty());
            provider.map(str::to_string)
        } else {
            None
        }
    })
}

fn publish(state: &GroupState, connected: bool, credential_id: &str) {
    let provider = provider_for_credential(state, credential_id);
    state
        .runtime()
        .publish_credential_event(connected, credential_id, provider.as_deref());
}

/// Parity: `handle_save_credential`.
pub async fn save_credential(State(state): State<GroupState>, body: Bytes) -> Response {
    // Upstream's bare `await request.json()` lets malformed JSON reach the
    // error middleware as 500.
    let Some(value) = parse_json(&body) else {
        return internal();
    };
    let Value::Object(body) = value else {
        return internal();
    };
    let credential_id = body
        .get("credential_id")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let Some(Value::Object(keys)) = body.get("keys") else {
        return bad_request("credential_id and keys are required");
    };
    if credential_id.is_empty() || keys.is_empty() {
        return bad_request("credential_id and keys are required");
    }

    if credential_id == ADEN_CREDENTIAL_ID {
        let api_key = keys
            .get("api_key")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim()
            .to_string();
        if api_key.is_empty() {
            return bad_request("api_key is required");
        }
        if state.save_aden_key(&api_key).is_err() {
            return internal();
        }
        publish(&state, true, ADEN_CREDENTIAL_ID);
        return json_response(StatusCode::CREATED, json!({"saved": ADEN_CREDENTIAL_ID}));
    }

    let store = match store_or_error(&state) {
        Ok(store) => store,
        Err(response) => return *response,
    };
    let mut credential = CredentialObject::new(credential_id);
    for (name, value) in keys {
        credential.set_key(name.clone(), py::py_str(value), None, None);
    }
    match store.save_credential(&credential) {
        Ok(()) => {}
        Err(CredentialError::ReadOnly(_)) => {
            return service_unavailable_with_detail(
                "credentials_store_locked",
                "Credential store is read-only (HIVE_CREDENTIAL_KEY missing). Restart hive serve to trigger the self-heal recovery.",
            );
        }
        Err(_) => return internal(),
    }
    publish(&state, true, credential_id);
    json_response(StatusCode::CREATED, json!({"saved": credential_id}))
}

fn service_unavailable_with_detail(error: &str, detail: &str) -> Response {
    crate::responses::json(
        StatusCode::SERVICE_UNAVAILABLE,
        json!({"error": error, "detail": detail}),
    )
}

/// Parity: `handle_delete_credential`.
pub async fn delete_credential(
    State(state): State<GroupState>,
    Path(credential_id): Path<String>,
) -> Response {
    if credential_id == ADEN_CREDENTIAL_ID {
        if !state.delete_aden_key() {
            return not_found(format!("Credential '{ADEN_CREDENTIAL_ID}' not found"));
        }
        publish(&state, false, ADEN_CREDENTIAL_ID);
        return json_response(StatusCode::OK, json!({"deleted": true}));
    }

    let store = match store_or_error(&state) {
        Ok(store) => store,
        Err(response) => return *response,
    };
    let deleted_from_store = match store.delete_credential(&credential_id) {
        Ok(deleted) => deleted,
        Err(_) => return internal(),
    };
    let deleted_from_env = PROVIDER_ENV_VARS
        .iter()
        .find(|(provider, _)| *provider == credential_id.to_lowercase())
        .is_some_and(|(_, env_var)| state.env().remove(env_var));
    if !deleted_from_store && !deleted_from_env {
        return not_found(format!("Credential '{credential_id}' not found"));
    }
    publish(&state, false, &credential_id);
    json_response(StatusCode::OK, json!({"deleted": true}))
}

// ---------------------------------------------------------------------------
// GET /api/credentials/specs
// ---------------------------------------------------------------------------

fn spec_store(state: &GroupState, specs: &[NamedSpec]) -> CredentialStore {
    let mut mapping = BTreeMap::new();
    for named in specs {
        mapping.insert(named.spec.id_for(&named.name), named.spec.env_var.clone());
    }
    let env_storage: Box<dyn hive_credentials::storage::CredentialStorage> =
        Box::new(EnvVarStorage::with_source(
            mapping,
            None,
            std::sync::Arc::clone(state.env()) as std::sync::Arc<dyn EnvSource>,
        ));
    if state.credential_key().is_some()
        && let Ok(encrypted) =
            EncryptedFileStorage::new(Some(state.home().credentials_dir()), state.credential_key())
    {
        let encrypted: Box<dyn hive_credentials::storage::CredentialStorage> = Box::new(encrypted);
        return CredentialStore::new(
            Some(Box::new(CompositeStorage::new(
                env_storage,
                vec![encrypted],
            ))),
            Vec::new(),
            300,
            true,
        );
    }
    CredentialStore::new(Some(env_storage), Vec::new(), 300, true)
}

fn accounts_value(accounts: &Value, provider_key: &str) -> Value {
    match accounts {
        Value::Object(map) => match map.get(provider_key) {
            Some(Value::Array(items)) => Value::Array(items.clone()),
            _ => Value::Array(Vec::new()),
        },
        _ => Value::Array(Vec::new()),
    }
}

/// Parity: `handle_list_specs`.
pub async fn list_specs(State(state): State<GroupState>) -> Response {
    let Some(specs) = state.credential_specs() else {
        // `aden_tools.CREDENTIAL_SPECS` is not imported: upstream's catch-all
        // answers 500 "Internal server error while listing credential specs".
        return internal();
    };
    let has_aden_key = state.aden_key_present();
    let accounts = state.accounts_by_provider();
    let store = spec_store(&state, specs);

    let mut rows = Vec::with_capacity(specs.len() + 1);
    let mut any_aden = false;
    for named in specs.iter() {
        let credential_id = named.spec.id_for(&named.name);
        if named.spec.aden_supported {
            any_aden = true;
        }
        let provider_key = named
            .spec
            .aden_provider_name
            .as_deref()
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .map_or_else(|| credential_id.clone(), str::to_string);
        let provider_accounts = accounts_value(&accounts, &provider_key);
        let account_count = provider_accounts.as_array().map_or(0, Vec::len);
        let mut available = account_count > 0;
        if !named.spec.aden_supported || named.spec.direct_api_key_supported {
            match store.is_available(&credential_id) {
                Ok(present) => available = available || present,
                Err(CredentialError::Decryption(_)) => {}
                Err(_) => return internal(),
            }
        }
        let tools: Vec<Value> = named
            .spec
            .tools
            .iter()
            .map(|tool| Value::String(tool.clone()))
            .collect();
        rows.push(json!({
            "credential_name": named.name,
            "credential_id": credential_id,
            "env_var": named.spec.env_var,
            "description": named.spec.description,
            "help_url": named.spec.help_url,
            "api_key_instructions": named.spec.api_key_instructions,
            "tools": tools,
            "aden_supported": named.spec.aden_supported,
            "direct_api_key_supported": named.spec.direct_api_key_supported,
            "credential_key": named.spec.credential_key,
            "credential_group": named.spec.credential_group.clone().unwrap_or_default(),
            "available": available,
            "accounts": provider_accounts,
        }));
    }

    if any_aden {
        let synthetic = json!({
            "credential_name": "Aden Platform",
            "credential_id": ADEN_CREDENTIAL_ID,
            "env_var": "ADEN_API_KEY",
            "description": "API key from the Developers tab in Settings",
            "help_url": "https://hive.adenhq.com/",
            "api_key_instructions": "1. Go to hive.adenhq.com\n2. Open Settings > Developers\n3. Copy your API key",
            "tools": [],
            "aden_supported": true,
            "direct_api_key_supported": true,
            "credential_key": "api_key",
            "credential_group": "",
            "available": has_aden_key,
        });
        rows.insert(0, synthetic);
    }

    json_response(
        StatusCode::OK,
        json!({
            "specs": rows,
            "has_aden_key": has_aden_key,
            "accounts_by_provider": accounts,
        }),
    )
}

fn now_millis() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| i64::try_from(duration.as_millis()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

/// Parity: `handle_oauth_status`.
pub async fn oauth_status(State(state): State<GroupState>) -> Response {
    json_response(
        StatusCode::OK,
        json!({
            "accounts_by_provider": state.accounts_by_provider(),
            "has_aden_key": state.aden_key_present(),
            "fetched_at": now_millis(),
        }),
    )
}

/// Parity: `handle_resync_credentials`.
pub async fn resync(State(state): State<GroupState>) -> Response {
    if !state.aden_key_present() {
        return json_response(
            StatusCode::BAD_REQUEST,
            json!({"error": "Aden API key not configured", "accounts_by_provider": {}}),
        );
    }
    // The Aden token sync lives in the unported `aden_tools` runtime; upstream
    // answers 500 when the resync raises.
    crate::responses::error(
        StatusCode::INTERNAL_SERVER_ERROR,
        "Internal server error during resync",
    )
}

/// Parity: `handle_validate_key`.
pub async fn validate_key(State(state): State<GroupState>, body: Bytes) -> Response {
    let Some(value) = parse_json(&body) else {
        return bad_request("Invalid JSON body");
    };
    let Value::Object(body) = value else {
        return bad_request("Invalid JSON body");
    };
    let provider_id = body
        .get("provider_id")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_string();
    let api_key = body
        .get("api_key")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_string();
    if provider_id.is_empty() || api_key.is_empty() {
        return bad_request("provider_id and api_key are required");
    }
    let result = validate_provider_key(&state, &provider_id, &api_key, None, None).await;
    json_response(StatusCode::OK, result.to_json())
}

/// Parity: `handle_check_agent`.
pub async fn check_agent(State(_state): State<GroupState>, body: Bytes) -> Response {
    let Some(value) = parse_json(&body) else {
        return internal();
    };
    let Value::Object(body) = value else {
        return internal();
    };
    if !body.get("agent_path").is_some_and(py::truthy) {
        return bad_request("agent_path is required");
    }
    // `load_agent_nodes`/`validate_agent_credentials` need the agent runtime;
    // upstream's catch-all answers 500 without leaking the exception.
    crate::responses::error(
        StatusCode::INTERNAL_SERVER_ERROR,
        "Internal server error while checking credentials",
    )
}

/// Build the local-account registry over `<home>/credentials`.
///
/// The Fernet key is the one [`GroupState`] resolved at startup (process env >
/// `<home>/secrets/credential_key`). A fresh `HIVE_HOME` has neither: generate
/// and persist one before the encrypted store resolves its key, matching the
/// upstream server startup bootstrap, so a later `hive-cred` process under the
/// same home can decrypt what this request stored.
fn local_registry(state: &GroupState) -> Result<LocalCredentialRegistry, CredentialError> {
    let key_store = KeyStorage::new(state.home().clone());
    let mut env = EnvVars::default();
    let key = match state.credential_key() {
        Some(key) => key.to_string(),
        None => match key_store.load_credential_key(&mut env) {
            Some(key) => key,
            None => key_store.generate_and_save_credential_key(&mut env)?.0,
        },
    };
    let storage =
        EncryptedFileStorage::new(Some(state.home().credentials_dir()), Some(key.as_str()))?;
    Ok(LocalCredentialRegistry::new(storage))
}

/// `str(body.get("account", "") or "default").strip() or "default"`.
fn local_account_alias(value: Option<&Value>) -> String {
    let alias = match value {
        Some(value) if py::truthy(value) => py::py_str(value).trim().to_string(),
        _ => String::new(),
    };
    if alias.is_empty() {
        "default".to_string()
    } else {
        alias
    }
}

/// `{str(k): str(v) for k, v in keys.items() if str(v).strip()}` in request
/// order. Keys are stored under their real names so multi-field credentials
/// survive.
fn normalize_local_keys(keys: &Map<String, Value>) -> Vec<(String, String)> {
    keys.iter()
        .filter_map(|(name, value)| {
            let text = py::py_str(value);
            (!text.trim().is_empty()).then_some((name.clone(), text))
        })
        .collect()
}

/// `_PRIMARY_KEY_HINTS`, in upstream order.
const PRIMARY_KEY_HINTS: [&str; 7] = [
    "api_key",
    "token",
    "access_token",
    "password",
    "secret",
    "value",
    "key",
];

/// Split normalized fields into the primary secret and the extra fields.
///
/// The first hint name present supplies `api_key`; otherwise the first
/// submitted field does (request order is preserved). Every field except
/// `api_key` is also stored under its real name, matching
/// `_save_local_credential`'s `extra` dict.
fn split_local_keys(keys: &[(String, String)]) -> (String, Vec<(String, String)>) {
    let primary_name = PRIMARY_KEY_HINTS
        .iter()
        .find(|hint| keys.iter().any(|(name, _)| name.as_str() == **hint))
        .map(|hint| (**hint).to_string())
        .or_else(|| keys.first().map(|(name, _)| name.clone()))
        .unwrap_or_default();
    let primary = keys
        .iter()
        .find(|(name, _)| name.as_str() == primary_name.as_str())
        .map(|(_, value)| value.clone())
        .unwrap_or_default();
    let extra = keys
        .iter()
        .filter(|(name, _)| name.as_str() != "api_key")
        .cloned()
        .collect();
    (primary, extra)
}

/// Parity: `handle_save_local_credential`.
pub async fn save_local(State(state): State<GroupState>, body: Bytes) -> Response {
    let Some(value) = parse_json(&body) else {
        return bad_request("Invalid JSON body");
    };
    let Value::Object(body) = value else {
        return bad_request("Invalid JSON body");
    };

    let credential_id = py::trimmed_str(body.get("credential_id"));
    let account = local_account_alias(body.get("account"));

    if credential_id.is_empty() || credential_id.contains([' ', '/', '\\']) {
        return bad_request("a valid credential_id is required");
    }
    if account.contains([' ', '/', '\\']) {
        return bad_request("account alias must not contain spaces or slashes");
    }
    let keys = match body.get("keys") {
        Some(Value::Object(keys)) if !keys.is_empty() => keys,
        _ => return bad_request("non-empty keys are required"),
    };
    let normalized = normalize_local_keys(keys);
    if normalized.is_empty() {
        return bad_request("no non-empty values provided");
    }
    let (primary, extra) = split_local_keys(&normalized);

    // HEALTH_CHECKERS live in the unported aden_tools runtime, so upstream's
    // `credential_id in HEALTH_CHECKERS` is False and no check runs.
    let run_health_check = false;
    let registry = match local_registry(&state) {
        Ok(registry) => registry,
        Err(error) => {
            return crate::responses::error(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("Failed to store credential: {error}"),
            );
        }
    };
    let info =
        match registry.save_account(&credential_id, &account, &primary, run_health_check, &extra) {
            Ok(info) => info,
            Err(error) => {
                return crate::responses::error(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    format!("Failed to store credential: {error}"),
                );
            }
        };

    publish(&state, true, &credential_id);
    json_response(
        StatusCode::CREATED,
        json!({
            "saved": format!("{credential_id}/{account}"),
            "status": info.status,
            "identity": info.identity.to_dict(),
            "valid": Value::Null,
            "message": Value::Null,
        }),
    )
}

/// Parity: `handle_delete_local_credential`.
pub async fn delete_local(
    State(state): State<GroupState>,
    Path((credential_id, alias)): Path<(String, String)>,
) -> Response {
    let registry = match local_registry(&state) {
        Ok(registry) => registry,
        Err(error) => {
            return crate::responses::error(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("Failed to delete credential: {error}"),
            );
        }
    };
    match registry.delete_account(&credential_id, &alias) {
        Ok(true) => {
            publish(&state, false, &credential_id);
            json_response(StatusCode::OK, json!({"deleted": true}))
        }
        Ok(false) => not_found(format!("Local account '{credential_id}/{alias}' not found")),
        Err(error) => crate::responses::error(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("Failed to delete credential: {error}"),
        ),
    }
}

/// Parity: `handle_credential_form`.
pub async fn credential_form(
    State(_state): State<GroupState>,
    Path(session_id): Path<String>,
    _body: Bytes,
) -> Response {
    // The secure form resumes a parked queen loop; no session manager is wired
    // into this route group.
    crate::responses::error(
        StatusCode::SERVICE_UNAVAILABLE,
        format!("session runtime not configured (session '{session_id}')"),
    )
}
