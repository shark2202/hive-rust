//! User-profile and avatar routes.
//!
//! Trace: SRV-05. Upstream: `framework/server/routes_config.py`
//! (`handle_get_profile`, `handle_update_profile`, `handle_upload_user_avatar`,
//! `handle_get_user_avatar`). Reference: `go_hive/.../profile.go`.
//!
//! The profile is stored under `user_profile` in `configuration.json`; the
//! avatar is `avatar.{jpg,png,webp}` beside it. The memory mirror is a runtime
//! hook: upstream treats it as best-effort and never fails the request.

use axum::body::{Body, Bytes};
use axum::extract::{Multipart, State};
use axum::http::{StatusCode, header};
use axum::response::Response;
use serde_json::{Map, Value, json};

use crate::config::normalize_prompt_sort;
use crate::py;
use crate::responses::{bad_request, internal, json as json_response, not_found, parse_json};
use crate::state::GroupState;

/// Largest accepted avatar (2 MiB).
pub const MAX_AVATAR_BYTES: usize = 2 * 1024 * 1024;

/// Allowed content type → extension.
const ALLOWED_AVATAR_TYPES: &[(&str, &str)] = &[
    ("image/jpeg", ".jpg"),
    ("image/png", ".png"),
    ("image/webp", ".webp"),
];

const AVATAR_PROBE_ORDER: &[&str] = &[".jpg", ".png", ".webp"];

fn profile_value(profile: &Map<String, Value>, key: &str) -> Value {
    profile
        .get(key)
        .cloned()
        .unwrap_or_else(|| Value::String(String::new()))
}

fn profile_body(profile: &Map<String, Value>) -> Value {
    json!({
        "displayName": profile_value(profile, "displayName"),
        "about": profile_value(profile, "about"),
        "theme": profile_value(profile, "theme"),
        "density": profile_value(profile, "density"),
        "prompt_library_sort": normalize_prompt_sort(profile.get("prompt_library_sort"))
            .unwrap_or(Value::Null),
    })
}

/// Parity: `handle_get_profile`.
pub async fn get_profile(State(state): State<GroupState>) -> Response {
    let config = state.config();
    let profile = match config.get("user_profile") {
        None => Map::new(),
        Some(Value::Object(profile)) => profile.clone(),
        Some(_) => return internal(),
    };
    json_response(StatusCode::OK, profile_body(&profile))
}

/// Parity: `handle_update_profile`.
pub async fn update_profile(State(state): State<GroupState>, body: Bytes) -> Response {
    let value = match parse_json(&body) {
        Some(value) => value,
        None => return bad_request("Invalid JSON body"),
    };
    let Value::Object(body) = value else {
        // Upstream's `body.get` fails for a non-object body (500).
        return internal();
    };

    let write = state.mutate_config(|config| {
        let mut profile = match config.get("user_profile") {
            None => Map::new(),
            Some(Value::Object(profile)) => profile.clone(),
            Some(_) => return Err(Box::new(internal())),
        };

        if let Some(value) = body.get("displayName") {
            profile.insert(
                "displayName".into(),
                Value::String(py::py_str(value).trim().to_string()),
            );
        }
        if let Some(value) = body.get("about") {
            profile.insert(
                "about".into(),
                Value::String(py::py_str(value).trim().to_string()),
            );
        }
        if let Some(theme) = body.get("theme").and_then(Value::as_str)
            && (theme == "light" || theme == "dark")
        {
            profile.insert("theme".into(), Value::String(theme.to_string()));
        }
        if let Some(density) = body.get("density").and_then(Value::as_str)
            && (density == "spacious" || density == "compact")
        {
            profile.insert("density".into(), Value::String(density.to_string()));
        }
        if let Some(Value::Object(incoming)) = body.get("prompt_library_sort") {
            let mut current = normalize_prompt_sort(profile.get("prompt_library_sort"))
                .and_then(|value| value.as_object().cloned())
                .unwrap_or_default();
            for key in ["my", "community"] {
                if let Some(Value::String(value)) = incoming.get(key)
                    && matches!(value.as_str(), "date" | "name" | "popular")
                {
                    current.insert(key.to_string(), Value::String(value.clone()));
                }
            }
            if !current.is_empty() {
                profile.insert("prompt_library_sort".into(), Value::Object(current));
            }
        }
        config.insert("user_profile".into(), Value::Object(profile.clone()));
        Ok(profile)
    });

    let profile = match write {
        Ok(profile) => profile,
        Err(response) => return *response,
    };
    state.runtime().sync_user_profile_memory(
        profile.get("displayName").unwrap_or(&Value::Null),
        profile.get("about").unwrap_or(&Value::Null),
    );
    json_response(StatusCode::OK, profile_body(&profile))
}

fn content_type_for_extension(ext: &str) -> &'static str {
    match ext {
        ".jpg" => "image/jpeg",
        ".png" => "image/png",
        ".webp" => "image/webp",
        _ => "application/octet-stream",
    }
}

/// Parity: `handle_upload_user_avatar`.
pub async fn upload_avatar(
    State(state): State<GroupState>,
    multipart: Option<Multipart>,
) -> Response {
    let Some(mut multipart) = multipart else {
        return bad_request("Expected a file field named 'avatar'");
    };
    let field = match multipart.next_field().await {
        Ok(Some(field)) => field,
        _ => return bad_request("Expected a file field named 'avatar'"),
    };
    if field.name() != Some("avatar") {
        return bad_request("Expected a file field named 'avatar'");
    }

    let content_type = field
        .content_type()
        .unwrap_or("application/octet-stream")
        .to_string();
    let Some((_, ext)) = ALLOWED_AVATAR_TYPES
        .iter()
        .find(|(allowed, _)| *allowed == content_type)
    else {
        return bad_request(format!(
            "Unsupported image type: {content_type}. Use JPEG, PNG, or WebP."
        ));
    };

    let mut data = Vec::new();
    let mut field = field;
    loop {
        match field.chunk().await {
            Ok(Some(chunk)) => {
                data.extend_from_slice(&chunk);
                if data.len() > MAX_AVATAR_BYTES {
                    return bad_request("Image too large. Maximum size is 2 MB.");
                }
            }
            Ok(None) => break,
            Err(_) => return internal(),
        }
    }
    if data.is_empty() {
        return bad_request("Empty file");
    }

    let root = &state.home().root;
    if let Ok(entries) = std::fs::read_dir(root) {
        for entry in entries.flatten() {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if name.starts_with("avatar.") {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }
    let path = root.join(format!("avatar{ext}"));
    if std::fs::write(&path, &data).is_err() {
        return internal();
    }
    json_response(
        StatusCode::OK,
        json!({"avatar_url": "/api/config/profile/avatar"}),
    )
}

/// Parity: `handle_get_user_avatar`.
pub async fn get_avatar(State(state): State<GroupState>) -> Response {
    for ext in AVATAR_PROBE_ORDER {
        let path = state.home().root.join(format!("avatar{ext}"));
        if path.is_file()
            && let Ok(bytes) = std::fs::read(&path)
        {
            return Response::builder()
                .status(StatusCode::OK)
                .header(header::CONTENT_TYPE, content_type_for_extension(ext))
                .header(header::CACHE_CONTROL, "public, max-age=3600")
                .body(Body::from(bytes))
                .unwrap_or_else(|_| internal());
        }
    }
    not_found("No avatar found")
}
