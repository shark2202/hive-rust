//! Per-colony bookkeeping SQLite store — `colonies/<id>/colony.db`.
//!
//! Trace: RT-11. Parity: `framework/host/colony_db.py`; reference
//! `go_hive/go-hive/internal/colony/colony_db.go`.
//!
//! Separate from the domain tracker (`tracker/tracker.db`). The tracker holds
//! work state the queen/workers read and write; `colony.db` holds framework
//! bookkeeping (currently the playbook run log). This is observability only —
//! never the resume authority (ADR-004 keeps the schema frozen).

use std::path::{Path, PathBuf};

use hive_home::Home;
use rusqlite::{Connection, params};
use serde_json::{Map, Value};

use crate::error::ColonyResult;

const PLAYBOOK_RUNS_SCHEMA: &str = "\
CREATE TABLE IF NOT EXISTS playbook_runs (
    run_id        TEXT PRIMARY KEY,
    name          TEXT,
    status        TEXT NOT NULL,           -- 'done' | 'error'
    dispatched    INTEGER NOT NULL DEFAULT 0,
    dead_lettered INTEGER NOT NULL DEFAULT 0,
    error         TEXT,
    result_json   TEXT,                    -- the playbook run() return value
    logs_json     TEXT,                    -- the log() narration lines
    created_at    TEXT NOT NULL
);";

/// Path to a colony's bookkeeping DB (sibling of `metadata.json`).
pub fn colony_db_path(home: &Home, colony_id: &str) -> PathBuf {
    home.colony_dir(colony_id).join("colony.db")
}

fn connect(db_path: &Path) -> ColonyResult<Connection> {
    if let Some(parent) = db_path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let connection = Connection::open(db_path)?;
    connection.execute_batch("PRAGMA journal_mode = WAL;")?;
    connection.execute_batch(PLAYBOOK_RUNS_SCHEMA)?;
    Ok(connection)
}

/// One playbook-run row to upsert.
#[derive(Clone, Debug, Default)]
pub struct PlaybookRunInput {
    pub run_id: String,
    pub name: Option<String>,
    pub status: String,
    pub dispatched: i64,
    pub dead_lettered: i64,
    pub error: Option<String>,
    pub result: Option<Value>,
    pub logs: Option<Vec<String>>,
}

/// A stored playbook-run row as read back.
#[derive(Clone, Debug, PartialEq)]
pub struct PlaybookRun {
    pub run_id: String,
    pub name: Option<String>,
    pub status: String,
    pub dispatched: i64,
    pub dead_lettered: i64,
    pub error: Option<String>,
    pub result_json: Option<String>,
    pub logs_json: Option<String>,
    pub created_at: String,
}

/// Upsert one playbook-run row (idempotent on `run_id`).
pub fn record_playbook_run(db_path: &Path, input: &PlaybookRunInput) -> ColonyResult<()> {
    let connection = connect(db_path)?;
    let result_json = input
        .result
        .as_ref()
        .map(|value| hive_tracker::pyjson::dumps(value, false));
    let logs: Vec<Value> = input
        .logs
        .clone()
        .unwrap_or_default()
        .into_iter()
        .map(Value::String)
        .collect();
    let logs_json = hive_tracker::pyjson::dumps(&Value::Array(logs), false);
    let created_at = python_timestamp_now();
    connection.execute(
        "INSERT OR REPLACE INTO playbook_runs
            (run_id, name, status, dispatched, dead_lettered, error,
             result_json, logs_json, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        params![
            &input.run_id,
            &input.name,
            &input.status,
            input.dispatched,
            input.dead_lettered,
            &input.error,
            result_json,
            logs_json,
            created_at,
        ],
    )?;
    Ok(())
}

/// Most-recent-first run records, capped at `limit`.
pub fn list_playbook_runs(db_path: &Path, limit: i64) -> ColonyResult<Vec<PlaybookRun>> {
    if !db_path.exists() {
        return Ok(Vec::new());
    }
    let connection = connect(db_path)?;
    let mut statement = connection.prepare(
        "SELECT run_id, name, status, dispatched, dead_lettered, error,
                result_json, logs_json, created_at
         FROM playbook_runs ORDER BY created_at DESC LIMIT ?1",
    )?;
    let rows = statement.query_map(params![limit], |row| {
        Ok(PlaybookRun {
            run_id: row.get(0)?,
            name: row.get(1)?,
            status: row.get(2)?,
            dispatched: row.get(3)?,
            dead_lettered: row.get(4)?,
            error: row.get(5)?,
            result_json: row.get(6)?,
            logs_json: row.get(7)?,
            created_at: row.get(8)?,
        })
    })?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row?);
    }
    Ok(out)
}

