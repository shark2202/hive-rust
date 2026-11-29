//! The per-colony tracker database (SQLite schema v3).
//!
//! Trace: DATA-05. Parity: `framework/host/tracker_db.py`
//! (`ensure_tracker_db`, `install_change_triggers`, `prune_change_log`,
//! `_tracker_meta`, the CRM promote-link watermark).
//!
//! Every colony gets `{colony_dir}/tracker/tracker.db`. The queen designs the
//! domain schema with full SQL (denylist enforced); workers fill rows through
//! `tracker_upsert`, gated by `_tracker_registry`.

pub mod crm;
pub mod denylist;
pub mod execute;

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use rusqlite::Connection;
use serde_json::Value;
use thiserror::Error;

pub use denylist::{DenylistError, MAX_STATEMENTS_PER_CALL, PROTECTED_PREFIX};
pub use execute::{ExecuteError, execute_sql};

use crate::timeutil::now_iso;

/// Current on-disk schema version (`PRAGMA user_version`).
pub const SCHEMA_VERSION: i64 = 3;
/// Keep at most this many change-log entries.
pub const CHANGE_LOG_MAX: i64 = 10_000;

/// Bootstrap schema: only framework-owned tables.
pub const BOOTSTRAP_SCHEMA: &str = r"
CREATE TABLE IF NOT EXISTS _tracker_registry (
    table_name      TEXT PRIMARY KEY,
    write_columns   TEXT NOT NULL,    -- JSON array of column names
    key_columns     TEXT NOT NULL,    -- JSON array; empty = append mode
    mode            TEXT NOT NULL CHECK (mode IN ('upsert', 'append')),
    registered_at   TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS _tracker_meta (
    key             TEXT PRIMARY KEY,
    value           TEXT NOT NULL,
    updated_at      TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS _tracker_changes (
    id              INTEGER PRIMARY KEY,  -- monotonic cursor for since reads
    table_name      TEXT NOT NULL,
    pk              TEXT NOT NULL,        -- JSON object of key column -> value
    op              TEXT NOT NULL CHECK (op IN ('insert', 'update')),
    changed_at      TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS _tracker_changes_table_id
    ON _tracker_changes (table_name, id);
";

const PRAGMAS: &str = "PRAGMA journal_mode = WAL; \
PRAGMA synchronous = NORMAL; \
PRAGMA foreign_keys = ON; \
PRAGMA busy_timeout = 5000;";

/// Errors opening, migrating or querying the tracker DB.
#[derive(Debug, Error)]
pub enum DbError {
    /// Filesystem failure.
    #[error(transparent)]
    Io(#[from] std::io::Error),
    /// SQLite failure.
    #[error(transparent)]
    Sqlite(#[from] rusqlite::Error),
    /// SQL rejected by the tracker denylist.
    #[error(transparent)]
    Denylist(#[from] DenylistError),
}

impl DbError {
    /// A classified CLI error for this failure.
    pub fn to_tracker_error(&self, what: &str) -> crate::error::TrackerError {
        match self {
            Self::Denylist(error) => crate::error::denied(error.message.clone()),
            Self::Sqlite(error) => crate::error::from_sqlite(error, what),
            Self::Io(error) => crate::error::from_sqlite(error, what),
        }
    }
}

/// Open a connection with the standard pragmas applied.
///
/// WAL is sticky on the file; the rest are per-connection. The connection is in
/// autocommit mode, so callers control transactions with explicit
/// `BEGIN`/`COMMIT`.
pub fn open_connection(db_path: &Path) -> Result<Connection, DbError> {
    let connection = Connection::open(db_path)?;
    connection.busy_timeout(Duration::from_millis(5_000))?;
    connection.execute_batch(PRAGMAS)?;
    Ok(connection)
}

/// Quote a SQLite identifier (double embedded double-quotes).
pub fn quote_ident(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

/// Quote a SQL string literal (double embedded single-quotes).
pub fn quote_str(value: &str) -> String {
    format!("'{}'", value.replace('\'', "''"))
}

/// The two change-log trigger names for `table`.
pub fn change_trigger_names(table: &str) -> (String, String) {
    (
        format!("_tracker_chg__{table}__ins"),
        format!("_tracker_chg__{table}__upd"),
    )
}

/// Create or migrate `{colony_dir}/tracker/tracker.db`; returns its resolved
/// absolute path. Idempotent and safe to call on an initialized DB.
pub fn ensure_tracker_db(colony_dir: impl AsRef<Path>) -> Result<PathBuf, DbError> {
    let colony_dir = colony_dir.as_ref();
    let tracker_dir = colony_dir.join("tracker");
    fs::create_dir_all(&tracker_dir)?;
    let db_path = tracker_dir.join("tracker.db");

    {
        let connection = open_connection(&db_path)?;
        let current_version: i64 =
            connection.query_row("PRAGMA user_version", [], |row| row.get(0))?;
        if current_version < SCHEMA_VERSION {
            connection.execute_batch(BOOTSTRAP_SCHEMA)?;
            connection.pragma_update(None, "user_version", SCHEMA_VERSION)?;
            set_tracker_meta(&connection, "schema_version", &SCHEMA_VERSION.to_string())?;
            // Tables registered before the change log existed (schema < 3)
            // need their triggers created now.
            backfill_change_triggers(&connection);
        }
        let _ = prune_change_log(&connection);
    }

    let resolved = fs::canonicalize(&db_path).unwrap_or_else(|_| absolute_path(&db_path));
    let _ = crate::binding::patch_worker_configs(colony_dir, &resolved);
    Ok(resolved)
}

fn absolute_path(path: &Path) -> PathBuf {
    if path.is_absolute() {
        return path.to_path_buf();
    }
    std::env::current_dir()
        .map(|cwd| cwd.join(path))
        .unwrap_or_else(|_| path.to_path_buf())
}

/// (Re)create the AFTER INSERT/UPDATE change-log triggers on `table`.
///
/// The triggers live in the DB file, so every writer is logged (worker upserts,
/// queen raw SQL, UI row edits). DROP+CREATE makes re-registration idempotent.
pub fn install_change_triggers(
    connection: &Connection,
    table: &str,
    key_columns: &[String],
) -> Result<(), rusqlite::Error> {
    let parts: Vec<String> = key_columns
        .iter()
        .map(|column| format!("{}, NEW.{}", quote_str(column), quote_ident(column)))
        .collect();
    let pk_expression = format!("json_object({})", parts.join(", "));
    let (insert_trigger, update_trigger) = change_trigger_names(table);
    for (trigger_name, operation, event) in [
        (insert_trigger, "insert", "INSERT"),
        (update_trigger, "update", "UPDATE"),
    ] {
        connection.execute(
            &format!("DROP TRIGGER IF EXISTS {}", quote_ident(&trigger_name)),
            [],
        )?;
        connection.execute(
            &format!(
                "CREATE TRIGGER {} AFTER {event} ON {} BEGIN \
                 INSERT INTO _tracker_changes (table_name, pk, op, changed_at) \
                 VALUES ({}, {pk_expression}, {}, \
                 strftime('%Y-%m-%dT%H:%M:%SZ', 'now')); END",
                quote_ident(&trigger_name),
                quote_ident(table),
                quote_str(table),
                quote_str(operation),
            ),
            [],
        )?;
    }
    Ok(())
}

/// Install change triggers for every already-registered table (schema
/// migration backfill).
pub fn backfill_change_triggers(connection: &Connection) {
    let rows = connection
        .prepare("SELECT table_name, key_columns FROM _tracker_registry")
        .and_then(|mut statement| {
            statement
                .query_map([], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                })?
                .collect::<Result<Vec<_>, _>>()
        });
    let Ok(entries) = rows else {
        return;
    };
    for (table, key_json) in entries {
        let Ok(parsed) = serde_json::from_str::<Value>(&key_json) else {
            continue;
        };
        let Some(items) = parsed.as_array() else {
            continue;
        };
        let keys: Vec<String> = items
            .iter()
            .filter_map(Value::as_str)
            .filter(|key| !key.is_empty())
            .map(str::to_string)
            .collect();
        if keys.is_empty() {
            continue;
        }
        let exists = connection.query_row(
            "SELECT 1 FROM sqlite_master WHERE type='table' AND name=?",
            [&table],
            |row| row.get::<_, i64>(0),
        );
        if exists.is_err() {
            continue;
        }
        let _ = install_change_triggers(connection, &table, &keys);
    }
}

/// Drop change-log entries beyond the newest [`CHANGE_LOG_MAX`].
pub fn prune_change_log(connection: &Connection) -> Result<(), rusqlite::Error> {
    connection.execute(
        "DELETE FROM _tracker_changes WHERE id <= \
         (SELECT COALESCE(MAX(id), 0) FROM _tracker_changes) - ?",
        [CHANGE_LOG_MAX],
    )?;
    Ok(())
}

/// Read a `_tracker_meta` value.
pub fn get_tracker_meta(
    connection: &Connection,
    key: &str,
) -> Result<Option<String>, rusqlite::Error> {
    use rusqlite::OptionalExtension;
    connection
        .query_row(
            "SELECT value FROM _tracker_meta WHERE key = ?",
            [key],
            |row| row.get::<_, String>(0),
        )
        .optional()
}

/// Write a `_tracker_meta` value (insert or replace).
pub fn set_tracker_meta(
    connection: &Connection,
    key: &str,
    value: &str,
) -> Result<(), rusqlite::Error> {
    connection.execute(
        "INSERT OR REPLACE INTO _tracker_meta(key, value, updated_at) VALUES (?, ?, ?)",
        rusqlite::params![key, value, now_iso()],
    )?;
    Ok(())
}

/// One row of the change log (the "since" cursor read).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChangeEntry {
    /// Monotonic cursor.
    pub id: i64,
    /// Domain table name.
    pub table_name: String,
    /// JSON object of key column -> value.
    pub pk: String,
    /// `insert` or `update`.
    pub op: String,
    /// UTC timestamp written by the trigger.
    pub changed_at: String,
}

/// Read change-log entries newer than `since_id`, optionally for one table.
///
/// Upstream exposes the log through raw SQL; this helper pins the cursor shape
/// used by the UI/snapshot reader (`_tracker_changes` is the timeline).
pub fn changes_since(
    connection: &Connection,
    table: Option<&str>,
    since_id: i64,
) -> Result<Vec<ChangeEntry>, rusqlite::Error> {
    let map_row = |row: &rusqlite::Row<'_>| {
        Ok(ChangeEntry {
            id: row.get(0)?,
            table_name: row.get(1)?,
            pk: row.get(2)?,
            op: row.get(3)?,
            changed_at: row.get(4)?,
        })
    };
    let mut entries = Vec::new();
    match table {
        Some(name) => {
            let mut statement = connection.prepare(
                "SELECT id, table_name, pk, op, changed_at FROM _tracker_changes \
                 WHERE table_name = ? AND id > ? ORDER BY id",
            )?;
            let rows = statement.query_map(rusqlite::params![name, since_id], map_row)?;
            for row in rows {
                entries.push(row?);
            }
        }
        None => {
            let mut statement = connection.prepare(
                "SELECT id, table_name, pk, op, changed_at FROM _tracker_changes \
                 WHERE id > ? ORDER BY id",
            )?;
            let rows = statement.query_map([since_id], map_row)?;
            for row in rows {
                entries.push(row?);
            }
        }
    }
    Ok(entries)
}

/// Idempotently ensure every colony directory under `root` has a tracker DB.
///
/// `root = None` resolves `HIVE_HOME/colonies` (upstream's `COLONIES_DIR`).
/// A missing root yields an empty list.
pub fn ensure_all_colony_tracker_dbs(root: Option<&Path>) -> Vec<PathBuf> {
    let resolved_root = match root {
        Some(path) => Some(path.to_path_buf()),
        None => hive_home::resolve().ok().map(|home| home.colonies_dir()),
    };
    let Some(root) = resolved_root else {
        return Vec::new();
    };
    if !root.is_dir() {
        return Vec::new();
    }
    let Ok(read_dir) = fs::read_dir(&root) else {
        return Vec::new();
    };
    let mut entries: Vec<PathBuf> = read_dir
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.is_dir())
        .collect();
    entries.sort();
    let mut initialized = Vec::new();
    for entry in entries {
        if let Ok(path) = ensure_tracker_db(&entry) {
            initialized.push(path);
        }
    }
    initialized
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn colony(temp: &TempDir, name: &str) -> PathBuf {
        let dir = temp.path().join(name);
        fs::create_dir_all(&dir).unwrap_or_else(|error| panic!("mkdir: {error}"));
        dir
    }

    // Parity: core/tests/test_tracker_db.py::test_ensure_tracker_db_fresh
    #[test]
    fn ensure_creates_fresh_schema_v3() {
        let temp = TempDir::new().unwrap_or_else(|error| panic!("temp: {error}"));
        let colony_dir = colony(&temp, "c");
        let db_path =
            ensure_tracker_db(&colony_dir).unwrap_or_else(|error| panic!("ensure: {error}"));

        assert_eq!(
            db_path.file_name().and_then(|name| name.to_str()),
            Some("tracker.db")
        );
        assert_eq!(
            db_path
                .parent()
                .and_then(|path| path.file_name())
                .and_then(|name| name.to_str()),
            Some("tracker")
        );
        assert!(db_path.is_absolute());

        let connection = open_connection(&db_path).unwrap_or_else(|error| panic!("open: {error}"));
        let journal: String = connection
            .query_row("PRAGMA journal_mode", [], |row| row.get(0))
            .unwrap_or_default();
        assert_eq!(journal.to_lowercase(), "wal");
        let version: i64 = connection
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .unwrap_or_default();
        assert_eq!(version, SCHEMA_VERSION);
        for table in ["_tracker_registry", "_tracker_meta", "_tracker_changes"] {
            let exists: i64 = connection
                .query_row(
                    "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name=?",
                    [table],
                    |row| row.get(0),
                )
                .unwrap_or_default();
            assert_eq!(exists, 1, "missing table {table}");
        }
        let index_exists: i64 = connection
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type='index' AND name='_tracker_changes_table_id'",
                [],
                |row| row.get(0),
            )
            .unwrap_or_default();
        assert_eq!(index_exists, 1);
        assert_eq!(
            get_tracker_meta(&connection, "schema_version").unwrap_or_default(),
            Some("3".to_string())
        );
    }

    // Parity: core/tests/test_tracker_db.py::test_ensure_tracker_db_idempotent
    #[test]
    fn ensure_is_idempotent() {
        let temp = TempDir::new().unwrap_or_else(|error| panic!("temp: {error}"));
        let colony_dir = colony(&temp, "c");
        let first =
            ensure_tracker_db(&colony_dir).unwrap_or_else(|error| panic!("ensure: {error}"));
        let second =
            ensure_tracker_db(&colony_dir).unwrap_or_else(|error| panic!("ensure: {error}"));
        assert_eq!(first, second);
        let connection = open_connection(&first).unwrap_or_else(|error| panic!("open: {error}"));
        let version: i64 = connection
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .unwrap_or_default();
        assert_eq!(version, SCHEMA_VERSION);
    }

    // Parity: core/tests/test_tracker_db.py::test_ensure_tracker_db_preserves_user_data
    #[test]
    fn ensure_preserves_queen_tables() {
        let temp = TempDir::new().unwrap_or_else(|error| panic!("temp: {error}"));
        let colony_dir = colony(&temp, "c");
        let db_path =
            ensure_tracker_db(&colony_dir).unwrap_or_else(|error| panic!("ensure: {error}"));
        execute_sql(
            &db_path,
            "CREATE TABLE competitors (name TEXT, url TEXT)",
            1000,
        )
        .unwrap_or_else(|error| panic!("create: {error}"));
        execute_sql(
            &db_path,
            "INSERT INTO competitors (name, url) VALUES ('acme', 'https://acme.test')",
            1000,
        )
        .unwrap_or_else(|error| panic!("insert: {error}"));
        ensure_tracker_db(&colony_dir).unwrap_or_else(|error| panic!("ensure: {error}"));
        let result = execute_sql(&db_path, "SELECT name, url FROM competitors", 1000)
            .unwrap_or_else(|error| panic!("select: {error}"));
        assert_eq!(
            result["rows"],
            serde_json::json!([["acme", "https://acme.test"]])
        );
    }

    // Parity: core/tests/test_tracker_db.py::test_migration_backfills_change_triggers
    #[test]
    fn migration_from_v2_backfills_change_triggers() {
        let temp = TempDir::new().unwrap_or_else(|error| panic!("temp: {error}"));
        let colony_dir = colony(&temp, "legacy");
        let tracker_dir = colony_dir.join("tracker");
        fs::create_dir_all(&tracker_dir).unwrap_or_else(|error| panic!("mkdir: {error}"));
        let db_path = tracker_dir.join("tracker.db");
        {
            let connection =
                Connection::open(&db_path).unwrap_or_else(|error| panic!("open: {error}"));
            connection
                .execute_batch(
                    "CREATE TABLE _tracker_registry (table_name TEXT PRIMARY KEY, write_columns TEXT NOT NULL, key_columns TEXT NOT NULL, mode TEXT NOT NULL, registered_at TEXT NOT NULL);
                     CREATE TABLE _tracker_meta (key TEXT PRIMARY KEY, value TEXT NOT NULL, updated_at TEXT NOT NULL);
                     CREATE TABLE leads (id TEXT PRIMARY KEY, v TEXT);
                     INSERT INTO _tracker_registry VALUES ('leads', '[\"v\"]', '[\"id\"]', 'upsert', 'x');
                     PRAGMA user_version = 2;",
                )
                .unwrap_or_else(|error| panic!("seed: {error}"));
        }

        ensure_tracker_db(&colony_dir).unwrap_or_else(|error| panic!("ensure: {error}"));

        let connection = Connection::open(&db_path).unwrap_or_else(|error| panic!("open: {error}"));
        let version: i64 = connection
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .unwrap_or_default();
        assert_eq!(version, SCHEMA_VERSION);
        let (insert_trigger, update_trigger) = change_trigger_names("leads");
        for trigger in [insert_trigger, update_trigger] {
            let exists: i64 = connection
                .query_row(
                    "SELECT COUNT(*) FROM sqlite_master WHERE type='trigger' AND name=?",
                    [&trigger],
                    |row| row.get(0),
                )
                .unwrap_or_default();
            assert_eq!(exists, 1, "missing trigger {trigger}");
        }
        connection
            .execute("INSERT INTO leads (id) VALUES ('a')", [])
            .unwrap_or_else(|error| panic!("insert: {error}"));
        let entry = changes_since(&connection, Some("leads"), 0)
            .unwrap_or_else(|error| panic!("changes: {error}"))
            .pop()
            .unwrap_or_else(|| panic!("no change logged"));
        assert_eq!(entry.pk, r#"{"id":"a"}"#);
        assert_eq!(entry.op, "insert");
    }

    // Parity: core/tests/test_tracker_db.py::test_prune_change_log_caps_entries
    #[test]
    fn prune_keeps_newest_entries_and_cursor() {
        let temp = TempDir::new().unwrap_or_else(|error| panic!("temp: {error}"));
        let colony_dir = colony(&temp, "c");
        let db_path =
            ensure_tracker_db(&colony_dir).unwrap_or_else(|error| panic!("ensure: {error}"));
        let mut connection =
            Connection::open(&db_path).unwrap_or_else(|error| panic!("open: {error}"));
        {
            let transaction = connection
                .transaction()
                .unwrap_or_else(|error| panic!("tx: {error}"));
            {
                let mut statement = transaction
                    .prepare("INSERT INTO _tracker_changes (table_name, pk, op, changed_at) VALUES ('t', '{}', 'insert', 'x')")
                    .unwrap_or_else(|error| panic!("prepare: {error}"));
                for _ in 0..CHANGE_LOG_MAX + 50 {
                    statement
                        .execute([])
                        .unwrap_or_else(|error| panic!("insert: {error}"));
                }
            }
            transaction
                .commit()
                .unwrap_or_else(|error| panic!("commit: {error}"));
        }
        prune_change_log(&connection).unwrap_or_else(|error| panic!("prune: {error}"));
        let count: i64 = connection
            .query_row("SELECT COUNT(*) FROM _tracker_changes", [], |row| {
                row.get(0)
            })
            .unwrap_or_default();
        assert_eq!(count, CHANGE_LOG_MAX);
        let minimum: i64 = connection
            .query_row("SELECT MIN(id) FROM _tracker_changes", [], |row| row.get(0))
            .unwrap_or_default();
        assert_eq!(minimum, 51);

        // Cursor reads return exactly the entries after the watermark.
        let tail = changes_since(&connection, None, CHANGE_LOG_MAX + 48)
            .unwrap_or_else(|error| panic!("changes: {error}"));
        assert_eq!(tail.len(), 2);
        assert_eq!(tail[1].id, CHANGE_LOG_MAX + 50);
    }

    // Parity-exempt: pins sqlite's "not a database" failure on ensure.
    #[test]
    fn corrupt_database_is_an_error_not_a_fresh_db() {
        let temp = TempDir::new().unwrap_or_else(|error| panic!("temp: {error}"));
        let colony_dir = colony(&temp, "broken");
        let tracker_dir = colony_dir.join("tracker");
        fs::create_dir_all(&tracker_dir).unwrap_or_else(|error| panic!("mkdir: {error}"));
        fs::write(tracker_dir.join("tracker.db"), b"definitely not sqlite")
            .unwrap_or_else(|error| panic!("write: {error}"));
        assert!(ensure_tracker_db(&colony_dir).is_err());
    }

    // Parity: framework/host/tracker_db.py::execute_sql (autocommit scripts)
    #[test]
    fn transaction_script_is_atomic() {
        let temp = TempDir::new().unwrap_or_else(|error| panic!("temp: {error}"));
        let colony_dir = colony(&temp, "tx");
        let db_path =
            ensure_tracker_db(&colony_dir).unwrap_or_else(|error| panic!("ensure: {error}"));
        execute_sql(
            &db_path,
            "CREATE TABLE t (id INTEGER); BEGIN; INSERT INTO t VALUES (1); ROLLBACK;",
            1000,
        )
        .unwrap_or_else(|error| panic!("script: {error}"));
        let result = execute_sql(&db_path, "SELECT COUNT(*) FROM t", 1000)
            .unwrap_or_else(|error| panic!("select: {error}"));
        assert_eq!(result["rows"], serde_json::json!([[0]]));
    }

    // Parity: core/tests/test_tracker_db.py::test_ensure_all_colony_tracker_dbs_backfill
    #[test]
    fn ensure_all_colonies_backfills_directories_only() {
        let temp = TempDir::new().unwrap_or_else(|error| panic!("temp: {error}"));
        let root = temp.path().join("colonies");
        for name in ["alpha", "beta"] {
            fs::create_dir_all(root.join(name)).unwrap_or_else(|error| panic!("mkdir: {error}"));
        }
        fs::write(root.join("gamma"), b"not a colony")
            .unwrap_or_else(|error| panic!("write: {error}"));

        let initialized = ensure_all_colony_tracker_dbs(Some(&root));
        assert_eq!(initialized.len(), 2);
        for path in &initialized {
            assert!(path.exists());
            assert_eq!(
                path.file_name().and_then(|name| name.to_str()),
                Some("tracker.db")
            );
        }
        assert!(ensure_all_colony_tracker_dbs(Some(&root.join("missing"))).is_empty());
    }
}
