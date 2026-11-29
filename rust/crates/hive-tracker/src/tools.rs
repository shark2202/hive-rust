//! Tracker tools: `tracker_sql`, `tracker_register_writable`,
//! `tracker_upsert`, `tracker_query` and the `scope='global'` dispatch.
//!
//! Trace: DATA-05. Parity: `framework/tools/tracker_tools.py`; structural
//! reference `go_hive/go-hive/internal/tracker/{tools,global}.go`.
//!
//! `scope='colony'` (the default) targets this colony's SQLite `tracker.db`.
//! `scope='global'` targets the team's shared cloud DB. The cloud client itself
//! belongs to DATA-04 (`hive-storage::global_db`); here the backend is a
//! [`GlobalDb`] trait so the contract can be tested without a network stack and
//! wired at integration time. The default provider reproduces upstream's
//! unsigned-host behaviour exactly (`NotSignedIn`), never a local fake.

use std::collections::BTreeSet;
use std::path::Path;
use std::sync::Arc;

use rusqlite::OptionalExtension;
use rusqlite::types::Value as SqlValue;
use serde_json::{Map, Value, json};

use crate::binding::ColonyBinding;
use crate::db::crm;
use crate::db::denylist::{effective_statement, is_protected_table, split_statements};
use crate::db::execute_sql;
use crate::db::{
    DbError, ExecuteError, ensure_tracker_db, install_change_triggers, open_connection,
    prune_change_log, quote_ident,
};
use crate::pyjson;
use crate::timeutil::now_iso;

/// The exact "no colony context" message upstream returns.
pub const NO_BINDING_ERROR: &str = "no colony context — this tool only works inside a colony. The queen reaches colony mode by \
     calling suggest_colony and waiting for the user to confirm the Create Colony popup; workers \
     receive the binding via input_data automatically.";

/// Workers may not reach the shared cloud DB.
pub const WORKER_GLOBAL_SCOPE_ERROR: &str = "scope='global' is queen-only — workers write only the colony tracker. Record your result \
     here (scope='colony') and report it to the queen; she owns the shared global DB.";

/// The message upstream's global-DB client raises without a cloud session.
pub const NOT_SIGNED_IN_ERROR: &str = "Sign in to use the shared global DB — no cloud session \
     (HIVE_CLOUD_JWT / HIVE_CLOUD_BASE unset).";

/// Tools that must never appear in a worker registry.
pub const QUEEN_ONLY_TRACKER_TOOLS: [&str; 2] = ["tracker_sql", "tracker_register_writable"];

fn failure(message: impl Into<String>) -> Value {
    let message = message.into();
    json!({"success": false, "error": message})
}

fn success_with(fields: Map<String, Value>) -> Value {
    let mut body = Map::new();
    body.insert("success".to_string(), Value::Bool(true));
    for (key, value) in fields {
        body.insert(key, value);
    }
    Value::Object(body)
}

fn success_from_result(result: Value) -> Value {
    match result {
        Value::Object(fields) => success_with(fields),
        other => success_with(Map::from_iter([("value".to_string(), other)])),
    }
}

/// Normalize the tool `scope` input: missing/blank means `"colony"`, else
/// trimmed lowercase.
pub fn scope_of(inputs: &Map<String, Value>) -> String {
    let scope = inputs
        .get("scope")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_lowercase();
    if scope.is_empty() {
        "colony".to_string()
    } else {
        scope
    }
}

/// `int(inputs.get("row_cap") or 1000)`, clamped to the Python default for
/// non-positive values (the tool schema's minimum is 1).
pub fn row_cap_of(inputs: &Map<String, Value>) -> i64 {
    let Some(value) = inputs.get("row_cap") else {
        return 1000;
    };
    let cap = value
        .as_i64()
        .or_else(|| value.as_u64().and_then(|n| i64::try_from(n).ok()))
        .or_else(|| value.as_f64().map(|n| n as i64));
    match cap {
        Some(number) if number > 0 => number,
        _ => 1000,
    }
}

/// `tracker_sql`: raw SQL against the colony tracker (queen-only at the
/// registry level).
pub fn tracker_sql(binding: Option<&ColonyBinding>, sql: &str, row_cap: i64) -> Value {
    let Some(binding) = binding else {
        return failure(NO_BINDING_ERROR);
    };
    if sql.trim().is_empty() {
        return failure("tracker_sql: 'sql' is required.");
    }
    if let Err(error) = ensure_tracker_db(&binding.dir) {
        return failure(format!("tracker_sql: {error}"));
    }
    match execute_sql(&binding.tracker_db, sql, row_cap) {
        Ok(result) => success_from_result(result),
        Err(ExecuteError::Denylist(error)) => {
            failure(format!("tracker_sql denied: {}", error.message))
        }
        Err(ExecuteError::Db(error)) => failure(format!("tracker_sql sqlite error: {error}")),
    }
}

fn table_exists(connection: &rusqlite::Connection, table: &str) -> bool {
    connection
        .query_row(
            "SELECT 1 FROM sqlite_master WHERE type='table' AND name=?",
            [table],
            |row| row.get::<_, i64>(0),
        )
        .is_ok()
}

fn table_columns(connection: &rusqlite::Connection, table: &str) -> rusqlite::Result<Vec<String>> {
    let mut statement =
        connection.prepare(&format!("PRAGMA table_info({})", quote_ident(table)))?;
    let rows = statement.query_map([], |row| row.get::<_, String>(1))?;
    rows.collect()
}

