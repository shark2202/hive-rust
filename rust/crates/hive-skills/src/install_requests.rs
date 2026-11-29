//! Pending skill-install requests (upstream `install_requests.py`).
//!
//! Trace: DATA-07. A queen cannot write into the shared library directly;
//! `write_skill(scope="global")` files a request in her session directory and
//! the user approves or denies it in the dashboard. Approving installs the
//! stored copy, not whatever the queen says later.

use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::overrides::utc_now;
use crate::pyutil::python_isoformat;
use crate::skill_writer::{SkillDraft, build_draft};

pub const FILE_NAME: &str = "skill_installs.json";
pub const STATUS_PENDING: &str = "pending";
pub const STATUS_APPROVED: &str = "approved";
pub const STATUS_DENIED: &str = "denied";

/// Supporting file stored with a request.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstallFile {
    pub path: String,
    pub content: String,
}

/// A pending or decided install request.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstallRequest {
    pub id: String,
    pub name: String,
    pub description: String,
    pub body: String,
    pub files: Vec<InstallFile>,
    pub requested_at: String,
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decided_at: Option<String>,
}

/// No request with that id in the session.
#[derive(Clone, Debug, Error, PartialEq, Eq)]
#[error("no skill install request {id}")]
pub struct RequestNotFound {
    pub id: String,
}

/// The request was already approved or denied.
#[derive(Clone, Debug, Error, PartialEq, Eq)]
#[error("skill install request {id} was already {status}")]
pub struct RequestDecided {
    pub id: String,
    pub status: String,
}

