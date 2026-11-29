//! CRM promote-link state: a local watermark over the change log.
//!
//! Trace: DATA-05. Parity: `framework/host/tracker_db.py`
//! (`crm_link_state`, `crm_unpromoted`, `advance_crm_watermark`,
//! `mark_crm_nudged`).
//!
//! The queen declares (once) which local table feeds the shared team CRM. From
//! then on the framework answers "how many rows changed since the last
//! promotion?" from `_tracker_changes`, with no global-DB query and no identity
//! inference. Every function here is advisory: a busy or missing DB must never
//! break a caller, so errors collapse to `None`/`false`.

use std::path::Path;
use std::time::Duration;

use rusqlite::{Connection, OpenFlags};
use serde_json::{Map, Value};

use super::{get_tracker_meta, open_connection, set_tracker_meta};
use crate::timeutil::{now_iso, parse_change_timestamp};

/// `_tracker_meta` key holding the linked local table name, or `"none"`.
pub const CRM_LINK_KEY: &str = "crm_link";
/// `_tracker_meta` key holding the last promoted change-log id.
pub const CRM_WATERMARK_KEY: &str = "crm_promoted_through";
/// `_tracker_meta` key holding the last promotion timestamp.
pub const CRM_PROMOTED_AT_KEY: &str = "crm_promoted_at";
/// `_tracker_meta` key marking the one-time declare/opt-out nudge as sent.
pub const CRM_NUDGE_KEY: &str = "crm_link_nudged";
/// Explicit opt-out value (non-GTM colony — never nag).
pub const CRM_OPT_OUT: &str = "none";

fn open_read_only(db_path: &Path) -> Option<Connection> {
    let connection = Connection::open_with_flags(db_path, OpenFlags::SQLITE_OPEN_READ_ONLY).ok()?;
    connection.busy_timeout(Duration::from_millis(1_000)).ok()?;
    Some(connection)
}

/// Read the promote-link state, or `None` on any error.
///
/// Returns `{"link": null | "none" | <table>, "watermark": int,
/// "promoted_at": str | null, "nudged": bool}`.
pub fn crm_link_state(db_path: &Path) -> Option<Value> {
    let connection = open_read_only(db_path)?;
    let link = get_tracker_meta(&connection, CRM_LINK_KEY).ok()?;
    let raw_watermark = get_tracker_meta(&connection, CRM_WATERMARK_KEY).ok()?;
    let watermark = match raw_watermark.as_deref() {
        None | Some("") => 0,
        Some(text) => text.parse::<i64>().ok()?,
    };
    let promoted_at = get_tracker_meta(&connection, CRM_PROMOTED_AT_KEY).ok()?;
    let nudged = get_tracker_meta(&connection, CRM_NUDGE_KEY)
        .ok()?
        .as_deref()
        == Some("1");

    let mut state = Map::new();
    state.insert(
        "link".to_string(),
        link.map(Value::String).unwrap_or(Value::Null),
    );
    state.insert("watermark".to_string(), Value::from(watermark));
    state.insert(
        "promoted_at".to_string(),
        promoted_at.map(Value::String).unwrap_or(Value::Null),
    );
    state.insert("nudged".to_string(), Value::Bool(nudged));
    Some(Value::Object(state))
}

/// The watermark diff, or `None` unless linked to a real table (or on error).
///
/// Returns `{"table": str, "rows_changed": int, "last_change_age_s": float |
/// null}`. `last_change_age_s` is the caller's quiescence signal.
pub fn crm_unpromoted(db_path: &Path) -> Option<Value> {
    let state = crm_link_state(db_path)?;
    let link = state.get("link")?.as_str()?.to_string();
    if link == CRM_OPT_OUT {
        return None;
    }
    let watermark = state.get("watermark")?.as_i64().unwrap_or(0);

    let connection = open_read_only(db_path)?;
    let row = connection
        .query_row(
            "SELECT COUNT(DISTINCT pk), MAX(changed_at) FROM _tracker_changes \
             WHERE table_name = ? AND id > ?",
            rusqlite::params![link, watermark],
            |row| {
                Ok((
                    row.get::<_, Option<i64>>(0)?,
                    row.get::<_, Option<String>>(1)?,
                ))
            },
        )
        .ok()?;
    let rows_changed = row.0.unwrap_or(0);
    let age = row.1.and_then(|changed_at| {
        let last = parse_change_timestamp(&changed_at)?;
        let seconds = (hive_foundation::clock::now() - last).num_milliseconds() as f64 / 1000.0;
        Some(seconds.max(0.0))
    });

    let mut result = Map::new();
    result.insert("table".to_string(), Value::String(link));
    result.insert("rows_changed".to_string(), Value::from(rows_changed));
    result.insert(
        "last_change_age_s".to_string(),
        age.and_then(serde_json::Number::from_f64)
            .map(Value::Number)
            .unwrap_or(Value::Null),
    );
    Some(Value::Object(result))
}

