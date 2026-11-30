//! Colony tracker data routes (`/api/colonies/{colony_id}/data/*`).
//!
//! Trace: SRV-04. Parity: `framework/server/routes_colony_workers.py`
//! (`handle_list_tables`, `handle_table_changes`, `handle_table_rows`,
//! `handle_update_row`).
//!
//! Reads run against the colony's `tracker.db` (WAL is fine for readers);
//! writes only touch user tables and never primary-key columns.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use axum::Router;
use axum::body::Bytes;
use axum::extract::{Path as AxumPath, RawQuery, State};
use axum::response::Response;
use axum::routing::{get, patch};
use rusqlite::types::ValueRef;
use rusqlite::{Connection, OpenFlags};
use serde_json::{Map, Value, json};

use crate::GroupState;
use crate::util::{bad_request, internal_with, not_found, ok, parse_json_or_empty};

const CHANGES_ROWS_CAP: usize = 2000;

pub fn routes() -> Router<GroupState> {
    Router::new()
        .route("/api/colonies/{colony_id}/data/tables", get(list_tables))
        .route("/api/colonies/{colony_id}/data/changes", get(changes))
        .route(
            "/api/colonies/{colony_id}/data/tables/{table}/rows",
            get(rows),
        )
        .merge(Router::new().route(
            "/api/colonies/{colony_id}/data/tables/{table}/rows",
            patch(update_row),
        ))
}

fn validate_colony(colony_id: &str) -> bool {
    !colony_id.is_empty()
        && colony_id.len() <= 255
        && colony_id != "."
        && colony_id != ".."
        && colony_id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

fn tracker_db(state: &GroupState, colony_id: &str) -> Option<PathBuf> {
    if !validate_colony(colony_id) {
        return None;
    }
    let colony_dir = state.home().colony_dir(colony_id);
    if !colony_dir.is_dir() {
        return None;
    }
    [
        colony_dir.join("tracker").join("tracker.db"),
        colony_dir.join("data").join("tracker.db"),
    ]
    .into_iter()
    .find(|candidate| candidate.is_file())
}

fn open_ro(path: &Path) -> Result<Connection, rusqlite::Error> {
    Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI,
    )
}

fn q(ident: &str) -> String {
    format!("\"{}\"", ident.replace('"', "\"\""))
}

fn user_tables(con: &Connection) -> Vec<String> {
    let Ok(mut stmt) = con.prepare(
        "SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%' \
         AND name NOT LIKE '\\_%' ESCAPE '\\' ORDER BY name",
    ) else {
        return Vec::new();
    };
    stmt.query_map([], |row| row.get::<_, String>(0))
        .map(|rows| rows.flatten().collect())
        .unwrap_or_default()
}

fn columns(con: &Connection, table: &str) -> Vec<Value> {
    let Ok(mut stmt) = con.prepare(&format!("PRAGMA table_info({})", q(table))) else {
        return Vec::new();
    };
    stmt.query_map([], |row| {
        let default: Option<String> = row.get(4)?;
        Ok(json!({
            "name": row.get::<_, String>(1)?,
            "type": row.get::<_, String>(2)?,
            "notnull": row.get::<_, i64>(3)? != 0,
            "pk": row.get::<_, i64>(5)?,
            "dflt_value": default,
        }))
    })
    .map(|rows| rows.flatten().collect())
    .unwrap_or_default()
}

fn sql_to_json(value: ValueRef<'_>) -> Value {
    match value {
        ValueRef::Null => Value::Null,
        ValueRef::Integer(int) => Value::from(int),
        ValueRef::Real(float) => serde_json::Number::from_f64(float)
            .map(Value::Number)
            .unwrap_or(Value::Null),
        ValueRef::Text(text) => Value::String(String::from_utf8_lossy(text).into_owned()),
        // Python's sqlite3 returns bytes; JSON has no bytes, so expose the
        // numeric byte array and let the client decode it.
        ValueRef::Blob(bytes) => Value::Array(bytes.iter().map(|b| Value::from(*b)).collect()),
    }
}