/// Lookup error for [`pending_request`].
#[derive(Debug, Error)]
pub enum RequestError {
    #[error(transparent)]
    NotFound(#[from] RequestNotFound),
    #[error(transparent)]
    Decided(#[from] RequestDecided),
}

static REQUEST_COUNTER: AtomicU64 = AtomicU64::new(0);

/// File a pending request; it replaces a pending one for the same skill name.
pub fn add_request(session_dir: &Path, draft: &SkillDraft) -> std::io::Result<InstallRequest> {
    let mut requests: Vec<InstallRequest> = load(session_dir)
        .into_iter()
        .filter(|request| !(request.status == STATUS_PENDING && request.name == draft.name))
        .collect();
    let request = InstallRequest {
        id: new_request_id(),
        name: draft.name.clone(),
        description: draft.description.clone(),
        body: draft.body.clone(),
        files: draft
            .files
            .iter()
            .map(|file| InstallFile {
                path: file.rel_path.clone(),
                content: file.content.clone(),
            })
            .collect(),
        requested_at: python_isoformat(utc_now()),
        status: STATUS_PENDING.to_string(),
        decided_at: None,
    };
    requests.push(request.clone());
    save(session_dir, &requests)?;
    Ok(request)
}

/// Requests the user hasn't decided yet, oldest first.
pub fn pending_requests(session_dir: &Path) -> Vec<InstallRequest> {
    load(session_dir)
        .into_iter()
        .filter(|request| request.status == STATUS_PENDING)
        .collect()
}

/// The pending request `request_id`.
pub fn pending_request(
    session_dir: &Path,
    request_id: &str,
) -> Result<InstallRequest, RequestError> {
    for request in load(session_dir) {
        if request.id == request_id {
            if request.status != STATUS_PENDING {
                return Err(RequestDecided {
                    id: request_id.to_string(),
                    status: request.status,
                }
                .into());
            }
            return Ok(request);
        }
    }
    Err(RequestNotFound {
        id: request_id.to_string(),
    }
    .into())
}

/// Record the user's decision on a pending request.
pub fn mark_decided(session_dir: &Path, request_id: &str, decision: &str) -> std::io::Result<()> {
    let mut requests = load(session_dir);
    let decided_at = python_isoformat(utc_now());
    for request in &mut requests {
        if request.id == request_id {
            request.status = decision.to_string();
            request.decided_at = Some(decided_at.clone());
        }
    }
    save(session_dir, &requests)
}

/// The skill a request installs (it was validated when filed).
pub fn draft_of(request: &InstallRequest) -> Result<SkillDraft, String> {
    let files = serde_json::Value::Array(
        request
            .files
            .iter()
            .map(|file| {
                serde_json::json!({
                    "path": file.path,
                    "content": file.content,
                })
            })
            .collect(),
    );
    build_draft(
        &request.name,
        &request.description,
        &request.body,
        Some(&files),
    )
    .map_err(|error| {
        format!(
            "skill install request {} is no longer a valid skill: {error}",
            request.id
        )
    })
}

fn install_requests_path(session_dir: &Path) -> std::path::PathBuf {
    session_dir.join(FILE_NAME)
}

fn load(session_dir: &Path) -> Vec<InstallRequest> {
    let Ok(text) = fs::read_to_string(install_requests_path(session_dir)) else {
        return Vec::new();
    };
    let Ok(serde_json::Value::Array(entries)) = serde_json::from_str::<serde_json::Value>(&text)
    else {
        return Vec::new();
    };
    entries
        .into_iter()
        .filter_map(|entry| {
            let map = entry.as_object()?;
            let id = map.get("id")?.as_str()?.to_string();
            let files = map
                .get("files")
                .and_then(serde_json::Value::as_array)
                .map(|items| {
                    items
                        .iter()
                        .filter_map(|item| {
                            let file = item.as_object()?;
                            Some(InstallFile {
                                path: file
                                    .get("path")
                                    .and_then(serde_json::Value::as_str)
                                    .unwrap_or_default()
                                    .to_string(),
                                content: file
                                    .get("content")
                                    .and_then(serde_json::Value::as_str)
                                    .unwrap_or_default()
                                    .to_string(),
                            })
                        })
                        .collect()
                })
                .unwrap_or_default();
            Some(InstallRequest {
                id,
                name: string_field(map, "name"),
                description: string_field(map, "description"),
                body: string_field(map, "body"),
                files,
                requested_at: string_field(map, "requested_at"),
                status: string_field(map, "status"),
                decided_at: map
                    .get("decided_at")
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_string),
            })
        })
        .collect()
}

fn string_field(map: &serde_json::Map<String, serde_json::Value>, key: &str) -> String {
    map.get(key)
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default()
        .to_string()
}

fn save(session_dir: &Path, requests: &[InstallRequest]) -> std::io::Result<()> {
    let data = serde_json::to_vec_pretty(requests).map_err(std::io::Error::other)?;
    hive_foundation::atomicfs::write_file(&install_requests_path(session_dir), &data, Some(0o644))
}

/// Opaque 32-hex-character request id.
///
/// Upstream uses `uuid.uuid4().hex`. The allowed dependency set for this crate
/// has no RNG crate, so this mixes wall-clock nanoseconds, the process id and
/// a per-process counter into 128 bits. It is unique, not cryptographic.
fn new_request_id() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let counter = u128::from(REQUEST_COUNTER.fetch_add(1, Ordering::Relaxed));
    let pid = u128::from(std::process::id());
    let mixed = nanos ^ (counter << 64) ^ (pid << 32);
    format!("{mixed:032x}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn draft(name: &str, body: &str) -> SkillDraft {
        let name = if name.is_empty() { "house-style" } else { name };
        let body = if body.is_empty() {
            "# House style\n\nLead with the answer.\n"
        } else {
            body
        };
        build_draft(name, "How Ava formats her reports.", body, None).unwrap()
    }

    // Parity: tests/test_skill_install_requests.py::test_a_new_request_replaces_the_pending_one_for_the_same_name
    #[test]
    fn new_request_replaces_pending_same_name() {
        let dir = tempfile::tempdir().unwrap();
        let first = add_request(dir.path(), &draft("", "")).unwrap();
        let other = add_request(dir.path(), &draft("other-skill", "")).unwrap();
        let second = add_request(dir.path(), &draft("", "# House style\n\nShorter.\n")).unwrap();

        let pending = pending_requests(dir.path());
        assert_eq!(pending.len(), 2);
        assert_eq!(pending[0].id, other.id);
        assert_eq!(pending[1].id, second.id);
        assert_ne!(first.id, second.id);
    }

