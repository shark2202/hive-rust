//! Attachment download and upload routes.
//!
//! Trace: SRV-10. Parity: `framework/server/routes_sessions.py` —
//! `handle_session_attachment`, `handle_upload_attachment`; reference
//! `go_hive/go-hive/internal/server/routes_session_attachment.go`.

use std::io::Write;
use std::path::{Path as FsPath, PathBuf};

use axum::extract::multipart::{Multipart, MultipartRejection};
use axum::extract::{Path, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};

use crate::attachments as helpers;
use crate::paths;
use crate::state::GroupState;

fn plain(status: StatusCode, body: &str) -> Response {
    (
        status,
        [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
        body.to_string(),
    )
        .into_response()
}

/// `GET /api/sessions/{session_id}/attachment/{filename}`.
pub async fn download(
    State(state): State<GroupState>,
    Path((session_id, filename)): Path<(String, String)>,
) -> Response {
    if filename.contains('/') || filename.contains('\\') || filename.contains("..") {
        return plain(StatusCode::BAD_REQUEST, "Invalid filename");
    }
    let session_dirs = match paths::iter_queen_session_dirs(&state.home, &session_id) {
        Ok(dirs) => dirs,
        Err(_) => return plain(StatusCode::BAD_REQUEST, "Invalid session id"),
    };
    let session_dirs = if session_dirs.is_empty() {
        match paths::find_queen_session_dir(&state.home, &session_id) {
            Ok(dir) => vec![dir],
            Err(_) => return plain(StatusCode::NOT_FOUND, "Attachment not found"),
        }
    } else {
        session_dirs
    };

    let mut found: Option<PathBuf> = None;
    'outer: for session_dir in &session_dirs {
        for candidate_dir in helpers::candidate_dirs(session_dir) {
            if let Some(resolved) =
                helpers::resolve_attachment(&state.home.root, &candidate_dir, &filename)
            {
                found = Some(resolved);
                break 'outer;
            }
        }
    }
    if found.is_none()
        && let Some(runtime) = &state.live
        && let Some(live) = runtime.get(&session_id)
        && let Some(queen_dir) = &live.queen_dir
    {
        for candidate_dir in helpers::candidate_dirs(queen_dir) {
            if let Some(resolved) =
                helpers::resolve_attachment(&state.home.root, &candidate_dir, &filename)
            {
                found = Some(resolved);
                break;
            }
        }
    }

    let Some(path) = found else {
        return plain(StatusCode::NOT_FOUND, "Attachment not found");
    };
    let Ok(bytes) = std::fs::read(&path) else {
        return plain(StatusCode::NOT_FOUND, "Attachment not found");
    };
    let content_type = helpers::mime_for(&path);
    ([(header::CONTENT_TYPE, content_type)], bytes).into_response()
}

fn read_prefix(path: &FsPath, limit: usize) -> Option<Vec<u8>> {
    use std::io::Read;
    let file = std::fs::File::open(path).ok()?;
    let mut buffer = Vec::with_capacity(limit.min(64 * 1024));
    file.take(limit as u64).read_to_end(&mut buffer).ok()?;
    Some(buffer)
}

fn create_attachment(dir: &FsPath, base: &str) -> std::io::Result<(String, std::fs::File)> {
    let mut filename = hive_foundation::attachments::disambiguate_filename(dir, base);
    for _ in 0..2 {
        let mut options = std::fs::OpenOptions::new();
        options.create_new(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            // Parity-exempt: deterministic owner-only mode for uploads. Python
            // inherits the process umask (usually 0644); the Go port hardens
            // this to 0600 and session transcripts are 0600 everywhere else.
            options.mode(0o600);
        }
        match options.open(dir.join(&filename)) {
            Ok(file) => return Ok((filename, file)),
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
                filename = hive_foundation::attachments::disambiguate_filename(dir, base);
            }
            Err(err) => return Err(err),
        }
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::AlreadyExists,
        "could not choose an attachment filename",
    ))
}

fn multipart_failure(status: StatusCode) -> Response {
    if status == StatusCode::PAYLOAD_TOO_LARGE {
        (
            StatusCode::PAYLOAD_TOO_LARGE,
            axum::Json(json!({"error": "attachment too large"})),
        )
            .into_response()
    } else {
        (
            StatusCode::BAD_REQUEST,
            axum::Json(json!({"error": "expected a 'file' field"})),
        )
            .into_response()
    }
}

