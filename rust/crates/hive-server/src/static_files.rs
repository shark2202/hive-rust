//! Static dashboard hosting with the upstream SPA fallback.
//!
//! Trace: SRV-02, SRV-12. Parity: `framework/server/app.py::{frontend_dist_dir,
//! _setup_static_serving, handle_spa}`; reference
//! `go_hive/go-hive/internal/server/app.go` (`handleSPA`).
//!
//! Contract (pinned by upstream tests):
//!
//! * A regular file inside the resolved dist directory is served as-is, with
//!   its guessed content type.
//! * Every other GET/HEAD path — a missing asset, a client-side route, an
//!   unregistered `/api/*` URL — answers `index.html` (200). The API no-store
//!   middleware still stamps `Cache-Control: no-store` for `/api/` paths.
//! * A path resolving outside the dist directory (traversal or symlink) is
//!   not a file to serve and therefore falls back to `index.html`.
//! * With no dist directory at all there is no catch-all: unknown paths answer
//!   upstream's plain `404: Not Found`.

use std::path::{Component, Path, PathBuf};

use axum::body::{Body, Bytes};
use axum::extract::{Request, State};
use axum::http::{HeaderValue, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use chrono::{DateTime, Utc};

use crate::app::AppState;

/// A resolved, canonicalised `frontend/dist` tree.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FrontendDist {
    root: PathBuf,
    index: PathBuf,
}

impl FrontendDist {
    /// Resolve `dir` if it contains an `index.html` (Python's
    /// `frontend_dist_dir` requirement).
    pub fn resolve(dir: impl AsRef<Path>) -> Option<Self> {
        let dir = dir.as_ref();
        let index = dir.join("index.html");
        if !index.is_file() {
            return None;
        }
        let root = dir.canonicalize().ok()?;
        let index = index.canonicalize().ok()?;
        Some(Self { root, index })
    }

    /// Upstream's candidate list: `./frontend/dist`, `./core/frontend/dist`,
    /// beside the binary, and one level above it (installed layouts). The first
    /// directory with an `index.html` wins (parity: `frontend_dist_dir`).
    pub fn discover() -> Option<Self> {
        let exe_dir = std::env::current_exe()
            .ok()
            .and_then(|exe| exe.parent().map(Path::to_path_buf));
        Self::discover_with(Path::new("."), exe_dir.as_deref())
    }

    /// Candidate resolution with explicit roots (tests avoid changing cwd).
    pub fn discover_with(cwd: &Path, exe_dir: Option<&Path>) -> Option<Self> {
        let mut candidates = vec![cwd.join("frontend/dist"), cwd.join("core/frontend/dist")];
        if let Some(dir) = exe_dir {
            candidates.push(dir.join("frontend/dist"));
            candidates.push(dir.join("../frontend/dist"));
            candidates.push(dir.join("../core/frontend/dist"));
        }
        candidates.into_iter().find_map(Self::resolve)
    }

    /// Canonical dist root.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Canonical `index.html`.
    pub fn index(&self) -> &Path {
        &self.index
    }

    /// Serve one request path with the SPA fallback.
    pub async fn serve(&self, method: &Method, raw_path: &str) -> Response {
        if let Some(relative) = safe_relative_path(raw_path) {
            let candidate = self.root.join(relative);
            if let Ok(canonical) = tokio::fs::canonicalize(&candidate).await
                && canonical.starts_with(&self.root)
                && let Ok(metadata) = tokio::fs::metadata(&canonical).await
                && metadata.is_file()
            {
                return file_response(canonical, method, Some(metadata.len())).await;
            }
        }
        file_response(self.index.clone(), method, None).await
    }
}

/// Decode `%XX` escapes and reject NUL bytes; returns a path relative to the
/// dist root (leading separators stripped, parent segments preserved so the
/// canonicalise check can reject them).
pub fn safe_relative_path(raw_path: &str) -> Option<PathBuf> {
    let decoded = percent_decode(raw_path.trim_start_matches('/'))?;
    if decoded.contains('\0') {
        return None;
    }
    let without_leading = decoded.trim_start_matches(['/', '\\']);
    if without_leading.is_empty() {
        return None;
    }
    let path = PathBuf::from(without_leading);
    // `Path::join` with an absolute path discards the root; strip it instead.
    let mut relative = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Normal(part) => relative.push(part),
            Component::ParentDir => relative.push(".."),
            Component::CurDir => {}
            Component::RootDir | Component::Prefix(_) => {}
        }
    }
    if relative.as_os_str().is_empty() {
        None
    } else {
        Some(relative)
    }
}

fn percent_decode(input: &str) -> Option<String> {
    let bytes = input.as_bytes();
    let mut output = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            let high = *bytes.get(index + 1)?;
            let low = *bytes.get(index + 2)?;
            let high = (high as char).to_digit(16)?;
            let low = (low as char).to_digit(16)?;
            output.push((high * 16 + low) as u8);
            index += 3;
        } else {
            output.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8(output).ok()
}

async fn file_response(path: PathBuf, method: &Method, known_len: Option<u64>) -> Response {
    let metadata = match tokio::fs::metadata(&path).await {
        Ok(metadata) => metadata,
        Err(_) => return not_found_text(),
    };
    let length = known_len.unwrap_or(metadata.len());
    let body = if method == Method::HEAD {
        Body::empty()
    } else {
        match tokio::fs::read(&path).await {
            Ok(bytes) => Body::from(Bytes::from(bytes)),
            Err(_) => return not_found_text(),
        }
    };
    let mut builder = Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, content_type_for(&path))
        .header(header::CONTENT_LENGTH, length)
        .header(header::ACCEPT_RANGES, "bytes");
    if let Ok(modified) = metadata.modified() {
        let stamp: DateTime<Utc> = modified.into();
        builder = builder.header(
            header::LAST_MODIFIED,
            stamp.format("%a, %d %b %Y %H:%M:%S GMT").to_string(),
        );
    }
    builder
        .body(body)
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

