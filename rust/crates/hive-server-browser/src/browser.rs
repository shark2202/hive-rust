//! Browser bridge routes and the `/api/browser/status/stream` SSE feed.
//!
//! Trace: SRV-04. Parity (semantic source):
//! `framework/server/app.py::{handle_browser_status,
//! handle_browser_status_stream, handle_browser_tab_reveal,
//! _browser_status_payload, _active_tab_for_profile, _probe_browser_bridge,
//! _probe_browser_contexts, _reveal_browser_tab}` and
//! `framework/server/routes_workers.py::{handle_browser_contexts,
//! handle_browser_tabs, handle_close_browser_context}`.
//! Reference: `go_hive/go-hive/internal/server/routesapp/routes_app_extra.go`
//! and `routesbrowser/routes_browser_panel.go`.
//! Contracts: `contracts/openapi.json` (BrowserStatusResponse,
//! BrowserContextsResponse, BrowserTabsResponse).
//!
//! The bridge itself is not part of the v1 backend (GOAL §4 / G5): every route
//! reads through [`BrowserBackend`]. An absent backend produces the upstream
//! availability envelope (200 + `available:false` / `health:"offline"`), so
//! the panel's state machine keeps working without a fabricated success.

use std::collections::BTreeSet;
use std::time::Duration;

use async_trait::async_trait;
use axum::Json;
use axum::body::Bytes;
use axum::extract::{RawQuery, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use hive_server::{SseFrame, SseHub};
use serde_json::{Map, Value, json};

use crate::BACKEND_UNAVAILABLE_REASON;
use crate::py::{py_float, py_int_value, py_truthy};
use crate::state::GroupState;

/// Milliseconds after which a connected bridge counts as `stale`
/// (`browserPongStaleMS`).
const PONG_STALE_MS: f64 = 15_000.0;

/// One bridge `/status` probe. Unreachable keeps the upstream three-key
/// envelope (`bridge:false, connected:false, connections:[]`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct BrowserStatus {
    pub bridge: bool,
    pub connected: bool,
    pub connections: Vec<Value>,
    /// Primary connection's `last_pong_age_ms` (emitted only when `bridge`).
    pub last_pong_age_ms: Option<Value>,
    /// Primary connection's extension `version` (emitted only when `bridge`).
    pub extension_version: Option<Value>,
    /// Bridge `uptime_ms` (emitted only when `bridge`).
    pub uptime_ms: Option<Value>,
}

impl BrowserStatus {
    /// Upstream's unreachable-bridge probe result.
    pub fn offline() -> Self {
        Self::default()
    }

    /// Raw status payload (health/active_tab are added by the route).
    fn to_value(&self) -> Value {
        let mut body = Map::new();
        body.insert("bridge".to_string(), json!(self.bridge));
        body.insert("connected".to_string(), json!(self.connected));
        body.insert(
            "connections".to_string(),
            Value::Array(self.connections.clone()),
        );
        if self.bridge {
            body.insert(
                "last_pong_age_ms".to_string(),
                self.last_pong_age_ms.clone().unwrap_or(Value::Null),
            );
            body.insert(
                "extension_version".to_string(),
                self.extension_version.clone().unwrap_or(Value::Null),
            );
            body.insert(
                "uptime_ms".to_string(),
                self.uptime_ms.clone().unwrap_or(Value::Null),
            );
        }
        Value::Object(body)
    }
}

/// The seam through which the browser routes reach the GCU bridge.
///
/// Implementations own the transport (localhost HTTP today); routes only see
/// typed snapshots so tests can inject success and failure without a socket.
#[async_trait]
pub trait BrowserBackend: Send + Sync {
    /// Probe the bridge. Unreachable is **not** an error: return
    /// [`BrowserStatus::offline`] like upstream's probe does.
    async fn status(&self) -> BrowserStatus;

    /// Bridge `/contexts`: one row per profile's Chrome tab group. `Err`
    /// carries the upstream `available:false` reason.
    async fn contexts(&self) -> Result<Vec<BrowserContext>, String>;

    /// Every tab the extension can see. `Err` carries the upstream
    /// `available:false` reason.
    async fn tabs(&self) -> Result<Vec<BrowserTab>, String>;

    /// Bridge `/tabs/{id}/reveal`. The payload is passed through verbatim
    /// (upstream returns the bridge's JSON or `{"ok": false, "error": ...}`).
    async fn reveal(&self, tab_id: i64) -> Value;

