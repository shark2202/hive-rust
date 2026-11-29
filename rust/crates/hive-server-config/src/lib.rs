#![forbid(unsafe_code)]
//! Configuration, credentials, models, providers, features, rate limits,
//! maintenance, logs and Sentinel HTTP routes.
//!
//! Trace: SRV-05, SRV-07 (MAP.md). Upstream: `framework/server/routes_config.py`,
//! `routes_credentials.py`, `routes_models.py`, `routes_logs.py`,
//! `routes_maintenance.py`, `routes_sentinel.py`. Reference:
//! `go_hive/go-hive/internal/server/` (`routes_config.go`,
//! `routes_credentials*.go`, `routes_models.go`, `routes_runtime_logs.go`,
//! `routes_maintenance.go`, `routes_sentinel.go`). Contracts:
//! `contracts/openapi.json` (`/api/config*`, `/api/credentials*`,
//! `/api/models*`, `/api/colony/{colony_id}/notifications*`,
//! `/api/sentinel*`, `/api/maintenance/janitor*`, `/api/runtime-logs`),
//! `contracts/config-keys.json`, `contracts/env-vars.json`.
//!
//! # Composition
//!
//! [`GroupState`] carries the `HIVE_HOME`, the credential store, an
//! environment overlay, the recent-logs ring, and the [`RuntimeHooks`] seam.
//! [`router()`] registers the whole group; the host mounts it with
//! `.with_state(state)`.
//!
//! ```ignore
//! let state = GroupState::new(hive_home::resolve()?);
//! let app = hive_server_config::router().with_state(state);
//! ```
//!
//! # Boundaries
//!
//! * Every route is accepted even when a capability is missing; the route then
//!   answers with the upstream failure (500/503/`valid: null`/`ok: false`) and
//!   never a fabricated success (R-021).
//! * Credential values never appear in a response, a log line or an error;
//!   Sentinel transport errors are redacted before they can echo a token
//!   (R-018).
//! * `POST /api/config/features` and credential deletes record their effect in
//!   [`EnvLayer`] instead of mutating the process environment: Rust 2024 makes
//!   `set_var`/`remove_var` unsafe, and this crate forbids `unsafe`.

pub mod config;
pub mod credentials;
pub mod external_skills;
pub mod logs;
pub mod maintenance;
pub mod models;
pub mod profile;
pub mod py;
pub mod responses;
pub mod sentinel;
pub mod state;

use axum::Router;
use axum::routing::{delete, get, post, put};

pub use state::{ADEN_CREDENTIAL_ID, CREDENTIAL_KEY_ENV, EnvLayer, GroupState, NoRuntimeHooks};
pub use state::{PROVIDER_CRED_MAP, PROVIDER_ENV_VARS, RuntimeHooks};

/// The routes this crate registers, in upstream registration order.
pub const ROUTES: &[(&str, &str)] = &[
    ("GET", "/api/config/llm"),
    ("GET", "/api/config/llm-sections"),
    ("GET", "/api/config/external-skills"),
    ("PUT", "/api/config/external-skills"),
    ("PUT", "/api/config/llm-sections"),
    ("GET", "/api/config/provider-library"),
    ("PUT", "/api/config/provider-library"),
    ("POST", "/api/config/provider-library/apply"),
    ("PUT", "/api/config/llm"),
    ("GET", "/api/config/models"),
    ("GET", "/api/config/sentinel"),
    ("PUT", "/api/config/sentinel"),
    ("GET", "/api/config/features"),
    ("PUT", "/api/config/features"),
    ("GET", "/api/config/memory"),
    ("PUT", "/api/config/memory"),
    ("GET", "/api/config/rate-limits"),
    ("PUT", "/api/config/rate-limits"),
    ("GET", "/api/config/profile"),
    ("PUT", "/api/config/profile"),
    ("POST", "/api/config/profile/avatar"),
    ("GET", "/api/config/profile/avatar"),
    ("GET", "/api/credentials/specs"),
    ("GET", "/api/credentials/oauth-status"),
    ("POST", "/api/credentials/resync"),
    ("POST", "/api/credentials/validate-key"),
    ("POST", "/api/credentials/check-agent"),
    ("POST", "/api/credentials/local"),
    ("DELETE", "/api/credentials/local/{credential_id}/{alias}"),
    ("GET", "/api/credentials"),
    ("POST", "/api/credentials"),
    ("POST", "/api/sessions/{session_id}/credential-form"),
    ("GET", "/api/credentials/{credential_id}"),
    ("DELETE", "/api/credentials/{credential_id}"),
    ("GET", "/api/models/overview"),
    ("PUT", "/api/models/slots/{slot}"),
    ("DELETE", "/api/models/slots/{slot}"),
    ("GET", "/api/models/endpoints/{name}/models"),
    ("PUT", "/api/models/endpoints/{name}"),
    ("DELETE", "/api/models/endpoints/{name}"),
    ("POST", "/api/maintenance/janitor/run"),
    ("GET", "/api/maintenance/janitor/report"),
    ("GET", "/api/runtime-logs"),
    ("GET", "/api/colony/{colony_id}/notifications"),
    ("PUT", "/api/colony/{colony_id}/notifications"),
    ("POST", "/api/colony/{colony_id}/notifications/test"),
    ("GET", "/api/sentinel/credentials"),
    ("POST", "/api/sentinel/telegram/validate"),
    ("POST", "/api/sentinel/telegram/detect-chat"),
    ("POST", "/api/sentinel/slack/validate"),
];

