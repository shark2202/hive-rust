//! `ColonyBinding` and resume-colony derivation.
//!
//! Trace: RT-12, RT-11. Parity: `framework/host/colony_binding.py` and
//! `framework/server/session_manager.py` (`derive_resume_colony_id`);
//! reference `go_hive/go-hive/internal/colony/resume.go`.
//!
//! [`ColonyBinding`] itself lives in `hive-tracker` because tracker tools are
//! its primary consumer; this module re-exports it and adds the hive-home
//! factory (`for_name`) plus the session-directory resume walk.

use std::fs;
use std::path::{Path, PathBuf};

use hive_home::Home;
use hive_tracker::binding::ColonyBinding;

pub use hive_tracker::binding::binding_from_input_data;

/// Resolve the standard on-disk paths for `name` without creating anything.
///
/// Parity: `ColonyBinding.for_name` — the caller already knows the colony
/// exists; provisioning the tracker DB is `ensure_tracker_db`'s job.
pub fn binding_for_name(home: &Home, name: &str) -> ColonyBinding {
    ColonyBinding {
        name: name.to_string(),
        dir: home.colony_dir(name),
        tracker_db: home.colony_tracker_db_path(name),
    }
}

/// Parse a binding from its `input_data` JSON object shape.
///
/// Returns `None` for malformed input, an empty name, or non-string paths.
pub fn binding_from_value(value: &serde_json::Value) -> Option<ColonyBinding> {
    let object = value.as_object()?;
    let binding: ColonyBinding =
        serde_json::from_value(serde_json::Value::Object(object.clone())).ok()?;
    if binding.name.is_empty() {
        return None;
    }
    Some(binding)
}

fn sorted_dir_names(root: &Path) -> Vec<String> {
    let Ok(entries) = fs::read_dir(root) else {
        return Vec::new();
    };
    let mut names: Vec<String> = entries
        .filter_map(Result::ok)
        .filter(|entry| entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false))
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

fn path_exists(path: &Path) -> bool {
    path.exists()
}

/// Every on-disk session directory for `session_id`, DM and colony ones.
pub fn iter_queen_session_dirs(home: &Home, session_id: &str) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for queen in sorted_dir_names(&home.queens_dir()) {
        let candidate = home
            .queens_dir()
            .join(&queen)
            .join("sessions")
            .join(session_id);
        if path_exists(&candidate) {
            out.push(candidate);
        }
    }
    for colony in sorted_dir_names(&home.colonies_dir()) {
        let queens_root = home.colonies_dir().join(&colony).join("queens");
        for queen in sorted_dir_names(&queens_root) {
            let candidate = queens_root.join(&queen).join("sessions").join(session_id);
            if path_exists(&candidate) {
                out.push(candidate);
            }
        }
    }
    out
}

/// The colony slug owning `session_dir`, when the path sits under a
/// `colonies/<slug>/...` subtree.
pub fn colony_id_for_session_dir(session_dir: &Path) -> Option<String> {
    let mut dir = session_dir.to_path_buf();
    loop {
        let parent = dir.parent()?;
        if parent == dir {
            return None;
        }
        if parent.file_name().and_then(|name| name.to_str()) == Some("colonies") {
            return dir
                .file_name()
                .map(|name| name.to_string_lossy().into_owned());
        }
        dir = parent.to_path_buf();
    }
}

/// Derive the colony owning a session id from the standard `~/.hive` layout.
///
/// Parity: `derive_resume_colony_id`. DM sessions yield `None`; a colony
/// session wins even when a DM shadow directory exists for the same id.
pub fn derive_resume_colony_id(home: &Home, session_id: &str) -> Option<String> {
    for candidate in iter_queen_session_dirs(home, session_id) {
        if let Some(colony) = colony_id_for_session_dir(&candidate) {
            return Some(colony);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    const SESSION: &str = "session_20260719_121546_afe89313";

    fn home() -> (TempDir, Home) {
        let temp = TempDir::new().unwrap_or_else(|error| panic!("temp: {error}"));
        let home = Home::new(temp.path().to_path_buf());
        (temp, home)
    }

    fn make_colony_session(home: &Home, colony: &str, queen: &str, sid: &str) {
        let dir = home
            .colonies_dir()
            .join(colony)
            .join("queens")
            .join(queen)
            .join("sessions")
            .join(sid);
        fs::create_dir_all(dir).unwrap_or_else(|error| panic!("mkdir: {error}"));
    }

    fn make_dm_session(home: &Home, queen: &str, sid: &str) {
        let dir = home.queens_dir().join(queen).join("sessions").join(sid);
        fs::create_dir_all(dir).unwrap_or_else(|error| panic!("mkdir: {error}"));
    }

    // Parity: test_derive_resume_colony_id.py
    #[test]
    fn colony_session_resolves_to_its_colony() {
        let (_temp, home) = home();
        make_colony_session(&home, "email_reply", "queen_outbound", SESSION);
        assert_eq!(
            derive_resume_colony_id(&home, SESSION).as_deref(),
            Some("email_reply")
        );
    }

    #[test]
    fn dm_session_yields_none() {
        let (_temp, home) = home();
        make_dm_session(&home, "queen_outbound", SESSION);
        assert_eq!(derive_resume_colony_id(&home, SESSION), None);
    }

    #[test]
    fn unknown_session_yields_none() {
        let (_temp, home) = home();
        assert_eq!(derive_resume_colony_id(&home, SESSION), None);
    }

    #[test]
    fn colony_wins_over_dm_shadow() {
        let (_temp, home) = home();
        make_dm_session(&home, "queen_outbound", SESSION);
        make_colony_session(&home, "email_reply", "queen_outbound", SESSION);
        assert_eq!(
            derive_resume_colony_id(&home, SESSION).as_deref(),
            Some("email_reply")
        );
    }

    #[test]
    fn colony_id_for_nested_session_dir() {
        let dir = Path::new("hive/colonies/slug/queens/q/sessions/sid");
        assert_eq!(colony_id_for_session_dir(dir).as_deref(), Some("slug"));
        let dm = Path::new("hive/queens/q/sessions/sid");
        assert_eq!(colony_id_for_session_dir(dm), None);
    }

    // Parity: ColonyBinding.for_name / to_dict / from_dict.
    #[test]
    fn binding_for_name_uses_standard_layout() {
        let (_temp, home) = home();
        let binding = binding_for_name(&home, "alpha");
        assert_eq!(binding.name, "alpha");
        assert_eq!(binding.dir, home.colony_dir("alpha"));
        assert_eq!(binding.tracker_db, home.colony_tracker_db_path("alpha"));

        let payload = binding.to_value();
        let parsed = binding_from_value(&payload).unwrap_or_else(|| panic!("binding"));
        assert_eq!(parsed, binding);
    }

    #[test]
    fn binding_from_value_rejects_malformed() {
        assert!(binding_from_value(&serde_json::json!({"binding": null})).is_none());
        assert!(binding_from_value(&serde_json::json!({"binding": "alpha"})).is_none());
        let empty = serde_json::json!({"name": "", "dir": "/x", "tracker_db": "/x/t.db"});
        assert!(binding_from_value(&empty).is_none());
    }
}