    /// Close one profile's tab group (`close_profile_context`). The returned
    /// value is the per-profile result placed in `closed[]`; `Err` becomes
    /// `{"profile": ..., "ok": false, "error": ...}`.
    async fn close_profile(&self, profile: &str) -> Result<Value, String>;
}

/// One bridge `/contexts` row (upstream `list_active_contexts` entry).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct BrowserContext {
    /// Profile name (== session id for queen DM sessions).
    pub profile: Option<String>,
    /// Chrome tab-group id (`groupId`); `None`/non-positive serialises as null.
    pub group_id: Option<i64>,
    /// Display name the bridge assigns the group.
    pub name: Option<String>,
    /// Tabs in the group.
    pub tabs: Vec<BrowserTab>,
    /// The bridge's focused tab id (`activeTab`).
    pub active_tab_id: Option<i64>,
}

impl BrowserContext {
    /// Upstream `/api/browser/contexts` row shape.
    fn to_upstream_row(&self) -> Value {
        let mut row = Map::new();
        row.insert(
            "profile".to_string(),
            self.profile
                .clone()
                .map(Value::String)
                .unwrap_or(Value::Null),
        );
        row.insert(
            "group_id".to_string(),
            self.group_id
                .filter(|group| *group > 0)
                .map_or(Value::Null, |group| json!(group)),
        );
        row.insert(
            "name".to_string(),
            self.name.clone().map(Value::String).unwrap_or(Value::Null),
        );
        row.insert("tab_count".to_string(), json!(self.tabs.len()));
        row.insert(
            "active_tab_id".to_string(),
            self.active_tab_id.map_or(Value::Null, |id| json!(id)),
        );
        Value::Object(row)
    }
}

/// One Chrome tab the extension reports.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct BrowserTab {
    pub id: Option<i64>,
    pub window_id: Option<i64>,
    pub group_id: Option<i64>,
    pub url: Option<String>,
    pub title: Option<String>,
    pub discarded: bool,
    pub active: bool,
    pub audible: bool,
    pub pinned: bool,
}

impl BrowserTab {
    /// Upstream `/api/browser/tabs` enriched row shape.
    fn to_upstream_row(&self, hive_group_ids: &BTreeSet<i64>) -> Value {
        let group_id = self.group_id.filter(|group| *group != -1);
        let is_hive_group = self
            .group_id
            .is_some_and(|group| group > 0 && hive_group_ids.contains(&group));
        let mut row = Map::new();
        row.insert(
            "id".to_string(),
            self.id.map_or(Value::Null, |id| json!(id)),
        );
        row.insert(
            "windowId".to_string(),
            self.window_id.map_or(Value::Null, |id| json!(id)),
        );
        row.insert(
            "groupId".to_string(),
            group_id.map_or(Value::Null, |group| json!(group)),
        );
        row.insert("isHiveGroup".to_string(), json!(is_hive_group));
        row.insert(
            "url".to_string(),
            self.url.clone().map(Value::String).unwrap_or(Value::Null),
        );
        row.insert(
            "title".to_string(),
            self.title.clone().map(Value::String).unwrap_or(Value::Null),
        );
        row.insert("discarded".to_string(), json!(self.discarded));
        row.insert("active".to_string(), json!(self.active));
        row.insert("audible".to_string(), json!(self.audible));
        row.insert("pinned".to_string(), json!(self.pinned));
        Value::Object(row)
    }
}

/// Unavailable envelope shared by contexts/tabs/close.
fn unavailable(reason: &str, collection: Option<&str>) -> Value {
    let mut body = Map::new();
    body.insert("available".to_string(), Value::Bool(false));
    body.insert("reason".to_string(), Value::String(reason.to_string()));
    if let Some(collection) = collection {
        body.insert(collection.to_string(), Value::Array(Vec::new()));
    }
    Value::Object(body)
}

fn status_health(status: &BrowserStatus) -> &'static str {
    if status.connected {
        match status.last_pong_age_ms.as_ref().and_then(py_float) {
            None => "healthy",
            Some(age) if age < PONG_STALE_MS => "healthy",
            Some(_) => "stale",
        }
    } else if status.bridge {
        "disconnected"
    } else {
        "offline"
    }
}