fn row_value(row: &rusqlite::Row<'_>) -> rusqlite::Result<Value> {
    let count = row.as_ref().column_count();
    let mut map = Map::new();
    for index in 0..count {
        let name = row.as_ref().column_name(index)?.to_string();
        map.insert(name, sql_to_json(row.get_ref(index)?));
    }
    Ok(Value::Object(map))
}

async fn list_tables(
    State(state): State<GroupState>,
    AxumPath(colony_id): AxumPath<String>,
) -> Response {
    let Some(db) = tracker_db(&state, &colony_id) else {
        return ok(json!({"tables": []}));
    };
    let con = match open_ro(&db) {
        Ok(con) => con,
        Err(error) => return internal_with(format!("tracker: {error}")),
    };
    let mut tables = Vec::new();
    for table in user_tables(&con) {
        let cols = columns(&con, &table);
        let count: i64 = con
            .query_row(&format!("SELECT COUNT(*) FROM {}", q(&table)), [], |row| {
                row.get(0)
            })
            .unwrap_or(0);
        let primary_key: Vec<Value> = cols
            .iter()
            .filter(|col| col.get("pk").and_then(Value::as_i64).unwrap_or(0) > 0)
            .filter_map(|col| col.get("name").cloned())
            .collect();
        tables.push(json!({
            "name": table,
            "columns": cols,
            "row_count": count,
            "primary_key": primary_key,
        }));
    }
    ok(json!({ "tables": tables }))
}

fn query_param(raw: Option<&str>, key: &str) -> Option<String> {
    raw?.split('&').find_map(|pair| {
        let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
        (name == key).then(|| value.to_string())
    })
}

#[expect(
    clippy::collapsible_if,
    reason = "two independent guards read more clearly"
)]
async fn changes(
    State(state): State<GroupState>,
    AxumPath(colony_id): AxumPath<String>,
    RawQuery(raw): RawQuery,
) -> Response {
    let since_raw = query_param(raw.as_deref(), "since").unwrap_or_else(|| "-1".into());
    let Ok(since) = since_raw.parse::<i64>() else {
        return bad_request("invalid since");
    };
    let Some(db) = tracker_db(&state, &colony_id) else {
        return ok(json!({"cursor": 0, "covered": [], "truncated": false, "tables": {}}));
    };
    let con = match open_ro(&db) {
        Ok(con) => con,
        Err(_) => {
            return ok(json!({
                "cursor": 0, "covered": [], "truncated": false, "tables": {}
            }));
        }
    };
    let cursor: i64 = con
        .query_row(
            "SELECT COALESCE(MAX(id), 0) FROM _tracker_changes",
            [],
            |row| row.get(0),
        )
        .unwrap_or(0);
    let mut covered: Vec<String> = con
        .prepare(
            "SELECT DISTINCT tbl_name FROM sqlite_master WHERE type='trigger' \
             AND name LIKE '\\_tracker\\_chg\\_%' ESCAPE '\\'",
        )
        .and_then(|mut stmt| {
            stmt.query_map([], |row| row.get::<_, String>(0))
                .map(|rows| rows.flatten().collect())
        })
        .unwrap_or_default();
    covered.sort();
    covered.dedup();

    let mut tables: BTreeMap<String, BTreeMap<String, Value>> = BTreeMap::new();
    let mut truncated = false;
    if since >= 0 && since < cursor {
        if let Ok(mut stmt) = con.prepare(
            "SELECT table_name, pk, op FROM _tracker_changes WHERE id > ? ORDER BY id LIMIT ?",
        ) {
            let cap = i64::try_from(CHANGES_ROWS_CAP + 1).unwrap_or(i64::MAX);
            let Ok(rows) = stmt.query_map((since, cap), |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                ))
            }) else {
                return ok(
                    json!({"cursor": cursor, "covered": covered, "truncated": false, "tables": {}}),
                );
            };
            let rows: Vec<_> = rows.flatten().collect();
            if rows.len() > CHANGES_ROWS_CAP {
                truncated = true;
            }
            for (table, pk_text, op) in rows.into_iter().take(CHANGES_ROWS_CAP) {
                let Ok(pk) = serde_json::from_str::<Value>(&pk_text) else {
                    continue;
                };
                let key = canonical_json(&pk);
                tables
                    .entry(table)
                    .or_default()
                    .entry(key)
                    .or_insert_with(|| json!({"pk": pk, "op": op}));
            }
        }
    }
    let tables: Map<String, Value> = tables
        .into_iter()
        .map(|(name, rows)| {
            let values: Vec<Value> = rows.into_values().collect();
            (name, json!({"count": values.len(), "rows": values}))
        })
        .collect();
    ok(json!({
        "cursor": cursor,
        "covered": covered,
        "truncated": truncated,
        "tables": tables,
    }))
}

