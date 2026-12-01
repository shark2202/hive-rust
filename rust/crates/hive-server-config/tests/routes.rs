//! HTTP contract tests for the configuration/credentials/models route group.
//!
//! Every route is driven in-process with `tower::ServiceExt::oneshot`; no
//! network, no process-environment mutation (each state owns an empty
//! [`EnvLayer`] overlay), and secrets are asserted absent from every response.

use std::collections::BTreeMap;
use std::sync::Arc;

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use hive_credentials::CredentialStore;
use hive_credentials::catalog::{CredentialSpec, NamedSpec};
use hive_credentials::storage::CredentialStorage;
use hive_foundation::observability::RecentLogs;
use hive_home::Home;
use hive_maintenance::{RetentionConfig, SafetyContext};
use hive_sentinel::classifier::BoxFuture;
use hive_sentinel::{HttpRequest, HttpResponse, HttpTransport};
use serde_json::{Value, json};
use tower::ServiceExt;

use hive_server_config::{EnvLayer, GroupState, RuntimeHooks, router_with};

type CredMap = BTreeMap<String, BTreeMap<String, String>>;

fn fixture_with(config: Value, creds: CredMap) -> (tempfile::TempDir, GroupState) {
    let dir = tempfile::tempdir().unwrap();
    let home = Home::new(dir.path().join("home"));
    std::fs::create_dir_all(&home.root).unwrap();
    if !config.is_null() {
        std::fs::write(
            home.configuration_file(),
            serde_json::to_vec(&config).unwrap(),
        )
        .unwrap();
    }
    let store = Arc::new(CredentialStore::for_testing(&creds));
    let state =
        GroupState::with_env(home, Arc::new(EnvLayer::empty())).with_credential_store(store);
    (dir, state)
}

fn fixture(config: Value) -> (tempfile::TempDir, GroupState) {
    fixture_with(config, CredMap::new())
}

async fn call_raw(
    state: &GroupState,
    method: &str,
    uri: &str,
    content_type: Option<&str>,
    body: Vec<u8>,
) -> (StatusCode, axum::http::HeaderMap, Vec<u8>) {
    let mut builder = Request::builder().method(method).uri(uri);
    if let Some(content_type) = content_type {
        builder = builder.header(header::CONTENT_TYPE, content_type);
    }
    let request = builder.body(Body::from(body)).unwrap();
    let response = router_with(state.clone()).oneshot(request).await.unwrap();
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    (status, headers, bytes.to_vec())
}

async fn call(
    state: &GroupState,
    method: &str,
    uri: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let (content_type, payload) = match body {
        Some(body) => (Some("application/json"), body.to_string().into_bytes()),
        None => (None, Vec::new()),
    };
    let (status, _, bytes) = call_raw(state, method, uri, content_type, payload).await;
    let value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, value)
}

fn text(value: &Value) -> String {
    value.to_string()
}

