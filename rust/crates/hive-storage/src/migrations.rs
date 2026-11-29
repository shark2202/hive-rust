//! One-time `HIVE_HOME` layout migrations (v2, v3, colony sessions).
//!
//! Trace: DATA-03. Parity: `framework/storage/migrate_v2.py`,
//! `migrate_v3.py`, `migrate_colony_sessions.py`; reference
//! `go_hive/go-hive/internal/storage/migrate_*.go`.
//!
//! Every migration is idempotent and marker-gated. Per-item filesystem errors
//! are logged-and-skipped upstream, so this port ignores them at the same
//! granularity; only marker creation/writes surface as errors.

use std::path::{Path, PathBuf};

use serde_json::{Map, Value};

use crate::error::StorageResult;
use crate::paths::{resolve_existing, resolved_prefix_matches};

// ---------------------------------------------------------------------------
// Shared helpers
// ---------------------------------------------------------------------------

fn file_exists(path: &Path) -> bool {
    std::fs::metadata(path).is_ok()
}

fn read_dir_names(dir: &Path) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut names: Vec<String> = entries
        .flatten()
        .filter_map(|entry| entry.file_name().to_str().map(str::to_string))
        .collect();
    names.sort();
    names
}

fn copy_file_with_mode(src: &Path, dst: &Path) -> std::io::Result<()> {
    if let Some(parent) = dst.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::copy(src, dst)?;
    Ok(())
}

fn copy_tree(src: &Path, dst: &Path) -> std::io::Result<()> {
    let info = std::fs::metadata(src)?;
    if !info.is_dir() {
        return copy_file_with_mode(src, dst);
    }
    std::fs::create_dir_all(dst)?;
    let _ = std::fs::set_permissions(dst, info.permissions());
    for name in read_dir_names(src) {
        copy_tree(&src.join(&name), &dst.join(&name))?;
    }
    Ok(())
}

fn move_path(src: &Path, dst: &Path) -> std::io::Result<()> {
    if std::fs::rename(src, dst).is_ok() {
        return Ok(());
    }
    let info = std::fs::metadata(src)?;
    if info.is_dir() {
        copy_tree(src, dst)?;
        std::fs::remove_dir_all(src)
    } else {
        copy_file_with_mode(src, dst)?;
        std::fs::remove_file(src)
    }
}

fn dir_is_empty(dir: &Path) -> bool {
    std::fs::read_dir(dir)
        .map(|mut entries| entries.next().is_none())
        .unwrap_or(false)
}

fn rmtree_if_empty(root: &Path) {
    if !root.is_dir() {
        return;
    }
    for name in read_dir_names(root) {
        let child = root.join(name);
        if child.is_dir() {
            rmtree_if_empty(&child);
        }
    }
    if dir_is_empty(root) {
        let _ = std::fs::remove_dir(root);
    }
}

fn json_truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(flag)) => *flag,
        Some(Value::String(text)) => !text.is_empty(),
        Some(Value::Number(number)) => number.as_f64().is_some_and(|value| value != 0.0),
        Some(Value::Array(items)) => !items.is_empty(),
        Some(Value::Object(map)) => !map.is_empty(),
    }
}

fn read_json_object(path: &Path) -> Option<Map<String, Value>> {
    let data = std::fs::read(path).ok()?;
    match serde_json::from_slice(&data).ok()? {
        Value::Object(map) => Some(map),
        _ => None,
    }
}

fn marker(root: &Path, name: &str) -> PathBuf {
    root.join(name)
}

// ---------------------------------------------------------------------------
// v2 migration
// ---------------------------------------------------------------------------

/// Whether the v2 migration has not yet run.
pub fn needs_migration_v2(home: &hive_home::Home) -> bool {
    !marker(&home.root, ".migrated-v2").exists()
}