/// Upstream `_active_tab_for_profile`.
fn active_tab_for_profile(contexts: &[BrowserContext], profile: &str) -> Value {
    let Some(entry) = contexts
        .iter()
        .find(|context| context.profile.as_deref() == Some(profile))
    else {
        return Value::Null;
    };
    let chosen = entry
        .tabs
        .iter()
        .find(
            |tab| matches!((tab.id, entry.active_tab_id), (Some(id), Some(active)) if id == active),
        )
        .or_else(|| entry.tabs.iter().find(|tab| tab.active));
    let Some(tab) = chosen else {
        return Value::Null;
    };
    if tab.title.is_none() && tab.url.is_none() {
        return Value::Null;
    }
    let mut payload = Map::new();
    payload.insert("id".to_string(), tab.id.map_or(Value::Null, |id| json!(id)));
    payload.insert(
        "title".to_string(),
        tab.title.clone().map(Value::String).unwrap_or(Value::Null),
    );
    payload.insert(
        "url".to_string(),
        tab.url.clone().map(Value::String).unwrap_or(Value::Null),
    );
    Value::Object(payload)
}

/// Upstream `_browser_status_payload`: status + `health`, plus `active_tab`
/// when a session id is supplied.
async fn status_payload(state: &GroupState, session_id: Option<&str>) -> Value {
    let status = match state.browser.as_ref() {
        Some(backend) => backend.status().await,
        None => BrowserStatus::offline(),
    };
    let mut payload = match status.to_value() {
        Value::Object(map) => map,
        _ => Map::new(),
    };
    payload.insert(
        "health".to_string(),
        Value::String(status_health(&status).to_string()),
    );
    if let Some(session_id) = session_id {
        let mut active = Value::Null;
        if status.connected
            && let Some(backend) = state.browser.as_ref()
        {
            let contexts = backend.contexts().await.unwrap_or_default();
            active = active_tab_for_profile(&contexts, session_id);
        }
        payload.insert("active_tab".to_string(), active);
    }
    Value::Object(payload)
}

/// First `session_id` query value, matching Python's `query.get` (duplicate
/// keys take the first; empty is unscoped).
fn first_session_id(raw: Option<&str>) -> Option<String> {
    let raw = raw?;
    for pair in raw.split('&') {
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        if key == "session_id" {
            return Some(percent_decode(value));
        }
    }
    None
}

/// Python treats an empty/absent `session_id` as unscoped.
fn scoped_session_id(raw: Option<&str>) -> Option<String> {
    first_session_id(raw).filter(|value| !value.is_empty())
}

fn percent_decode(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'+' => {
                out.push(b' ');
                index += 1;
            }
            b'%' if index + 2 < bytes.len() => {
                let hex = std::str::from_utf8(&bytes[index + 1..index + 3]).ok();
                if let Some(byte) = hex.and_then(|hex| u8::from_str_radix(hex, 16).ok()) {
                    out.push(byte);
                    index += 3;
                } else {
                    out.push(bytes[index]);
                    index += 1;
                }
            }
            byte => {
                out.push(byte);
                index += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// `GET /api/browser/status`.
pub async fn browser_status(
    State(state): State<GroupState>,
    RawQuery(raw): RawQuery,
) -> Json<Value> {
    Json(status_payload(&state, scoped_session_id(raw.as_deref()).as_deref()).await)
}

#[derive(Debug, PartialEq)]
struct StatusSignature {
    bridge: bool,
    connected: bool,
    health: String,
    title: Option<String>,
    url: Option<String>,
}

fn signature_of(payload: &Value) -> StatusSignature {
    let tab = payload.get("active_tab");
    StatusSignature {
        bridge: payload.get("bridge").is_some_and(py_truthy),
        connected: payload.get("connected").is_some_and(py_truthy),
        health: payload
            .get("health")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        title: tab
            .and_then(|tab| tab.get("title"))
            .and_then(Value::as_str)
            .map(str::to_string),
        url: tab
            .and_then(|tab| tab.get("url"))
            .and_then(Value::as_str)
            .map(str::to_string),
    }
}

/// `GET /api/browser/status/stream` — `status` events on change, with the
/// upstream 15 s keepalive supplied by [`SseHub`]'s subscription heartbeat.
pub async fn browser_status_stream(
    State(state): State<GroupState>,
    RawQuery(raw): RawQuery,
) -> Response {
    let hub = SseHub::new();
    let subscription = hub.subscribe_with_heartbeat(16, Duration::from_secs(15));
    let session_id = scoped_session_id(raw.as_deref());

    let first = status_payload(&state, session_id.as_deref()).await;
    hub.publish(&SseFrame::event("status", first.clone()));
    let mut last = signature_of(&first);

    let poll = state.poll_interval;
    let task_state = state.clone();
    let task_hub = hub.clone();
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(poll).await;
            if task_hub.subscriber_count() == 0 {
                break;
            }
            let payload = status_payload(&task_state, session_id.as_deref()).await;
            let signature = signature_of(&payload);
            if signature != last {
                task_hub.publish(&SseFrame::event("status", payload));
                last = signature;
            }
        }
    });

    subscription.into_response()
}

