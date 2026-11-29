//! Error types and the frozen HTTP error envelopes.
//!
//! Trace: SRV-04/SRV-07. Parity: `framework/server/routes_colony_workers.py`
//! (`_global_db_error_response`, `handle_global_crm_status`) and
//! `framework/global_db/client.py` (`NotSignedInError`, `GlobalDbError`).
//! Contract: `contracts/openapi.json` (`/api/global/*` 401 snapshots).
//!
//! Upstream has three observable error classes:
//!
//! * signed out → `401 {"error": <message>, "signed_out": true}`;
//! * a backend rejection → its status (default 400) with `{"error": <message>}`;
//! * anything else → `502 {"error": "global_db_proxy_error"}` (never a leaked
//!   transport detail, R-021).

use axum::http::StatusCode;
use axum::response::Response;
use hive_storage::StorageError;
use thiserror::Error;

use crate::responses::json;

/// Canonical signed-out message emitted when no cloud session is configured.
///
/// Parity: `framework/global_db/client.py::parse_cloud_config`; this exact text
/// is frozen in the 401 examples of `contracts/openapi.json`.
pub const NOT_SIGNED_IN_MESSAGE: &str = "Sign in to use the shared global DB — no cloud session (HIVE_CLOUD_JWT / HIVE_CLOUD_BASE unset).";

/// A global-DB failure, mirroring the upstream exception split.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum GlobalDbError {
    /// No cloud session (upstream `NotSignedInError`).
    #[error("{0}")]
    NotSignedIn(String),
    /// The backend answered non-2xx (upstream `GlobalDbError`).
    #[error("{message}")]
    Backend {
        /// Backend error message.
        message: String,
        /// HTTP status, when the backend supplied one.
        status: Option<u16>,
    },
    /// The transport could not complete the request.
    #[error("global-db transport error: {0}")]
    Transport(String),
    /// Any other failure; surfaced as the generic 502 envelope.
    #[error("{0}")]
    Other(String),
}

impl GlobalDbError {
    /// `GlobalDbError` with a 409 conflict status.
    pub fn conflict(message: impl Into<String>) -> Self {
        Self::Backend {
            message: message.into(),
            status: Some(409),
        }
    }

    /// Whether this is a backend 409 (the insert-conflict case).
    pub fn is_conflict(&self) -> bool {
        matches!(
            self,
            Self::Backend {
                status: Some(409),
                ..
            }
        )
    }
}

impl From<StorageError> for GlobalDbError {
    fn from(error: StorageError) -> Self {
        match error {
            StorageError::NotSignedIn(message) => Self::NotSignedIn(message),
            StorageError::GlobalDb { message, status } => Self::Backend { message, status },
            StorageError::Transport(message) => Self::Transport(message),
            other => Self::Other(other.to_string()),
        }
    }
}

/// Upstream `framework.crm.errors.ExitCode` values the status route maps.
pub const EXIT_NOT_SIGNED_IN: i32 = 2;
/// Permission denied.
pub const EXIT_PERMISSION: i32 = 3;
/// The team has no CRM / record not found.
pub const EXIT_NOT_FOUND: i32 = 4;

/// A CRM failure carrying the CLI exit code the status route maps to HTTP.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("{message}")]
pub struct CrmError {
    /// Upstream `CrmError.message`.
    pub message: String,
    /// Upstream `CrmError.code`.
    pub code: String,
    /// Upstream `CrmError.exit_code`.
    pub exit_code: i32,
}

impl CrmError {
    /// Build a CRM error.
    pub fn new(message: impl Into<String>, code: impl Into<String>, exit_code: i32) -> Self {
        Self {
            message: message.into(),
            code: code.into(),
            exit_code,
        }
    }
}