/// Run the full v2 migration. Idempotent.
pub fn run_migration_v2(home: &hive_home::Home, exports_dir: Option<&Path>) -> StorageResult<()> {
    if !needs_migration_v2(home) {
        return Ok(());
    }
    let exports = exports_dir
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("exports"));

    migrate_v2_colonies(home, &exports)?;
    migrate_v2_queen_sessions(home)?;
    migrate_v2_memories(home)?;
    let _ = std::fs::remove_dir_all(home.root.join("queen"));

    std::fs::create_dir_all(&home.root)?;
    std::fs::write(marker(&home.root, ".migrated-v2"), b"1\n")?;
    Ok(())
}

fn migrate_v2_colonies(home: &hive_home::Home, exports_dir: &Path) -> StorageResult<()> {
    if !exports_dir.exists() {
        return Ok(());
    }
    let colonies = home.colonies_dir();
    std::fs::create_dir_all(&colonies)?;
    for name in read_dir_names(exports_dir) {
        if name.starts_with('.') {
            continue;
        }
        let source = exports_dir.join(&name);
        if !source.is_dir() {
            continue;
        }
        let target = colonies.join(&name);
        if file_exists(&target) {
            continue;
        }
        let _ = copy_tree(&source, &target);
    }
    Ok(())
}

fn migrate_v2_queen_sessions(home: &hive_home::Home) -> StorageResult<()> {
    let old_sessions = home.root.join("queen").join("session");
    if !old_sessions.exists() {
        return Ok(());
    }
    let new_sessions = home.queens_dir().join("default").join("sessions");
    std::fs::create_dir_all(&new_sessions)?;
    for name in read_dir_names(&old_sessions) {
        let source = old_sessions.join(&name);
        if !source.is_dir() {
            continue;
        }
        let target = new_sessions.join(&name);
        if file_exists(&target) {
            continue;
        }
        let _ = std::fs::rename(&source, &target);
    }
    Ok(())
}

fn migrate_v2_memories(home: &hive_home::Home) -> StorageResult<()> {
    let old_global = home.root.join("queen").join("global_memory");
    if !old_global.exists() {
        return Ok(());
    }
    let new_global = home.memories_dir().join("global");
    if new_global.exists() {
        merge_memory_files(&old_global, &new_global);
        return Ok(());
    }
    std::fs::create_dir_all(&new_global)?;
    for name in read_dir_names(&old_global) {
        let source = old_global.join(&name);
        if !source.is_file() {
            continue;
        }
        let _ = copy_file_with_mode(&source, &new_global.join(&name));
    }
    Ok(())
}

fn merge_memory_files(source_dir: &Path, target_dir: &Path) {
    for name in read_dir_names(source_dir) {
        let source = source_dir.join(&name);
        if !source.is_file() {
            continue;
        }
        let target = target_dir.join(&name);
        if file_exists(&target) {
            continue;
        }
        let _ = copy_file_with_mode(&source, &target);
    }
}

// ---------------------------------------------------------------------------
// v3 migration
// ---------------------------------------------------------------------------

/// True only when genuine v2 layout artifacts are present.
pub fn needs_migration_v3(home: &hive_home::Home) -> bool {
    if marker(&home.root, ".migrated-v3").exists() {
        return false;
    }
    home.root.join("agents").join("queens").exists() || has_v2_tracker_layout(home)
}

fn has_v2_tracker_layout(home: &hive_home::Home) -> bool {
    let colonies = home.colonies_dir();
    if !colonies.exists() {
        return false;
    }
    let Ok(entries) = std::fs::read_dir(colonies) else {
        return false;
    };
    for entry in entries.flatten() {
        if entry.path().join("data").join("tracker.db").exists() {
            return true;
        }
    }
    false
}

/// Run the v2 → v3 layout migration. Idempotent.
pub fn run_migration_v3(home: &hive_home::Home) -> StorageResult<()> {
    if !needs_migration_v3(home) {
        return Ok(());
    }
    migrate_v3_queen_profiles(home)?;
    migrate_v3_queen_sessions(home)?;
    migrate_v3_agent_colony_subtrees(home)?;
    migrate_v3_tracker_dirs(home)?;
    cleanup_empty_v2_dirs(home);

    std::fs::create_dir_all(&home.root)?;
    std::fs::write(marker(&home.root, ".migrated-v3"), b"1\n")?;
    Ok(())
}

