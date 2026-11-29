//! Maintenance (janitor) routes.
//!
//! Trace: SRV-07. Upstream: `framework/server/routes_maintenance.py`.
//! Reference: `go_hive/go-hive/internal/server/routes_maintenance.go`.
//! Contract: `contracts/openapi.json` (`/api/maintenance/janitor/*`).
//!
//! `POST .../janitor/run` defaults to a dry run (`execute: false`). A real
//! pass needs the live-session safety snapshot; when no runtime manager is
//! wired the route refuses with an explicit 503 instead of pruning without
//! that protection (R-021).

use std::collections::BTreeSet;

use axum::body::Bytes;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::Response;
use hive_maintenance::{RunOptions, load_last_report, run_once};
use serde_json::{Map, Value, json};

use crate::py;
use crate::responses::{bad_request, error, internal, json as json_response, parse_json};
use crate::state::GroupState;

/// Parse `tiers` the way `{int(t) for t in raw_tiers}` does for a JSON list.
fn parse_tiers(raw: &Value) -> Option<BTreeSet<i32>> {
    // Python iterates any iterable: a JSON array, or a string's characters
    // (`"12"` -> {1, 2}). Other values raise TypeError and become invalid.
    let items: Vec<&Value> = match raw {
        Value::Array(items) => items.iter().collect(),
        Value::String(text) => {
            let mut tiers = BTreeSet::new();
            for ch in text.chars() {
                let digit = ch.to_digit(10)?;
                tiers.insert(i32::try_from(digit).ok()?);
            }
            return validate_tiers(tiers);
        }
        _ => return None,
    };
    let mut tiers = BTreeSet::new();
    for item in items {
        let tier = py::python_int(item)?;
        let tier = i32::try_from(tier).ok()?;
        tiers.insert(tier);
    }
    validate_tiers(tiers)
}

fn validate_tiers(tiers: BTreeSet<i32>) -> Option<BTreeSet<i32>> {
    if tiers.is_empty() || tiers.iter().any(|tier| !(1..=3).contains(tier)) {
        return None;
    }
    Some(tiers)
}

/// Parity: `handle_janitor_run`.
pub async fn janitor_run(State(state): State<GroupState>, body: Bytes) -> Response {
    let body = match parse_json(&body) {
        Some(Value::Object(body)) => body,
        // Upstream catches malformed/non-object bodies and treats them as `{}`.
        _ => Map::new(),
    };
    let execute = body.get("execute").is_some_and(py::truthy);
    let raw_tiers = body
        .get("tiers")
        .cloned()
        .unwrap_or_else(|| json!([1, 2, 3]));
    let Some(tiers) = parse_tiers(&raw_tiers) else {
        return bad_request(format!("invalid tiers: {}", py::py_repr_value(&raw_tiers)));
    };

    if !state.try_start_janitor() {
        return error(StatusCode::CONFLICT, "a janitor run is already in progress");
    }

    let cfg = hive_conf::retention::RetentionConfig::load(state.home());
    let Some(safety) = state.janitor_safety(&cfg) else {
        state.finish_janitor();
        return crate::responses::service_unavailable(
            "janitor run requires a runtime session manager",
        );
    };

    let options = RunOptions {
        tiers,
        execute,
        include_legacy: body.get("legacy").is_some_and(py::truthy),
        include_junk: body.get("junk").is_some_and(py::truthy),
        process_start_ts: Some(state.process_start_ts()),
    };
    let root = state.home().root.clone();
    let joined = tokio::task::spawn_blocking(move || {
        let mut safety = safety;
        run_once(&root, &mut safety, &cfg, &options)
    })
    .await;
    state.finish_janitor();

    match joined {
        Ok(report) => json_response(StatusCode::OK, json!({"report": report.to_dict()})),
        Err(_) => internal(),
    }
}

/// Parity: `handle_janitor_report`.
pub async fn janitor_report(State(state): State<GroupState>) -> Response {
    let report = load_last_report(&state.home().root).unwrap_or(Value::Null);
    json_response(StatusCode::OK, json!({"report": report}))
}
