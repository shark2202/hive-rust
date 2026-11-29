//! `/api/global/data/*` routes — proxies to the cloud team global DB.
//!
//! Trace: SRV-04. Parity: `framework/server/routes_colony_workers.py`
//! (`handle_global_list_tables`, `handle_global_table_rows`,
//! `handle_global_changes`, `handle_global_update_row`,
//! `handle_global_table_query`, `handle_global_table_group_counts`,
//! `handle_global_insert_row`, `handle_global_delete_row`,
//! `handle_global_foreign_keys`, `_derive_lead_id`, `_normalize_linkedin`).
//! Reference: `go_hive/go-hive/internal/server/routes_colony_workers_global.go`
//! and `internal/server/global_data.go`. Contracts: `contracts/openapi.json`
//! (`/api/global/data/*`).
//!
//! The cloud global DB stores the team's tables (Postgres). Structured REST
//! covers list/update; filtering, search, insert and delete compose the raw-SQL
//! endpoints through `hive-storage`'s [`grid_query`] builder, which is the
//! single identifier/literal trust boundary. Nothing here reshapes backend
//! payloads; only locally built SQL statements and grids are constructed.

use std::collections::BTreeSet;

use axum::body::Bytes;
use axum::extract::{Path, RawQuery, State};
use axum::http::StatusCode;
use axum::response::Response;
use hive_storage::global_db::Filter;
use hive_storage::global_db::grid_query::{
    SelectOptions, build_count, build_delete, build_group_counts, build_select,
};
use serde_json::{Map, Value, json};
use uuid::Uuid;

use crate::errors::global_error_response;
use crate::py;
use crate::responses::{bad_request, json as json_response, parse_object};
use crate::state::{GlobalDataClient, GroupState};

/// Cap on distinct groups returned by `/group-counts`.
///
/// Parity: `_GROUP_COUNTS_CAP`.
pub const GROUP_COUNTS_CAP: i64 = 200;

/// Foreign-key discovery SQL (information_schema, team schema only).
///
/// Parity: `_FK_INTROSPECT_SQL`.
pub const FOREIGN_KEY_SQL: &str = "SELECT tc.table_name AS table_name, kcu.column_name AS column_name, \
ccu.table_name AS ref_table, ccu.column_name AS ref_column \
FROM information_schema.table_constraints tc \
JOIN information_schema.key_column_usage kcu \
ON tc.constraint_name = kcu.constraint_name \
AND tc.constraint_schema = kcu.constraint_schema \
JOIN information_schema.constraint_column_usage ccu \
ON tc.constraint_name = ccu.constraint_name \
AND tc.constraint_schema = ccu.constraint_schema \
WHERE tc.constraint_type = 'FOREIGN KEY' \
AND tc.table_schema NOT IN ('pg_catalog', 'information_schema') \
ORDER BY tc.table_name, kcu.column_name";

/// Column metadata + primary key discovered with a 1-row list call.
struct TableMeta {
    /// `columns` exactly as the backend returned it (`[]` when absent).
    columns: Value,
    /// `primary_key` exactly as the backend returned it (`[]` when absent).
    primary_key: Value,
    /// String entries of `primary_key`, in backend order.
    pk_columns: Vec<String>,
    /// Column names, for the identifier allow-list.
    allowed: BTreeSet<String>,
}

async fn introspect(
    client: &std::sync::Arc<dyn GlobalDataClient>,
    table: &str,
) -> Result<TableMeta, Response> {
    let params: [(&str, &str); 2] = [("limit", "1"), ("offset", "0")];
    let meta = client
        .list_rows(table, Some(&params))
        .await
        .map_err(|error| global_error_response(&error))?;
    let columns = meta
        .get("columns")
        .filter(|value| py::truthy(value))
        .cloned()
        .unwrap_or_else(|| Value::Array(Vec::new()));
    let primary_key = meta
        .get("primary_key")
        .filter(|value| py::truthy(value))
        .cloned()
        .unwrap_or_else(|| Value::Array(Vec::new()));
    let pk_columns = primary_key
        .as_array()
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    let allowed = columns
        .as_array()
        .map(|items| {
            items
                .iter()
                .filter_map(|column| {
                    column
                        .get("name")
                        .and_then(Value::as_str)
                        .map(str::to_string)
                })
                .collect()
        })
        .unwrap_or_default();
    Ok(TableMeta {
        columns,
        primary_key,
        pk_columns,
        allowed,
    })
}