fn key_columns_uniquely_indexed(
    connection: &rusqlite::Connection,
    table: &str,
    keys: &[String],
) -> rusqlite::Result<bool> {
    let key_set: BTreeSet<&str> = keys.iter().map(String::as_str).collect();
    let mut list = connection.prepare(&format!("PRAGMA index_list({})", quote_ident(table)))?;
    let indexes = list.query_map([], |row| {
        Ok((row.get::<_, String>(1)?, row.get::<_, i64>(2)?))
    })?;
    let mut collected = Vec::new();
    for index in indexes {
        let (name, unique) = index?;
        if unique != 0 {
            collected.push(name);
        }
    }
    drop(list);
    for index_name in collected {
        let mut info =
            connection.prepare(&format!("PRAGMA index_info({})", quote_ident(&index_name)))?;
        let names = info.query_map([], |row| row.get::<_, Option<String>>(2))?;
        let mut columns: BTreeSet<String> = BTreeSet::new();
        for name in names {
            if let Some(name) = name? {
                columns.insert(name);
            }
        }
        let index_set: BTreeSet<&str> = columns.iter().map(String::as_str).collect();
        if index_set == key_set {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Validate and record a `_tracker_registry` row, installing change triggers.
#[allow(clippy::too_many_lines)]
pub fn register_writable(
    binding: Option<&ColonyBinding>,
    table: &str,
    write_columns: &[String],
    key_columns: &[String],
) -> Value {
    let Some(binding) = binding else {
        return failure(NO_BINDING_ERROR);
    };
    let table = table.trim();
    if table.is_empty() {
        return failure("table is required");
    }
    if is_protected_table(table) {
        return failure(format!(
            "table '{table}' is in the protected '_*' namespace and cannot be registered for \
             worker writes."
        ));
    }
    if key_columns.is_empty() {
        return failure(
            "key_columns is required and must be non-empty. Without keys, workers can't upsert \
             idempotently — re-dispatched workers would create duplicate rows. Add a PRIMARY KEY \
             or UNIQUE INDEX on the table and pass those column(s) as key_columns.",
        );
    }
    let mode = "upsert";
    if let Err(error) = ensure_tracker_db(&binding.dir) {
        return failure(format!("tracker_register_writable: {error}"));
    }
    let connection = match open_connection(&binding.tracker_db) {
        Ok(connection) => connection,
        Err(error) => {
            return failure(format!("tracker_register_writable sqlite error: {error}"));
        }
    };
    if !table_exists(&connection, table) {
        return failure(format!(
            "table '{table}' does not exist in tracker.db. CREATE the table via tracker_sql first."
        ));
    }
    let actual_columns = match table_columns(&connection, table) {
        Ok(columns) => columns,
        Err(error) => {
            return failure(format!("tracker_register_writable sqlite error: {error}"));
        }
    };
    let actual_set: BTreeSet<&str> = actual_columns.iter().map(String::as_str).collect();
    let missing_write: Vec<&String> = write_columns
        .iter()
        .filter(|column| !actual_set.contains(column.as_str()))
        .collect();
    if !missing_write.is_empty() {
        let missing: Vec<String> = missing_write.into_iter().cloned().collect();
        return failure(format!(
            "write_columns not found on '{table}': {}. Existing: {}",
            pyjson::repr_string_list(&missing),
            pyjson::repr_string_list(&actual_columns)
        ));
    }
    let missing_key: Vec<&String> = key_columns
        .iter()
        .filter(|column| !actual_set.contains(column.as_str()))
        .collect();
    if !missing_key.is_empty() {
        let missing: Vec<String> = missing_key.into_iter().cloned().collect();
        return failure(format!(
            "key_columns not found on '{table}': {}",
            pyjson::repr_string_list(&missing)
        ));
    }
    match key_columns_uniquely_indexed(&connection, table, key_columns) {
        Ok(true) => {}
        Ok(false) => {
            return failure(format!(
                "key_columns {} are not covered by a UNIQUE index on '{table}'. Add PRIMARY KEY \
                 or CREATE UNIQUE INDEX before registering for upsert.",
                pyjson::repr_string_list(key_columns)
            ));
        }
        Err(error) => {
            return failure(format!("tracker_register_writable sqlite error: {error}"));
        }
    }

    if let Err(error) = connection.execute(
        "INSERT INTO _tracker_registry
            (table_name, write_columns, key_columns, mode, registered_at)
         VALUES (?, ?, ?, ?, ?)
         ON CONFLICT(table_name) DO UPDATE SET
            write_columns = excluded.write_columns,
            key_columns   = excluded.key_columns,
            mode          = excluded.mode,
            registered_at = excluded.registered_at",
        rusqlite::params![
            table,
            pyjson::string_array(write_columns),
            pyjson::string_array(key_columns),
            mode,
            now_iso()
        ],
    ) {
        return failure(format!("tracker_register_writable sqlite error: {error}"));
    }
    if let Err(error) = install_change_triggers(&connection, table, key_columns) {
        return failure(format!("tracker_register_writable sqlite error: {error}"));
    }

    let mut fields = Map::new();
    fields.insert("table".to_string(), Value::String(table.to_string()));
    fields.insert(
        "write_columns".to_string(),
        Value::Array(write_columns.iter().cloned().map(Value::String).collect()),
    );
    fields.insert(
        "key_columns".to_string(),
        Value::Array(key_columns.iter().cloned().map(Value::String).collect()),
    );
    fields.insert("mode".to_string(), Value::String(mode.to_string()));
    fields.insert(
        "message".to_string(),
        Value::String(format!(
            "Registered '{table}' for worker writes (mode={mode}, key_columns={}).",
            pyjson::repr_string_list(key_columns)
        )),
    );
    success_with(fields)
}

fn decode_string_list(raw: &str) -> Option<Vec<String>> {
    let parsed: Vec<Value> = serde_json::from_str(raw).ok()?;
    parsed
        .into_iter()
        .map(|item| item.as_str().map(str::to_string))
        .collect()
}

fn to_sql_value(value: &Value) -> SqlValue {
    match value {
        Value::Null => SqlValue::Null,
        Value::Bool(flag) => SqlValue::Integer(if *flag { 1 } else { 0 }),
        Value::Number(number) => {
            if let Some(integer) = number.as_i64() {
                SqlValue::Integer(integer)
            } else if let Some(integer) = number.as_u64().and_then(|n| i64::try_from(n).ok()) {
                SqlValue::Integer(integer)
            } else {
                SqlValue::Real(number.as_f64().unwrap_or_default())
            }
        }
        Value::String(text) => SqlValue::Text(text.clone()),
        Value::Array(_) | Value::Object(_) => SqlValue::Text(pyjson::dumps(value, false)),
    }
}

/// `tracker_upsert`: INSERT ... ON CONFLICT(<keys>) DO UPDATE for a registered
/// table.
pub fn upsert(binding: Option<&ColonyBinding>, table: &str, row: &Map<String, Value>) -> Value {
    let Some(binding) = binding else {
        return failure(NO_BINDING_ERROR);
    };
    let table = table.trim();
    if table.is_empty() {
        return failure("table is required");
    }
    if is_protected_table(table) {
        return failure(format!(
            "refusing to write to framework-owned table '{table}' (_* is reserved)."
        ));
    }
    if row.is_empty() {
        return failure("row must be a non-empty object of column→value");
    }
    let connection = match open_connection(&binding.tracker_db) {
        Ok(connection) => connection,
        Err(error) => return failure(format!("tracker_upsert sqlite error: {error}")),
    };

    let registry: Option<(String, String, String)> = match connection
        .query_row(
            "SELECT write_columns, key_columns, mode FROM _tracker_registry WHERE table_name = ?",
            [table],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                ))
            },
        )
        .optional()
    {
        Ok(registry) => registry,
        Err(error) => return failure(format!("tracker_upsert sqlite error: {error}")),
    };
    let Some((write_raw, key_raw, mode)) = registry else {
        return failure(format!(
            "table '{table}' is not registered for worker writes. The queen must call \
             tracker_register_writable first."
        ));
    };
    let (Some(write_columns), Some(key_columns)) =
        (decode_string_list(&write_raw), decode_string_list(&key_raw))
    else {
        return failure("registry row is corrupt; re-register the table");
    };

    let allowed: BTreeSet<&str> = write_columns
        .iter()
        .chain(key_columns.iter())
        .map(String::as_str)
        .collect();
    let unknown: Vec<String> = row
        .keys()
        .filter(|column| !allowed.contains(column.as_str()))
        .cloned()
        .collect();
    if !unknown.is_empty() {
        let mut allowed_sorted: Vec<String> =
            allowed.iter().map(|name| (*name).to_string()).collect();
        allowed_sorted.sort();
        return failure(format!(
            "columns not in write/key list: {}. Allowed: {}",
            pyjson::repr_string_list(&unknown),
            pyjson::repr_string_list(&allowed_sorted)
        ));
    }
    if mode == "upsert" {
        let missing: Vec<String> = key_columns
            .iter()
            .filter(|key| !row.contains_key(key.as_str()))
            .cloned()
            .collect();
        if !missing.is_empty() {
            return failure(format!(
                "row is missing key_columns {} required for upsert",
                pyjson::repr_string_list(&missing)
            ));
        }
    }

    // Python iterates `row.keys()` (insertion order) and pre-encodes
    // bool/list/dict values before binding.
    let columns: Vec<&String> = row.keys().collect();
    let values: Vec<SqlValue> = columns
        .iter()
        .map(|column| to_sql_value(row.get(column.as_str()).unwrap_or(&Value::Null)))
        .collect();
    let quoted_columns = columns
        .iter()
        .map(|column| quote_ident(column))
        .collect::<Vec<_>>()
        .join(", ");
    let placeholders = vec!["?"; columns.len()].join(", ");
    let base = format!(
        "INSERT INTO {} ({quoted_columns}) VALUES ({placeholders})",
        quote_ident(table)
    );
    let statement = if mode == "upsert" {
        let key_set: BTreeSet<&str> = key_columns.iter().map(String::as_str).collect();
        let conflict = key_columns
            .iter()
            .map(|key| quote_ident(key))
            .collect::<Vec<_>>()
            .join(", ");
        let update_columns: Vec<&String> = columns
            .iter()
            .filter(|column| !key_set.contains(column.as_str()))
            .copied()
            .collect();
        if update_columns.is_empty() {
            format!("{base} ON CONFLICT ({conflict}) DO NOTHING")
        } else {
            let assignments = update_columns
                .iter()
                .map(|column| format!("{} = excluded.{}", quote_ident(column), quote_ident(column)))
                .collect::<Vec<_>>()
                .join(", ");
            format!("{base} ON CONFLICT ({conflict}) DO UPDATE SET {assignments}")
        }
    } else {
        base
    };

    let rowcount = match connection.execute(&statement, rusqlite::params_from_iter(values.iter())) {
        Ok(changed) => changed as i64,
        Err(error) => return failure(format!("tracker_upsert sqlite error: {error}")),
    };
    let last_insert_rowid = connection.last_insert_rowid();
    let _ = prune_change_log(&connection);

    let mut fields = Map::new();
    fields.insert("table".to_string(), Value::String(table.to_string()));
    fields.insert("mode".to_string(), Value::String(mode));
    fields.insert("rowcount".to_string(), Value::from(rowcount));
    fields.insert(
        "last_insert_rowid".to_string(),
        Value::from(last_insert_rowid),
    );
    success_with(fields)
}

/// `tracker_query`: SELECT/EXPLAIN-only reads against the colony tracker.
pub fn query(binding: Option<&ColonyBinding>, sql: &str, row_cap: i64) -> Value {
    let Some(binding) = binding else {
        return failure(NO_BINDING_ERROR);
    };
    if sql.trim().is_empty() {
        return failure("tracker_query: 'sql' is required.");
    }
    let statements = split_statements(sql);
    if statements.is_empty() {
        return failure("tracker_query: no statements");
    }
    if statements.len() > 1 {
        return failure(format!(
            "tracker_query accepts ONE statement per call (got {}). Use tracker_sql for scripts.",
            statements.len()
        ));
    }
    let (verb, _) = effective_statement(&statements[0]);
    if verb != "SELECT" && verb != "EXPLAIN" {
        return failure(format!(
            "tracker_query is SELECT-only; rejected statement verb '{verb}'. For writes, use \
             tracker_upsert."
        ));
    }
    match execute_sql(&binding.tracker_db, sql, row_cap) {
        Ok(result) => success_from_result(result),
        Err(ExecuteError::Denylist(error)) => {
            failure(format!("tracker_query denied: {}", error.message))
        }
        Err(ExecuteError::Db(error)) => failure(format!("tracker_query sqlite error: {error}")),
    }
}

// ---------------------------------------------------------------------------
// scope='global'
// ---------------------------------------------------------------------------

/// Failure from the shared cloud DB backend.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GlobalDbError {
    /// No signed-in cloud session (upstream `NotSignedInError`).
    NotSignedIn(String),
    /// Any other backend failure (upstream `GlobalDbError`).
    Failed(String),
}

impl std::fmt::Display for GlobalDbError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotSignedIn(message) | Self::Failed(message) => formatter.write_str(message),
        }
    }
}

impl std::error::Error for GlobalDbError {}