/// Failure of `GET /api/global/crm/status`: either a CRM exit code (mapped to
/// 401/403/404) or any other error (routed through the global-DB envelope).
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum CrmStatusError {
    /// Upstream `CrmError` (maps through the exit-code ladder).
    #[error(transparent)]
    Crm(#[from] CrmError),
    /// Any non-CRM failure (maps through [`global_error_response`]).
    #[error(transparent)]
    Global(#[from] GlobalDbError),
}

/// Render a [`GlobalDbError`] as the upstream envelope.
pub fn global_error_response(error: &GlobalDbError) -> Response {
    match error {
        GlobalDbError::NotSignedIn(message) => json(
            StatusCode::UNAUTHORIZED,
            serde_json::json!({"error": message, "signed_out": true}),
        ),
        GlobalDbError::Backend { message, status } => {
            let code = status
                .filter(|status| *status != 0)
                .and_then(|status| StatusCode::from_u16(status).ok())
                .unwrap_or(StatusCode::BAD_REQUEST);
            json(code, serde_json::json!({"error": message}))
        }
        GlobalDbError::Transport(_) | GlobalDbError::Other(_) => json(
            StatusCode::BAD_GATEWAY,
            serde_json::json!({"error": "global_db_proxy_error"}),
        ),
    }
}

/// Render a [`CrmError`] as the upstream status-route envelope.
///
/// Parity: `handle_global_crm_status` — 2 → 401, 3 → 403, 4 → 404, else 400;
/// the body always carries `error`, `code` and `signed_out`.
pub fn crm_error_response(error: &CrmError) -> Response {
    let status = match error.exit_code {
        EXIT_NOT_SIGNED_IN => StatusCode::UNAUTHORIZED,
        EXIT_PERMISSION => StatusCode::FORBIDDEN,
        EXIT_NOT_FOUND => StatusCode::NOT_FOUND,
        _ => StatusCode::BAD_REQUEST,
    };
    json(
        status,
        serde_json::json!({
            "error": error.message,
            "code": error.code,
            "signed_out": error.exit_code == EXIT_NOT_SIGNED_IN,
        }),
    )
}

/// Render the `CrmStatusError` split.
pub fn crm_status_error_response(error: &CrmStatusError) -> Response {
    match error {
        CrmStatusError::Crm(error) => crm_error_response(error),
        CrmStatusError::Global(error) => global_error_response(error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::to_bytes;
    use serde_json::Value;

    async fn body_of(response: Response) -> (u16, Value) {
        let status = response.status().as_u16();
        let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        (status, serde_json::from_slice(&bytes).unwrap())
    }

    #[tokio::test]
    async fn signed_out_is_401_with_flag() {
        let error = GlobalDbError::NotSignedIn("sign in".to_string());
        let (status, body) = body_of(global_error_response(&error)).await;
        assert_eq!(status, 401);
        assert_eq!(
            body,
            serde_json::json!({"error": "sign in", "signed_out": true})
        );
    }

    #[tokio::test]
    async fn backend_status_passthrough_and_default() {
        let (status, body) = body_of(global_error_response(&GlobalDbError::Backend {
            message: "no such table".to_string(),
            status: Some(404),
        }))
        .await;
        assert_eq!(status, 404);
        assert_eq!(body, serde_json::json!({"error": "no such table"}));

        for status_value in [None, Some(0)] {
            let (status, _) = body_of(global_error_response(&GlobalDbError::Backend {
                message: "bad".to_string(),
                status: status_value,
            }))
            .await;
            assert_eq!(status, 400);
        }
    }

    #[tokio::test]
    async fn transport_and_other_are_generic_502() {
        for error in [
            GlobalDbError::Transport("dns".to_string()),
            GlobalDbError::Other("boom".to_string()),
        ] {
            let (status, body) = body_of(global_error_response(&error)).await;
            assert_eq!(status, 502);
            assert_eq!(body, serde_json::json!({"error": "global_db_proxy_error"}));
        }
    }

    #[tokio::test]
    async fn crm_exit_code_ladder() {
        for (exit_code, want_status, signed_out) in [
            (EXIT_NOT_SIGNED_IN, 401, true),
            (EXIT_PERMISSION, 403, false),
            (EXIT_NOT_FOUND, 404, false),
            (99, 400, false),
        ] {
            let error = CrmError::new("crm failed", "crm_code", exit_code);
            let (status, body) = body_of(crm_error_response(&error)).await;
            assert_eq!(status, want_status);
            assert_eq!(
                body,
                serde_json::json!({"error": "crm failed", "code": "crm_code", "signed_out": signed_out})
            );
        }
    }

    #[test]
    fn storage_errors_map_to_upstream_classes() {
        assert_eq!(
            GlobalDbError::from(StorageError::NotSignedIn("x".to_string())),
            GlobalDbError::NotSignedIn("x".to_string())
        );
        assert_eq!(
            GlobalDbError::from(StorageError::GlobalDb {
                message: "m".to_string(),
                status: Some(409),
            }),
            GlobalDbError::Backend {
                message: "m".to_string(),
                status: Some(409),
            }
        );
        assert!(matches!(
            GlobalDbError::from(StorageError::Transport("t".to_string())),
            GlobalDbError::Transport(_)
        ));
        assert!(matches!(
            GlobalDbError::from(StorageError::message("m")),
            GlobalDbError::Other(_)
        ));
        assert!(GlobalDbError::conflict("dup").is_conflict());
    }
}