fn column_type(columns: &Value, name: &str) -> String {
    columns
        .as_array()
        .and_then(|items| {
            items
                .iter()
                .find(|column| column.get("name").and_then(Value::as_str) == Some(name))
        })
        .and_then(|column| column.get("type"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

/// `GET /api/global/data/tables`.
pub async fn list_tables(State(state): State<GroupState>) -> Response {
    let client = match state.global_client() {
        Ok(client) => client,
        Err(error) => return global_error_response(&error),
    };
    match client.list_tables().await {
        Ok(result) => {
            record_table_counts(&result);
            json_response(StatusCode::OK, result)
        }
        Err(error) => global_error_response(&error),
    }
}

/// Best-effort refresh of the shared count cache (upstream wraps it in
/// `try/except` and only logs at debug level).
fn record_table_counts(result: &Value) {
    let Some(tables) = result.get("tables").filter(|value| py::truthy(value)) else {
        return;
    };
    let Some(items) = tables.as_array() else {
        return;
    };
    let objects: Vec<Map<String, Value>> = items
        .iter()
        .filter_map(|item| item.as_object().cloned())
        .collect();
    hive_storage::global_db::record_global_tables(&objects);
}

/// `GET /api/global/data/changes?since=<cursor>`.
pub async fn list_changes(State(state): State<GroupState>, RawQuery(raw): RawQuery) -> Response {
    let client = match state.global_client() {
        Ok(client) => client,
        Err(error) => return global_error_response(&error),
    };
    let query = py::parse_query(raw.as_deref());
    let since = py::first_param(&query, "since").filter(|value| !value.is_empty());
    match client.list_changes(since).await {
        Ok(result) => json_response(StatusCode::OK, result),
        Err(error) => global_error_response(&error),
    }
}

/// `GET /api/global/data/foreign-keys`.
pub async fn foreign_keys(State(state): State<GroupState>) -> Response {
    let client = match state.global_client() {
        Ok(client) => client,
        Err(error) => return global_error_response(&error),
    };
    let result = match client.query(FOREIGN_KEY_SQL, None).await {
        Ok(result) => result,
        Err(error) => return global_error_response(&error),
    };
    let rows = result
        .get("rows")
        .filter(|value| py::truthy(value))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let foreign_keys: Vec<Value> = rows
        .iter()
        .filter_map(Value::as_object)
        .map(|row| {
            json!({
                "table": row.get("table_name").cloned().unwrap_or(Value::Null),
                "column": row.get("column_name").cloned().unwrap_or(Value::Null),
                "ref_table": row.get("ref_table").cloned().unwrap_or(Value::Null),
                "ref_column": row.get("ref_column").cloned().unwrap_or(Value::Null),
            })
        })
        .collect();
    json_response(StatusCode::OK, json!({"foreign_keys": foreign_keys}))
}

/// `GET /api/global/data/tables/{table}/rows`.
pub async fn table_rows(
    State(state): State<GroupState>,
    Path(table): Path<String>,
    RawQuery(raw): RawQuery,
) -> Response {
    let client = match state.global_client() {
        Ok(client) => client,
        Err(error) => return global_error_response(&error),
    };
    let query = py::parse_query(raw.as_deref());
    // Upstream forwards exactly these four, first occurrence, in this order.
    let mut params: Vec<(&str, &str)> = Vec::new();
    for key in ["limit", "offset", "order_by", "order_dir"] {
        if let Some(value) = py::first_param(&query, key) {
            params.push((key, value));
        }
    }
    let params = if params.is_empty() {
        None
    } else {
        Some(params.as_slice())
    };
    match client.list_rows(&table, params).await {
        Ok(result) => json_response(StatusCode::OK, result),
        Err(error) => global_error_response(&error),
    }
}

/// `PATCH /api/global/data/tables/{table}/rows` with `{pk, updates}`.
pub async fn update_row(
    State(state): State<GroupState>,
    Path(table): Path<String>,
    body: Bytes,
) -> Response {
    let Some(body) = parse_object(&body) else {
        return bad_request("invalid JSON body");
    };
    let (pk, updates) = match object_fields(&body) {
        Ok(fields) => fields,
        Err(message) => return bad_request(message),
    };
    let client = match state.global_client() {
        Ok(client) => client,
        Err(error) => return global_error_response(&error),
    };
    match client.update_row(&table, &pk, &updates).await {
        Ok(result) => json_response(StatusCode::OK, result),
        Err(error) => global_error_response(&error),
    }
}

/// Python `body.get("pk") or {}` / `body.get("updates") or {}` followed by the
/// `isinstance(..., dict)` guard; returns the `pk` / `updates` pair.
type PkAndUpdates = (Map<String, Value>, Map<String, Value>);

fn object_fields(body: &Map<String, Value>) -> Result<PkAndUpdates, &'static str> {
    let mut fields = Vec::with_capacity(2);
    for key in ["pk", "updates"] {
        let object = match body.get(key) {
            Some(value) if py::truthy(value) => match value.as_object() {
                Some(object) => object.clone(),
                None => return Err("pk and updates must be objects"),
            },
            _ => Map::new(),
        };
        fields.push(object);
    }
    let updates = fields.pop().unwrap_or_default();
    let pk = fields.pop().unwrap_or_default();
    Ok((pk, updates))
}

fn parse_filters(body: &Map<String, Value>) -> Result<Vec<Filter>, String> {
    let Some(raw) = body.get("filter") else {
        return Ok(Vec::new());
    };
    if !py::truthy(raw) {
        return Ok(Vec::new());
    }
    let Some(items) = raw.as_array() else {
        return Err("filter must be a list".to_string());
    };
    let mut filters = Vec::with_capacity(items.len());
    for item in items {
        let Some(object) = item.as_object() else {
            return Err("each filter must be an object".to_string());
        };
        let column = object.get("column").cloned().unwrap_or(Value::Null);
        let op = match object.get("op") {
            None => None,
            Some(value) => match value.as_str() {
                Some(text) => Some(text.to_string()),
                None => {
                    return Err(format!(
                        "unsupported filter op: {}",
                        py::py_repr_value(value)
                    ));
                }
            },
        };
        filters.push(Filter {
            column,
            op,
            value: object.get("value").cloned(),
        });
    }
    Ok(filters)
}

/// Python `body.get("search")` with an explicit `null` staying `None`.
fn search_value(body: &Map<String, Value>) -> Option<Value> {
    body.get("search").filter(|value| !value.is_null()).cloned()
}

fn order_by<'a>(body: &'a Map<String, Value>, allowed: &BTreeSet<String>) -> Option<&'a str> {
    body.get("order_by")
        .filter(|value| py::truthy(value))
        .and_then(Value::as_str)
        .filter(|column| allowed.contains(*column))
}

