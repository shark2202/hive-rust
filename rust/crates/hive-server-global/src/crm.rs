//! `/api/crm/*` routes — grid proxies plus the write ping.
//!
//! Trace: SRV-04/SRV-07. Parity: `framework/server/routes_colony_workers.py`
//! (`_crm_proxy`, `handle_crm_*`) and `framework/server/routes_events.py`
//! (`handle_crm_changed`). Reference:
//! `go_hive/go-hive/internal/server/routes_colony_workers_global.go` and
//! `routes_events.go`. Contracts: `contracts/openapi.json` (`/api/crm/*`).
//!
//! The grid routes are thin pass-throughs to the backend CRM service: all
//! projection, FK resolution and visibility live server-side, so the proxy
//! forwards the method, the quoted path segments and the body untouched.
//! `/api/global/crm/status` is the only route that consults the optional CRM
//! client; `/api/crm/changed` only validates the entity slugs and republishes.

use std::collections::BTreeSet;

use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::Response;
use hive_storage::global_db::quote_table;
use serde_json::{Value, json};

use crate::errors::{crm_status_error_response, global_error_response};
use crate::py;
use crate::responses::{bad_request, json as json_response};
use crate::state::GroupState;

/// Entity slugs `/api/crm/changed` may name.
///
/// Parity: `_CRM_ENTITIES`.
pub const CRM_ENTITIES: &[&str] = &["people", "organizations", "opportunities", "interactions"];

/// `GET /api/global/crm/status`.
///
/// Without the desktop CRM package this build answers `501 crm_unavailable`
/// (not 404, which the desktop reads as "this team has no CRM yet").
pub async fn status(State(state): State<GroupState>) -> Response {
    let Some(client) = state.crm_client() else {
        return json_response(
            StatusCode::NOT_IMPLEMENTED,
            json!({
                "error": "CRM is not available in this build",
                "code": "crm_unavailable",
            }),
        );
    };
    match client.setup_status().await {
        Ok(value) => json_response(StatusCode::OK, value),
        Err(error) => crm_status_error_response(&error),
    }
}

/// `GET /api/crm/grid/schema`.
pub async fn grid_schema(State(state): State<GroupState>) -> Response {
    proxy(&state, "GET", "/v1/crm/grid/schema", None).await
}

/// `POST /api/crm/grid/{entity}/query`.
pub async fn entity_query(
    State(state): State<GroupState>,
    Path(entity): Path<String>,
    body: Bytes,
) -> Response {
    let path = format!("/v1/crm/grid/{}/query", quote_table(&entity));
    proxy_body(&state, "POST", path, &body).await
}

/// `POST /api/crm/grid/{entity}/group-counts`.
pub async fn entity_group_counts(
    State(state): State<GroupState>,
    Path(entity): Path<String>,
    body: Bytes,
) -> Response {
    let path = format!("/v1/crm/grid/{}/group-counts", quote_table(&entity));
    proxy_body(&state, "POST", path, &body).await
}

/// `POST /api/crm/grid/{entity}` — create.
pub async fn entity_create(
    State(state): State<GroupState>,
    Path(entity): Path<String>,
    body: Bytes,
) -> Response {
    let path = format!("/v1/crm/grid/{}", quote_table(&entity));
    proxy_body(&state, "POST", path, &body).await
}

/// `GET /api/crm/grid/{entity}/{id}`.
pub async fn entity_detail(
    State(state): State<GroupState>,
    Path((entity, id)): Path<(String, String)>,
) -> Response {
    let path = format!("/v1/crm/grid/{}/{}", quote_table(&entity), quote_table(&id));
    proxy(&state, "GET", &path, None).await
}

/// `PATCH /api/crm/grid/{entity}/{id}`.
pub async fn entity_update(
    State(state): State<GroupState>,
    Path((entity, id)): Path<(String, String)>,
    body: Bytes,
) -> Response {
    let path = format!("/v1/crm/grid/{}/{}", quote_table(&entity), quote_table(&id));
    proxy_body(&state, "PATCH", path, &body).await
}