fn v2_agents_dir(home: &hive_home::Home) -> PathBuf {
    home.root.join("agents")
}

fn migrate_v3_queen_profiles(home: &hive_home::Home) -> StorageResult<()> {
    let v2_queens = v2_agents_dir(home).join("queens");
    if !v2_queens.exists() {
        return Ok(());
    }
    for queen_name in read_dir_names(&v2_queens) {
        let queen_v2 = v2_queens.join(&queen_name);
        if !queen_v2.is_dir() {
            continue;
        }
        let queen_v3 = home.queens_dir().join(&queen_name);
        std::fs::create_dir_all(&queen_v3)?;
        for entry_name in read_dir_names(&queen_v2) {
            if entry_name == "sessions" {
                continue;
            }
            let entry = queen_v2.join(&entry_name);
            let target = queen_v3.join(&entry_name);
            if file_exists(&target) {
                continue;
            }
            let _ = move_path(&entry, &target);
        }
    }
    Ok(())
}

fn migrate_v3_queen_sessions(home: &hive_home::Home) -> StorageResult<()> {
    let v2_queens = v2_agents_dir(home).join("queens");
    if !v2_queens.exists() {
        return Ok(());
    }
    let colonies = home.colonies_dir();
    let resolved_colonies = resolve_existing(&colonies);
    for queen_id in read_dir_names(&v2_queens) {
        let sessions_dir = v2_queens.join(&queen_id).join("sessions");
        if !sessions_dir.exists() {
            continue;
        }
        for sid in read_dir_names(&sessions_dir) {
            let session_dir = sessions_dir.join(&sid);
            if !session_dir.is_dir() {
                continue;
            }
            let colony_id =
                colony_id_from_agent_path(&session_dir.join("meta.json"), &resolved_colonies);
            let target = match colony_id {
                Some(colony_id) => colonies
                    .join(colony_id)
                    .join("queens")
                    .join(&queen_id)
                    .join("sessions")
                    .join(&sid),
                None => home
                    .queens_dir()
                    .join(&queen_id)
                    .join("sessions")
                    .join(&sid),
            };
            if let Some(parent) = target.parent() {
                std::fs::create_dir_all(parent)?;
            }
            if file_exists(&target) {
                continue;
            }
            let _ = move_path(&session_dir, &target);
        }
    }
    Ok(())
}

fn colony_id_from_agent_path(meta_path: &Path, resolved_colonies: &Path) -> Option<String> {
    let meta = read_json_object(meta_path)?;
    let raw = meta.get("agent_path").and_then(Value::as_str)?;
    if raw.is_empty() {
        return None;
    }
    let candidate = Path::new(raw);
    if !candidate.is_dir() {
        return None;
    }
    if !resolved_prefix_matches(candidate, resolved_colonies) {
        return None;
    }
    candidate
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
}

fn migrate_v3_agent_colony_subtrees(home: &hive_home::Home) -> StorageResult<()> {
    let agents_dir = v2_agents_dir(home);
    if !agents_dir.exists() {
        return Ok(());
    }
    let colonies = home.colonies_dir();
    for agent_name in read_dir_names(&agents_dir) {
        if agent_name == "queens" {
            continue;
        }
        let agent_dir = agents_dir.join(&agent_name);
        if !agent_dir.is_dir() {
            continue;
        }
        let colony_root = colonies.join(&agent_name);
        if !colony_root.is_dir() {
            continue;
        }
        for sub_name in read_dir_names(&agent_dir) {
            let sub = agent_dir.join(&sub_name);
            if !sub.is_dir() {
                continue;
            }
            if sub_name == "worker" {
                let source = sub.join("conversations");
                if !source.exists() {
                    continue;
                }
                let target = colony_root.join("seed_conversation");
                if file_exists(&target) {
                    continue;
                }
                let _ = move_path(&source, &target);
                continue;
            }
            let target = colony_root.join("workers").join(&sub_name);
            if let Some(parent) = target.parent() {
                std::fs::create_dir_all(parent)?;
            }
            if file_exists(&target) {
                continue;
            }
            let _ = move_path(&sub, &target);
        }
    }
    Ok(())
}