fn limit_offset(body: &Map<String, Value>) -> Option<(i64, i64)> {
    let limit = py::py_int_with_default(body, "limit", 100)?;
    let offset = py::py_int_with_default(body, "offset", 0)?;
    Some((limit.clamp(1, 500), offset.max(0)))
}

/// `POST /api/global/data/tables/{table}/query`.
pub async fn table_query(
    State(state): State<GroupState>,
    Path(table): Path<String>,
    body: Bytes,
) -> Response {
    let Some(body) = parse_object(&body) else {
        return bad_request("invalid JSON body");
    };
    let filters = match parse_filters(&body) {
        Ok(filters) => filters,
        Err(message) => return bad_request(message),
    };
    let search = search_value(&body);
    let Some((limit, offset)) = limit_offset(&body) else {
        return bad_request("invalid limit/offset");
    };
    let client = match state.global_client() {
        Ok(client) => client,
        Err(error) => return global_error_response(&error),
    };

    let meta = match introspect(client, &table).await {
        Ok(meta) => meta,
        Err(response) => return response,
    };
    let order_by = order_by(&body, &meta.allowed);
    let order_dir = body
        .get("order_dir")
        .and_then(Value::as_str)
        .unwrap_or("asc");

    let select_sql = match build_select(
        &table,
        &meta.allowed,
        &SelectOptions {
            filters: Some(&filters),
            search: search.as_ref(),
            order_by,
            order_dir,
            limit,
            offset,
        },
    ) {
        Ok(sql) => sql,
        Err(error) => return bad_request(error.to_string()),
    };
    let count_sql = match build_count(&table, &meta.allowed, Some(&filters), search.as_ref()) {
        Ok(sql) => sql,
        Err(error) => return bad_request(error.to_string()),
    };

    let rows_result = match client.query(&select_sql, Some(limit)).await {
        Ok(result) => result,
        Err(error) => return global_error_response(&error),
    };
    let count_result = match client.query(&count_sql, None).await {
        Ok(result) => result,
        Err(error) => return global_error_response(&error),
    };

    let rows = rows_result
        .get("rows")
        .filter(|value| py::truthy(value))
        .cloned()
        .unwrap_or_else(|| Value::Array(Vec::new()));
    let rows_len = rows.as_array().map(Vec::len).unwrap_or(0);
    let total = count_total(&count_result, rows_len);
    json_response(
        StatusCode::OK,
        json!({
            "table": table,
            "columns": meta.columns,
            "primary_key": meta.primary_key,
            "rows": rows,
            "total": total,
            "limit": limit,
            "offset": offset,
        }),
    )
}