/// Transport-independent cloud global-DB client.
///
/// The real HTTP client lives in DATA-04; this trait is what the tracker tools
/// need, and what tests can fake.
pub trait GlobalDb: Send + Sync {
    /// `POST /v1/global-db/sql`.
    fn sql(&self, sql: &str, row_cap: i64) -> Result<Value, GlobalDbError>;
    /// `POST /v1/global-db/query`.
    fn query(&self, sql: &str, row_cap: i64) -> Result<Value, GlobalDbError>;
    /// `POST /v1/global-db/upsert`.
    fn upsert(
        &self,
        table: &str,
        row: &Map<String, Value>,
        source_colony: Option<&str>,
    ) -> Result<Value, GlobalDbError>;
}

/// A provider builds the client lazily per call (upstream reads env at call
/// time). Tests inject a fake; production wiring injects DATA-04's client.
pub type GlobalProvider = Arc<dyn Fn() -> Result<Box<dyn GlobalDb>, GlobalDbError> + Send + Sync>;

/// Upstream's unsigned-host provider: always `NotSignedIn`.
///
/// Parity-exempt: the signed-in HTTP client is DATA-04; without the env pair
/// this is byte-identical to upstream's failure, and with it the integration
/// layer must substitute the real provider.
pub fn env_global_db() -> Result<Box<dyn GlobalDb>, GlobalDbError> {
    Err(GlobalDbError::NotSignedIn(NOT_SIGNED_IN_ERROR.to_string()))
}

fn global_error(error: GlobalDbError) -> Value {
    match error {
        GlobalDbError::NotSignedIn(message) => failure(message),
        GlobalDbError::Failed(message) => failure(format!("global DB error: {message}")),
    }
}

/// Reshape the backend's `{columns, rows(objects), rowCount, truncated}` onto
/// the colony tracker's positional-rows contract.
pub fn shape_global_sql(raw: &Value) -> Map<String, Value> {
    let columns: Vec<String> = raw
        .get("columns")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    let raw_rows: &[Value] = raw
        .get("rows")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let mut body = Map::new();
    if !columns.is_empty() {
        let rows: Vec<Value> = raw_rows
            .iter()
            .map(|raw_row| {
                let object = raw_row.as_object();
                Value::Array(
                    columns
                        .iter()
                        .map(|column| {
                            object
                                .and_then(|map| map.get(column))
                                .cloned()
                                .unwrap_or(Value::Null)
                        })
                        .collect(),
                )
            })
            .collect();
        let rowcount = raw
            .get("rowCount")
            .cloned()
            .unwrap_or_else(|| Value::from(rows.len() as i64));
        let truncated = raw
            .get("truncated")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        body.insert("kind".to_string(), Value::String("rows".to_string()));
        body.insert(
            "columns".to_string(),
            Value::Array(columns.into_iter().map(Value::String).collect()),
        );
        body.insert("rows".to_string(), Value::Array(rows));
        body.insert("rowcount".to_string(), rowcount);
        body.insert("truncated".to_string(), Value::Bool(truncated));
    } else {
        body.insert("kind".to_string(), Value::String("exec".to_string()));
        body.insert(
            "rowcount".to_string(),
            raw.get("rowCount")
                .cloned()
                .unwrap_or_else(|| Value::from(0)),
        );
    }
    body
}

/// Shared body of `tracker_sql`/`tracker_query` for `scope='global'`.
///
/// `read_only` selects `/query` vs `/sql`. `tracker_db` is the ambient colony
/// DB used to observe a `leads` promotion; the tool dispatch passes `None`
/// (matching the Go reference), while callers that already hold a binding can
/// pass it.
pub fn global_sql(
    provider: &GlobalProvider,
    inputs: &Map<String, Value>,
    read_only: bool,
    tracker_db: Option<&Path>,
) -> Value {
    let sql = inputs.get("sql").and_then(Value::as_str).unwrap_or("");
    if sql.trim().is_empty() {
        return failure("'sql' is required.");
    }
    let client = match provider() {
        Ok(client) => client,
        Err(error) => return global_error(error),
    };
    let row_cap = row_cap_of(inputs);
    let result = if read_only {
        client.query(sql, row_cap)
    } else {
        client.sql(sql, row_cap)
    };
    match result {
        Ok(raw) => {
            if !read_only && let Some(db_path) = tracker_db {
                crm::observe_global_promotion(db_path, sql);
            }
            success_with(shape_global_sql(&raw))
        }
        Err(error) => global_error(error),
    }
}

/// Shared body of `tracker_upsert` for `scope='global'`.
pub fn global_upsert(
    provider: &GlobalProvider,
    inputs: &Map<String, Value>,
    source_colony: Option<&str>,
    tracker_db: Option<&Path>,
) -> Value {
    let table = inputs
        .get("table")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    if table.is_empty() {
        return failure("table is required");
    }
    let row = match inputs.get("row").and_then(Value::as_object) {
        Some(row) if !row.is_empty() => row.clone(),
        _ => return failure("row must be a non-empty object of column→value"),
    };
    let client = match provider() {
        Ok(client) => client,
        Err(error) => return global_error(error),
    };
    match client.upsert(&table, &row, source_colony) {
        Ok(raw) => {
            if let Some(db_path) = tracker_db
                && table.eq_ignore_ascii_case("leads")
            {
                let _ = crm::advance_crm_watermark(db_path);
            }
            let rowcount = raw.get("inserted").and_then(Value::as_i64).unwrap_or(1);
            let mut fields = Map::new();
            fields.insert("table".to_string(), Value::String(table));
            fields.insert("rowcount".to_string(), Value::from(rowcount));
            success_with(fields)
        }
        Err(error) => global_error(error),
    }
}

/// `scope='global'` has no registry: the team schema uses free DDL.
pub fn global_register_info() -> Value {
    success_with(Map::from_iter([(
        "message".to_string(),
        Value::String(
            "The global DB uses free DDL within your team's schema — no registration is needed. \
             Workers may tracker_upsert(scope='global') into any existing table; use \
             tracker_sql(scope='global') to CREATE/ALTER tables."
                .to_string(),
        ),
    )]))
}

// ---------------------------------------------------------------------------
// Tool registry
// ---------------------------------------------------------------------------

/// Resolver from the execution context to a colony binding.
pub type BindingResolver = Arc<dyn Fn() -> Result<Option<ColonyBinding>, DbError> + Send + Sync>;

/// A resolver that always yields the given binding.
pub fn static_resolver(binding: Option<ColonyBinding>) -> BindingResolver {
    Arc::new(move || Ok(binding.clone()))
}

type ToolExecutor = Arc<dyn Fn(&Map<String, Value>) -> Value + Send + Sync>;

/// One tool definition plus its synchronous executor.
#[derive(Clone)]
pub struct Tool {
    /// Tool name.
    pub name: String,
    /// Description shown to the LLM.
    pub description: String,
    /// JSON schema.
    pub parameters: Value,
    /// Whether concurrent calls are safe.
    pub concurrency_safe: bool,
    /// Whether workers must not see this tool.
    pub queen_only: bool,
    /// Executor.
    pub execute: ToolExecutor,
}

impl std::fmt::Debug for Tool {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Tool")
            .field("name", &self.name)
            .field("concurrency_safe", &self.concurrency_safe)
            .field("queen_only", &self.queen_only)
            .finish_non_exhaustive()
    }
}

fn scope_param() -> Value {
    json!({
        "type": "string",
        "enum": ["colony", "global"],
        "description": "Which tracker to target. 'colony' (default) is THIS colony's private \
            tracker.db (local — your work queue). 'global' targets the team's shared cloud \
            database (requires a signed-in cloud session; other colonies read/write it too, so \
            scope queries to your own rows and expand the schema only additively)."
    })
}

const TRACKER_SQL_DESC: &str = "Run raw SQL against this colony's tracker.db. The tracker is your \
queen-owned domain model — design the table(s) that describe progress toward the goal, then \
validate worker output by querying the table.\n\nTypical workflow after the colony is created:\n\
  1. CREATE TABLE <name> (...)  -- design columns that describe one unit of progress (one row = \
one company, one paper, one row, etc.).\n\
  2. INSERT INTO <name> (key_col, ...) VALUES (...)  -- seed primary keys you already know so \
workers fan out across disjoint rows.\n\
  3. tracker_register_writable(...)  -- whitelist which columns workers may write to; without \
this they cannot upsert.\n\
  4. run_worker(...)  -- delegate row-fill work.\n\
  5. SELECT ... WHERE <col> IS NULL  -- find gaps; re-dispatch if needed.\n\nReturns:\n\
  - SELECT: {kind: 'rows', columns: [...], rows: [[...], ...], rowcount, truncated}. Rows past \
row_cap are dropped (truncated=true); paginate with LIMIT/OFFSET.\n\
  - DDL/DML: {kind: 'exec', rowcount, last_insert_rowid}.\n\
  - Multi-statement script (statements separated by ';'): {kind: 'script', results: \
[<per-stmt result>, ...]}.\n\nForbidden: ATTACH, DETACH, PRAGMA, VACUUM, REINDEX, \
load_extension(). Tables starting with '_' are framework-owned (DDL/DML rejected; SELECT is \
fine). Cap of 20 statements per call.";