fn canonical_json(value: &Value) -> String {
    fn sorted(value: &Value) -> Value {
        match value {
            Value::Object(map) => {
                let mut keys: Vec<_> = map.keys().collect();
                keys.sort();
                let mut out = Map::new();
                for key in keys {
                    out.insert(key.clone(), sorted(&map[key]));
                }
                Value::Object(out)
            }
            Value::Array(items) => Value::Array(items.iter().map(sorted).collect()),
            other => other.clone(),
        }
    }
    serde_json::to_string(&sorted(value)).unwrap_or_default()
}

async fn rows(
    State(state): State<GroupState>,
    AxumPath((colony_id, table)): AxumPath<(String, String)>,
    RawQuery(raw): RawQuery,
) -> Response {
    let Some(db) = tracker_db(&state, &colony_id) else {
        return not_found("no tracker.db");
    };
    let limit = query_param(raw.as_deref(), "limit")
        .and_then(|value| value.parse::<i64>().ok())
        .map(|value| value.clamp(1, 500))
        .unwrap_or(100);
    let Some(offset) = query_param(raw.as_deref(), "offset").map(|value| value.parse::<i64>().ok())
    else {
        return bad_request("invalid limit/offset");
    };
    let offset = offset.unwrap_or(0).max(0);
    let order_by = query_param(raw.as_deref(), "order_by").filter(|value| !value.is_empty());
    let order_dir = query_param(raw.as_deref(), "order_dir").unwrap_or_else(|| "asc".into());

    let con = match open_ro(&db) {
        Ok(con) => con,
        Err(error) => return internal_with(format!("tracker: {error}")),
    };
    let tables: BTreeSet<String> = user_tables(&con).into_iter().collect();
    if !tables.contains(&table) {
        return bad_request(format!("unknown table: {table}"));
    }
    let cols = columns(&con, &table);
    let names: BTreeSet<&str> = cols
        .iter()
        .filter_map(|col| col.get("name").and_then(Value::as_str))
        .collect();
    let mut sql = format!("SELECT * FROM {}", q(&table));
    if let Some(order) = order_by.as_deref().filter(|order| names.contains(order)) {
        sql.push_str(&format!(
            " ORDER BY {} {}",
            q(order),
            if order_dir.eq_ignore_ascii_case("desc") {
                "DESC"
            } else {
                "ASC"
            }
        ));
    }
    sql.push_str(" LIMIT ? OFFSET ?");
    let fetched = con
        .prepare(&sql)
        .and_then(|mut stmt| {
            stmt.query_map((limit, offset), row_value)
                .map(|rows| rows.flatten().collect::<Vec<_>>())
        })
        .unwrap_or_default();
    let total: i64 = con
        .query_row(&format!("SELECT COUNT(*) FROM {}", q(&table)), [], |row| {
            row.get(0)
        })
        .unwrap_or(0);
    let primary_key: Vec<Value> = cols
        .iter()
        .filter(|col| col.get("pk").and_then(Value::as_i64).unwrap_or(0) > 0)
        .filter_map(|col| col.get("name").cloned())
        .collect();
    ok(json!({
        "table": table,
        "columns": cols,
        "primary_key": primary_key,
        "rows": fetched,
        "total": total,
        "limit": limit,
        "offset": offset,
    }))
}