/// `int(next(iter(count_rows[0].values())))`, falling back to `len(rows)`.
fn count_total(count_result: &Value, rows_len: usize) -> i64 {
    let Some(count_rows) = count_result.get("rows").filter(|value| py::truthy(value)) else {
        return 0;
    };
    let Some(first) = count_rows.as_array().and_then(|items| items.first()) else {
        return 0;
    };
    let Some(object) = first.as_object() else {
        return 0;
    };
    match object.values().next() {
        None => 0,
        Some(value) => py::py_int(value).unwrap_or(rows_len as i64),
    }
}

/// `POST /api/global/data/tables/{table}/group-counts`.
pub async fn group_counts(
    State(state): State<GroupState>,
    Path(table): Path<String>,
    body: Bytes,
) -> Response {
    let Some(body) = parse_object(&body) else {
        return bad_request("invalid JSON body");
    };
    let group_by_value = body.get("group_by").cloned().unwrap_or(Value::Null);
    if !py::truthy(&group_by_value) {
        return bad_request("group_by is required");
    }
    let filters = match parse_filters(&body) {
        Ok(filters) => filters,
        Err(message) => return bad_request(message),
    };
    let search = search_value(&body);
    let client = match state.global_client() {
        Ok(client) => client,
        Err(error) => return global_error_response(&error),
    };

    let meta = match introspect(client, &table).await {
        Ok(meta) => meta,
        Err(response) => return response,
    };
    let Some(group_by) = group_by_value.as_str() else {
        return bad_request(format!(
            "invalid identifier: {}",
            py::py_repr_value(&group_by_value)
        ));
    };

    let sql = match build_group_counts(
        &table,
        &meta.allowed,
        group_by,
        Some(&filters),
        search.as_ref(),
        Some(GROUP_COUNTS_CAP),
    ) {
        Ok(sql) => sql,
        Err(error) => return bad_request(error.to_string()),
    };
    let result = match client.query(&sql, Some(GROUP_COUNTS_CAP)).await {
        Ok(result) => result,
        Err(error) => return global_error_response(&error),
    };
    let rows = result
        .get("rows")
        .filter(|value| py::truthy(value))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let groups: Vec<Value> = rows
        .iter()
        .filter_map(Value::as_object)
        .map(|row| {
            let count = row.get("count").and_then(py::py_int).unwrap_or(0);
            json!({
                "value": row.get("value").cloned().unwrap_or(Value::Null),
                "count": count,
            })
        })
        .collect();
    json_response(
        StatusCode::OK,
        json!({
            "table": table,
            "group_by": group_by_value,
            "groups": groups,
        }),
    )
}