fn migrate_v3_tracker_dirs(home: &hive_home::Home) -> StorageResult<()> {
    let colonies = home.colonies_dir();
    if !colonies.exists() {
        return Ok(());
    }
    for colony_name in read_dir_names(&colonies) {
        let colony_dir = colonies.join(&colony_name);
        if !colony_dir.is_dir() {
            continue;
        }
        let old_path = colony_dir.join("data");
        let new_path = colony_dir.join("tracker");
        if !old_path.exists() || new_path.exists() {
            continue;
        }
        let _ = move_path(&old_path, &new_path);
    }
    Ok(())
}

fn cleanup_empty_v2_dirs(home: &hive_home::Home) {
    let agents_dir = v2_agents_dir(home);
    let v2_queens = agents_dir.join("queens");
    if agents_dir.exists() && v2_queens.exists() {
        for queen_name in read_dir_names(&v2_queens) {
            let queen_v2 = v2_queens.join(&queen_name);
            let sessions_dir = queen_v2.join("sessions");
            if dir_is_empty(&sessions_dir) {
                let _ = std::fs::remove_dir(&sessions_dir);
            }
            if dir_is_empty(&queen_v2) {
                let _ = std::fs::remove_dir(&queen_v2);
            }
        }
        if dir_is_empty(&v2_queens) {
            let _ = std::fs::remove_dir(&v2_queens);
        }
    }
    if !agents_dir.exists() {
        return;
    }
    for agent_name in read_dir_names(&agents_dir) {
        if agent_name == "queens" {
            continue;
        }
        rmtree_if_empty(&agents_dir.join(&agent_name));
    }
    if dir_is_empty(&agents_dir) {
        let _ = std::fs::remove_dir(&agents_dir);
    }
}

// ---------------------------------------------------------------------------
// Colony session consolidation
// ---------------------------------------------------------------------------

fn colony_sessions_marker(home: &hive_home::Home) -> PathBuf {
    home.colonies_dir()
        .join(".migrations")
        .join("colony_sessions_v1")
}

/// Whether the colony-session consolidation has not yet run.
pub fn needs_migration_colony_sessions(home: &hive_home::Home) -> bool {
    !colony_sessions_marker(home).exists()
        && (home.queens_dir().exists() || home.colonies_dir().exists())
}

/// Consolidate stray colony overseer sessions into the canonical tree.
pub fn run_migration_colony_sessions(home: &hive_home::Home) -> StorageResult<()> {
    if !needs_migration_colony_sessions(home) {
        return Ok(());
    }
    let queens_dir = home.queens_dir();
    if queens_dir.exists() {
        for queen_id in read_dir_names(&queens_dir) {
            let sessions_dir = queens_dir.join(&queen_id).join("sessions");
            if !sessions_dir.exists() {
                continue;
            }
            for sid in read_dir_names(&sessions_dir) {
                let session_dir = sessions_dir.join(&sid);
                if !session_dir.is_dir() {
                    continue;
                }
                let _ = migrate_colony_session_one(home, &session_dir, &queen_id);
            }
        }
    }
    migrate_legacy_singular_queen_dirs(home);

    let marker_path = colony_sessions_marker(home);
    if let Some(parent) = marker_path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(marker_path, b"1\n")?;
    Ok(())
}