/// Record a run from its JSON shape (convenience for playbook callers).
#[allow(clippy::too_many_arguments)]
pub fn record_playbook_run_value(
    db_path: &Path,
    run_id: &str,
    name: Option<&str>,
    status: &str,
    dispatched: i64,
    dead_lettered: i64,
    error: Option<&str>,
    result: Option<&Value>,
    logs: Option<&[String]>,
) -> ColonyResult<()> {
    record_playbook_run(
        db_path,
        &PlaybookRunInput {
            run_id: run_id.to_string(),
            name: name.map(str::to_string),
            status: status.to_string(),
            dispatched,
            dead_lettered,
            error: error.map(str::to_string),
            result: result.cloned(),
            logs: logs.map(<[String]>::to_vec),
        },
    )
}

/// `datetime.now(UTC).isoformat()`: microsecond precision, no fraction when
/// the microsecond is zero (the Go port's `pyTimestampNow`).
pub fn python_timestamp_now() -> String {
    let now = chrono::Utc::now();
    python_timestamp(now)
}

fn python_timestamp(now: chrono::DateTime<chrono::Utc>) -> String {
    if now.timestamp_subsec_micros() == 0 {
        now.format("%Y-%m-%dT%H:%M:%S+00:00").to_string()
    } else {
        now.format("%Y-%m-%dT%H:%M:%S%.6f+00:00").to_string()
    }
}

/// Convert a stored row back into the dict shape `list_playbook_runs` returns.
pub fn playbook_run_to_value(run: &PlaybookRun) -> Value {
    let mut map = Map::new();
    map.insert("run_id".to_string(), Value::String(run.run_id.clone()));
    map.insert(
        "name".to_string(),
        run.name.clone().map(Value::String).unwrap_or(Value::Null),
    );
    map.insert("status".to_string(), Value::String(run.status.clone()));
    map.insert("dispatched".to_string(), Value::from(run.dispatched));
    map.insert("dead_lettered".to_string(), Value::from(run.dead_lettered));
    map.insert(
        "error".to_string(),
        run.error.clone().map(Value::String).unwrap_or(Value::Null),
    );
    map.insert(
        "result_json".to_string(),
        run.result_json
            .clone()
            .map(Value::String)
            .unwrap_or(Value::Null),
    );
    map.insert(
        "logs_json".to_string(),
        run.logs_json
            .clone()
            .map(Value::String)
            .unwrap_or(Value::Null),
    );
    map.insert(
        "created_at".to_string(),
        Value::String(run.created_at.clone()),
    );
    Value::Object(map)
}

/// Optional helper mirroring the Python `list_playbook_runs` return of dicts.
pub fn list_playbook_runs_value(db_path: &Path, limit: i64) -> ColonyResult<Vec<Value>> {
    Ok(list_playbook_runs(db_path, limit)?
        .iter()
        .map(playbook_run_to_value)
        .collect())
}

