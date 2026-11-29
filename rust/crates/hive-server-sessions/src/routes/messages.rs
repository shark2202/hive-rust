//! Home-message classification routes.
//!
//! Trace: SRV-08. Parity: `framework/server/routes_messages.py` —
//! `handle_classify_message`, `handle_classify_colony`; reference
//! `go_hive/go-hive/internal/server/routes_messages_extra.go`.
//!
//! Classification needs the configured LLM, so it enters through the
//! [`crate::state::MessageClassifier`] seam. Without one the routes answer
//! `501` after the deterministic body validation (R-021).

use axum::Json;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde_json::{Map, Value, json};

use crate::state::GroupState;

fn parse_object(body: &Bytes) -> Result<Map<String, Value>, crate::routes::ApiError> {
    let value = if body.is_empty() {
        Value::Object(Map::new())
    } else {
        serde_json::from_slice::<Value>(body).map_err(|_| {
            crate::routes::ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, "Invalid JSON body")
        })?
    };
    match value {
        Value::Object(map) => Ok(map),
        other => Err(crate::routes::ApiError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("{} object has no attribute 'get'", json_type(&other)),
        )),
    }
}

fn json_type(value: &Value) -> &'static str {
    match value {
        Value::Null => "NoneType",
        Value::Bool(_) => "bool",
        Value::Number(_) => "number",
        Value::String(_) => "str",
        Value::Array(_) => "list",
        Value::Object(_) => "dict",
    }
}

fn required_message(body: &Map<String, Value>) -> Result<String, crate::routes::ApiError> {
    let message = body.get("message").and_then(Value::as_str);
    match message.map(str::trim).filter(|text| !text.is_empty()) {
        Some(text) => Ok(text.to_string()),
        None => Err(crate::routes::ApiError::bad_request("message is required")),
    }
}

/// `POST /api/messages/classify`.
pub async fn classify(
    State(state): State<GroupState>,
    body: Bytes,
) -> Result<Response, crate::routes::ApiError> {
    let body = parse_object(&body)?;
    let message = required_message(&body)?;
    let Some(classifier) = state.classifier.as_ref() else {
        return Err(crate::routes::ApiError::new(
            StatusCode::NOT_IMPLEMENTED,
            "message classification is not available",
        ));
    };
    match classifier.classify(&message).await {
        Ok(queen_id) => Ok(Json(json!({"queen_id": queen_id})).into_response()),
        Err(error) => Err(crate::routes::ApiError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            error,
        )),
    }
}

/// `POST /api/messages/classify-colony`.
pub async fn classify_colony(
    State(state): State<GroupState>,
    body: Bytes,
) -> Result<Response, crate::routes::ApiError> {
    let body = parse_object(&body)?;
    let message = required_message(&body)?;
    let active_queen_ids = body
        .get("active_queen_ids")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect::<Vec<_>>()
        });
    let Some(classifier) = state.classifier.as_ref() else {
        return Err(crate::routes::ApiError::new(
            StatusCode::NOT_IMPLEMENTED,
            "message classification is not available",
        ));
    };
    match classifier.classify_colony(&message, active_queen_ids).await {
        Ok(selection) => Ok(Json(json!({
            "queen_id": selection.queen_id,
            "colony_name": selection.colony_name,
            "reason": selection.reason,
        }))
        .into_response()),
        Err(error) => Err(crate::routes::ApiError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            error,
        )),
    }
}