fn migrate_colony_session_one(
    home: &hive_home::Home,
    session_dir: &Path,
    queen_id: &str,
) -> String {
    let Some(meta) = read_json_object(&session_dir.join("meta.json")) else {
        return "skipped".to_string();
    };
    if !json_truthy(meta.get("colony_fork")) {
        return "skipped".to_string();
    }
    let Some(colony_id) = derive_colony_id(&meta, &home.colonies_dir()) else {
        return "skipped".to_string();
    };
    let Some(sid) = session_dir.file_name().and_then(|name| name.to_str()) else {
        return "skipped".to_string();
    };
    let target = home
        .colonies_dir()
        .join(&colony_id)
        .join("queens")
        .join(queen_id)
        .join("sessions")
        .join(sid);
    if let Some(parent) = target.parent()
        && std::fs::create_dir_all(parent).is_err()
    {
        return "skipped".to_string();
    }

    if !file_exists(&target) {
        return if move_path(session_dir, &target).is_ok() {
            "moved".to_string()
        } else {
            "skipped".to_string()
        };
    }

    let target_events = target.join("events.jsonl");
    let events_empty = match std::fs::metadata(&target_events) {
        Ok(info) => info.len() == 0,
        Err(_) => true,
    };
    if events_empty {
        if std::fs::remove_dir_all(&target).is_err() {
            return "skipped".to_string();
        }
        return if move_path(session_dir, &target).is_ok() {
            "overwrote".to_string()
        } else {
            "skipped".to_string()
        };
    }

    let archive_root = home
        .colonies_dir()
        .join(&colony_id)
        .join("legacy_fork_snapshots");
    if std::fs::create_dir_all(&archive_root).is_err() {
        return "skipped".to_string();
    }
    let mut archive_target = archive_root.join(sid);
    let mut suffix = 0;
    while file_exists(&archive_target) {
        suffix += 1;
        archive_target = archive_root.join(format!("{sid}.{suffix}"));
    }
    if move_path(session_dir, &archive_target).is_ok() {
        "archived".to_string()
    } else {
        "skipped".to_string()
    }
}

fn migrate_legacy_singular_queen_dirs(home: &hive_home::Home) {
    let colonies = home.colonies_dir();
    if !colonies.exists() {
        return;
    }
    for colony_name in read_dir_names(&colonies) {
        let colony_dir = colonies.join(&colony_name);
        if !colony_dir.is_dir() {
            continue;
        }
        let legacy_root = colony_dir.join("queen");
        if !legacy_root.is_dir() {
            continue;
        }
        for sid in read_dir_names(&legacy_root) {
            let session_dir = legacy_root.join(&sid);
            if !session_dir.is_dir() || !sid.starts_with("session_") {
                continue;
            }
            let mut queen_id = "default".to_string();
            if let Some(meta) = read_json_object(&session_dir.join("meta.json"))
                && let Some(raw) = meta.get("queen_id").and_then(Value::as_str)
                && !raw.is_empty()
            {
                queen_id = raw.to_string();
            }
            let target = colony_dir
                .join("queens")
                .join(&queen_id)
                .join("sessions")
                .join(&sid);
            if let Some(parent) = target.parent()
                && std::fs::create_dir_all(parent).is_err()
            {
                continue;
            }
            if file_exists(&target) {
                continue;
            }
            let _ = move_path(&session_dir, &target);
        }
        if dir_is_empty(&legacy_root) {
            let _ = std::fs::remove_dir(&legacy_root);
        }
    }
}

fn derive_colony_id(meta: &Map<String, Value>, colonies_dir: &Path) -> Option<String> {
    let raw = meta.get("agent_path").and_then(Value::as_str)?;
    if raw.is_empty() {
        return None;
    }
    let candidate = resolve_existing(Path::new(raw));
    let root = resolve_existing(colonies_dir);
    if candidate.parent()? != root {
        return None;
    }
    candidate
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
}

#[cfg(test)]
mod tests {
    // Parity: framework/storage/migrate_v2.py, migrate_v3.py, migrate_colony_sessions.py
    use super::*;
    use hive_home::Home;

