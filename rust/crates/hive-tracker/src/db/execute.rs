//! Validate-and-execute for `tracker.db` SQL.
//!
//! Trace: DATA-05. Parity: `framework/host/tracker_db.py::execute_sql`.
//!
//! Single-statement reads return `{kind: "rows", columns, rows, rowcount,
//! truncated}`; writes/DDL return `{kind: "exec", rowcount,
//! last_insert_rowid}`; a script returns `{kind: "script", results: [...]}`.
//! Rows are positional JSON arrays, like Python's `list(row)`.

use std::path::Path;

use rusqlite::Connection;
use rusqlite::types::ValueRef;
use serde_json::{Map, Value};
use thiserror::Error;

use super::denylist::{DenylistError, split_statements, validate_sql};
use super::{DbError, open_connection};

/// Failure while validating or executing tracker SQL.
#[derive(Debug, Error)]
pub enum ExecuteError {
    /// Rejected by the denylist before any statement ran.
    #[error(transparent)]
    Denylist(#[from] DenylistError),
    /// Connection/prepare/step failure.
    #[error(transparent)]
    Db(#[from] DbError),
}

impl From<rusqlite::Error> for ExecuteError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Db(DbError::Sqlite(error))
    }
}

impl ExecuteError {
    /// The denylist message, when this was a policy rejection.
    pub fn denied_message(&self) -> Option<&str> {
        match self {
            Self::Denylist(error) => Some(&error.message),
            Self::Db(_) => None,
        }
    }

    /// A human-readable message (upstream's `str(exception)`).
    pub fn text(&self) -> String {
        self.to_string()
    }
}

/// Validate and execute `sql` against `db_path` with a per-read row cap.
pub fn execute_sql(db_path: &Path, sql: &str, row_cap: i64) -> Result<Value, ExecuteError> {
    validate_sql(sql)?;
    let statements = split_statements(sql);
    let connection = open_connection(db_path)?;

    let mut results = Vec::with_capacity(statements.len());
    for statement in &statements {
        results.push(execute_statement(&connection, statement, row_cap)?);
    }
    if results.len() == 1 {
        return Ok(results.remove(0));
    }
    let mut body = Map::new();
    body.insert("kind".to_string(), Value::String("script".to_string()));
    body.insert("results".to_string(), Value::Array(results));
    Ok(Value::Object(body))
}

fn execute_statement(
    connection: &Connection,
    statement: &str,
    row_cap: i64,
) -> Result<Value, ExecuteError> {
    let mut prepared = connection.prepare(statement)?;
    if prepared.column_count() > 0 {
        return read_rows(&mut prepared, row_cap);
    }
    let rowcount = prepared.execute([])? as i64;
    let last_insert_rowid = connection.last_insert_rowid();
    let mut body = Map::new();
    body.insert("kind".to_string(), Value::String("exec".to_string()));
    body.insert("rowcount".to_string(), Value::from(rowcount));
    body.insert(
        "last_insert_rowid".to_string(),
        Value::from(last_insert_rowid),
    );
    Ok(Value::Object(body))
}

fn read_rows(prepared: &mut rusqlite::Statement<'_>, row_cap: i64) -> Result<Value, ExecuteError> {
    let columns: Vec<String> = prepared
        .column_names()
        .iter()
        .map(|name| (*name).to_string())
        .collect();
    let cap = row_cap.max(0) as usize;
    let mut rows = prepared.query([])?;
    let mut values: Vec<Value> = Vec::new();
    let mut truncated = false;
    while let Some(row) = rows.next()? {
        if values.len() >= cap {
            truncated = true;
            break;
        }
        let mut cells = Vec::with_capacity(columns.len());
        for index in 0..columns.len() {
            cells.push(cell_to_value(row.get_ref(index)?));
        }
        values.push(Value::Array(cells));
    }

    let mut body = Map::new();
    body.insert("kind".to_string(), Value::String("rows".to_string()));
    body.insert(
        "columns".to_string(),
        Value::Array(columns.into_iter().map(Value::String).collect()),
    );
    let rowcount = values.len();
    body.insert("rows".to_string(), Value::Array(values));
    body.insert("rowcount".to_string(), Value::from(rowcount as i64));
    body.insert("truncated".to_string(), Value::Bool(truncated));
    Ok(Value::Object(body))
}