/// `POST /api/global/data/tables/{table}/rows` with `{row}` — true INSERT.
pub async fn insert_row(
    State(state): State<GroupState>,
    Path(table): Path<String>,
    body: Bytes,
) -> Response {
    let Some(body) = parse_object(&body) else {
        return bad_request("invalid JSON body");
    };
    let Some(row) = body.get("row").and_then(Value::as_object) else {
        return bad_request("row must be an object");
    };
    let mut row = row.clone();
    let client = match state.global_client() {
        Ok(client) => client,
        Err(error) => return global_error_response(&error),
    };

    let meta = match introspect(client, &table).await {
        Ok(meta) => meta,
        Err(response) => return response,
    };
    let bad: Vec<String> = row
        .keys()
        .filter(|key| !meta.allowed.contains(*key))
        .cloned()
        .collect();
    if !bad.is_empty() {
        return bad_request(format!("unknown columns: {}", py::py_list_repr(&bad)));
    }

    if meta.pk_columns.len() == 1 {
        let key = &meta.pk_columns[0];
        let missing = !row.get(key).is_some_and(py::truthy);
        if missing {
            if table == "leads" && key == "lead_id" {
                let Some(derived) = derive_lead_id(&row) else {
                    return bad_request("Add an email or LinkedIn URL to identify the lead.");
                };
                row.insert(key.clone(), Value::String(derived));
            } else {
                let col_type = column_type(&meta.columns, key);
                if !col_type.to_lowercase().contains("int") {
                    row.insert(
                        key.clone(),
                        Value::String(Uuid::new_v4().simple().to_string()),
                    );
                }
            }
        }
    }

    let mut attempted = Map::new();
    for key in &meta.pk_columns {
        attempted.insert(key.clone(), row.get(key).cloned().unwrap_or(Value::Null));
    }

    match client.upsert(&table, &row, Some("insert")).await {
        Ok(result) => {
            let inserted = match &result {
                Value::Object(map) => map.get("inserted").cloned().unwrap_or(json!(0)),
                _ => json!(0),
            };
            json_response(
                StatusCode::OK,
                json!({"inserted": inserted, "pk": Value::Object(attempted)}),
            )
        }
        Err(error) if error.is_conflict() => json_response(
            StatusCode::CONFLICT,
            json!({
                "error": "conflict",
                "message": error.to_string(),
                "pk": Value::Object(attempted),
            }),
        ),
        Err(error) => global_error_response(&error),
    }
}

/// `DELETE /api/global/data/tables/{table}/rows` with `{pk}`.
pub async fn delete_row(
    State(state): State<GroupState>,
    Path(table): Path<String>,
    body: Bytes,
) -> Response {
    let Some(body) = parse_object(&body) else {
        return bad_request("invalid JSON body");
    };
    let Some(pk) = body
        .get("pk")
        .and_then(Value::as_object)
        .filter(|object| !object.is_empty())
    else {
        return bad_request("pk must be a non-empty object");
    };
    let client = match state.global_client() {
        Ok(client) => client,
        Err(error) => return global_error_response(&error),
    };

    let meta = match introspect(client, &table).await {
        Ok(meta) => meta,
        Err(response) => return response,
    };
    if meta.pk_columns.is_empty() {
        return bad_request(format!(
            "table {} has no primary key",
            py::py_repr_str(&table)
        ));
    }
    let missing: Vec<String> = meta
        .pk_columns
        .iter()
        .filter(|column| !pk.contains_key(*column))
        .cloned()
        .collect();
    if !missing.is_empty() {
        return bad_request(format!(
            "missing primary key columns: {}",
            py::py_list_repr(&missing)
        ));
    }

    let sql = match build_delete(&table, pk, &meta.pk_columns) {
        Ok(sql) => sql,
        Err(error) => return bad_request(error.to_string()),
    };
    let result = match client.sql(&sql).await {
        Ok(result) => result,
        Err(error) => return global_error_response(&error),
    };
    let deleted = match result {
        Value::Object(map) => map.get("rowCount").cloned().unwrap_or(json!(0)),
        _ => json!(0),
    };
    json_response(StatusCode::OK, json!({"deleted": deleted}))
}

/// Normalize a LinkedIn URL to the canonical lead slug.
///
/// Parity: `_normalize_linkedin` — lowercase, drop scheme/www, drop
/// query/fragment, strip trailing slashes.
pub fn normalize_linkedin(url: &str) -> String {
    let mut text = url.trim().to_lowercase();
    for scheme in ["https://", "http://"] {
        if let Some(rest) = text.strip_prefix(scheme) {
            text = rest.to_string();
            break;
        }
    }
    if let Some(rest) = text.strip_prefix("www.") {
        text = rest.to_string();
    }
    if let Some(index) = text.find(['?', '#']) {
        text.truncate(index);
    }
    text.trim_end_matches('/').to_string()
}