const REGISTER_DESC: &str = "Whitelist a tracker table for worker writes. Workers cannot call \
tracker_upsert against an unregistered table — without registration the table is invisible to \
them. Call this after CREATE TABLE.\n\nArgs:\n\
  table         — the table name in tracker.db (must already exist).\n\
  write_columns — list of columns workers may set on each row. Columns NOT in this list (e.g. an \
internal 'reviewed_at') stay queen-only.\n\
  key_columns   — REQUIRED. List of columns that uniquely identify a row (used for ON CONFLICT). \
Without keys, re-dispatched workers create duplicate rows instead of updating in place. Add a \
PRIMARY KEY or UNIQUE INDEX on the table before registering.\n\nValidation: the table must exist \
in tracker.db, every named column must exist, key_columns must be non-empty, and the key_columns \
must be covered by a UNIQUE index (a PRIMARY KEY counts). Re-registering a table is fine — the \
new spec replaces the old one.";

const UPSERT_DESC: &str = "Write a row to a tracker table the queen has registered for worker \
writes. This is your channel for reporting findings — prefer it over embedding structured data \
in your final-message text, because the queen reads tracker rows directly and can validate \
them.\n\nArgs:\n\
  table — the registered tracker table.\n\
  row   — dict of column→value. Must include all key_columns the queen registered. Columns not \
in the registered write_columns (or key_columns) are rejected.\n\nBehavior: INSERT ... ON \
CONFLICT(<keys>) DO UPDATE — call again with the same key to update the row in place.\n\nRefuses \
unregistered tables and any '_*' framework table.";

const QUERY_DESC: &str = "Read rows from the colony's tracker.db. SELECT-only — DDL, INSERT, \
UPDATE, and DELETE are rejected (use tracker_upsert for writes).\n\nWorkers: use this to read \
your assignment context (e.g. \"which rows still need work\", \"what columns are expected\") \
instead of asking the queen. The queen has already designed the table; you can introspect via \
SELECT against ``sqlite_master`` or the table directly.\n\nQueen: also fine to use for read-only \
checks; tracker_sql covers the same ground with broader powers.\n\nReturns ``{kind: 'rows', \
columns: [...], rows: [[...], ...], rowcount, truncated}``. Rows past row_cap are dropped \
(truncated=true); paginate with LIMIT/OFFSET.\n\nAllowed: SELECT, WITH, EXPLAIN. Forbidden: \
ATTACH, DETACH, PRAGMA, VACUUM, REINDEX, load_extension(), and ALL writes/DDL.";

fn tracker_sql_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "sql": {
                "type": "string",
                "description": "Raw SQL. May be a single statement or a script of statements \
                    separated by ';'. CTEs, transactions (BEGIN/COMMIT), and views are allowed."
            },
            "row_cap": {
                "type": "integer",
                "description": "Max rows returned per SELECT (default 1000).",
                "minimum": 1,
                "maximum": 10000
            },
            "scope": scope_param()
        },
        "required": ["sql"]
    })
}

fn register_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "table": {
                "type": "string",
                "description": "Tracker table name (must already exist)."
            },
            "write_columns": {
                "type": "array",
                "items": {"type": "string"},
                "minItems": 1,
                "description": "Columns workers may write. Other columns stay queen-only."
            },
            "key_columns": {
                "type": "array",
                "items": {"type": "string"},
                "minItems": 1,
                "description": "Required. Columns that uniquely identify a row (for ON CONFLICT). \
                    Must be covered by a PRIMARY KEY or UNIQUE index so re-dispatched workers \
                    update in place instead of creating duplicate rows."
            },
            "scope": scope_param()
        },
        "required": ["table", "write_columns", "key_columns"]
    })
}

fn upsert_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "table": {"type": "string"},
            "row": {
                "type": "object",
                "description": "Column→value pairs. Values may be string, number, boolean, or \
                    null. Lists/objects are JSON-encoded before write."
            },
            "scope": scope_param()
        },
        "required": ["table", "row"]
    })
}

fn query_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "sql": {
                "type": "string",
                "description": "SELECT (or WITH … SELECT) statement. Single statement; scripts \
                    not allowed."
            },
            "row_cap": {
                "type": "integer",
                "description": "Max rows returned (default 1000).",
                "minimum": 1,
                "maximum": 10000
            },
            "scope": scope_param()
        },
        "required": ["sql"]
    })
}

fn string_list_input(value: Option<&Value>) -> Option<Vec<String>> {
    let Some(value) = value else {
        return Some(Vec::new());
    };
    let items = value.as_array()?;
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let text = item.as_str()?;
        if text.is_empty() {
            return None;
        }
        out.push(text.to_string());
    }
    Some(out)
}

fn resolve_or_failure(
    resolver: &BindingResolver,
    core: impl FnOnce(&ColonyBinding) -> Value,
) -> Value {
    match resolver() {
        Ok(Some(binding)) => core(&binding),
        Ok(None) => failure(NO_BINDING_ERROR),
        Err(error) => failure(error.to_string()),
    }
}

/// Build the four tracker tools with the production (unsigned) global provider.
pub fn build_tracker_tools(resolve: BindingResolver) -> Vec<Tool> {
    build_tracker_tools_with_global(resolve, Arc::new(env_global_db))
}

/// Build the four tracker tools with an injectable global-DB provider.
pub fn build_tracker_tools_with_global(
    resolve: BindingResolver,
    global: GlobalProvider,
) -> Vec<Tool> {
    let sql_resolver = Arc::clone(&resolve);
    let sql_global = Arc::clone(&global);
    let tracker_sql_exec: ToolExecutor = Arc::new(move |inputs: &Map<String, Value>| {
        if scope_of(inputs) == "global" {
            return global_sql(&sql_global, inputs, false, None);
        }
        let sql = inputs.get("sql").and_then(Value::as_str).unwrap_or("");
        let row_cap = row_cap_of(inputs);
        resolve_or_failure(&sql_resolver, |binding| {
            tracker_sql(Some(binding), sql, row_cap)
        })
    });

    let register_resolver = Arc::clone(&resolve);
    let register_exec: ToolExecutor = Arc::new(move |inputs: &Map<String, Value>| {
        if scope_of(inputs) == "global" {
            return global_register_info();
        }
        let table = inputs.get("table").and_then(Value::as_str).unwrap_or("");
        let Some(write_columns) = string_list_input(inputs.get("write_columns")) else {
            return failure("write_columns must be a non-empty list of strings");
        };
        let Some(key_columns) = string_list_input(inputs.get("key_columns")) else {
            return failure("key_columns must be a list of strings");
        };
        resolve_or_failure(&register_resolver, |binding| {
            register_writable(Some(binding), table, &write_columns, &key_columns)
        })
    });

    let upsert_resolver = Arc::clone(&resolve);
    let upsert_global = Arc::clone(&global);
    let upsert_exec: ToolExecutor = Arc::new(move |inputs: &Map<String, Value>| {
        if scope_of(inputs) == "global" {
            // The ambient binding only supplies source_colony (and the local
            // watermark target); its absence/failure must not fail the call.
            let binding = upsert_resolver().ok().flatten();
            let source = binding.as_ref().map(|binding| binding.name.as_str());
            let tracker_db = binding.as_ref().map(|binding| binding.tracker_db.as_path());
            return global_upsert(&upsert_global, inputs, source, tracker_db);
        }
        let table = inputs.get("table").and_then(Value::as_str).unwrap_or("");
        let row = inputs
            .get("row")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        resolve_or_failure(&upsert_resolver, |binding| {
            upsert(Some(binding), table, &row)
        })
    });

    let query_resolver = Arc::clone(&resolve);
    let query_global = Arc::clone(&global);
    let query_exec: ToolExecutor = Arc::new(move |inputs: &Map<String, Value>| {
        if scope_of(inputs) == "global" {
            return global_sql(&query_global, inputs, true, None);
        }
        let sql = inputs.get("sql").and_then(Value::as_str).unwrap_or("");
        let row_cap = row_cap_of(inputs);
        resolve_or_failure(&query_resolver, |binding| {
            query(Some(binding), sql, row_cap)
        })
    });

    vec![
        Tool {
            name: "tracker_sql".to_string(),
            description: TRACKER_SQL_DESC.to_string(),
            parameters: tracker_sql_schema(),
            concurrency_safe: false,
            queen_only: true,
            execute: tracker_sql_exec,
        },
        Tool {
            name: "tracker_register_writable".to_string(),
            description: REGISTER_DESC.to_string(),
            parameters: register_schema(),
            concurrency_safe: false,
            queen_only: true,
            execute: register_exec,
        },
        Tool {
            name: "tracker_upsert".to_string(),
            description: UPSERT_DESC.to_string(),
            parameters: upsert_schema(),
            concurrency_safe: false,
            queen_only: false,
            execute: upsert_exec,
        },
        Tool {
            name: "tracker_query".to_string(),
            description: QUERY_DESC.to_string(),
            parameters: query_schema(),
            concurrency_safe: true,
            queen_only: false,
            execute: query_exec,
        },
    ]
}

/// A role-filtered tracker tool table.
#[derive(Clone)]
pub struct Registry {
    tools: std::collections::BTreeMap<String, Tool>,
    resolver: BindingResolver,
    global: GlobalProvider,
    role: Option<String>,
}

impl std::fmt::Debug for Registry {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Registry")
            .field("tools", &self.tools.keys().collect::<Vec<_>>())
            .field("role", &self.role)
            .finish_non_exhaustive()
    }
}