/// `DELETE /api/crm/grid/{entity}/{id}` — soft-delete (archive).
pub async fn entity_delete(
    State(state): State<GroupState>,
    Path((entity, id)): Path<(String, String)>,
    body: Bytes,
) -> Response {
    let path = format!("/v1/crm/grid/{}/{}", quote_table(&entity), quote_table(&id));
    proxy_body(&state, "DELETE", path, &body).await
}

/// `POST /api/crm/grid/{entity}/{id}/stage` — the one write the grid allows.
pub async fn entity_set_stage(
    State(state): State<GroupState>,
    Path((entity, id)): Path<(String, String)>,
    body: Bytes,
) -> Response {
    let path = format!(
        "/v1/crm/grid/{}/{}/stage",
        quote_table(&entity),
        quote_table(&id)
    );
    proxy_body(&state, "POST", path, &body).await
}

/// `POST /api/crm/claim`.
pub async fn claim(State(state): State<GroupState>, body: Bytes) -> Response {
    proxy_body(&state, "POST", "/v1/crm/claim".to_string(), &body).await
}

/// `POST /api/crm/release`.
pub async fn release(State(state): State<GroupState>, body: Bytes) -> Response {
    proxy_body(&state, "POST", "/v1/crm/release".to_string(), &body).await
}

/// `POST /api/crm/changed` — the `hive-crm` CLI's post-write ping.
pub async fn changed(State(state): State<GroupState>, body: Bytes) -> Response {
    // A malformed ping is not worth a 500; both parse and shape failures fall
    // back to an empty body (upstream `body = {}`).
    let body = serde_json::from_slice::<Value>(&body)
        .ok()
        .and_then(|value| match value {
            Value::Object(map) => Some(map),
            _ => None,
        })
        .unwrap_or_default();
    let mut entities = BTreeSet::new();
    if let Some(Value::Array(items)) = body.get("entities") {
        for item in items {
            if let Some(name) = item.as_str()
                && CRM_ENTITIES.contains(&name)
            {
                entities.insert(name.to_string());
            }
        }
    }
    let schema = body.get("schema").is_some_and(py::truthy);
    let entities: Vec<String> = entities.into_iter().collect();
    state
        .crm_change_sink()
        .publish_crm_changed(&entities, schema)
        .await;
    json_response(StatusCode::OK, json!({"ok": true}))
}

async fn proxy_body(state: &GroupState, method: &str, path: String, bytes: &[u8]) -> Response {
    let body = match proxy_body_value(method, bytes) {
        Ok(body) => body,
        Err(message) => return bad_request(message),
    };
    proxy(state, method, &path, body).await
}

/// Parse a proxy body: GET has none; POST/PATCH/PUT/DELETE parse when present.
/// An unparseable DELETE body is tolerated and forwarded as `null`.
fn proxy_body_value(method: &str, bytes: &[u8]) -> Result<Option<Value>, &'static str> {
    if !matches!(method, "POST" | "PATCH" | "PUT" | "DELETE") {
        return Ok(None);
    }
    if bytes.is_empty() {
        return Ok(None);
    }
    match serde_json::from_slice::<Value>(bytes) {
        Ok(value) => Ok(Some(value)),
        Err(_) if method == "DELETE" => Ok(None),
        Err(_) => Err("invalid JSON body"),
    }
}

async fn proxy(state: &GroupState, method: &str, path: &str, body: Option<Value>) -> Response {
    let client = match state.global_client() {
        Ok(client) => client,
        Err(error) => return global_error_response(&error),
    };
    match client.request(method, path, body.as_ref(), None).await {
        Ok(result) => json_response(StatusCode::OK, result),
        Err(error) => global_error_response(&error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn proxy_body_rules() {
        assert_eq!(proxy_body_value("GET", b"x").unwrap(), None);
        assert_eq!(proxy_body_value("POST", b"").unwrap(), None);
        assert_eq!(
            proxy_body_value("POST", br#"{"a":1}"#).unwrap(),
            Some(json!({"a": 1}))
        );
        assert!(proxy_body_value("POST", b"not json").is_err());
        assert_eq!(proxy_body_value("DELETE", b"not json").unwrap(), None);
        assert_eq!(proxy_body_value("DELETE", b"").unwrap(), None);
    }
}