/// Upstream's plain-text 404 (`aiohttp` default body).
pub fn not_found_text() -> Response {
    (
        StatusCode::NOT_FOUND,
        [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
        "404: Not Found",
    )
        .into_response()
}

/// 405 for a non-GET method when the SPA catch-all exists (upstream registers
/// the catch-all for GET only, so aiohttp answers 405 for the path).
pub fn method_not_allowed_text() -> Response {
    let mut response = (
        StatusCode::METHOD_NOT_ALLOWED,
        [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
        "405: Method Not Allowed",
    )
        .into_response();
    response
        .headers_mut()
        .insert(header::ALLOW, HeaderValue::from_static("GET, HEAD"));
    response
}

/// `Router::fallback` handler: SPA catch-all or plain 404.
pub async fn spa_fallback(State(state): State<AppState>, request: Request) -> Response {
    let Some(dist) = state.frontend_dist.as_ref() else {
        return not_found_text();
    };
    let method = request.method().clone();
    if method != Method::GET && method != Method::HEAD {
        return method_not_allowed_text();
    }
    dist.serve(&method, request.uri().path()).await
}

/// Minimal extension → media-type map (the `mimetypes` subset the dashboard
/// ships). Unknown extensions are `application/octet-stream`, like Python's
/// fallback and Go's `http.ServeFile`.
pub fn content_type_for(path: &Path) -> &'static str {
    let extension = path
        .extension()
        .and_then(|value| value.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    match extension.as_str() {
        "html" | "htm" => "text/html; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "json" | "map" => "application/json",
        "txt" | "md" => "text/plain; charset=utf-8",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "ico" => "image/x-icon",
        "woff" => "font/woff",
        "woff2" => "font/woff2",
        "ttf" => "font/ttf",
        "otf" => "font/otf",
        "wasm" => "application/wasm",
        "pdf" => "application/pdf",
        "mp4" => "video/mp4",
        "webm" => "video/webm",
        "xml" => "application/xml",
        _ => "application/octet-stream",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn discover_checks_cwd_then_checkout_and_binary_layouts() {
        let temp = tempfile::tempdir().unwrap();
        let cwd = temp.path().join("repo");
        let dist = cwd.join("core/frontend/dist");
        std::fs::create_dir_all(&dist).unwrap();
        std::fs::write(dist.join("index.html"), "<html></html>").unwrap();

        // core/frontend/dist (real checkout layout).
        let found = FrontendDist::discover_with(&cwd, None).expect("checkout dist");
        assert_eq!(found.root(), dist.canonicalize().unwrap());

        // cwd/frontend/dist wins when both exist.
        let primary = cwd.join("frontend/dist");
        std::fs::create_dir_all(&primary).unwrap();
        std::fs::write(primary.join("index.html"), "<html></html>").unwrap();
        let found = FrontendDist::discover_with(&cwd, None).expect("primary dist");
        assert_eq!(found.root(), primary.canonicalize().unwrap());

        // Binary-adjacent layout when cwd has no dist.
        let exe_dir = temp.path().join("bin");
        let beside = exe_dir.join("frontend/dist");
        std::fs::create_dir_all(&beside).unwrap();
        std::fs::write(beside.join("index.html"), "<html></html>").unwrap();
        let empty = temp.path().join("empty");
        std::fs::create_dir_all(&empty).unwrap();
        let found = FrontendDist::discover_with(&empty, Some(&exe_dir)).expect("beside binary");
        assert_eq!(found.root(), beside.canonicalize().unwrap());
    }

    #[test]
    fn content_types_cover_dashboard_assets() {
        assert!(content_type_for(Path::new("index.html")).starts_with("text/html"));
        assert!(content_type_for(Path::new("app.js")).contains("javascript"));
        assert_eq!(
            content_type_for(Path::new("style.css")),
            "text/css; charset=utf-8"
        );
        assert_eq!(content_type_for(Path::new("logo.svg")), "image/svg+xml");
        assert_eq!(
            content_type_for(Path::new("blob.unknownext")),
            "application/octet-stream"
        );
    }

    #[test]
    fn percent_decoding() {
        assert_eq!(
            percent_decode("assets/app.js").as_deref(),
            Some("assets/app.js")
        );
        assert_eq!(percent_decode("a%20b").as_deref(), Some("a b"));
        assert_eq!(
            percent_decode("%2e%2e/secret").as_deref(),
            Some("../secret")
        );
        assert_eq!(percent_decode("%zz"), None);
        assert_eq!(percent_decode("%2"), None);
    }

    #[test]
    fn relative_paths_are_neutralised() {
        assert_eq!(
            safe_relative_path("/assets/app.js"),
            Some(PathBuf::from("assets/app.js"))
        );
        assert_eq!(safe_relative_path("/"), None);
        assert_eq!(
            safe_relative_path("/%2e%2e/secret"),
            Some(PathBuf::from("../secret"))
        );
        assert_eq!(safe_relative_path("/a//b"), Some(PathBuf::from("a/b")));
    }

    #[test]
    fn resolve_requires_index_html() {
        let dir = tempfile::tempdir().unwrap();
        assert!(FrontendDist::resolve(dir.path()).is_none());
        std::fs::write(dir.path().join("index.html"), "hi").unwrap();
        let dist = FrontendDist::resolve(dir.path()).expect("dist");
        assert!(dist.index().ends_with("index.html"));
    }
}