/// Build the route group. Mount with `.with_state(GroupState::new(home))`.
///
/// Every method is its own `.route(...)` call: axum merges method routers for
/// the same path, and `scripts/check-route-coverage.py` is source-based — a
/// chained `get(..).put(..)` would only surface its first method to the
/// coverage gate.
pub fn router() -> Router<GroupState> {
    Router::new()
        // Models (static paths before the `{name}/models` suffix).
        .route("/api/models/overview", get(models::overview))
        .route(
            "/api/models/endpoints/{name}/models",
            get(models::endpoint_models),
        )
        .route("/api/models/endpoints/{name}", put(models::put_endpoint))
        .route(
            "/api/models/endpoints/{name}",
            delete(models::delete_endpoint),
        )
        .route("/api/models/slots/{slot}", put(models::put_slot))
        .route("/api/models/slots/{slot}", delete(models::delete_slot))
        // Maintenance and logs.
        .route(
            "/api/maintenance/janitor/run",
            post(maintenance::janitor_run),
        )
        .route(
            "/api/maintenance/janitor/report",
            get(maintenance::janitor_report),
        )
        .route("/api/runtime-logs", get(logs::runtime_logs))
        // Sentinel.
        .route(
            "/api/colony/{colony_id}/notifications",
            get(sentinel::get_notifications),
        )
        .route(
            "/api/colony/{colony_id}/notifications",
            put(sentinel::put_notifications),
        )
        .route(
            "/api/colony/{colony_id}/notifications/test",
            post(sentinel::test_notification),
        )
        .route(
            "/api/sentinel/credentials",
            get(sentinel::credential_status),
        )
        .route(
            "/api/sentinel/telegram/validate",
            post(sentinel::telegram_validate),
        )
        .route(
            "/api/sentinel/telegram/detect-chat",
            post(sentinel::telegram_detect_chat),
        )
        .route(
            "/api/sentinel/slack/validate",
            post(sentinel::slack_validate),
        )
        // Credentials: static paths before the `{credential_id}` wildcard.
        .route(
            "/api/credentials/local/{credential_id}/{alias}",
            delete(credentials::delete_local),
        )
        .route("/api/credentials/local", post(credentials::save_local))
        .route("/api/credentials/specs", get(credentials::list_specs))
        .route(
            "/api/credentials/oauth-status",
            get(credentials::oauth_status),
        )
        .route(
            "/api/credentials/check-agent",
            post(credentials::check_agent),
        )
        .route("/api/credentials/resync", post(credentials::resync))
        .route(
            "/api/credentials/validate-key",
            post(credentials::validate_key),
        )
        .route("/api/credentials", get(credentials::list_credentials))
        .route("/api/credentials", post(credentials::save_credential))
        .route(
            "/api/credentials/{credential_id}",
            get(credentials::get_credential),
        )
        .route(
            "/api/credentials/{credential_id}",
            delete(credentials::delete_credential),
        )
        .route(
            "/api/sessions/{session_id}/credential-form",
            post(credentials::credential_form),
        )
        // Configuration.
        .route("/api/config/llm", get(config::get_llm))
        .route("/api/config/llm", put(config::update_llm))
        .route("/api/config/llm-sections", get(config::get_llm_sections))
        .route("/api/config/llm-sections", put(config::put_llm_section))
        .route(
            "/api/config/external-skills",
            get(external_skills::get_external_skills),
        )
        .route(
            "/api/config/external-skills",
            put(external_skills::put_external_skills),
        )
        .route(
            "/api/config/provider-library",
            get(config::get_provider_library),
        )
        .route(
            "/api/config/provider-library",
            put(config::put_provider_library),
        )
        .route(
            "/api/config/provider-library/apply",
            post(config::apply_provider_library),
        )
        .route("/api/config/models", get(config::get_models))
        .route("/api/config/sentinel", get(config::get_sentinel))
        .route("/api/config/sentinel", put(config::update_sentinel))
        .route("/api/config/features", get(config::get_features))
        .route("/api/config/features", put(config::update_features))
        .route("/api/config/memory", get(config::get_memory))
        .route("/api/config/memory", put(config::update_memory))
        .route("/api/config/rate-limits", get(config::get_rate_limits))
        .route("/api/config/rate-limits", put(config::update_rate_limits))
        .route("/api/config/profile", get(profile::get_profile))
        .route("/api/config/profile", put(profile::update_profile))
        .route("/api/config/profile/avatar", get(profile::get_avatar))
        .route("/api/config/profile/avatar", post(profile::upload_avatar))
}

/// Build the route group with its state already supplied (`Router<()>`).
pub fn router_with(state: GroupState) -> Router {
    router().with_state(state)
}

#[cfg(test)]
mod tests {
    #[test]
    fn route_inventory_has_no_duplicates() {
        use std::collections::BTreeSet;
        let mut seen = BTreeSet::new();
        for (method, path) in super::ROUTES {
            assert!(seen.insert((*method, *path)), "duplicate {method} {path}");
        }
        assert_eq!(super::ROUTES.len(), 50);
    }
}