    // Parity: tests/test_skill_install_requests.py::test_a_decided_request_is_no_longer_pending
    #[test]
    fn decided_request_is_not_pending() {
        let dir = tempfile::tempdir().unwrap();
        let request = add_request(dir.path(), &draft("", "")).unwrap();
        mark_decided(dir.path(), &request.id, STATUS_DENIED).unwrap();
        assert!(pending_requests(dir.path()).is_empty());
        let error = pending_request(dir.path(), &request.id).unwrap_err();
        assert!(matches!(error, RequestError::Decided(_)));
        assert!(error.to_string().contains("already denied"));
    }

    // Parity: tests/test_skill_install_requests.py::test_an_unknown_request_is_not_found
    #[test]
    fn unknown_request_is_not_found() {
        let dir = tempfile::tempdir().unwrap();
        let error = pending_request(dir.path(), "nope").unwrap_err();
        assert!(matches!(error, RequestError::NotFound(_)));
        assert!(error.to_string().contains("no skill install request nope"));
    }

    // Parity: tests/test_skill_install_requests.py::test_the_stored_copy_is_what_gets_installed
    #[test]
    fn stored_copy_is_what_gets_installed() {
        let dir = tempfile::tempdir().unwrap();
        let request = add_request(dir.path(), &draft("", "")).unwrap();
        let pending = pending_request(dir.path(), &request.id).unwrap();
        let installed = draft_of(&pending).unwrap();
        assert_eq!(installed.name, "house-style");
        assert_eq!(installed.body, "# House style\n\nLead with the answer.\n");
    }

    // Parity-exempt: the request-store JSON shape.
    #[test]
    fn store_json_shape() {
        let dir = tempfile::tempdir().unwrap();
        let request = add_request(dir.path(), &draft("", "")).unwrap();
        let text = fs::read_to_string(dir.path().join(FILE_NAME)).unwrap();
        for want in [
            format!("\"id\": \"{}\"", request.id),
            "\"name\": \"house-style\"".to_string(),
            "\"requested_at\": \"".to_string(),
            "\"status\": \"pending\"".to_string(),
            "\"files\": []".to_string(),
        ] {
            assert!(text.contains(&want), "store missing {want}:\n{text}");
        }
        assert!(!text.contains("decided_at"));
        assert_eq!(request.id.len(), 32);
        assert!(request.id.chars().all(|ch| ch.is_ascii_hexdigit()));
    }

    // Parity-exempt: permissive loading of a corrupt request store.
    #[test]
    fn load_is_permissive() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE_NAME);
        fs::write(&path, "{not json").unwrap();
        assert!(pending_requests(dir.path()).is_empty());

        fs::write(
            &path,
            r#"[
              {"id": "keep-me", "name": "a", "status": "pending"},
              {"name": "no-id"},
              7
            ]"#,
        )
        .unwrap();
        let pending = pending_requests(dir.path());
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].id, "keep-me");
        assert!(pending[0].files.is_empty());
    }

    #[test]
    fn add_request_stores_files() {
        let dir = tempfile::tempdir().unwrap();
        let value = serde_json::json!([{"path": "notes.md", "content": "n"}]);
        let draft = build_draft("demo", "desc", "body", Some(&value)).unwrap();
        let request = add_request(dir.path(), &draft).unwrap();
        assert_eq!(
            request.files,
            [InstallFile {
                path: "notes.md".into(),
                content: "n".into()
            }]
        );
        let reopened = pending_request(dir.path(), &request.id).unwrap();
        assert_eq!(reopened.files[0].path, "notes.md");
    }

    // Parity-exempt (R-013): the store is written as UTF-8, not \u escapes
    // (upstream json.dumps(..., ensure_ascii=False)).
    #[test]
    fn unicode_content_is_written_unescaped() {
        let dir = tempfile::tempdir().unwrap();
        let value = serde_json::json!([{"path": "notes.md", "content": "中文说明"}]);
        let draft = build_draft("unicode-notes", "说明", "正文", Some(&value)).unwrap();
        let request = add_request(dir.path(), &draft).unwrap();
        let text = fs::read_to_string(dir.path().join(FILE_NAME)).unwrap();
        assert!(text.contains("中文说明"), "{text}");
        assert!(!text.contains("\\u4e2d"), "{text}");
        let reopened = pending_request(dir.path(), &request.id).unwrap();
        assert_eq!(reopened.description, "说明");
        assert_eq!(reopened.files[0].content, "中文说明");
    }
}