impl Registry {
    /// New registry backed by the production global provider.
    pub fn new(resolver: BindingResolver) -> Self {
        Self::with_global(resolver, Arc::new(env_global_db))
    }

    /// New registry with an injected global provider.
    pub fn with_global(resolver: BindingResolver, global: GlobalProvider) -> Self {
        Self {
            tools: std::collections::BTreeMap::new(),
            resolver,
            global,
            role: None,
        }
    }

    /// Sorted tool names.
    pub fn names(&self) -> Vec<String> {
        self.tools.keys().cloned().collect()
    }

    /// Look up a tool.
    pub fn get(&self, name: &str) -> Option<&Tool> {
        self.tools.get(name)
    }

    /// Execute a tool; `None` when the name is unknown.
    pub fn execute(&self, name: &str, inputs: &Map<String, Value>) -> Option<Value> {
        self.tools.get(name).map(|tool| (tool.execute)(inputs))
    }

    /// The resolver this registry was built with.
    pub fn resolve(&self) -> Result<Option<ColonyBinding>, DbError> {
        (self.resolver)()
    }

    /// Rebuild the same role-filtered table against another resolver.
    pub fn with_resolver(&self, resolver: BindingResolver) -> Self {
        let mut rebuilt = Self {
            tools: std::collections::BTreeMap::new(),
            resolver,
            global: Arc::clone(&self.global),
            role: self.role.clone(),
        };
        rebuilt.rebuild();
        rebuilt
    }

    fn insert_tool(&mut self, tool: Tool) {
        self.tools.insert(tool.name.clone(), tool);
    }

    fn rebuild(&mut self) {
        self.tools.clear();
        for mut tool in
            build_tracker_tools_with_global(Arc::clone(&self.resolver), Arc::clone(&self.global))
        {
            if self.role.as_deref() == Some("worker") {
                if tool.queen_only {
                    continue;
                }
                restrict_scope_to_colony(&mut tool);
                let original = Arc::clone(&tool.execute);
                tool.execute = Arc::new(move |inputs: &Map<String, Value>| {
                    if scope_of(inputs) == "global" {
                        failure(WORKER_GLOBAL_SCOPE_ERROR)
                    } else {
                        original(inputs)
                    }
                });
            }
            self.insert_tool(tool);
        }
    }
}

fn restrict_scope_to_colony(tool: &mut Tool) {
    let Some(properties) = tool.parameters.get_mut("properties") else {
        return;
    };
    let Some(properties) = properties.as_object_mut() else {
        return;
    };
    let Some(scope) = properties.get_mut("scope") else {
        return;
    };
    if let Some(scope) = scope.as_object_mut() {
        scope.insert("enum".to_string(), json!(["colony"]));
    }
}