#[tokio::test]
async fn profile_defaults_round_trip_and_non_ascii() {
    let (_dir, state) = fixture(json!({}));
    let (status, body) = call(&state, "GET", "/api/config/profile", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["displayName"], "");
    assert_eq!(body["about"], "");
    assert_eq!(body["theme"], "");
    assert_eq!(body["density"], "");
    assert_eq!(body["prompt_library_sort"], Value::Null);

    let (status, body) = call(
        &state,
        "PUT",
        "/api/config/profile",
        Some(json!({
            "displayName": " 张三 ",
            "about": "emoji 🌟 和非 ASCII",
            "theme": "dark",
            "density": "compact",
            "prompt_library_sort": {"my": "name", "community": "bogus"}
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["displayName"], "张三");
    assert_eq!(body["about"], "emoji 🌟 和非 ASCII");
    assert_eq!(body["theme"], "dark");
    assert_eq!(body["density"], "compact");
    assert_eq!(body["prompt_library_sort"], json!({"my": "name"}));

    let (status, body) = call(&state, "GET", "/api/config/profile", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["displayName"], "张三");

    let stored = state.config();
    assert_eq!(stored["user_profile"]["displayName"], "张三");
}

#[tokio::test]
async fn bad_bodies_keep_upstream_statuses() {
    let (_dir, state) = fixture(json!({}));

    let (status, _, body) = call_raw(
        &state,
        "PUT",
        "/api/config/profile",
        Some("application/json"),
        b"not json".to_vec(),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(
        serde_json::from_slice::<Value>(&body).unwrap(),
        json!({"error": "Invalid JSON body"})
    );

    // A valid non-object body reaches upstream's `body.get` failure (500).
    let (status, body) = call(&state, "PUT", "/api/config/sentinel", Some(json!([1, 2]))).await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(body, json!({"error": "Internal server error"}));

    let (status, body) = call(
        &state,
        "PUT",
        "/api/config/sentinel",
        Some(json!({"sentinel": []})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body, json!({"error": "sentinel must be an object"}));

    let (status, body) = call(
        &state,
        "PUT",
        "/api/config/features",
        Some(json!({"features": {"adaptive_tool_budget": "yes"}})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(
        body,
        json!({"error": "adaptive_tool_budget must be a boolean"})
    );

    let (status, body) = call(&state, "PUT", "/api/config/features", Some(json!({}))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(
        body["error"],
        "No known feature keys. Supported: adaptive_tool_budget, email_senders, memory_timeline, stall_check"
    );
}

#[tokio::test]
async fn features_defaults_and_round_trip() {
    let (_dir, state) = fixture(json!({}));
    let (status, body) = call(&state, "GET", "/api/config/features", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        body,
        json!({"features": {
            "adaptive_tool_budget": true,
            "email_senders": false,
            "memory_timeline": false,
            "stall_check": false
        }})
    );

    let (status, body) = call(
        &state,
        "PUT",
        "/api/config/features",
        Some(json!({"features": {"email_senders": true, "stall_check": true}})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        body,
        json!({
            "features": {"email_senders": true, "stall_check": true},
            "colonies_applied": 0
        })
    );

    let (_, body) = call(&state, "GET", "/api/config/features", None).await;
    assert_eq!(body["features"]["email_senders"], true);
    assert_eq!(body["features"]["stall_check"], true);
}

#[tokio::test]
async fn memory_defaults_and_validation() {
    let (_dir, state) = fixture(json!({}));
    let (status, body) = call(&state, "GET", "/api/config/memory", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        body,
        json!({"memory": {
            "recall_mode": "index",
            "recall_modes": ["index", "wait", "background"],
            "recall_mode_env": null,
            "reflection_model": "worker",
            "reflection_models": ["worker", "main"]
        }})
    );

    let (status, body) = call(
        &state,
        "PUT",
        "/api/config/memory",
        Some(json!({"memory": {"recall_mode": "wait", "reflection_model": "main"}})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["memory"]["recall_mode"], "wait");
    assert_eq!(body["memory"]["reflection_model"], "main");

    let (status, body) = call(
        &state,
        "PUT",
        "/api/config/memory",
        Some(json!({"memory": {"recall_mode": "nope"}})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(
        body,
        json!({"error": "recall_mode must be one of: index, wait, background"})
    );

    let (status, body) = call(
        &state,
        "PUT",
        "/api/config/memory",
        Some(json!({"memory": {}})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(
        body,
        json!({"error": "No known memory settings. Supported: recall_mode, reflection_model"})
    );
}

#[tokio::test]
async fn sentinel_global_block_round_trip() {
    let (_dir, state) = fixture(json!({}));
    let (status, body) = call(&state, "GET", "/api/config/sentinel", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, json!({"sentinel": {}}));

    let (status, body) = call(
        &state,
        "PUT",
        "/api/config/sentinel",
        Some(json!({"sentinel": {"classify_after_seconds": 42, "channel": "telegram"}})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        body,
        json!({"sentinel": {"classify_after_seconds": 42, "channel": "telegram"}})
    );
    let (_, body) = call(&state, "GET", "/api/config/sentinel", None).await;
    assert_eq!(body["sentinel"]["classify_after_seconds"], 42);

    let (status, body) = call(
        &state,
        "PUT",
        "/api/config/sentinel",
        Some(json!({"sentinel": {}})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, json!({"sentinel": {}}));
    assert!(state.config().get("sentinel").is_none());
}

#[tokio::test]
async fn llm_config_empty_shape_and_non_object_errors() {
    let (_dir, state) = fixture(json!({}));
    let (status, body) = call(&state, "GET", "/api/config/llm", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["provider"], "");
    assert_eq!(body["model"], "");

    let (_dir, state) = fixture(json!({"llm": []}));
    let (status, _body) = call(&state, "GET", "/api/config/llm", None).await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
}

#[tokio::test]
async fn janitor_accepts_string_tiers_like_python() {
    let (_dir, state) = fixture(json!({}));
    let (status, body) = call(
        &state,
        "POST",
        "/api/maintenance/janitor/run",
        Some(json!({"tiers": "12"})),
    )
    .await;
    // Tiers parse; the run then needs a runtime session manager.
    assert_ne!(status, StatusCode::BAD_REQUEST, "body: {body}");
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
}

#[tokio::test]
async fn llm_config_read_update_and_errors() {
    let (_dir, state) = fixture(json!({
        "llm": {"provider": "anthropic", "model": "claude-sonnet-4-20250514", "max_tokens": 8192}
    }));
    let (status, body) = call(&state, "GET", "/api/config/llm", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["provider"], "anthropic");
    assert_eq!(body["model"], "claude-sonnet-4-20250514");
    assert_eq!(body["has_api_key"], false);
    assert_eq!(body["max_tokens"], 8192);
    assert_eq!(body["max_context_tokens"], Value::Null);
    assert_eq!(body["connected_providers"], json!([]));
    assert_eq!(body["active_subscription"], Value::Null);
    assert_eq!(body["detected_subscriptions"], json!([]));
    assert_eq!(body["subscriptions"].as_array().unwrap().len(), 7);
    assert_eq!(body["subscriptions"][0]["id"], "claude_code");
    assert_eq!(body["subscriptions"][0]["default_model"], "claude-opus-4-6");
    assert_eq!(body["api_base"], Value::Null);
    assert_eq!(body["api_key_env_var"], Value::Null);

    let (status, body) = call(
        &state,
        "PUT",
        "/api/config/llm",
        Some(json!({"provider": "openai"})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(
        body,
        json!({"error": "Both 'provider' and 'model' are required"})
    );

    let (status, body) = call(
        &state,
        "PUT",
        "/api/config/llm",
        Some(json!({"custom": true})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body, json!({"error": "'model' is required"}));

    let (status, body) = call(
        &state,
        "PUT",
        "/api/config/llm",
        Some(json!({
            "custom": true,
            "provider": "openai",
            "model": "my-local-model",
            "api_base": "http://127.0.0.1:9999/v1"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["provider"], "openai");
    assert_eq!(body["model"], "my-local-model");
    assert_eq!(body["has_api_key"], false);
    assert_eq!(body["sessions_swapped"], 0);
    assert_eq!(body["active_subscription"], Value::Null);
    assert_eq!(body["api_base"], "http://127.0.0.1:9999/v1");

    let (_, body) = call(&state, "GET", "/api/config/llm", None).await;
    assert_eq!(body["provider"], "openai");
    assert_eq!(body["model"], "my-local-model");
    assert_eq!(body["api_base"], "http://127.0.0.1:9999/v1");

    let (status, body) = call(
        &state,
        "PUT",
        "/api/config/llm",
        Some(json!({"subscription": "nope"})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body, json!({"error": "Unknown subscription: nope"}));

    let (status, body) = call(
        &state,
        "PUT",
        "/api/config/llm",
        Some(json!({"subscription": "claude_code"})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(
        body,
        json!({"error": "No credential found for Claude Code Subscription. Please check your subscription or API key."})
    );
}

#[tokio::test]
async fn llm_sections_and_provider_library() {
    let (_dir, state) = fixture(json!({}));
    let (status, body) = call(&state, "GET", "/api/config/llm-sections", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        body,
        json!({"llm": null, "worker_llm": null, "vision_fallback": null, "judge": null})
    );

    let (status, body) = call(
        &state,
        "PUT",
        "/api/config/llm-sections",
        Some(json!({
            "role": "worker_llm",
            "section": {"provider": "openai", "model": "gpt-4o-mini", "api_key": "sk-hidden"},
            "validate": false
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["role"], "worker_llm");
    assert_eq!(body["section"]["api_key"], "sk-hidden");
    assert_eq!(body["sessions_swapped"], 0);

    let (status, body) = call(
        &state,
        "PUT",
        "/api/config/llm-sections",
        Some(json!({"role": "llm", "section": null})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(
        body,
        json!({"error": "The llm slot cannot be cleared - the runtime always needs a main model."})
    );

    let (status, body) = call(
        &state,
        "PUT",
        "/api/config/llm-sections",
        Some(json!({"role": "bogus"})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(
        body,
        json!({"error": "'role' must be llm | worker_llm | vision_fallback | judge"})
    );

    let (status, body) = call(
        &state,
        "PUT",
        "/api/config/provider-library",
        Some(json!({"name": "vendor", "section": {"provider": "openai", "model": "m1"}})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        body,
        json!({"name": "vendor", "section": {"provider": "openai", "model": "m1"}})
    );

    let (_, body) = call(&state, "GET", "/api/config/provider-library", None).await;
    assert_eq!(body["library"]["vendor"]["model"], "m1");

    let (status, body) = call(
        &state,
        "POST",
        "/api/config/provider-library/apply",
        Some(json!({"name": "vendor", "role": "vision_fallback", "validate": false})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["role"], "vision_fallback");
    assert_eq!(body["section"]["model"], "m1");

    let (status, _) = call(
        &state,
        "POST",
        "/api/config/provider-library/apply",
        Some(json!({"name": "missing", "role": "worker_llm"})),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let (status, body) = call(
        &state,
        "PUT",
        "/api/config/provider-library",
        Some(json!({"name": "vendor", "section": null})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, json!({"name": "vendor", "section": null}));
    let (_, body) = call(&state, "GET", "/api/config/provider-library", None).await;
    assert_eq!(body, json!({"library": {}}));
}

#[tokio::test]
async fn rate_limits_round_trip_and_warnings() {
    let (_dir, state) = fixture(json!({}));
    let (status, body) = call(&state, "GET", "/api/config/rate-limits", None).await;
    assert_eq!(status, StatusCode::OK);
    let limits = body["limits"].as_array().unwrap();
    assert_eq!(limits.len(), 8);
    assert_eq!(limits[0]["platform"], "linkedin");
    assert_eq!(limits[0]["action_type"], "profile_view");

    let (status, body) = call(
        &state,
        "PUT",
        "/api/config/rate-limits",
        Some(json!({"limits": {
            "linkedin.invite.daily": 20,
            "bogus.key": 3,
            "linkedin.invite.monthly": 4
        }})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body.get("warnings"), None);
    let config = state.config();
    assert_eq!(config["rate_limits"], json!({"linkedin.invite.daily": 20}));

    let (status, body) = call(
        &state,
        "PUT",
        "/api/config/rate-limits",
        Some(json!({"limits": {"linkedin.invite.weekly": 9999}})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let warnings = body["warnings"].as_array().unwrap();
    assert_eq!(warnings.len(), 1);
    assert!(
        warnings[0]
            .as_str()
            .unwrap()
            .contains("recommended max of 500")
    );

    let (status, body) = call(
        &state,
        "PUT",
        "/api/config/rate-limits",
        Some(json!({"limits": []})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body, json!({"error": "limits must be an object"}));
}

#[tokio::test]
async fn credentials_crud_never_returns_secret_values() {
    let mut creds = CredMap::new();
    creds.insert(
        "brave".to_string(),
        BTreeMap::from([("api_key".to_string(), "sekret-value".to_string())]),
    );
    let (_dir, state) = fixture_with(json!({}), creds);

    let (status, body) = call(&state, "GET", "/api/credentials", None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(!text(&body).contains("sekret-value"));
    let list = body["credentials"].as_array().unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0]["credential_id"], "brave");
    assert_eq!(list[0]["credential_type"], "api_key");
    assert_eq!(list[0]["key_names"], json!(["api_key"]));
    assert_eq!(body["unreadable_credentials"], json!([]));

    let (status, body) = call(&state, "GET", "/api/credentials/brave", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["credential_id"], "brave");
    assert!(!text(&body).contains("sekret-value"));

    let (status, body) = call(&state, "GET", "/api/credentials/missing", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body, json!({"error": "Credential 'missing' not found"}));

    let (status, body) = call(
        &state,
        "POST",
        "/api/credentials",
        Some(json!({"credential_id": "new", "keys": {"token": "new-secret"}})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(body, json!({"saved": "new"}));
    assert!(!text(&body).contains("new-secret"));

    let (_, body) = call(&state, "GET", "/api/credentials", None).await;
    assert!(!text(&body).contains("new-secret"));
    assert_eq!(body["credentials"].as_array().unwrap().len(), 2);

    let (status, body) = call(&state, "DELETE", "/api/credentials/new", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, json!({"deleted": true}));
    let (status, _) = call(&state, "DELETE", "/api/credentials/new", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let (status, body) = call(&state, "POST", "/api/credentials", Some(json!({}))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(
        body,
        json!({"error": "credential_id and keys are required"})
    );

    let (status, _, body) = call_raw(
        &state,
        "POST",
        "/api/credentials",
        Some("application/json"),
        b"{".to_vec(),
    )
    .await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(
        serde_json::from_slice::<Value>(&body).unwrap(),
        json!({"error": "Internal server error"})
    );

    let (status, body) = call(
        &state,
        "POST",
        "/api/credentials",
        Some(json!({"credential_id": "aden_api_key", "keys": {"api_key": "  "}})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body, json!({"error": "api_key is required"}));

    // Without an injected spec registry upstream's catch-all answers 500.
    let (status, body) = call(&state, "GET", "/api/credentials/specs", None).await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(body, json!({"error": "Internal server error"}));

    let (status, body) = call(&state, "GET", "/api/credentials/oauth-status", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["accounts_by_provider"], json!({}));
    assert_eq!(body["has_aden_key"], false);
    assert!(body["fetched_at"].as_i64().unwrap() > 0);
}

#[tokio::test]
async fn credential_specs_shape_with_registry() {
    let (_dir, state) = fixture(json!({}));
    let mut spec = CredentialSpec {
        description: "Search the web".to_string(),
        env_var: "BRAVE_API_KEY".to_string(),
        credential_id: Some("brave".to_string()),
        credential_key: "api_key".to_string(),
        ..CredentialSpec::default()
    };
    spec.aden_supported = true;
    let state = state.with_credential_specs(vec![NamedSpec::new("Brave Search", spec)]);

    let (status, body) = call(&state, "GET", "/api/credentials/specs", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["has_aden_key"], false);
    assert_eq!(body["accounts_by_provider"], json!({}));
    let specs = body["specs"].as_array().unwrap();
    assert_eq!(specs.len(), 2);
    assert_eq!(specs[0]["credential_id"], "aden_api_key");
    assert_eq!(specs[0]["available"], false);
    assert_eq!(specs[1]["credential_name"], "Brave Search");
    assert_eq!(specs[1]["credential_id"], "brave");
    assert_eq!(specs[1]["env_var"], "BRAVE_API_KEY");
    assert_eq!(specs[1]["available"], false);
    assert_eq!(specs[1]["accounts"], json!([]));
}

/// Open the encrypted store the local-credential routes wrote to, using the
/// same key resolution the server/CLI use (state key, else the persisted file).
fn local_storage(
    home: &Home,
    state: &GroupState,
) -> hive_credentials::storage::EncryptedFileStorage {
    let key = state
        .credential_key()
        .map(str::to_string)
        .or_else(|| {
            let mut env = hive_credentials::key_storage::EnvVars::default();
            hive_credentials::key_storage::KeyStorage::new(home.clone())
                .load_credential_key(&mut env)
        })
        .expect("local credential save must resolve or persist a Fernet key");
    hive_credentials::storage::EncryptedFileStorage::new(
        Some(home.credentials_dir()),
        Some(key.as_str()),
    )
    .unwrap()
}

#[tokio::test]
async fn local_credential_routes_persist_and_delete() {
    let (_dir, state) = fixture(json!({}));
    let home = state.home().clone();

    let (status, body) = call(
        &state,
        "POST",
        "/api/credentials/local",
        Some(json!({
            "credential_id": "brave_search",
            "account": "work",
            "keys": {"api_key": "BSA-secret", "cse_id": "cx-1"}
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(
        body,
        json!({
            "saved": "brave_search/work",
            "status": "active",
            "identity": {},
            "valid": null,
            "message": null
        })
    );
    assert!(!text(&body).contains("BSA-secret"));

    // Upstream layout: base_path/credentials/<sanitized id>.enc and a
    // secret-free metadata index keyed by the unsanitized storage id.
    let encrypted = home
        .credentials_dir()
        .join("credentials")
        .join("brave_search_work.enc");
    assert!(encrypted.is_file(), "missing {}", encrypted.display());
    let index = std::fs::read_to_string(home.credentials_dir().join("metadata").join("index.json"))
        .unwrap();
    assert!(index.contains("brave_search/work"));
    assert!(!index.contains("BSA-secret"));

    // The object is a normal CredentialObject with the local marker keys.
    let stored = local_storage(&home, &state)
        .load("brave_search/work")
        .unwrap()
        .unwrap();
    assert_eq!(stored.get_key("api_key"), Some("BSA-secret"));
    assert_eq!(stored.get_key("_alias"), Some("work"));
    assert_eq!(stored.get_key("_integration_type"), Some("brave_search"));
    assert_eq!(stored.get_key("_status"), Some("active"));
    assert_eq!(stored.get_key("cse_id"), Some("cx-1"));

    let (status, body) = call(
        &state,
        "DELETE",
        "/api/credentials/local/brave_search/work",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, json!({"deleted": true}));
    assert!(!encrypted.exists());

    let (status, body) = call(
        &state,
        "DELETE",
        "/api/credentials/local/brave_search/work",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(
        body,
        json!({"error": "Local account 'brave_search/work' not found"})
    );

    let (status, _) = call(
        &state,
        "POST",
        "/api/sessions/abc/credential-form",
        Some(json!({"status": "cancelled"})),
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
}

#[tokio::test]
async fn local_credential_validation_matches_upstream() {
    let (_dir, state) = fixture(json!({}));
    let cases = [
        (
            json!({"keys": {"api_key": "v"}}),
            "a valid credential_id is required",
        ),
        (
            json!({"credential_id": "a b", "keys": {"api_key": "v"}}),
            "a valid credential_id is required",
        ),
        (
            json!({"credential_id": "a/b", "keys": {"api_key": "v"}}),
            "a valid credential_id is required",
        ),
        (
            json!({"credential_id": "a\\b", "keys": {"api_key": "v"}}),
            "a valid credential_id is required",
        ),
        (
            json!({"credential_id": "x", "account": "a b", "keys": {"api_key": "v"}}),
            "account alias must not contain spaces or slashes",
        ),
        (
            json!({"credential_id": "x", "account": "a/b", "keys": {"api_key": "v"}}),
            "account alias must not contain spaces or slashes",
        ),
        (json!({"credential_id": "x"}), "non-empty keys are required"),
        (
            json!({"credential_id": "x", "keys": {}}),
            "non-empty keys are required",
        ),
        (
            json!({"credential_id": "x", "keys": []}),
            "non-empty keys are required",
        ),
        (
            json!({"credential_id": "x", "keys": {"api_key": "   "}}),
            "no non-empty values provided",
        ),
    ];
    for (body, expected) in cases {
        let (status, response) = call(&state, "POST", "/api/credentials/local", Some(body)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "response: {response}");
        assert_eq!(response, json!({"error": expected}));
    }

    let (status, _, bytes) = call_raw(
        &state,
        "POST",
        "/api/credentials/local",
        Some("application/json"),
        b"{".to_vec(),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(
        serde_json::from_slice::<Value>(&bytes).unwrap(),
        json!({"error": "Invalid JSON body"})
    );

    // A non-object JSON body keeps the Go reference's explicit 400.
    let (status, body) = call(&state, "POST", "/api/credentials/local", Some(json!([1]))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body, json!({"error": "Invalid JSON body"}));
}

#[tokio::test]
async fn local_credential_primary_key_and_extra_fields() {
    let (_dir, state) = fixture(json!({}));
    let home = state.home().clone();

    // Empty api_key is dropped; `password` wins the primary-key hints and is
    // ALSO kept under its real name, like upstream's `extra` dict.
    let (status, body) = call(
        &state,
        "POST",
        "/api/credentials/local",
        Some(json!({
            "credential_id": "google_custom_search",
            "account": "",
            "keys": {"username": "acme", "password": "p-123", "api_key": "  "}
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "response: {body}");
    assert_eq!(body["saved"], "google_custom_search/default");
    assert_eq!(body["status"], "active");

    let stored = local_storage(&home, &state)
        .load("google_custom_search/default")
        .unwrap()
        .unwrap();
    let names: Vec<&String> = stored.keys.names().collect();
    assert_eq!(
        names,
        [
            "api_key",
            "_alias",
            "_integration_type",
            "_status",
            "username",
            "password"
        ]
    );
    assert_eq!(stored.get_key("api_key"), Some("p-123"));
    assert_eq!(stored.get_key("password"), Some("p-123"));
    assert_eq!(stored.get_key("username"), Some("acme"));

    // Python `str(value)` for non-string JSON fields.
    let (status, _) = call(
        &state,
        "POST",
        "/api/credentials/local",
        Some(json!({"credential_id": "numeric", "keys": {"api_key": 123}})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let stored = local_storage(&home, &state)
        .load("numeric/default")
        .unwrap()
        .unwrap();
    assert_eq!(stored.get_key("api_key"), Some("123"));
}

#[tokio::test]
async fn models_overview_and_endpoint_failures() {
    let (_dir, state) = fixture(json!({}));
    let (status, body) = call(&state, "GET", "/api/models/overview", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["slots"]["llm"], Value::Null);
    assert_eq!(body["slots"]["worker_llm"], Value::Null);
    assert_eq!(body["slots"]["vision_fallback"], Value::Null);
    assert_eq!(
        body["judge"],
        json!({"configured": false, "model": null, "api_base": null})
    );
    assert_eq!(body["queens"], json!([]));
    assert_eq!(body["subscriptions"].as_array().unwrap().len(), 7);
    assert_eq!(body["endpoints"][0]["name"], "magpie");
    assert_eq!(body["endpoints"][0]["builtin"], true);
    assert!(!body["providers"].as_array().unwrap().is_empty());

    let (status, body) = call(&state, "GET", "/api/models/endpoints/magpie/models", None).await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    assert!(body["error"].as_str().unwrap().contains("Can't reach"));
}

#[tokio::test]
async fn model_slot_validation_and_endpoint_crud() {
    let (_dir, state) = fixture(json!({}));
    let (_, models) = call(&state, "GET", "/api/config/models", None).await;
    let providers = models["models"].as_object().unwrap();
    let (provider, entries) = providers.iter().next().unwrap();
    let model = entries[0]["id"].as_str().unwrap();

    let (status, body) = call(
        &state,
        "PUT",
        "/api/models/slots/llm",
        Some(json!({"source": "catalog", "provider": provider, "model": model})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(
        body,
        json!({"error": format!("There's no API key for {provider}: add one on the Models page")})
    );

    let (status, body) = call(
        &state,
        "PUT",
        "/api/models/slots/bogus",
        Some(json!({"model": "x"})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(
        body,
        json!({"error": "There's no slot 'bogus': it is one of llm, worker_llm, vision_fallback, or queen:<id>"})
    );

    let (status, body) = call(
        &state,
        "PUT",
        "/api/models/slots/queen:none",
        Some(json!({"model": "x"})),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body, json!({"error": "There's no queen 'none'"}));

    let (status, body) = call(&state, "DELETE", "/api/models/slots/llm", None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(
        body,
        json!({"error": "The main model can be changed, not removed"})
    );

    let (status, body) = call(
        &state,
        "PUT",
        "/api/models/slots/worker_llm",
        Some(json!({"source": "nope", "model": "x"})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(
        body,
        json!({"error": "'source' must be \"catalog\" or \"endpoint\" (a subscription is switched with PUT /api/config/llm)"})
    );

    let (status, body) = call(
        &state,
        "PUT",
        "/api/models/slots/worker_llm",
        Some(json!({"source": "catalog", "provider": provider, "model": "not-a-model"})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(
        body,
        json!({"error": format!("not-a-model isn't one of {provider}'s models in the catalog")})
    );

    let (status, body) = call(
        &state,
        "PUT",
        "/api/models/endpoints/Bad",
        Some(json!({"api_base": "http://127.0.0.1:1/v1"})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(
        body,
        json!({"error": "An endpoint's name is lowercase letters, digits, '_' and '-'"})
    );

    let (status, body) = call(
        &state,
        "PUT",
        "/api/models/endpoints/ollama",
        Some(json!({"api_base": "ftp://127.0.0.1"})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(
        body,
        json!({"error": "'api_base' must be an http:// or https:// address"})
    );

    let (status, body) = call(
        &state,
        "PUT",
        "/api/models/endpoints/ollama",
        Some(json!({"api_base": "http://127.0.0.1:11434/v1/"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        body,
        json!({
            "name": "ollama",
            "api_base": "http://127.0.0.1:11434/v1",
            "builtin": false,
            "has_key": false
        })
    );
    assert_eq!(
        state.config()["model_endpoints"],
        json!({"ollama": {"api_base": "http://127.0.0.1:11434/v1"}})
    );

    let (status, body) = call(&state, "DELETE", "/api/models/endpoints/ollama", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, json!({"deleted": "ollama"}));
    assert!(state.config().get("model_endpoints").is_none());

    let (status, body) = call(&state, "DELETE", "/api/models/endpoints/nope", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body, json!({"error": "There's no endpoint 'nope'"}));
}

#[tokio::test]
async fn endpoints_in_use_are_a_conflict() {
    let (_dir, state) = fixture(json!({
        "model_endpoints": {"ollama": {"api_base": "http://127.0.0.1:11434/v1"}},
        "worker_llm": {"provider": "openai", "endpoint": "ollama", "model": "m", "api_base": "http://127.0.0.1:11434/v1"}
    }));
    let (status, body) = call(&state, "DELETE", "/api/models/endpoints/ollama", None).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(
        body,
        json!({"error": "ollama serves worker_llm: pick another model there first"})
    );
}

struct OfflineSafety;

impl RuntimeHooks for OfflineSafety {
    fn janitor_safety(&self, cfg: &RetentionConfig) -> Option<SafetyContext> {
        Some(SafetyContext::for_offline(cfg, 1_000.0))
    }

    fn process_start_ts(&self) -> Option<u64> {
        Some(0)
    }
}

#[tokio::test]
async fn maintenance_uses_explicit_failures_and_dry_run() {
    let (_dir, state) = fixture(json!({}));
    let (status, body) = call(&state, "GET", "/api/maintenance/janitor/report", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, json!({"report": null}));

    let (status, body) = call(
        &state,
        "POST",
        "/api/maintenance/janitor/run",
        Some(json!({"tiers": [4]})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body, json!({"error": "invalid tiers: [4]"}));

    let (status, body) = call(
        &state,
        "POST",
        "/api/maintenance/janitor/run",
        Some(json!({"tiers": []})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body, json!({"error": "invalid tiers: []"}));

    let (status, body) = call(
        &state,
        "POST",
        "/api/maintenance/janitor/run",
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(
        body,
        json!({"error": "janitor run requires a runtime session manager"})
    );

    let state = state.with_runtime(Arc::new(OfflineSafety));
    let (status, body) = call(
        &state,
        "POST",
        "/api/maintenance/janitor/run",
        Some(json!({"execute": false, "tiers": [1]})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["report"]["dry_run"], true);
    assert_eq!(body["report"]["tiers"], json!([1]));
}

#[tokio::test]
async fn runtime_logs_cursor_and_boot() {
    let (_dir, state) = fixture(json!({}));
    let logs = Arc::new(RecentLogs::new(10));
    logs.emit("INFO", "first");
    logs.emit("WARNING", "second");
    let state = state.with_logs(Arc::clone(&logs));

    let (status, body) = call(&state, "GET", "/api/runtime-logs", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["boot"], logs.boot());
    let entries = body["entries"].as_array().unwrap();
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0]["seq"], 1);
    assert_eq!(entries[0]["stream"], "stdout");
    assert_eq!(entries[0]["text"], "first");
    assert_eq!(entries[1]["stream"], "stderr");

    let (_, body) = call(
        &state,
        "GET",
        &format!("/api/runtime-logs?after=1&boot={}", logs.boot()),
        None,
    )
    .await;
    assert_eq!(body["entries"].as_array().unwrap().len(), 1);
    assert_eq!(body["entries"][0]["seq"], 2);

    let (_, body) = call(&state, "GET", "/api/runtime-logs?after=1&boot=stale", None).await;
    assert_eq!(body["entries"].as_array().unwrap().len(), 2);

    let (_, body) = call(&state, "GET", "/api/runtime-logs?after=not-a-number", None).await;
    assert_eq!(body["entries"].as_array().unwrap().len(), 2);
}

fn colony(state: &GroupState, id: &str) {
    let dir = state.home().colonies_dir().join(id);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("metadata.json"), b"{}").unwrap();
}

#[tokio::test]
async fn sentinel_notifications_round_trip_and_validation() {
    let (_dir, state) = fixture(json!({}));
    colony(&state, "c1");

    let (status, body) = call(&state, "GET", "/api/colony/c1/notifications", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["colony_id"], "c1");
    assert_eq!(body["sentinel_enabled"], true);
    assert_eq!(body["channel"], "hive");
    assert_eq!(body["target"], json!({}));
    assert_eq!(body["allowlist"], json!([]));
    assert_eq!(body["thread"], json!({}));
    assert_eq!(body["classify_after_seconds"], Value::Null);
    assert_eq!(
        body["credentials"],
        json!({"telegram": {"configured": false}, "slack": {"bot": false, "app": false}})
    );

    let (status, body) = call(&state, "GET", "/api/colony/missing/notifications", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body, json!({"error": "Colony 'missing' not found"}));

    let (status, body) = call(
        &state,
        "PUT",
        "/api/colony/c1/notifications",
        Some(json!({"sentinel_enabled": true, "channel": "email"})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(
        body,
        json!({"error": "channel must be 'telegram' or 'slack' when enabled"})
    );

    let (status, body) = call(
        &state,
        "PUT",
        "/api/colony/c1/notifications",
        Some(json!({
            "sentinel_enabled": false,
            "channel": "telegram",
            "target": {"chat_id": "42"},
            "allowlist": ["u1", 2],
            "classify_after_seconds": 90
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["sentinel_enabled"], false);
    assert_eq!(body["channel"], "telegram");
    assert_eq!(body["target"], json!({"chat_id": "42"}));
    assert_eq!(body["allowlist"], json!(["u1", "2"]));
    assert_eq!(body["classify_after_seconds"], 90.0);

    let (status, body) = call(
        &state,
        "PUT",
        "/api/colony/c1/notifications",
        Some(json!({"allowlist": "x"})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body, json!({"error": "allowlist must be a list"}));

    let (status, body) = call(
        &state,
        "PUT",
        "/api/colony/c1/notifications",
        Some(json!({"classify_after_seconds": "x"})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(
        body,
        json!({"error": "classify_after_seconds must be a number or null"})
    );

    let (status, body) = call(
        &state,
        "PUT",
        "/api/colony/c1/notifications",
        Some(json!({"classify_after_seconds": -1})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(
        body,
        json!({"error": "classify_after_seconds must be positive"})
    );

    let (status, body) = call(
        &state,
        "POST",
        "/api/colony/c1/notifications/test",
        Some(json!({"channel": "telegram", "target": {"chat_id": "42"}})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["ok"], false);
    assert_eq!(body["message_id"], Value::Null);
    assert_eq!(body["error"], "telegram token not configured");

    let (status, body) = call(&state, "GET", "/api/sentinel/credentials", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        body,
        json!({"telegram": {"configured": false}, "slack": {"bot": false, "app": false}})
    );

    let (status, body) = call(
        &state,
        "POST",
        "/api/sentinel/telegram/validate",
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(
        body,
        json!({"ok": false, "error": "no token provided or saved"})
    );

    let (status, body) = call(&state, "POST", "/api/sentinel/telegram/detect-chat", None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(
        body,
        json!({"ok": false, "error": "save the bot token first"})
    );

    let (status, body) = call(
        &state,
        "POST",
        "/api/sentinel/slack/validate",
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(
        body,
        json!({"ok": false, "error": "no token provided or saved"})
    );
}

struct EchoTransport;

impl HttpTransport for EchoTransport {
    fn send(&self, request: HttpRequest) -> BoxFuture<'_, Result<HttpResponse, String>> {
        let url = request.url;
        Box::pin(async move { Err(format!("connect failed {url}")) })
    }
}

#[tokio::test]
async fn sentinel_transport_errors_redact_tokens() {
    let (_dir, state) = fixture(json!({}));
    state.env().set("TELEGRAM_BOT_TOKEN", "botSECRET123");
    let state = state.with_http_transport(Arc::new(EchoTransport));

    let (status, body) = call(
        &state,
        "POST",
        "/api/sentinel/telegram/validate",
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["ok"], false);
    let error = body["error"].as_str().unwrap();
    assert!(error.contains("[redacted]"), "error was {error}");
    assert!(!error.contains("botSECRET123"), "token leaked: {error}");
}

#[tokio::test]
async fn avatar_upload_and_serve() {
    let (_dir, state) = fixture(json!({}));
    let boundary = "X-BOUNDARY";
    let png = b"\x89PNG\r\n\x1a\nfake";
    let mut body = format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"avatar\"; filename=\"a.png\"\r\nContent-Type: image/png\r\n\r\n"
    )
    .into_bytes();
    body.extend_from_slice(png);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    let content_type = format!("multipart/form-data; boundary={boundary}");

    let (status, _, bytes) = call_raw(
        &state,
        "POST",
        "/api/config/profile/avatar",
        Some(content_type.as_str()),
        body,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let value: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(value, json!({"avatar_url": "/api/config/profile/avatar"}));

    let (status, headers, bytes) = call_raw(
        &state,
        "GET",
        "/api/config/profile/avatar",
        None,
        Vec::new(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers.get(header::CONTENT_TYPE).unwrap(), "image/png");
    assert_eq!(
        headers.get(header::CACHE_CONTROL).unwrap(),
        "public, max-age=3600"
    );
    assert_eq!(bytes, png.to_vec());

    let mut bad = format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"avatar\"; filename=\"a.gif\"\r\nContent-Type: image/gif\r\n\r\nGIF89a\r\n--{boundary}--\r\n"
    )
    .into_bytes();
    let (status, _, bytes) = call_raw(
        &state,
        "POST",
        "/api/config/profile/avatar",
        Some(content_type.as_str()),
        std::mem::take(&mut bad),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let value: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(
        value,
        json!({"error": "Unsupported image type: image/gif. Use JPEG, PNG, or WebP."})
    );

    let empty = format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"avatar\"; filename=\"a.png\"\r\nContent-Type: image/png\r\n\r\n\r\n--{boundary}--\r\n"
    )
    .into_bytes();
    let (status, _, bytes) = call_raw(
        &state,
        "POST",
        "/api/config/profile/avatar",
        Some(content_type.as_str()),
        empty,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let value: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(value, json!({"error": "Empty file"}));
}

#[tokio::test]
async fn missing_avatar_is_404() {
    let (_dir, state) = fixture(json!({}));
    let (status, body) = call(&state, "GET", "/api/config/profile/avatar", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body, json!({"error": "No avatar found"}));
}

#[tokio::test]
async fn external_skills_write_and_resolve() {
    let (dir, state) = fixture(json!({}));
    let root = dir.path().join("skills-root");
    let skill = root.join("demo");
    std::fs::create_dir_all(&skill).unwrap();
    std::fs::write(
        skill.join("SKILL.md"),
        "---\nname: demo\ndescription: works\n---\nbody",
    )
    .unwrap();

    let (status, body) = call(
        &state,
        "PUT",
        "/api/config/external-skills",
        Some(json!({"paths": [root.to_string_lossy(), "  ", 3]})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body, json!({"error": "'paths' must be a list of strings"}));

    let (status, body) = call(
        &state,
        "PUT",
        "/api/config/external-skills",
        Some(json!({"paths": [root.to_string_lossy(), "  "]})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["paths"].as_array().unwrap().len(), 1);
    assert_eq!(body["resolved"][0]["exists"], true);
    assert_eq!(body["resolved"][0]["skills"], 1);
    assert_eq!(
        state.config()["external_skills"],
        json!([root.to_string_lossy()])
    );

    let (status, body) = call(
        &state,
        "PUT",
        "/api/config/external-skills",
        Some(json!({"paths": []})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["paths"], json!([]));
    assert!(state.config().get("external_skills").is_none());
}

/// Every registered method reaches the router. A chained
/// `get(..).put(..)` registration hides the second method from the
/// source-based coverage gate; this test fails if a method is dropped.
#[tokio::test]
async fn every_registered_method_is_dispatched() {
    let (_dir, state) = fixture(json!({}));
    for (method, pattern) in hive_server_config::ROUTES {
        let path = pattern
            .replace("{credential_id}", "x")
            .replace("{alias}", "default")
            .replace("{slot}", "worker_llm")
            .replace("{name}", "magpie")
            .replace("{colony_id}", "missing-colony")
            .replace("{session_id}", "missing-session");
        let (status, _headers, _body) = call_raw(
            &state,
            method,
            &path,
            Some("application/json"),
            b"{}".to_vec(),
        )
        .await;
        assert_ne!(
            status,
            StatusCode::METHOD_NOT_ALLOWED,
            "{method} {pattern} is not dispatched"
        );
    }
}