/// `POST /api/sessions/{session_id}/upload-attachment`.
pub async fn upload(
    State(state): State<GroupState>,
    Path(session_id): Path<String>,
    multipart: Result<Multipart, MultipartRejection>,
) -> Response {
    let Some(live) = state
        .live
        .as_ref()
        .and_then(|runtime| runtime.get(&session_id))
    else {
        return (
            StatusCode::NOT_FOUND,
            axum::Json(json!({"error": "session not found"})),
        )
            .into_response();
    };

    let queen_dir = match live.queen_dir.clone() {
        Some(dir) => dir,
        None => {
            let resume_id = live
                .queen_resume_from
                .clone()
                .filter(|id| !id.is_empty())
                .unwrap_or_else(|| session_id.clone());
            match paths::find_queen_session_dir(&state.home, &resume_id) {
                Ok(dir) => dir,
                Err(_) => {
                    return (
                        StatusCode::NOT_FOUND,
                        axum::Json(json!({"error": "session not found"})),
                    )
                        .into_response();
                }
            }
        }
    };
    let Some(storage_root) = helpers::resolve_storage_root(&state.home.root, &queen_dir) else {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            axum::Json(json!({"error": "could not create attachment directory"})),
        )
            .into_response();
    };
    let attachments_dir = storage_root.join("data").join("attachments");
    if std::fs::create_dir_all(&attachments_dir).is_err() {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            axum::Json(json!({"error": "could not create attachment directory"})),
        )
            .into_response();
    }

    let mut multipart = match multipart {
        Ok(multipart) => multipart,
        // A non-multipart request is the upstream "expected a 'file' field"
        // 400. Body-limit violations surface as `MultipartError` below.
        Err(_) => return multipart_failure(StatusCode::BAD_REQUEST),
    };
    let field = match multipart.next_field().await {
        Ok(Some(field)) => field,
        Ok(None) => return multipart_failure(StatusCode::BAD_REQUEST),
        Err(err) => return multipart_failure(err.status()),
    };
    if field.name() != Some("file") {
        return multipart_failure(StatusCode::BAD_REQUEST);
    }

    let original_name = field
        .file_name()
        .filter(|name| !name.is_empty())
        .unwrap_or("upload")
        .to_string();
    let content_type = field
        .content_type()
        .unwrap_or("application/octet-stream")
        .to_string();
    let extension = helpers::upload_extension(&content_type, &original_name);
    let base =
        hive_foundation::attachments::sanitize_basename(&original_name, Some(&extension), "upload");
    let (filename, mut file) = match create_attachment(&attachments_dir, &base) {
        Ok(created) => created,
        Err(_) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                axum::Json(json!({"error": "could not save attachment"})),
            )
                .into_response();
        }
    };
    let stored_path = attachments_dir.join(&filename);

    let mut field = field;
    let mut written: u64 = 0;
    loop {
        match field.chunk().await {
            Ok(Some(chunk)) => {
                written = written.saturating_add(chunk.len() as u64);
                if written > hive_server::MAX_ATTACHMENT_UPLOAD_BYTES as u64 {
                    drop(file);
                    let _ = std::fs::remove_file(&stored_path);
                    return (
                        StatusCode::PAYLOAD_TOO_LARGE,
                        axum::Json(json!({"error": "attachment too large"})),
                    )
                        .into_response();
                }
                if file.write_all(&chunk).is_err() {
                    drop(file);
                    let _ = std::fs::remove_file(&stored_path);
                    return (
                        StatusCode::INTERNAL_SERVER_ERROR,
                        axum::Json(json!({"error": "could not save attachment"})),
                    )
                        .into_response();
                }
            }
            Ok(None) => break,
            Err(err) => {
                drop(file);
                let _ = std::fs::remove_file(&stored_path);
                return multipart_failure(err.status());
            }
        }
    }
    if file.flush().is_err() {
        drop(file);
        let _ = std::fs::remove_file(&stored_path);
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            axum::Json(json!({"error": "could not save attachment"})),
        )
            .into_response();
    }
    drop(file);

    let size = std::fs::metadata(&stored_path)
        .map(|meta| meta.len())
        .unwrap_or(0);
    let extracted_text = if extension == ".pdf" {
        // Parity gap: upstream runs pdfplumber on PDFs up to 10 MB. This port
        // has no PDF parser dependency yet, so the preview stays empty (a
        // parse failure upstream also yields empty text; the file is intact).
        let _ = size;
        String::new()
    } else if extension == ".csv" {
        std::fs::read(&stored_path)
            .map(|bytes| helpers::csv_preview(&bytes, &original_name))
            .unwrap_or_default()
    } else if hive_foundation::attachments::text_ext_to_mime(&extension).is_some()
        && extension != ".svg"
    {
        // Bounded read: the preview needs at most CAP+1 characters (≤ 4 bytes
        // each), never the whole upload.
        read_prefix(&stored_path, helpers::TEXT_PREVIEW_CAP_CHARS * 4 + 4)
            .map(|bytes| helpers::text_preview(&bytes))
            .unwrap_or_default()
    } else {
        String::new()
    };

    let response = json!({
        "filename": filename,
        "path": format!("data/attachments/{filename}"),
        "session_id": session_id,
        "content_type": content_type,
        "original_name": original_name,
        "extracted_text": extracted_text,
        "page_images": Vec::<Value>::new(),
    });
    axum::Json(response).into_response()
}