/// Whether a colony DB exists (introspection helper).
pub fn colony_db_exists(home: &Home, colony_id: &str) -> bool {
    colony_db_path(home, colony_id).exists()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tempfile::TempDir;

    fn temp_db() -> (TempDir, PathBuf) {
        let temp = TempDir::new().unwrap_or_else(|error| panic!("temp: {error}"));
        let path = temp.path().join("colony.db");
        (temp, path)
    }

    // Parity: test_colony_db.py::test_record_and_list_roundtrip
    #[test]
    fn record_and_list_roundtrip() {
        let (_temp, db) = temp_db();
        record_playbook_run(
            &db,
            &PlaybookRunInput {
                run_id: "pb_1".to_string(),
                name: Some("enrich".to_string()),
                status: "done".to_string(),
                dispatched: 12,
                dead_lettered: 2,
                result: Some(json!({"remaining": 0})),
                logs: Some(vec![
                    "round 1: 12 dispatched".to_string(),
                    "converged".to_string(),
                ]),
                ..PlaybookRunInput::default()
            },
        )
        .unwrap_or_else(|error| panic!("record: {error}"));

        let runs = list_playbook_runs(&db, 50).unwrap_or_else(|error| panic!("list: {error}"));
        assert_eq!(runs.len(), 1);
        let row = &runs[0];
        assert_eq!(row.run_id, "pb_1");
        assert_eq!(row.status, "done");
        assert_eq!(row.dispatched, 12);
        assert_eq!(row.dead_lettered, 2);
        assert_eq!(row.name.as_deref(), Some("enrich"));
        assert!(
            row.result_json
                .as_deref()
                .is_some_and(|text| text.contains("\"remaining\": 0")),
            "result_json = {:?}",
            row.result_json
        );
        assert!(
            row.logs_json
                .as_deref()
                .is_some_and(|text| text.contains("converged"))
        );
        assert!(!row.created_at.is_empty());
    }

    // Parity: test_colony_db.py::test_error_run_records_message
    #[test]
    fn error_run_records_message() {
        let (_temp, db) = temp_db();
        record_playbook_run_value(&db, "pb_err", None, "error", 0, 0, Some("boom"), None, None)
            .unwrap_or_else(|error| panic!("record: {error}"));
        let runs = list_playbook_runs(&db, 50).unwrap_or_else(|error| panic!("list: {error}"));
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].status, "error");
        assert_eq!(runs[0].error.as_deref(), Some("boom"));
        assert_eq!(runs[0].dispatched, 0);
    }

    // Parity: test_colony_db.py::test_upsert_replaces_same_run_id
    #[test]
    fn upsert_replaces_same_run_id() {
        let (_temp, db) = temp_db();
        record_playbook_run_value(
            &db,
            "pb_x",
            Some("a"),
            "error",
            0,
            0,
            Some("first"),
            None,
            None,
        )
        .unwrap_or_else(|error| panic!("record 1: {error}"));
        record_playbook_run_value(&db, "pb_x", Some("a"), "done", 5, 0, None, None, None)
            .unwrap_or_else(|error| panic!("record 2: {error}"));
        let runs = list_playbook_runs(&db, 50).unwrap_or_else(|error| panic!("list: {error}"));
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].status, "done");
        assert_eq!(runs[0].dispatched, 5);
    }

    // Parity: test_colony_db.py::test_list_empty_when_no_db
    #[test]
    fn list_empty_when_no_db() {
        let (_temp, db) = temp_db();
        let runs = list_playbook_runs(&db, 50).unwrap_or_else(|error| panic!("list: {error}"));
        assert!(runs.is_empty());
    }

    #[test]
    fn db_path_and_home_layout() {
        let temp = TempDir::new().unwrap_or_else(|error| panic!("temp: {error}"));
        let home = Home::new(temp.path().to_path_buf());
        let path = colony_db_path(&home, "c1");
        assert_eq!(
            path.file_name().and_then(|name| name.to_str()),
            Some("colony.db")
        );
        assert_eq!(path, home.colony_dir("c1").join("colony.db"));
    }

    #[test]
    fn python_timestamp_formats_like_upstream() {
        use chrono::TimeZone;
        let zero = chrono::Utc
            .with_ymd_and_hms(2026, 11, 30, 12, 0, 0)
            .single()
            .unwrap_or_else(|| panic!("time"));
        assert_eq!(python_timestamp(zero), "2026-11-30T12:00:00+00:00");
        let micros = chrono::Utc
            .with_ymd_and_hms(2026, 11, 30, 12, 0, 0)
            .single()
            .unwrap_or_else(|| panic!("time"))
            + chrono::Duration::microseconds(123_456);
        assert_eq!(python_timestamp(micros), "2026-11-30T12:00:00.123456+00:00");
    }

    #[test]
    fn list_value_shape_has_nulls() {
        let (_temp, db) = temp_db();
        record_playbook_run_value(&db, "pb", None, "done", 1, 0, None, None, None)
            .unwrap_or_else(|error| panic!("{error}"));
        let rows = list_playbook_runs_value(&db, 50).unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].get("name"), Some(&Value::Null));
        assert_eq!(rows[0].get("error"), Some(&Value::Null));
    }
}