/// Register the tracker tools for a role (`"queen"` or `"worker"`).
///
/// Workers get `tracker_upsert` and `tracker_query` only, with the scope enum
/// restricted to `colony` and a guard rejecting `scope='global'`.
pub fn register_tracker_tools(registry: &mut Registry, role: &str) -> Result<(), String> {
    if role != "queen" && role != "worker" {
        return Err(format!(
            "role must be 'queen' or 'worker', got {}",
            pyjson::repr_string(role)
        ));
    }
    registry.role = Some(role.to_string());
    registry.rebuild();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::ensure_tracker_db;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use tempfile::TempDir;

    fn binding_fixture() -> (TempDir, ColonyBinding) {
        let temp = TempDir::new().unwrap_or_else(|error| panic!("temp: {error}"));
        let colony_dir = temp.path().join("alpha");
        std::fs::create_dir_all(&colony_dir).unwrap_or_else(|error| panic!("mkdir: {error}"));
        let tracker_db =
            ensure_tracker_db(&colony_dir).unwrap_or_else(|error| panic!("ensure: {error}"));
        (
            temp,
            ColonyBinding {
                name: "alpha".to_string(),
                dir: colony_dir,
                tracker_db,
            },
        )
    }

    fn tool_set(binding: Option<ColonyBinding>) -> std::collections::BTreeMap<String, Tool> {
        build_tracker_tools(static_resolver(binding))
            .into_iter()
            .map(|tool| (tool.name.clone(), tool))
            .collect()
    }

    fn call(tools: &std::collections::BTreeMap<String, Tool>, name: &str, inputs: Value) -> Value {
        let Some(tool) = tools.get(name) else {
            panic!("tool {name} not registered");
        };
        let object = inputs.as_object().cloned().unwrap_or_default();
        (tool.execute)(&object)
    }

    fn require_success(result: &Value) {
        assert_eq!(result["success"], true, "{result}");
    }

    fn require_failure(result: &Value, wanted: &[&str]) {
        assert_eq!(result["success"], false, "expected failure: {result}");
        let message = result["error"].as_str().unwrap_or_default();
        for want in wanted {
            assert!(message.contains(want), "{message:?} lacks {want:?}");
        }
    }

    fn exec_tool(tools: &std::collections::BTreeMap<String, Tool>, sql: &str) -> Value {
        let result = call(tools, "tracker_sql", json!({"sql": sql}));
        require_success(&result);
        result
    }

    fn register(
        tools: &std::collections::BTreeMap<String, Tool>,
        table: &str,
        writes: Option<&[&str]>,
        keys: Option<&[&str]>,
    ) -> Value {
        let mut inputs = Map::new();
        inputs.insert("table".to_string(), Value::String(table.to_string()));
        if let Some(writes) = writes {
            inputs.insert(
                "write_columns".to_string(),
                Value::Array(writes.iter().map(|s| json!(s)).collect()),
            );
        }
        if let Some(keys) = keys {
            inputs.insert(
                "key_columns".to_string(),
                Value::Array(keys.iter().map(|s| json!(s)).collect()),
            );
        }
        call(tools, "tracker_register_writable", Value::Object(inputs))
    }

    // Parity: core/tests/test_tracker_tools.py::test_no_colony_context_returns_clear_error
    #[test]
    fn tools_without_colony_context() {
        let tools = tool_set(None);
        for (name, inputs) in [
            ("tracker_sql", json!({"sql": "SELECT 1"})),
            ("tracker_upsert", json!({"table": "t", "row": {"a": 1}})),
            ("tracker_query", json!({"sql": "SELECT 1"})),
            (
                "tracker_register_writable",
                json!({"table": "t", "write_columns": ["a"], "key_columns": ["a"]}),
            ),
        ] {
            require_failure(&call(&tools, name, inputs), &["no colony context"]);
        }
    }

    // Parity: core/tests/test_tracker_tools.py::test_resolves_via_colony_id_when_path_missing
    #[test]
    fn resolve_binding_from_colony_id_and_path() {
        let temp = TempDir::new().unwrap_or_else(|error| panic!("temp: {error}"));
        let root = temp.path().join("colonies");
        let colony = root.join("c1");
        std::fs::create_dir_all(&colony).unwrap_or_else(|error| panic!("mkdir: {error}"));
        let binding = crate::binding::binding_from_colony_id(&root, "c1")
            .unwrap_or_else(|error| panic!("binding: {error}"))
            .unwrap_or_else(|| panic!("binding"));
        assert_eq!(binding.name, "c1");
        let tools = tool_set(Some(binding));
        let result = call(&tools, "tracker_sql", json!({"sql": "SELECT 1 AS x"}));
        require_success(&result);
        assert_eq!(result["columns"], json!(["x"]));
        assert_eq!(result["rows"], json!([[1]]));
    }

    // Parity: core/tests/test_tracker_tools.py::test_tracker_sql_create_insert_select
    #[test]
    fn tracker_sql_basics() {
        let (_temp, binding) = binding_fixture();
        let tools = tool_set(Some(binding));
        let created = exec_tool(&tools, "CREATE TABLE competitors (name TEXT, url TEXT)");
        assert_eq!(created["kind"], "exec");
        let inserted = exec_tool(
            &tools,
            "INSERT INTO competitors (name, url) VALUES ('acme', 'https://acme.test')",
        );
        assert_eq!(inserted["rowcount"], 1);
        let selected = call(
            &tools,
            "tracker_sql",
            json!({"sql": "SELECT name, url FROM competitors"}),
        );
        require_success(&selected);
        assert_eq!(selected["rows"], json!([["acme", "https://acme.test"]]));
    }

    // Parity: core/tests/test_tracker_tools.py::test_tracker_sql_denylist_passthrough
    #[test]
    fn tracker_sql_failures() {
        let (_temp, binding) = binding_fixture();
        let tools = tool_set(Some(binding));
        require_failure(
            &call(
                &tools,
                "tracker_sql",
                json!({"sql": "ATTACH DATABASE 'x' AS y"}),
            ),
            &["denied"],
        );
        require_failure(
            &call(
                &tools,
                "tracker_sql",
                json!({"sql": "SELECT * FROM no_such_table"}),
            ),
            &["sqlite error"],
        );
        for empty in ["", "   "] {
            require_failure(
                &call(&tools, "tracker_sql", json!({"sql": empty})),
                &["'sql' is required"],
            );
        }
        require_failure(
            &call(
                &tools,
                "tracker_sql",
                json!({"sql": "SELECT 1", "scope": "global"}),
            ),
            &["Sign in to use the shared global DB", "HIVE_CLOUD_JWT"],
        );
    }

    // Parity: core/tests/test_tracker_tools.py::test_register_happy_path_upsert
    #[test]
    fn register_writable_success() {
        let (_temp, binding) = binding_fixture();
        let tools = tool_set(Some(binding));
        exec_tool(
            &tools,
            "CREATE TABLE leads (id TEXT PRIMARY KEY, title TEXT, owner TEXT)",
        );
        let result = register(&tools, "leads", Some(&["title", "owner"]), Some(&["id"]));
        require_success(&result);
        assert_eq!(result["mode"], "upsert");
        assert_eq!(result["write_columns"], json!(["title", "owner"]));
        assert!(
            result["message"]
                .as_str()
                .unwrap_or_default()
                .contains("leads")
        );

        let query = call(
            &tools,
            "tracker_query",
            json!({"sql": "SELECT write_columns, key_columns, mode FROM _tracker_registry WHERE table_name='leads'"}),
        );
        require_success(&query);
        assert_eq!(
            query["rows"],
            json!([[r#"["title", "owner"]"#, r#"["id"]"#, "upsert"]])
        );
    }

    // Parity: core/tests/test_tracker_tools.py::test_register_rejects_*
    #[test]
    fn register_writable_validation() {
        let (_temp, binding) = binding_fixture();
        let tools = tool_set(Some(binding));
        exec_tool(
            &tools,
            "CREATE TABLE leads (id TEXT PRIMARY KEY, title TEXT, owner TEXT)",
        );
        exec_tool(&tools, "CREATE TABLE notes (id TEXT, body TEXT)");

        require_failure(
            &register(&tools, "leads", Some(&["title"]), None),
            &["key_columns is required"],
        );
        require_failure(
            &register(&tools, "leads", Some(&["title"]), Some(&[])),
            &["key_columns is required"],
        );
        require_failure(
            &register(&tools, "", Some(&["title"]), Some(&["id"])),
            &["table is required"],
        );
        require_failure(
            &register(&tools, "_tracker_meta", Some(&["title"]), Some(&["id"])),
            &["protected"],
        );
        require_failure(
            &register(&tools, "ghosts", Some(&["title"]), Some(&["id"])),
            &["does not exist"],
        );
        require_failure(
            &register(&tools, "leads", Some(&["nonexistent"]), Some(&["id"])),
            &["write_columns not found", "nonexistent"],
        );
        require_failure(
            &register(&tools, "leads", Some(&["title"]), Some(&["nonexistent"])),
            &["key_columns not found", "nonexistent"],
        );
        require_failure(
            &register(&tools, "notes", Some(&["body"]), Some(&["id"])),
            &["UNIQUE"],
        );
        exec_tool(&tools, "CREATE UNIQUE INDEX notes_id ON notes(id)");
        require_success(&register(&tools, "notes", Some(&["body"]), Some(&["id"])));
    }

    // Parity: core/tests/test_tracker_tools.py::test_register_re_register_replaces_spec
    #[test]
    fn re_register_replaces_spec() {
        let (_temp, binding) = binding_fixture();
        let tools = tool_set(Some(binding));
        exec_tool(
            &tools,
            "CREATE TABLE t_reg (a TEXT PRIMARY KEY, b TEXT, c TEXT)",
        );
        require_success(&register(&tools, "t_reg", Some(&["b"]), Some(&["a"])));
        require_success(&register(&tools, "t_reg", Some(&["b", "c"]), Some(&["a"])));
        let query = call(
            &tools,
            "tracker_query",
            json!({"sql": "SELECT write_columns FROM _tracker_registry WHERE table_name='t_reg'"}),
        );
        require_success(&query);
        assert_eq!(query["rows"], json!([[r#"["b", "c"]"#]]));
    }

    // Parity: core/tests/test_tracker_tools.py::test_upsert_inserts_then_updates
    #[test]
    fn upsert_inserts_then_updates() {
        let (_temp, binding) = binding_fixture();
        let tools = tool_set(Some(binding));
        exec_tool(
            &tools,
            "CREATE TABLE leads (id TEXT PRIMARY KEY, name TEXT, funding INTEGER)",
        );
        require_success(&register(
            &tools,
            "leads",
            Some(&["name", "funding"]),
            Some(&["id"]),
        ));

        let inserted = call(
            &tools,
            "tracker_upsert",
            json!({"table": "leads", "row": {"id": "a", "name": "Acme", "funding": 1000}}),
        );
        require_success(&inserted);
        assert_eq!(inserted["mode"], "upsert");
        assert_eq!(inserted["rowcount"], 1);

        let updated = call(
            &tools,
            "tracker_upsert",
            json!({"table": "leads", "row": {"id": "a", "funding": 2000}}),
        );
        require_success(&updated);
        let query = call(
            &tools,
            "tracker_query",
            json!({"sql": "SELECT name, funding FROM leads"}),
        );
        require_success(&query);
        assert_eq!(query["rows"], json!([["Acme", 2000]]));
    }

    // Parity: core/tests/test_tracker_tools.py::test_upsert_rejects_*
    #[test]
    fn upsert_validation() {
        let (_temp, binding) = binding_fixture();
        let tools = tool_set(Some(binding));
        exec_tool(
            &tools,
            "CREATE TABLE leads (id TEXT PRIMARY KEY, name TEXT, funding INTEGER)",
        );
        require_success(&register(
            &tools,
            "leads",
            Some(&["name", "funding"]),
            Some(&["id"]),
        ));

        require_failure(
            &call(
                &tools,
                "tracker_upsert",
                json!({"table": "ghosts", "row": {"id": "a"}}),
            ),
            &["not registered"],
        );
        require_failure(
            &call(
                &tools,
                "tracker_upsert",
                json!({"table": "_tracker_meta", "row": {"k": 1}}),
            ),
            &["framework-owned"],
        );
        require_failure(
            &call(
                &tools,
                "tracker_upsert",
                json!({"table": "", "row": {"id": "a"}}),
            ),
            &["table is required"],
        );
        require_failure(
            &call(
                &tools,
                "tracker_upsert",
                json!({"table": "leads", "row": {}}),
            ),
            &["non-empty"],
        );
        require_failure(
            &call(
                &tools,
                "tracker_upsert",
                json!({"table": "leads", "row": {"id": "a", "secret": "x"}}),
            ),
            &["columns not in write/key list", "secret"],
        );
        require_failure(
            &call(
                &tools,
                "tracker_upsert",
                json!({"table": "leads", "row": {"name": "Acme"}}),
            ),
            &["key_columns", "id"],
        );
    }

    // Parity: core/tests/test_tracker_tools.py::test_upsert_encodes_complex_values_as_json
    #[test]
    fn upsert_json_encodes_complex_values() {
        let (_temp, binding) = binding_fixture();
        let tools = tool_set(Some(binding));
        exec_tool(
            &tools,
            "CREATE TABLE tags (id TEXT PRIMARY KEY, tags TEXT, meta TEXT)",
        );
        require_success(&register(
            &tools,
            "tags",
            Some(&["tags", "meta"]),
            Some(&["id"]),
        ));
        require_success(&call(
            &tools,
            "tracker_upsert",
            json!({"table": "tags", "row": {"id": "a", "tags": ["x", "y"], "meta": {"ok": true, "flag": false}}}),
        ));
        let query = call(
            &tools,
            "tracker_query",
            json!({"sql": "SELECT tags, meta FROM tags"}),
        );
        require_success(&query);
        let row = &query["rows"][0];
        assert_eq!(row[0], r#"["x", "y"]"#);
        assert_eq!(row[1], r#"{"ok": true, "flag": false}"#);
    }

    // Parity: core/tests/test_tracker_tools.py::test_tracker_query_*
    #[test]
    fn tracker_query_reads_and_rejects_writes() {
        let (_temp, binding) = binding_fixture();
        let tools = tool_set(Some(binding));
        exec_tool(&tools, "CREATE TABLE q (n INTEGER, s TEXT)");
        exec_tool(&tools, "INSERT INTO q VALUES (1, 'x'), (2, 'y')");

        let selected = call(
            &tools,
            "tracker_query",
            json!({"sql": "SELECT n, s FROM q ORDER BY n"}),
        );
        require_success(&selected);
        assert_eq!(selected["rows"], json!([[1, "x"], [2, "y"]]));

        let cte = call(
            &tools,
            "tracker_query",
            json!({"sql": "WITH x AS (SELECT 2 AS n UNION ALL SELECT 3) SELECT n FROM x ORDER BY n"}),
        );
        require_success(&cte);
        assert_eq!(cte["rows"], json!([[2], [3]]));

        require_failure(
            &call(
                &tools,
                "tracker_query",
                json!({"sql": "SELECT 1; SELECT 2"}),
            ),
            &["ONE statement"],
        );
        for sql in [
            "INSERT INTO q VALUES (3, 'z')",
            "UPDATE q SET s = 'z'",
            "DELETE FROM q",
            "CREATE TABLE z (id INTEGER)",
            "DROP TABLE q",
            "ALTER TABLE q ADD COLUMN t TEXT",
            "REPLACE INTO q VALUES (3, 'z')",
            "WITH x AS (SELECT 1) DELETE FROM q",
            "/* hi */ DELETE FROM q",
            "ATTACH DATABASE 'x' AS y",
        ] {
            let result = call(&tools, "tracker_query", json!({"sql": sql}));
            let message = result["error"].as_str().unwrap_or_default();
            assert!(
                message.contains("SELECT-only")
                    || message.contains("denied")
                    || message.contains("rejected"),
                "{sql:?} not rejected as a write: {message:?}"
            );
        }
        require_failure(
            &call(&tools, "tracker_query", json!({"sql": ""})),
            &["'sql' is required"],
        );
        require_failure(
            &call(&tools, "tracker_query", json!({"sql": "-- nothing\n"})),
            &["no statements"],
        );
    }

    // Parity: core/tests/test_tracker_tools.py::test_queen_only_tracker_tools_set
    #[test]
    fn tool_roles_filter_and_restrict_scope() {
        let (_temp, binding) = binding_fixture();
        let resolver = static_resolver(Some(binding));
        let mut queen = Registry::new(resolver.clone());
        register_tracker_tools(&mut queen, "queen").unwrap_or_else(|error| panic!("role: {error}"));
        assert_eq!(queen.names().len(), 4);

        let mut worker = Registry::new(resolver);
        register_tracker_tools(&mut worker, "worker")
            .unwrap_or_else(|error| panic!("role: {error}"));
        assert_eq!(worker.names(), vec!["tracker_query", "tracker_upsert"]);
        for hidden in QUEEN_ONLY_TRACKER_TOOLS {
            assert!(worker.get(hidden).is_none(), "worker sees {hidden}");
        }
        let upsert_tool = worker
            .get("tracker_upsert")
            .unwrap_or_else(|| panic!("tool"));
        let result = (upsert_tool.execute)(&Map::from_iter([
            ("table".to_string(), json!("t")),
            ("row".to_string(), json!({"k": "a"})),
            ("scope".to_string(), json!("global")),
        ]));
        require_failure(&result, &["queen-only"]);

        for name in ["tracker_query", "tracker_upsert"] {
            let tool = worker.get(name).unwrap_or_else(|| panic!("tool"));
            assert_eq!(
                tool.parameters["properties"]["scope"]["enum"],
                json!(["colony"])
            );
        }
        let queen_query = queen.get("tracker_query").unwrap_or_else(|| panic!("tool"));
        assert_eq!(
            queen_query.parameters["properties"]["scope"]["enum"],
            json!(["colony", "global"])
        );
        assert!(
            register_tracker_tools(&mut Registry::new(static_resolver(None)), "bogus").is_err()
        );
    }

    // Parity: core/tests/test_tracker_tools.py::test_change_log_records_worker_upserts
    #[test]
    fn change_log_records_worker_upserts_and_queen_sql() {
        let (_temp, binding) = binding_fixture();
        let tools = tool_set(Some(binding));
        exec_tool(&tools, "CREATE TABLE c (k TEXT PRIMARY KEY, v TEXT)");
        require_success(&register(&tools, "c", Some(&["v"]), Some(&["k"])));
        require_success(&call(
            &tools,
            "tracker_upsert",
            json!({"table": "c", "row": {"k": "a", "v": "1"}}),
        ));
        require_success(&call(
            &tools,
            "tracker_upsert",
            json!({"table": "c", "row": {"k": "a", "v": "2"}}),
        ));
        let query = call(
            &tools,
            "tracker_query",
            json!({"sql": "SELECT table_name, pk, op FROM _tracker_changes ORDER BY id"}),
        );
        require_success(&query);
        assert_eq!(
            query["rows"],
            json!([
                ["c", r#"{"k":"a"}"#, "insert"],
                ["c", r#"{"k":"a"}"#, "update"]
            ])
        );

        exec_tool(&tools, "INSERT INTO c (k, v) VALUES ('x', '1')");
        let count = call(
            &tools,
            "tracker_query",
            json!({"sql": "SELECT COUNT(*) FROM _tracker_changes"}),
        );
        assert_eq!(count["rows"], json!([[3]]));

        let (insert_trigger, _) = crate::db::change_trigger_names("c");
        require_failure(
            &call(
                &tools,
                "tracker_sql",
                json!({"sql": format!("DROP TRIGGER {insert_trigger}")}),
            ),
            &["framework table"],
        );
    }

    // Parity: core/tests/test_tracker_tools.py::test_change_log_unregistered_table_not_logged
    #[test]
    fn unregistered_table_is_not_logged() {
        let (_temp, binding) = binding_fixture();
        let tools = tool_set(Some(binding));
        exec_tool(&tools, "CREATE TABLE unreg (k TEXT)");
        exec_tool(&tools, "INSERT INTO unreg (k) VALUES ('a')");
        let count = call(
            &tools,
            "tracker_query",
            json!({"sql": "SELECT COUNT(*) FROM _tracker_changes"}),
        );
        assert_eq!(count["rows"], json!([[0]]));
    }

    // Parity-exempt: `append` is a schema-supported registry mode (empty
    // key_columns) that no current upstream helper creates; the worker upsert
    // must still honour it instead of emitting ON CONFLICT.
    #[test]
    fn append_mode_inserts_every_call() {
        let (_temp, binding) = binding_fixture();
        exec_tool_owned(
            &binding,
            "CREATE TABLE events (id INTEGER PRIMARY KEY, body TEXT)",
        );
        {
            let connection = open_connection(&binding.tracker_db)
                .unwrap_or_else(|error| panic!("open: {error}"));
            connection
                .execute(
                    "INSERT INTO _tracker_registry (table_name, write_columns, key_columns, mode, registered_at) \
                     VALUES ('events', '[\"body\"]', '[]', 'append', 'x')",
                    [],
                )
                .unwrap_or_else(|error| panic!("registry: {error}"));
            install_change_triggers(&connection, "events", &[])
                .unwrap_or_else(|error| panic!("triggers: {error}"));
        }
        let tools = tool_set(Some(binding));
        for body in ["one", "two"] {
            let result = call(
                &tools,
                "tracker_upsert",
                json!({"table": "events", "row": {"body": body}}),
            );
            require_success(&result);
            assert_eq!(result["mode"], "append");
            assert_eq!(result["rowcount"], 1);
        }
        let count = call(
            &tools,
            "tracker_query",
            json!({"sql": "SELECT COUNT(*) FROM events"}),
        );
        assert_eq!(count["rows"], json!([[2]]));
        let changes = call(
            &tools,
            "tracker_query",
            json!({"sql": "SELECT pk, op FROM _tracker_changes ORDER BY id"}),
        );
        assert_eq!(changes["rows"], json!([["{}", "insert"], ["{}", "insert"]]));
    }

    fn exec_tool_owned(binding: &ColonyBinding, sql: &str) {
        exec_tool(&tool_set(Some(binding.clone())), sql);
    }

    // Parity-exempt: Go concurrency pin for WAL-safe worker upserts.
    #[test]
    fn concurrent_upserts_keep_wal_and_triggers_consistent() {
        let (_temp, binding) = binding_fixture();
        exec_tool_owned(
            &binding,
            "CREATE TABLE jobs (id TEXT PRIMARY KEY, body TEXT)",
        );
        require_success(&register(
            &tool_set(Some(binding.clone())),
            "jobs",
            Some(&["body"]),
            Some(&["id"]),
        ));

        std::thread::scope(|scope| {
            for worker in 0..8 {
                let binding = &binding;
                scope.spawn(move || {
                    for index in 0..10 {
                        let mut row = Map::new();
                        row.insert("id".to_string(), json!(format!("{worker}-{index}")));
                        row.insert("body".to_string(), json!("payload"));
                        let result = upsert(Some(binding), "jobs", &row);
                        assert_eq!(result["success"], true, "{result}");
                    }
                });
            }
        });

        let tools = tool_set(Some(binding));
        let count = call(
            &tools,
            "tracker_query",
            json!({"sql": "SELECT COUNT(*) FROM jobs"}),
        );
        assert_eq!(count["rows"], json!([[80]]));
        let changes = call(
            &tools,
            "tracker_query",
            json!({"sql": "SELECT COUNT(*) FROM _tracker_changes"}),
        );
        assert_eq!(changes["rows"], json!([[80]]));
    }

    // ------------------------------------------------------------------
    // Global scope (fake backend)
    // ------------------------------------------------------------------

    #[derive(Default)]
    struct FakeState {
        calls: Mutex<Vec<String>>,
        source_colony: Mutex<Option<String>>,
        response: Mutex<Option<Value>>,
        upsert_response: Mutex<Option<Value>>,
        error: Mutex<Option<GlobalDbError>>,
    }

    #[derive(Clone, Default)]
    struct FakeGlobal {
        state: Arc<FakeState>,
    }

    impl FakeGlobal {
        fn record(&self, call: String) {
            if let Ok(mut calls) = self.state.calls.lock() {
                calls.push(call);
            }
        }

        fn maybe_error(&self) -> Result<(), GlobalDbError> {
            match self.state.error.lock() {
                Ok(error) => match error.clone() {
                    Some(error) => Err(error),
                    None => Ok(()),
                },
                Err(_) => Ok(()),
            }
        }
    }

    impl GlobalDb for FakeGlobal {
        fn sql(&self, sql: &str, row_cap: i64) -> Result<Value, GlobalDbError> {
            self.record(format!("sql:{sql}:{row_cap}"));
            self.maybe_error()?;
            Ok(self
                .state
                .response
                .lock()
                .ok()
                .and_then(|value| value.clone())
                .unwrap_or(Value::Null))
        }

        fn query(&self, sql: &str, row_cap: i64) -> Result<Value, GlobalDbError> {
            self.record(format!("query:{sql}:{row_cap}"));
            self.maybe_error()?;
            Ok(self
                .state
                .response
                .lock()
                .ok()
                .and_then(|value| value.clone())
                .unwrap_or(Value::Null))
        }

        fn upsert(
            &self,
            table: &str,
            _row: &Map<String, Value>,
            source_colony: Option<&str>,
        ) -> Result<Value, GlobalDbError> {
            self.record(format!("upsert:{table}"));
            if let Ok(mut source) = self.state.source_colony.lock() {
                *source = source_colony.map(str::to_string);
            }
            self.maybe_error()?;
            Ok(self
                .state
                .upsert_response
                .lock()
                .ok()
                .and_then(|value| value.clone())
                .unwrap_or(Value::Null))
        }
    }

    fn fake_tools(
        binding: Option<ColonyBinding>,
        fake: &FakeGlobal,
        resolver_override: Option<BindingResolver>,
    ) -> std::collections::BTreeMap<String, Tool> {
        let resolver = resolver_override.unwrap_or_else(|| static_resolver(binding));
        let clone = fake.clone();
        let provider: GlobalProvider = Arc::new(move || Ok(Box::new(clone.clone())));
        build_tracker_tools_with_global(resolver, provider)
            .into_iter()
            .map(|tool| (tool.name.clone(), tool))
            .collect()
    }

    // Parity: core/framework/tools/tracker_tools.py::_global_sql
    #[test]
    fn global_sql_shapes_backend_response() {
        let fake = FakeGlobal::default();
        if let Ok(mut response) = fake.state.response.lock() {
            *response = Some(json!({
                "columns": ["id", "name"],
                "rows": [{"id": 1, "name": "Ada"}],
                "rowCount": 2,
                "truncated": true
            }));
        }
        let tools = fake_tools(None, &fake, None);
        let result = call(
            &tools,
            "tracker_sql",
            json!({"sql": "SELECT id, name FROM people", "row_cap": 250, "scope": "global"}),
        );
        require_success(&result);
        assert_eq!(result["kind"], "rows");
        assert_eq!(result["columns"], json!(["id", "name"]));
        assert_eq!(result["rows"], json!([[1, "Ada"]]));
        assert_eq!(result["rowcount"], 2);
        assert_eq!(result["truncated"], true);

        let read = call(
            &tools,
            "tracker_query",
            json!({"sql": "SELECT id, name FROM people", "row_cap": 250, "scope": "global"}),
        );
        require_success(&read);
        let calls = fake
            .state
            .calls
            .lock()
            .map(|calls| calls.clone())
            .unwrap_or_default();
        assert_eq!(calls[0], "sql:SELECT id, name FROM people:250");
        assert_eq!(calls[1], "query:SELECT id, name FROM people:250");
    }

    // Parity: core/framework/tools/tracker_tools.py::_global_upsert
    #[test]
    fn global_upsert_sends_source_colony() {
        let fake = FakeGlobal::default();
        if let Ok(mut response) = fake.state.upsert_response.lock() {
            *response = Some(json!({"inserted": 3}));
        }
        let (_temp, binding) = binding_fixture();
        let tools = fake_tools(Some(binding), &fake, None);
        let result = call(
            &tools,
            "tracker_upsert",
            json!({"table": "people", "row": {"id": 1, "name": "Ada"}, "scope": "global"}),
        );
        require_success(&result);
        assert_eq!(result["table"], "people");
        assert_eq!(result["rowcount"], 3);
        assert_eq!(
            fake.state
                .source_colony
                .lock()
                .ok()
                .and_then(|source| source.clone())
                .as_deref(),
            Some("alpha")
        );
    }

    // Parity: core/framework/tools/tracker_tools.py::_global_sql — unsigned host
    #[test]
    fn global_scope_unsigned_host_returns_sign_in_error() {
        let tools = tool_set(None);
        for name in ["tracker_sql", "tracker_query"] {
            require_failure(
                &call(&tools, name, json!({"sql": "SELECT 1", "scope": "global"})),
                &["Sign in to use the shared global DB", "HIVE_CLOUD_JWT"],
            );
        }
        require_failure(
            &call(
                &tools,
                "tracker_upsert",
                json!({"table": "people", "row": {"id": 1}, "scope": "global"}),
            ),
            &["Sign in to use the shared global DB", "HIVE_CLOUD_JWT"],
        );
    }

    // Parity: core/framework/tools/tracker_tools.py::_global_sql — backend error
    #[test]
    fn global_scope_backend_error_prefix() {
        let fake = FakeGlobal::default();
        if let Ok(mut error) = fake.state.error.lock() {
            *error = Some(GlobalDbError::Failed(
                "relation \"nope\" does not exist".to_string(),
            ));
        }
        let tools = fake_tools(None, &fake, None);
        require_failure(
            &call(
                &tools,
                "tracker_query",
                json!({"sql": "SELECT * FROM nope", "scope": "global"}),
            ),
            &["global DB error: relation \"nope\" does not exist"],
        );
    }

    // Parity: core/framework/tools/tracker_tools.py::_global_sql — validation first
    #[test]
    fn global_scope_validates_before_building_client() {
        let called = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&called);
        let provider: GlobalProvider = Arc::new(move || {
            flag.store(true, Ordering::SeqCst);
            Ok(Box::new(FakeGlobal::default()))
        });
        let tools: std::collections::BTreeMap<String, Tool> =
            build_tracker_tools_with_global(static_resolver(None), provider)
                .into_iter()
                .map(|tool| (tool.name.clone(), tool))
                .collect();
        require_failure(
            &call(
                &tools,
                "tracker_sql",
                json!({"sql": "  ", "scope": "global"}),
            ),
            &["'sql' is required"],
        );
        require_failure(
            &call(
                &tools,
                "tracker_upsert",
                json!({"table": "", "row": {"id": 1}, "scope": "global"}),
            ),
            &["table is required"],
        );
        require_failure(
            &call(
                &tools,
                "tracker_upsert",
                json!({"table": "people", "row": {}, "scope": "global"}),
            ),
            &["row must be a non-empty object"],
        );
        assert!(
            !called.load(Ordering::SeqCst),
            "client built before validation"
        );
    }

    // Parity: core/framework/tools/tracker_tools.py — global scope does not
    // require a colony binding.
    #[test]
    fn global_scope_does_not_require_colony_binding() {
        let fake = FakeGlobal::default();
        if let Ok(mut response) = fake.state.response.lock() {
            *response = Some(json!({"columns": ["n"], "rows": [{"n": 1}], "rowCount": 1}));
        }
        if let Ok(mut response) = fake.state.upsert_response.lock() {
            *response = Some(json!({"inserted": 1}));
        }
        let resolve_calls = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&resolve_calls);
        let resolver: BindingResolver = Arc::new(move || {
            counter.fetch_add(1, Ordering::SeqCst);
            Err(DbError::Io(std::io::Error::other(
                "colony binding unavailable",
            )))
        });
        let tools = fake_tools(None, &fake, Some(resolver));

        for name in ["tracker_sql", "tracker_query"] {
            let result = call(
                &tools,
                name,
                json!({"sql": "SELECT 1", "scope": " Global "}),
            );
            require_success(&result);
            assert_eq!(result["kind"], "rows");
        }
        assert_eq!(resolve_calls.load(Ordering::SeqCst), 0);
        require_success(&call(
            &tools,
            "tracker_register_writable",
            json!({"table": "people", "write_columns": ["name"], "key_columns": ["id"], "scope": "global"}),
        ));
        assert_eq!(resolve_calls.load(Ordering::SeqCst), 0);

        require_success(&call(
            &tools,
            "tracker_upsert",
            json!({"table": "people", "row": {"id": 1}, "scope": "global"}),
        ));
        assert_eq!(
            fake.state
                .source_colony
                .lock()
                .ok()
                .and_then(|source| source.clone()),
            None
        );
        assert_eq!(resolve_calls.load(Ordering::SeqCst), 1);

        require_failure(
            &call(&tools, "tracker_sql", json!({"sql": "SELECT 1"})),
            &["colony binding unavailable"],
        );
    }

    // Parity: framework/tools/tracker_tools.py::_global_register_info
    #[test]
    fn global_register_info_mentions_free_ddl() {
        let fake = FakeGlobal::default();
        let tools = fake_tools(None, &fake, None);
        let result = call(
            &tools,
            "tracker_register_writable",
            json!({"table": "t", "write_columns": ["k"], "key_columns": ["k"], "scope": "global"}),
        );
        require_success(&result);
        assert!(
            result["message"]
                .as_str()
                .unwrap_or_default()
                .contains("no registration is needed")
        );
    }

    // Parity: framework/tools/tracker_tools.py::_shape_cloud_sql
    #[test]
    fn shape_global_exec_and_rows_shapes() {
        let rows = shape_global_sql(&json!({
            "columns": ["a"],
            "rows": [{"a": 1}, {"b": 2}],
            "rowCount": 7,
            "truncated": true
        }));
        assert_eq!(rows["kind"], "rows");
        assert_eq!(rows["rows"], json!([[1], [null]]));
        assert_eq!(rows["rowcount"], 7);
        let exec = shape_global_sql(&json!({"rowCount": 4}));
        assert_eq!(exec["kind"], "exec");
        assert_eq!(exec["rowcount"], 4);
    }
}