/// Bookmark "promoted through now": watermark = change log's current MAX(id).
///
/// No-op unless linked. Snapshotting the global max (not just the linked
/// table's) is deliberate: a concurrent local write racing the promotion lands
/// on the silent side, so the reminder can under-report but never false-fire.
pub fn advance_crm_watermark(db_path: &Path) -> bool {
    let Some(state) = crm_link_state(db_path) else {
        return false;
    };
    match state.get("link").and_then(Value::as_str) {
        None | Some(CRM_OPT_OUT) => return false,
        Some(_) => {}
    }
    let Ok(connection) = open_connection(db_path) else {
        return false;
    };
    let max_id: i64 = connection
        .query_row(
            "SELECT COALESCE(MAX(id), 0) FROM _tracker_changes",
            [],
            |row| row.get(0),
        )
        .unwrap_or(0);
    if set_tracker_meta(&connection, CRM_WATERMARK_KEY, &max_id.to_string()).is_err() {
        return false;
    }
    set_tracker_meta(&connection, CRM_PROMOTED_AT_KEY, &now_iso()).is_ok()
}

/// Persist that the one-time "declare or opt out" nudge was sent.
pub fn mark_crm_nudged(db_path: &Path) {
    let Ok(connection) = open_connection(db_path) else {
        return;
    };
    let _ = set_tracker_meta(&connection, CRM_NUDGE_KEY, "1");
}

/// Best-effort lowercase table names mutated by a SQL script (promotion
/// observation). A miss means one skipped watermark advance, never a wrong nag.
pub fn mutated_tables(sql: &str) -> Vec<String> {
    use super::denylist::{effective_statement, referenced_tables_for_mutation, split_statements};
    let mut tables = Vec::new();
    for statement in split_statements(sql) {
        let (verb, body) = effective_statement(&statement);
        if matches!(
            verb.as_str(),
            "CREATE" | "ALTER" | "DROP" | "INSERT" | "UPDATE" | "DELETE" | "REPLACE" | "TRUNCATE"
        ) {
            for table in referenced_tables_for_mutation(&body) {
                let lowered = table.to_lowercase();
                if !tables.contains(&lowered) {
                    tables.push(lowered);
                }
            }
        }
    }
    tables
}

