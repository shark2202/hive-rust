//! Runtime-logs drawer feed.
//!
//! Trace: SRV-07. Upstream: `framework/server/routes_logs.py`.
//! Reference: `go_hive/go-hive/internal/server/routes_runtime_logs.go`.
//! Contract: `contracts/openapi.json` (`GET /api/runtime-logs`).
//!
//! `after` is a sequence cursor, not an offset: a `boot` that does not match
//! this process replays the whole buffer because the old sequence numbers no
//! longer apply. The ring itself (capacity, ANSI stripping, boot id) is
//! `hive-foundation`'s [`RecentLogs`](hive_foundation::observability::RecentLogs).

use std::collections::BTreeMap;

use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::Response;
use serde_json::json;

use crate::responses::json as json_response;
use crate::state::GroupState;

/// Parity: `handle_runtime_logs`.
pub async fn runtime_logs(
    State(state): State<GroupState>,
    Query(query): Query<BTreeMap<String, String>>,
) -> Response {
    let logs = state.logs();
    let mut after = query
        .get("after")
        .and_then(|raw| raw.trim().parse::<i128>().ok())
        .filter(|value| *value > 0)
        .map_or(0, |value| u64::try_from(value).unwrap_or(u64::MAX));
    if query.get("boot").map(String::as_str) != Some(logs.boot()) {
        after = 0;
    }
    let entries = logs.since(after);
    json_response(
        StatusCode::OK,
        json!({"boot": logs.boot(), "entries": entries}),
    )
}
