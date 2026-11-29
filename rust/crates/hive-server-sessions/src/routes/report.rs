//! `POST /api/sessions/{session_id}/report-bundle`.
//!
//! Trace: SRV-10. Parity: `framework/server/routes_sessions.py` —
//! `handle_report_session_bundle`; reference
//! `go_hive/go-hive/internal/server/routes_session_report.go`.

use axum::Json;
use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};

use crate::paths;
use crate::report::{
    SEVERITIES, build_session_report_bundle, sha256_hex, write_user_report_marker,
};
use crate::state::GroupState;
use crate::util::truthy;

fn py_str_or_empty(value: Option<&Value>) -> String {
    match value {
        None | Some(Value::Null) => String::new(),
        Some(value) if !truthy(value) => String::new(),
        Some(Value::String(text)) => text.clone(),
        Some(Value::Bool(flag)) => {
            if *flag {
                "True".to_string()
            } else {
                "False".to_string()
            }
        }
        Some(other) => other.to_string(),
    }
}

/// Build, hash and persist a report bundle for the session.
pub async fn report_bundle(
    State(state): State<GroupState>,
    Path(session_id): Path<String>,
    body: Bytes,
) -> Response {
    let live = state
        .live
        .as_ref()
        .and_then(|runtime| runtime.get(&session_id));
    let storage_id = live
        .as_ref()
        .map(|session| {
            session
                .queen_resume_from
                .clone()
                .filter(|id| !id.is_empty())
                .unwrap_or_else(|| session.id.clone())
        })
        .unwrap_or_else(|| session_id.clone());
    if !paths::valid_session_segment(&storage_id) {
        return crate::routes::ApiError::bad_request("Invalid session id").into_response();
    }

    let folder = match live.as_ref().and_then(|session| session.queen_dir.clone()) {
        Some(dir) => dir,
        None => match paths::find_queen_session_dir(&state.home, &storage_id) {
            Ok(dir) => dir,
            Err(_) => {
                return crate::routes::ApiError::bad_request("Invalid session id").into_response();
            }
        },
    };
    if !folder.exists() {
        return crate::routes::ApiError::not_found("session folder not found").into_response();
    }

    let body = serde_json::from_slice::<Value>(&body).unwrap_or(Value::Null);
    let body = body.as_object();
    let description = py_str_or_empty(body.and_then(|body| body.get("description")));
    let mut severity = py_str_or_empty(body.and_then(|body| body.get("severity")));
    if severity.is_empty() {
        severity = "medium".to_string();
    }
    if !SEVERITIES.contains(&severity.as_str()) {
        severity = "medium".to_string();
    }

    let marker = match write_user_report_marker(&folder, &description, &severity) {
        Ok(marker) => marker,
        Err(err) => {
            return crate::routes::ApiError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                err.to_string(),
            )
            .into_response();
        }
    };
    let (bundle, stats) = match build_session_report_bundle(
        &folder,
        &storage_id,
        &description,
        &severity,
        Some(&marker),
    ) {
        Ok(result) => result,
        Err(err) => {
            return crate::routes::ApiError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                err.to_string(),
            )
            .into_response();
        }
    };

    let reports_dir = std::env::temp_dir().join("hive-session-reports");
    if std::fs::create_dir_all(&reports_dir).is_err() {
        return crate::routes::ApiError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "could not create report directory",
        )
        .into_response();
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&reports_dir, std::fs::Permissions::from_mode(0o700));
    }
    let filename = format!(
        "report_{}_{}.tar.gz",
        chrono::Local::now().format("%Y%m%d_%H%M%S"),
        storage_id
    );
    let bundle_path = reports_dir.join(&filename);
    let write_result = {
        let mut options = std::fs::OpenOptions::new();
        options.create(true).truncate(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        options
            .open(&bundle_path)
            .and_then(|mut file| std::io::Write::write_all(&mut file, &bundle))
    };
    if let Err(err) = write_result {
        return crate::routes::ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, err.to_string())
            .into_response();
    }

    Json(json!({
        "ok": true,
        "filename": filename,
        "bundle_path": bundle_path,
        "size": bundle.len(),
        "sha256": sha256_hex(&bundle),
        "content_type": "application/gzip",
        "marker": marker,
        "stats": {
            "files": stats.files,
            "text_files": stats.text_files,
            "binary_files": stats.binary_files,
            "binary_omitted": stats.binary_omitted,
            "images_stripped": stats.images_stripped,
        },
    }))
    .into_response()
}