/// Canonical `lead_id`: normalized LinkedIn slug, else normalized email.
///
/// Parity: `_derive_lead_id`; `None` when neither identifier is supplied.
pub fn derive_lead_id(row: &Map<String, Value>) -> Option<String> {
    if let Some(linkedin) = row.get("linkedin_url").and_then(Value::as_str) {
        let slug = normalize_linkedin(linkedin);
        if !slug.is_empty() {
            return Some(slug);
        }
    }
    if let Some(email) = row.get("email").and_then(Value::as_str) {
        let email = email.trim();
        if !email.is_empty() {
            return Some(email.to_lowercase());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn derived_lead_id_prefers_linkedin_slug() {
        let row = json!({
            "email": "Jane@Acme.com",
            "linkedin_url": "https://www.LinkedIn.com/in/Jane-Doe/?utm_source=x#top",
        })
        .as_object()
        .unwrap()
        .clone();
        assert_eq!(
            derive_lead_id(&row).as_deref(),
            Some("linkedin.com/in/jane-doe")
        );
    }

    #[test]
    fn derived_lead_id_falls_back_to_email() {
        let row = json!({"email": "  Jane@Acme.com "})
            .as_object()
            .unwrap()
            .clone();
        assert_eq!(derive_lead_id(&row).as_deref(), Some("jane@acme.com"));
        let row = json!({"name": "no identifiers"})
            .as_object()
            .unwrap()
            .clone();
        assert_eq!(derive_lead_id(&row), None);
    }

    #[test]
    fn normalize_linkedin_edge_cases() {
        assert_eq!(normalize_linkedin("  HTTP://WWW.X.com/a//  "), "x.com/a");
        assert_eq!(normalize_linkedin("https://x.com"), "x.com");
        assert_eq!(normalize_linkedin("https://www."), "");
        assert_eq!(normalize_linkedin("https://x.com/p?q#f"), "x.com/p");
    }

    #[test]
    fn filters_follow_python_validation() {
        let body = json!({"filter": [{"column": "name", "op": "eq", "value": "x"}]})
            .as_object()
            .unwrap()
            .clone();
        let filters = parse_filters(&body).unwrap();
        assert_eq!(filters.len(), 1);
        assert_eq!(filters[0].column, json!("name"));

        let body = json!({"filter": {}}).as_object().unwrap().clone();
        assert!(parse_filters(&body).unwrap().is_empty());

        let body = json!({"filter": [1]}).as_object().unwrap().clone();
        assert_eq!(
            parse_filters(&body).unwrap_err(),
            "each filter must be an object"
        );

        let body = json!({"filter": [{"column": "name", "op": 5}]})
            .as_object()
            .unwrap()
            .clone();
        assert_eq!(
            parse_filters(&body).unwrap_err(),
            "unsupported filter op: 5"
        );
    }

    #[test]
    fn limits_clamp_like_upstream() {
        let body = json!({"limit": 0, "offset": -3})
            .as_object()
            .unwrap()
            .clone();
        assert_eq!(limit_offset(&body), Some((1, 0)));
        let body = json!({"limit": 9000, "offset": 2})
            .as_object()
            .unwrap()
            .clone();
        assert_eq!(limit_offset(&body), Some((500, 2)));
        let body = json!({}).as_object().unwrap().clone();
        assert_eq!(limit_offset(&body), Some((100, 0)));
        let body = json!({"limit": null}).as_object().unwrap().clone();
        assert_eq!(limit_offset(&body), None);
        let body = json!({"offset": "nope"}).as_object().unwrap().clone();
        assert_eq!(limit_offset(&body), None);
    }

    #[test]
    fn count_total_extraction() {
        let count = json!({"rows": [{"total": 7}]});
        assert_eq!(count_total(&count, 3), 7);
        let count = json!({"rows": []});
        assert_eq!(count_total(&count, 3), 0);
        let count = json!({"rows": [{}]});
        assert_eq!(count_total(&count, 3), 0);
        let count = json!({"rows": [{"total": "nope"}]});
        assert_eq!(count_total(&count, 3), 3);
        let count = json!({});
        assert_eq!(count_total(&count, 3), 0);
    }
}