/// Advance the local watermark when a global CRM write touches `leads`.
pub fn observe_global_promotion(tracker_db: &Path, sql: &str) {
    if mutated_tables(sql).iter().any(|table| table == "leads") {
        let _ = advance_crm_watermark(tracker_db);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::ensure_tracker_db;
    use crate::db::execute_sql;
    use std::fs;
    use tempfile::TempDir;

    fn linked_db() -> (TempDir, std::path::PathBuf) {
        let temp = TempDir::new().unwrap_or_else(|error| panic!("temp: {error}"));
        let colony = temp.path().join("c");
        let db_path = ensure_tracker_db(&colony).unwrap_or_else(|error| panic!("ensure: {error}"));
        let connection = open_connection(&db_path).unwrap_or_else(|error| panic!("open: {error}"));
        set_tracker_meta(&connection, CRM_LINK_KEY, "leads")
            .unwrap_or_else(|error| panic!("meta: {error}"));
        drop(connection);
        execute_sql(
            &db_path,
            "CREATE TABLE leads (id TEXT PRIMARY KEY, name TEXT)",
            1000,
        )
        .unwrap_or_else(|error| panic!("create: {error}"));
        let keys = vec!["id".to_string()];
        let connection = open_connection(&db_path).unwrap_or_else(|error| panic!("open: {error}"));
        crate::db::install_change_triggers(&connection, "leads", &keys)
            .unwrap_or_else(|error| panic!("triggers: {error}"));
        drop(connection);
        (temp, db_path)
    }

    // Parity: framework/host/tracker_db.py::crm_link_state
    #[test]
    fn missing_or_opt_out_has_no_promotion() {
        let temp = TempDir::new().unwrap_or_else(|error| panic!("temp: {error}"));
        assert!(crm_link_state(&temp.path().join("missing.db")).is_none());
        assert!(crm_unpromoted(&temp.path().join("missing.db")).is_none());

        let colony = temp.path().join("optout");
        let db_path = ensure_tracker_db(&colony).unwrap_or_else(|error| panic!("ensure: {error}"));
        let connection = open_connection(&db_path).unwrap_or_else(|error| panic!("open: {error}"));
        set_tracker_meta(&connection, CRM_LINK_KEY, CRM_OPT_OUT)
            .unwrap_or_else(|error| panic!("meta: {error}"));
        drop(connection);
        assert!(crm_unpromoted(&db_path).is_none());
        assert!(!advance_crm_watermark(&db_path));
    }

    // Parity: framework/host/tracker_db.py::crm_unpromoted
    #[test]
    fn watermark_diff_tracks_new_changes() {
        let (_temp, db_path) = linked_db();
        execute_sql(&db_path, "INSERT INTO leads VALUES ('a', 'Acme')", 1000)
            .unwrap_or_else(|error| panic!("insert: {error}"));
        execute_sql(
            &db_path,
            "UPDATE leads SET name = 'Acme 2' WHERE id = 'a'",
            1000,
        )
        .unwrap_or_else(|error| panic!("update: {error}"));

        let state = crm_link_state(&db_path).unwrap_or_else(|| panic!("state"));
        assert_eq!(state["link"], "leads");
        assert_eq!(state["watermark"], 0);
        assert_eq!(state["nudged"], false);

        let pending = crm_unpromoted(&db_path).unwrap_or_else(|| panic!("unpromoted"));
        assert_eq!(pending["table"], "leads");
        assert_eq!(pending["rows_changed"], 1, "COUNT(DISTINCT pk)");
        assert!(pending["last_change_age_s"].as_f64().is_some());

        assert!(advance_crm_watermark(&db_path));
        let promoted = crm_link_state(&db_path).unwrap_or_else(|| panic!("state"));
        assert_eq!(promoted["watermark"], 2);
        assert!(promoted["promoted_at"].as_str().is_some());
        let after = crm_unpromoted(&db_path).unwrap_or_else(|| panic!("unpromoted"));
        assert_eq!(after["rows_changed"], 0);
        assert_eq!(after["last_change_age_s"], Value::Null);

        execute_sql(&db_path, "INSERT INTO leads VALUES ('b', 'Beta')", 1000)
            .unwrap_or_else(|error| panic!("insert: {error}"));
        let next = crm_unpromoted(&db_path).unwrap_or_else(|| panic!("unpromoted"));
        assert_eq!(next["rows_changed"], 1);
    }

    // Parity: framework/host/tracker_db.py::mark_crm_nudged
    #[test]
    fn nudge_is_persisted() {
        let (_temp, db_path) = linked_db();
        mark_crm_nudged(&db_path);
        let state = crm_link_state(&db_path).unwrap_or_else(|| panic!("state"));
        assert_eq!(state["nudged"], true);
        mark_crm_nudged(&db_path.join("missing").join("no.db"));
    }

    // Parity: framework/tools/tracker_tools.py::_observe_global_promotion
    #[test]
    fn promotion_observation_matches_only_leads() {
        assert!(
            mutated_tables("INSERT INTO Leads (id) VALUES ('a')")
                .iter()
                .any(|table| table == "leads")
        );
        assert!(
            mutated_tables("WITH x AS (SELECT 1) DELETE FROM leads")
                .iter()
                .any(|table| table == "leads")
        );
        assert!(
            !mutated_tables("UPDATE accounts SET x = 1")
                .iter()
                .any(|table| table == "leads")
        );

        let (_temp, db_path) = linked_db();
        execute_sql(&db_path, "INSERT INTO leads VALUES ('z', 'Zeta')", 1000)
            .unwrap_or_else(|error| panic!("insert: {error}"));
        observe_global_promotion(&db_path, "INSERT INTO leads VALUES ('z', 'Zeta')");
        let state = crm_link_state(&db_path).unwrap_or_else(|| panic!("state"));
        assert_eq!(state["watermark"], 1);
    }

    // Parity: framework/host/tracker_db.py::crm_link_state (error -> None)
    #[test]
    fn advisory_reads_never_fail_on_a_non_database() {
        let temp = TempDir::new().unwrap_or_else(|error| panic!("temp: {error}"));
        let path = temp.path().join("junk.db");
        fs::write(&path, b"nope").unwrap_or_else(|error| panic!("write: {error}"));
        assert!(crm_link_state(&path).is_none());
        assert!(crm_unpromoted(&path).is_none());
        assert!(!advance_crm_watermark(&path));
        mark_crm_nudged(&path);
    }
}