async fn update_row(
    State(state): State<GroupState>,
    AxumPath((colony_id, table)): AxumPath<(String, String)>,
    body: Bytes,
) -> Response {
    let Some(db) = tracker_db(&state, &colony_id) else {
        return not_found("no tracker.db");
    };
    let body = match parse_json_or_empty(&body) {
        Ok(Value::Object(body)) => body,
        Ok(_) => return bad_request("invalid JSON body"),
        Err(response) => return response,
    };
    let pk = body
        .get("pk")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let updates = body
        .get("updates")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    if !pk.is_empty() && body.get("pk").is_some_and(|value| !value.is_object()) {
        return bad_request("pk and updates must be objects");
    }
    if body.get("updates").is_some_and(|value| !value.is_object()) {
        return bad_request("pk and updates must be objects");
    }
    if updates.is_empty() {
        return bad_request("no updates provided");
    }
    let con = match Connection::open_with_flags(&db, OpenFlags::SQLITE_OPEN_READ_WRITE) {
        Ok(con) => con,
        Err(error) => return internal_with(format!("tracker: {error}")),
    };
    let tables: BTreeSet<String> = user_tables(&con).into_iter().collect();
    if !tables.contains(&table) {
        return bad_request(format!("unknown table: {table}"));
    }
    let cols = columns(&con, &table);
    let names: BTreeSet<&str> = cols
        .iter()
        .filter_map(|col| col.get("name").and_then(Value::as_str))
        .collect();
    let pk_cols: Vec<String> = cols
        .iter()
        .filter(|col| col.get("pk").and_then(Value::as_i64).unwrap_or(0) > 0)
        .filter_map(|col| col.get("name").and_then(Value::as_str).map(str::to_string))
        .collect();
    if pk_cols.is_empty() {
        return bad_request(format!(
            "table '{table}' has no primary key; cannot edit by row"
        ));
    }
    let missing: Vec<&str> = pk_cols
        .iter()
        .filter(|col| !pk.contains_key(col.as_str()))
        .map(String::as_str)
        .collect();
    if !missing.is_empty() {
        return bad_request(format!("missing primary key columns: {missing:?}"));
    }
    let bad: Vec<&str> = updates
        .keys()
        .filter(|col| !names.contains(col.as_str()))
        .map(String::as_str)
        .collect();
    if !bad.is_empty() {
        return bad_request(format!("unknown columns: {bad:?}"));
    }
    let pk_update: Vec<&str> = updates
        .keys()
        .filter(|col| pk_cols.iter().any(|pk| pk == *col))
        .map(String::as_str)
        .collect();
    if !pk_update.is_empty() {
        return bad_request(format!("cannot edit primary key columns: {pk_update:?}"));
    }
    let set_sql = updates
        .keys()
        .map(|col| format!("{} = ?", q(col)))
        .collect::<Vec<_>>()
        .join(", ");
    let where_sql = pk_cols
        .iter()
        .map(|col| format!("{} = ?", q(col)))
        .collect::<Vec<_>>()
        .join(" AND ");
    let sql = format!("UPDATE {} SET {set_sql} WHERE {where_sql}", q(&table));
    let mut params: Vec<rusqlite::types::Value> = Vec::new();
    for value in updates.values() {
        params.push(json_to_sql(value));
    }
    for col in &pk_cols {
        params.push(json_to_sql(&pk[col]));
    }
    match con.execute(&sql, rusqlite::params_from_iter(params)) {
        Ok(updated) => ok(json!({"updated": updated})),
        Err(error) => internal_with(format!("tracker: {error}")),
    }
}

fn json_to_sql(value: &Value) -> rusqlite::types::Value {
    match value {
        Value::Null => rusqlite::types::Value::Null,
        Value::Bool(flag) => rusqlite::types::Value::Integer(i64::from(*flag)),
        Value::Number(number) => number
            .as_i64()
            .map(rusqlite::types::Value::Integer)
            .or_else(|| number.as_f64().map(rusqlite::types::Value::Real))
            .unwrap_or(rusqlite::types::Value::Null),
        Value::String(text) => rusqlite::types::Value::Text(text.clone()),
        other => rusqlite::types::Value::Text(serde_json::to_string(other).unwrap_or_default()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colony_id_validation_blocks_traversal() {
        assert!(validate_colony("demo_1"));
        assert!(!validate_colony("../demo"));
        assert!(!validate_colony("Demo"));
        assert!(!validate_colony(""));
    }

    #[test]
    fn canonical_json_sorts_keys() {
        assert_eq!(
            canonical_json(&json!({"b": 1, "a": {"d": 2, "c": 3}})),
            canonical_json(&json!({"a": {"c": 3, "d": 2}, "b": 1}))
        );
    }
}