/// `GET /api/browser/contexts`.
pub async fn browser_contexts(State(state): State<GroupState>) -> Json<Value> {
    let Some(backend) = state.browser.as_ref() else {
        return Json(unavailable(BACKEND_UNAVAILABLE_REASON, Some("contexts")));
    };
    match backend.contexts().await {
        Ok(contexts) => {
            let rows: Vec<Value> = contexts
                .iter()
                .map(BrowserContext::to_upstream_row)
                .collect();
            let mut body = Map::new();
            body.insert("available".to_string(), Value::Bool(true));
            body.insert("count".to_string(), json!(rows.len()));
            body.insert("contexts".to_string(), Value::Array(rows));
            Json(Value::Object(body))
        }
        Err(reason) => Json(unavailable(&reason, Some("contexts"))),
    }
}

/// `GET /api/browser/tabs` — enriched with the Hive tab-group verdict.
pub async fn browser_tabs(State(state): State<GroupState>) -> Json<Value> {
    let Some(backend) = state.browser.as_ref() else {
        return Json(unavailable(BACKEND_UNAVAILABLE_REASON, Some("tabs")));
    };
    let tabs = match backend.tabs().await {
        Ok(tabs) => tabs,
        Err(reason) => return Json(unavailable(&reason, Some("tabs"))),
    };
    // A registry read failure only drops the enrichment, never the tab list.
    let hive_group_ids: BTreeSet<i64> = backend
        .contexts()
        .await
        .unwrap_or_default()
        .iter()
        .filter_map(|context| context.group_id)
        .filter(|group| *group > 0)
        .collect();

    let rows: Vec<Value> = tabs
        .iter()
        .map(|tab| tab.to_upstream_row(&hive_group_ids))
        .collect();
    let live_count = tabs.iter().filter(|tab| !tab.discarded).count();
    let mut body = Map::new();
    body.insert("available".to_string(), Value::Bool(true));
    body.insert("count".to_string(), json!(rows.len()));
    body.insert("live_count".to_string(), json!(live_count));
    body.insert(
        "discarded_count".to_string(),
        json!(rows.len() - live_count),
    );
    body.insert("hive_group_count".to_string(), json!(hive_group_ids.len()));
    body.insert("tabs".to_string(), Value::Array(rows));
    Json(Value::Object(body))
}

/// Parse a JSON request body the way upstream `request.json()` + `except` does:
/// malformed or non-object bodies become `{}`.
fn object_body(bytes: &Bytes) -> Map<String, Value> {
    match serde_json::from_slice::<Value>(bytes) {
        Ok(Value::Object(map)) => map,
        _ => Map::new(),
    }
}

/// `POST /api/browser/contexts/close`.
pub async fn browser_contexts_close(State(state): State<GroupState>, body: Bytes) -> Response {
    let Some(backend) = state.browser.as_ref() else {
        return Json(unavailable(BACKEND_UNAVAILABLE_REASON, None)).into_response();
    };
    let body = object_body(&body);

    let profiles: Vec<String> = if body.get("all").is_some_and(py_truthy) {
        match backend.contexts().await {
            Ok(contexts) => contexts
                .into_iter()
                .filter_map(|context| context.profile)
                .filter(|profile| !profile.is_empty())
                .collect(),
            Err(reason) => return Json(unavailable(&reason, None)).into_response(),
        }
    } else {
        match body.get("profile").and_then(Value::as_str) {
            Some(profile) if !profile.is_empty() => vec![profile.to_string()],
            _ => {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({"error": "profile (or all=true) is required"})),
                )
                    .into_response();
            }
        }
    };

    let mut closed = Vec::with_capacity(profiles.len());
    for profile in profiles {
        let result = match backend.close_profile(&profile).await {
            Ok(value) => value,
            Err(error) => json!({"profile": profile, "ok": false, "error": error}),
        };
        closed.push(result);
    }
    Json(json!({ "closed": closed })).into_response()
}

/// `POST /api/browser/tab/reveal`.
pub async fn browser_tab_reveal(State(state): State<GroupState>, body: Bytes) -> Response {
    let body = object_body(&body);
    let Some(tab_id) = body.get("tab_id").and_then(py_int_value) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"ok": false, "error": "tab_id (int) is required"})),
        )
            .into_response();
    };
    let payload = match state.browser.as_ref() {
        Some(backend) => backend.reveal(tab_id).await,
        None => json!({"ok": false, "error": "bridge unreachable"}),
    };
    Json(payload).into_response()
}