fn cell_to_value(value: ValueRef<'_>) -> Value {
    match value {
        ValueRef::Null => Value::Null,
        ValueRef::Integer(number) => Value::from(number),
        ValueRef::Real(number) => serde_json::Number::from_f64(number)
            .map(Value::Number)
            // Python's `json.dumps` emits bare `NaN`/`Infinity`; JSON has no
            // number for those, so they surface as strings (documented parity
            // gap for pathological float cells).
            .unwrap_or_else(|| Value::String(format!("{number}"))),
        ValueRef::Text(bytes) => Value::String(String::from_utf8_lossy(bytes).into_owned()),
        ValueRef::Blob(bytes) => Value::String(python_bytes_repr(bytes)),
    }
}

/// Python `str(bytes)` (`b'...'`) for BLOB cells.
fn python_bytes_repr(bytes: &[u8]) -> String {
    let mut out = String::from("b'");
    for byte in bytes {
        match byte {
            b'\t' => out.push_str("\\t"),
            b'\n' => out.push_str("\\n"),
            b'\r' => out.push_str("\\r"),
            b'\\' => out.push_str("\\\\"),
            b'\'' => out.push_str("\\'"),
            0x20..=0x7e => out.push(char::from(*byte)),
            other => out.push_str(&format!("\\x{other:02x}")),
        }
    }
    out.push('\'');
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::ensure_tracker_db;
    use tempfile::TempDir;

    fn fresh_db() -> (TempDir, std::path::PathBuf) {
        let temp = TempDir::new().unwrap_or_else(|error| panic!("temp: {error}"));
        let colony = temp.path().join("c");
        let path = ensure_tracker_db(&colony).unwrap_or_else(|error| panic!("ensure: {error}"));
        (temp, path)
    }

    // Parity: core/tests/test_tracker_db.py::test_execute_sql_create_insert_select
    #[test]
    fn create_insert_select_shapes() {
        let (_temp, db_path) = fresh_db();
        let created = execute_sql(
            &db_path,
            "CREATE TABLE competitors (name TEXT, url TEXT)",
            1000,
        )
        .unwrap_or_else(|error| panic!("create: {error}"));
        assert_eq!(created["kind"], "exec");
        assert_eq!(created["rowcount"], 0);

        let inserted = execute_sql(
            &db_path,
            "INSERT INTO competitors (name, url) VALUES ('acme', 'https://acme.test')",
            1000,
        )
        .unwrap_or_else(|error| panic!("insert: {error}"));
        assert_eq!(inserted["kind"], "exec");
        assert_eq!(inserted["rowcount"], 1);
        assert_eq!(inserted["last_insert_rowid"], 1);

        let selected = execute_sql(&db_path, "SELECT name, url FROM competitors", 1000)
            .unwrap_or_else(|error| panic!("select: {error}"));
        assert_eq!(selected["kind"], "rows");
        assert_eq!(selected["columns"], serde_json::json!(["name", "url"]));
        assert_eq!(
            selected["rows"],
            serde_json::json!([["acme", "https://acme.test"]])
        );
        assert_eq!(selected["rowcount"], 1);
        assert_eq!(selected["truncated"], false);
    }

    // Parity: core/tests/test_tracker_db.py::test_execute_sql_multi_statement_script
    #[test]
    fn multi_statement_script_returns_each_result() {
        let (_temp, db_path) = fresh_db();
        let result = execute_sql(
            &db_path,
            "CREATE TABLE nums (n INTEGER); INSERT INTO nums VALUES (1); \
             INSERT INTO nums VALUES (2); SELECT n FROM nums ORDER BY n",
            1000,
        )
        .unwrap_or_else(|error| panic!("script: {error}"));
        assert_eq!(result["kind"], "script");
        let results = result["results"]
            .as_array()
            .unwrap_or_else(|| panic!("results missing"));
        assert_eq!(results.len(), 4);
        assert_eq!(results[3]["rows"], serde_json::json!([[1], [2]]));
    }

    // Parity: core/tests/test_tracker_db.py::test_execute_sql_truncation
    #[test]
    fn row_cap_truncates_and_flags() {
        let (_temp, db_path) = fresh_db();
        execute_sql(
            &db_path,
            "CREATE TABLE nums (n INTEGER); INSERT INTO nums VALUES (1); \
             INSERT INTO nums VALUES (2); INSERT INTO nums VALUES (3); \
             INSERT INTO nums VALUES (4); INSERT INTO nums VALUES (5)",
            1000,
        )
        .unwrap_or_else(|error| panic!("seed: {error}"));
        let result = execute_sql(&db_path, "SELECT n FROM nums ORDER BY n", 3)
            .unwrap_or_else(|error| panic!("select: {error}"));
        assert_eq!(result["rows"], serde_json::json!([[1], [2], [3]]));
        assert_eq!(result["rowcount"], 3);
        assert_eq!(result["truncated"], true);
    }

    // Parity: core/tests/test_tracker_db.py::test_execute_sql_rejects_before_running
    #[test]
    fn denied_script_does_not_run_any_statement() {
        let (_temp, db_path) = fresh_db();
        let error = execute_sql(
            &db_path,
            "CREATE TABLE will_not_be_made (id INTEGER); ATTACH DATABASE 'x' AS y",
            1000,
        )
        .unwrap_err();
        assert!(
            error
                .denied_message()
                .is_some_and(|text| text.contains("ATTACH"))
        );
        let connection = Connection::open(&db_path).unwrap_or_else(|err| panic!("open: {err}"));
        let exists: i64 = connection
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='will_not_be_made'",
                [],
                |row| row.get(0),
            )
            .unwrap_or_default();
        assert_eq!(exists, 0);
    }

    // Parity: core/tests/test_tracker_db.py::test_execute_sql_select_from_protected_works
    #[test]
    fn protected_tables_are_readable() {
        let (_temp, db_path) = fresh_db();
        let result = execute_sql(&db_path, "SELECT * FROM _tracker_registry", 1000)
            .unwrap_or_else(|error| panic!("select: {error}"));
        assert_eq!(result["rows"], serde_json::json!([]));
    }

    // Parity: framework/host/tracker_db.py::execute_sql (sqlite error)
    #[test]
    fn sqlite_failure_is_reported_as_db_error() {
        let (_temp, db_path) = fresh_db();
        let error = execute_sql(&db_path, "SELECT * FROM no_such_table", 1000).unwrap_err();
        assert!(matches!(error, ExecuteError::Db(_)));
        assert!(error.text().contains("no such table"));
    }

    // Parity-exempt: pins Python bytes repr for BLOB cells.
    #[test]
    fn blob_cells_render_like_python_str_bytes() {
        let (_temp, db_path) = fresh_db();
        execute_sql(&db_path, "CREATE TABLE blobs (b BLOB)", 1000)
            .unwrap_or_else(|error| panic!("create: {error}"));
        execute_sql(&db_path, "INSERT INTO blobs VALUES (x'00ff41')", 1000)
            .unwrap_or_else(|error| panic!("insert: {error}"));
        let result = execute_sql(&db_path, "SELECT b FROM blobs", 1000)
            .unwrap_or_else(|error| panic!("select: {error}"));
        assert_eq!(result["rows"], serde_json::json!([["b'\\x00\\xffA'"]]));
    }
}