    // Verifier REG-011: a failed directory creation must abort before the
    // migration marker is written, so the next startup retries.
    #[test]
    fn failed_mkdir_does_not_write_the_v2_marker() {
        let dir = tempfile::tempdir().unwrap();
        let home = Home::new(dir.path().join("home"));
        std::fs::create_dir_all(&home.root).unwrap();
        // Make `colonies` a file so `create_dir_all(colonies)` fails.
        std::fs::write(home.colonies_dir(), b"not a dir").unwrap();
        let exports = dir.path().join("exports");
        std::fs::create_dir_all(exports.join("agent")).unwrap();

        let err = run_migration_v2(&home, Some(&exports)).unwrap_err();
        assert!(
            !marker(&home.root, ".migrated-v2").exists(),
            "marker must not be written after a failed migration: {err}"
        );
    }

    fn write(path: &Path, body: &str) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(path, body).unwrap();
    }

    #[test]
    fn v2_colonies_queen_sessions_and_memories() {
        let dir = tempfile::tempdir().unwrap();
        let home = Home::new(dir.path().join("hive"));
        let exports = dir.path().join("exports");
        write(&exports.join("agent_a").join("meta.json"), "{\"a\":1}");
        write(
            &home.root.join("queen/session/session_1/state.json"),
            "{\"session_id\":\"session_1\"}",
        );
        write(
            &home.root.join("queen/global_memory/global.json"),
            "{\"m\":1}",
        );

        assert!(needs_migration_v2(&home));
        run_migration_v2(&home, Some(&exports)).unwrap();

        assert!(home.colonies_dir().join("agent_a/meta.json").exists());
        assert!(
            home.queens_dir()
                .join("default/sessions/session_1/state.json")
                .exists()
        );
        assert!(home.memories_dir().join("global/global.json").exists());
        assert!(!home.root.join("queen").exists());
        assert!(home.root.join(".migrated-v2").exists());
        assert!(!needs_migration_v2(&home));

        // Idempotent: a second run is a no-op.
        run_migration_v2(&home, Some(&exports)).unwrap();
    }

    #[test]
    fn v2_memories_merge_existing_target() {
        let dir = tempfile::tempdir().unwrap();
        let home = Home::new(dir.path().join("hive"));
        write(&home.root.join("queen/global_memory/a.json"), "{}");
        write(&home.root.join("queen/global_memory/b.json"), "{}");
        write(&home.memories_dir().join("global/a.json"), "existing");

        run_migration_v2(&home, None).unwrap();
        assert_eq!(
            std::fs::read_to_string(home.memories_dir().join("global/a.json")).unwrap(),
            "existing"
        );
        assert!(home.memories_dir().join("global/b.json").exists());
    }

    #[test]
    fn v3_queen_profiles_and_dm_sessions() {
        let dir = tempfile::tempdir().unwrap();
        let home = Home::new(dir.path().join("hive"));
        write(
            &home.root.join("agents/queens/queen_a/profile.yaml"),
            "name: queen_a",
        );
        write(
            &home
                .root
                .join("agents/queens/queen_a/sessions/session_1/meta.json"),
            "{}",
        );
        assert!(needs_migration_v3(&home));
        run_migration_v3(&home).unwrap();

        assert!(home.queens_dir().join("queen_a/profile.yaml").exists());
        assert!(
            home.queens_dir()
                .join("queen_a/sessions/session_1/meta.json")
                .exists()
        );
        assert!(home.root.join(".migrated-v3").exists());
    }

    #[test]
    fn v3_overseer_sessions_follow_agent_path() {
        let dir = tempfile::tempdir().unwrap();
        let home = Home::new(dir.path().join("hive"));
        let colony = home.colonies_dir().join("colony_a");
        std::fs::create_dir_all(&colony).unwrap();
        write(
            &home
                .root
                .join("agents/queens/queen_a/sessions/session_1/meta.json"),
            &format!("{{\"agent_path\":\"{}\"}}", colony.display()),
        );
        run_migration_v3(&home).unwrap();
        assert!(
            home.colonies_dir()
                .join("colony_a/queens/queen_a/sessions/session_1/meta.json")
                .exists()
        );
    }

    #[test]
    fn v3_worker_subtrees_and_tracker_dirs() {
        let dir = tempfile::tempdir().unwrap();
        let home = Home::new(dir.path().join("hive"));
        std::fs::create_dir_all(home.colonies_dir().join("colony_a")).unwrap();
        write(
            &home
                .root
                .join("agents/colony_a/worker/conversations/meta.json"),
            "{}",
        );
        write(&home.root.join("agents/colony_a/worker_1/state.json"), "{}");
        write(&home.colonies_dir().join("colony_a/data/tracker.db"), "db");
        run_migration_v3(&home).unwrap();

        assert!(
            home.colonies_dir()
                .join("colony_a/seed_conversation/meta.json")
                .exists()
        );
        assert!(
            home.colonies_dir()
                .join("colony_a/workers/worker_1/state.json")
                .exists()
        );
        assert!(
            home.colonies_dir()
                .join("colony_a/tracker/tracker.db")
                .exists()
        );
        assert!(!home.colonies_dir().join("colony_a/data").exists());
    }

    #[test]
    fn colony_session_fork_moves_into_colony_tree() {
        let dir = tempfile::tempdir().unwrap();
        let home = Home::new(dir.path().join("hive"));
        let colony = home.colonies_dir().join("colony_a");
        std::fs::create_dir_all(&colony).unwrap();
        write(
            &home
                .queens_dir()
                .join("queen_a/sessions/session_1/meta.json"),
            &format!(
                "{{\"colony_fork\":true,\"agent_path\":\"{}\"}}",
                colony.display()
            ),
        );
        write(
            &home
                .queens_dir()
                .join("queen_a/sessions/session_1/state.json"),
            "{}",
        );
        assert!(needs_migration_colony_sessions(&home));
        run_migration_colony_sessions(&home).unwrap();

        assert!(
            home.colonies_dir()
                .join("colony_a/queens/queen_a/sessions/session_1/state.json")
                .exists()
        );
        assert!(
            !home
                .queens_dir()
                .join("queen_a/sessions/session_1")
                .exists()
        );
        assert!(colony_sessions_marker(&home).exists());
        assert!(!needs_migration_colony_sessions(&home));
    }

    #[test]
    fn colony_session_archives_when_target_is_live() {
        let dir = tempfile::tempdir().unwrap();
        let home = Home::new(dir.path().join("hive"));
        let colony = home.colonies_dir().join("colony_a");
        std::fs::create_dir_all(&colony).unwrap();
        let meta = format!(
            "{{\"colony_fork\":true,\"agent_path\":\"{}\"}}",
            colony.display()
        );
        write(
            &home
                .queens_dir()
                .join("queen_a/sessions/session_1/meta.json"),
            &meta,
        );
        let canonical = home
            .colonies_dir()
            .join("colony_a/queens/queen_a/sessions/session_1");
        write(&canonical.join("events.jsonl"), "{\"live\":true}\n");
        run_migration_colony_sessions(&home).unwrap();

        assert!(canonical.join("events.jsonl").exists());
        assert!(
            home.colonies_dir()
                .join("colony_a/legacy_fork_snapshots/session_1/meta.json")
                .exists()
        );
    }

    #[test]
    fn legacy_singular_queen_dirs_are_relocated() {
        let dir = tempfile::tempdir().unwrap();
        let home = Home::new(dir.path().join("hive"));
        let colony = home.colonies_dir().join("colony_a");
        write(
            &colony.join("queen/session_1/meta.json"),
            "{\"queen_id\":\"queen_b\"}",
        );
        run_migration_colony_sessions(&home).unwrap();
        assert!(
            colony
                .join("queens/queen_b/sessions/session_1/meta.json")
                .exists()
        );
        assert!(!colony.join("queen").exists());
    }

    #[test]
    fn fresh_install_writes_no_marker() {
        let dir = tempfile::tempdir().unwrap();
        let home = Home::new(dir.path().join("hive"));
        std::fs::create_dir_all(&home.root).unwrap();
        assert!(!needs_migration_v3(&home));
        run_migration_v3(&home).unwrap();
        assert!(!home.root.join(".migrated-v3").exists());
    }
}
