//! Safe SQL construction for the global-DB grid endpoints.
//!
//! Trace: DATA-04. Parity: `framework/global_db/grid_query.py`; reference
//! `go_hive/go-hive/internal/globaldb/grid_query.go`.
//!
//! The cloud API accepts raw SQL text with no bound-parameter channel, so every
//! identifier and literal interpolated into a generated statement is validated
//! or escaped here. This module is the single trust boundary; a regression is a
//! security hole, not a cosmetic bug.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use thiserror::Error;

use crate::jsonfmt::python_float_repr;

/// A filter/search/identifier failed validation. Surfaced as HTTP 400.
#[derive(Clone, Debug, Error, PartialEq, Eq)]
#[error("{0}")]
pub struct SqlBuildError(String);

impl SqlBuildError {
    fn new(message: impl Into<String>) -> Self {
        Self(message.into())
    }
}

/// One structured filter (`{column, op, value}` upstream dict).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Default)]
pub struct Filter {
    /// Column identifier (any JSON value; non-strings are rejected).
    pub column: Value,
    /// Comparison operator; defaults to `"eq"`.
    #[serde(default)]
    pub op: Option<String>,
    /// Comparison value.
    #[serde(default)]
    pub value: Option<Value>,
}

impl Filter {
    /// Build a filter from a column name, operator and value.
    pub fn new(column: impl Into<String>, op: Option<&str>, value: Option<Value>) -> Self {
        Self {
            column: Value::String(column.into()),
            op: op.map(str::to_string),
            value,
        }
    }
}

/// Options for [`build_select`].
#[derive(Clone, Debug, Default)]
pub struct SelectOptions<'a> {
    /// AND-joined filters.
    pub filters: Option<&'a [Filter]>,
    /// Free-text search across every column.
    pub search: Option<&'a Value>,
    /// Order column (allow-listed).
    pub order_by: Option<&'a str>,
    /// `"asc"`/`"desc"` (anything else clamps to `ASC`).
    pub order_dir: &'a str,
    /// Page size.
    pub limit: i64,
    /// Page offset.
    pub offset: i64,
}

/// Validate and double-quote a column/table identifier.
pub fn quote_ident(
    name: &str,
    allowed: Option<&BTreeSet<String>>,
) -> Result<String, SqlBuildError> {
    if !is_identifier(name) {
        return Err(SqlBuildError::new(format!(
            "invalid identifier: {}",
            python_repr(name)
        )));
    }
    if let Some(allowed) = allowed
        && !allowed.contains(name)
    {
        return Err(SqlBuildError::new(format!("unknown column: {name}")));
    }
    Ok(format!("\"{name}\""))
}

fn is_identifier(name: &str) -> bool {
    let mut bytes = name.bytes();
    let Some(first) = bytes.next() else {
        return false;
    };
    if !(first.is_ascii_alphabetic() || first == b'_') {
        return false;
    }
    bytes.all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
}

/// Render a JSON scalar as a Postgres literal. Rejects non-finite floats.
pub fn sql_literal(value: &Value) -> Result<String, SqlBuildError> {
    match value {
        Value::Null => Ok("NULL".to_string()),
        Value::Bool(true) => Ok("TRUE".to_string()),
        Value::Bool(false) => Ok("FALSE".to_string()),
        Value::Number(number) => {
            if let Some(int) = number.as_i64() {
                return Ok(int.to_string());
            }
            if let Some(uint) = number.as_u64() {
                return Ok(uint.to_string());
            }
            let float = number
                .as_f64()
                .ok_or_else(|| SqlBuildError::new("non-finite numeric literal"))?;
            sql_literal_float(float)
        }
        Value::String(text) => Ok(quote_text(text)),
        other => Ok(quote_text(&python_str(other))),
    }
}

/// Render a float as a Postgres literal (Python `repr`).
pub fn sql_literal_float(value: f64) -> Result<String, SqlBuildError> {
    if !value.is_finite() {
        return Err(SqlBuildError::new("non-finite numeric literal"));
    }
    Ok(python_float_repr(value))
}

fn quote_text(text: &str) -> String {
    let text = text.replace('\0', "");
    format!("'{}'", text.replace('\'', "''"))
}

fn like_escape(value: &Value) -> String {
    python_str(value)
        .replace('\0', "")
        .replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_")
}

fn as_text(ident: &str) -> String {
    format!("CAST({ident} AS TEXT)")
}

/// `AND`-joined boolean expression for a list of filters (no `WHERE` prefix).
pub fn build_filter_clause(
    filters: Option<&[Filter]>,
    allowed: &BTreeSet<String>,
) -> Result<String, SqlBuildError> {
    let Some(filters) = filters else {
        return Ok(String::new());
    };
    if filters.is_empty() {
        return Ok(String::new());
    }
    let mut parts = Vec::with_capacity(filters.len());
    for filter in filters {
        let part = condition(filter, allowed)?;
        if !part.is_empty() {
            parts.push(part);
        }
    }
    Ok(parts.join(" AND "))
}

fn condition(filter: &Filter, allowed: &BTreeSet<String>) -> Result<String, SqlBuildError> {
    let column = filter.column.as_str().ok_or_else(|| {
        SqlBuildError::new(format!(
            "invalid identifier: {}",
            python_str(&filter.column)
        ))
    })?;
    let ident = quote_ident(column, Some(allowed))?;
    let op = filter.op.as_deref().unwrap_or("eq");
    match op {
        "is_empty" => Ok(format!("({ident} IS NULL OR {} = '')", as_text(&ident))),
        "is_not_empty" => Ok(format!(
            "({ident} IS NOT NULL AND {} <> '')",
            as_text(&ident)
        )),
        "eq" | "ne" | "gt" | "gte" | "lt" | "lte" => {
            let operator = match op {
                "eq" => "=",
                "ne" => "<>",
                "gt" => ">",
                "gte" => ">=",
                "lt" => "<",
                _ => "<=",
            };
            let literal = sql_literal(filter.value.as_ref().unwrap_or(&Value::Null))?;
            Ok(format!("{ident} {operator} {literal}"))
        }
        "contains" | "starts_with" | "ends_with" => {
            let (prefix, suffix) = match op {
                "contains" => ("%", "%"),
                "starts_with" => ("", "%"),
                _ => ("%", ""),
            };
            let pattern = format!(
                "{prefix}{}{suffix}",
                like_escape(filter.value.as_ref().unwrap_or(&Value::Null))
            );
            let literal = sql_literal(&Value::String(pattern))?;
            Ok(format!("{} ILIKE {literal} ESCAPE '\\'", as_text(&ident)))
        }
        other => Err(SqlBuildError::new(format!(
            "unsupported filter op: {}",
            python_repr(other)
        ))),
    }
}

/// `OR`-joined `CAST(col AS TEXT) ILIKE '%term%'` across every column.
pub fn build_search_clause(
    search: Option<&Value>,
    allowed: &BTreeSet<String>,
) -> Result<String, SqlBuildError> {
    let Some(search) = search else {
        return Ok(String::new());
    };
    let text = python_str(search);
    if text.trim().is_empty() {
        return Ok(String::new());
    }
    let pattern = format!("%{}%", like_escape(search));
    let literal = sql_literal(&Value::String(pattern))?;
    if allowed.is_empty() {
        return Ok(String::new());
    }
    let mut ors = Vec::with_capacity(allowed.len());
    for column in allowed {
        let ident = quote_ident(column, None)?;
        ors.push(format!("{} ILIKE {literal} ESCAPE '\\'", as_text(&ident)));
    }
    Ok(format!("({})", ors.join(" OR ")))
}

fn combine_where(clauses: &[String]) -> String {
    let active: Vec<&String> = clauses.iter().filter(|clause| !clause.is_empty()).collect();
    if active.is_empty() {
        String::new()
    } else {
        format!(
            " WHERE {}",
            active
                .into_iter()
                .map(String::as_str)
                .collect::<Vec<_>>()
                .join(" AND ")
        )
    }
}

/// `SELECT * FROM table [WHERE …] [ORDER BY …] LIMIT n OFFSET m`.
pub fn build_select(
    table: &str,
    allowed: &BTreeSet<String>,
    options: &SelectOptions<'_>,
) -> Result<String, SqlBuildError> {
    let table = quote_ident(table, None)?;
    let filters = build_filter_clause(options.filters, allowed)?;
    let search = build_search_clause(options.search, allowed)?;
    let mut sql = format!("SELECT * FROM {table}{}", combine_where(&[filters, search]));
    if let Some(order_by) = options.order_by.filter(|value| !value.is_empty()) {
        let direction = if options.order_dir.eq_ignore_ascii_case("desc") {
            "DESC"
        } else {
            "ASC"
        };
        let column = quote_ident(order_by, Some(allowed))?;
        sql.push_str(&format!(" ORDER BY {column} {direction}"));
    }
    sql.push_str(&format!(
        " LIMIT {} OFFSET {}",
        options.limit, options.offset
    ));
    Ok(sql)
}

/// `SELECT count(*) AS total FROM table [WHERE …]`.
pub fn build_count(
    table: &str,
    allowed: &BTreeSet<String>,
    filters: Option<&[Filter]>,
    search: Option<&Value>,
) -> Result<String, SqlBuildError> {
    let table = quote_ident(table, None)?;
    let filters = build_filter_clause(filters, allowed)?;
    let search = build_search_clause(search, allowed)?;
    Ok(format!(
        "SELECT count(*) AS total FROM {table}{}",
        combine_where(&[filters, search])
    ))
}

/// One row per distinct `group_by` value with its count under the active
/// filters/search.
#[allow(clippy::too_many_arguments)]
pub fn build_group_counts(
    table: &str,
    allowed: &BTreeSet<String>,
    group_by: &str,
    filters: Option<&[Filter]>,
    search: Option<&Value>,
    limit: Option<i64>,
) -> Result<String, SqlBuildError> {
    let table = quote_ident(table, None)?;
    let column = quote_ident(group_by, Some(allowed))?;
    let filters = build_filter_clause(filters, allowed)?;
    let search = build_search_clause(search, allowed)?;
    let mut sql = format!(
        "SELECT {column} AS value, count(*) AS count FROM {table}{} GROUP BY {column} ORDER BY count(*) DESC, {column} ASC",
        combine_where(&[filters, search])
    );
    if let Some(limit) = limit {
        sql.push_str(&format!(" LIMIT {limit}"));
    }
    Ok(sql)
}

/// `DELETE FROM table WHERE pk = …`.
pub fn build_delete(
    table: &str,
    pk: &serde_json::Map<String, Value>,
    pk_cols: &[String],
) -> Result<String, SqlBuildError> {
    if pk_cols.is_empty() {
        return Err(SqlBuildError::new("table has no primary key"));
    }
    let table = quote_ident(table, None)?;
    let mut conditions = Vec::with_capacity(pk_cols.len());
    for column in pk_cols {
        let ident = quote_ident(column, None)?;
        let value = pk.get(column).ok_or_else(|| {
            SqlBuildError::new(format!("missing primary key value for '{column}'"))
        })?;
        conditions.push(format!("{ident} = {}", sql_literal(value)?));
    }
    Ok(format!(
        "DELETE FROM {table} WHERE {}",
        conditions.join(" AND ")
    ))
}

fn python_str(value: &Value) -> String {
    match value {
        Value::Null => "None".to_string(),
        Value::Bool(true) => "True".to_string(),
        Value::Bool(false) => "False".to_string(),
        Value::String(text) => text.clone(),
        Value::Number(number) => {
            if let Some(int) = number.as_i64() {
                int.to_string()
            } else if let Some(uint) = number.as_u64() {
                uint.to_string()
            } else {
                number.as_f64().map(python_float_repr).unwrap_or_default()
            }
        }
        other => serde_json::to_string(other).unwrap_or_default(),
    }
}

fn python_repr(text: &str) -> String {
    if !text.contains('\'') {
        format!("'{text}'")
    } else if !text.contains('"') {
        format!("\"{text}\"")
    } else {
        format!("'{}'", text.replace('\'', "\\'"))
    }
}

#[cfg(test)]
mod tests {
    // Parity: framework/global_db/tests/test_grid_query.py
    use super::*;
    use serde_json::json;

    fn columns() -> BTreeSet<String> {
        ["name", "status", "amount", "email"]
            .into_iter()
            .map(str::to_string)
            .collect()
    }

    #[test]
    fn quote_ident_allows_known_column() {
        assert_eq!(
            quote_ident("status", Some(&columns())).unwrap(),
            "\"status\""
        );
    }

    #[test]
    fn quote_ident_rejects_malicious() {
        for bad in [
            "status; DROP TABLE leads",
            "name\"",
            "amount OR 1=1",
            "",
            "1col",
            "col-name",
        ] {
            assert!(quote_ident(bad, None).is_err(), "expected {bad:?} rejected");
        }
    }

    #[test]
    fn quote_ident_rejects_unknown_column() {
        assert!(quote_ident("secret_col", Some(&columns())).is_err());
    }

    #[test]
    fn sql_literal_escapes_quote_breakout() {
        assert_eq!(
            sql_literal(&json!("a' OR '1'='1")).unwrap(),
            "'a'' OR ''1''=''1'"
        );
    }

    #[test]
    fn sql_literal_types() {
        assert_eq!(sql_literal(&Value::Null).unwrap(), "NULL");
        assert_eq!(sql_literal(&json!(true)).unwrap(), "TRUE");
        assert_eq!(sql_literal(&json!(false)).unwrap(), "FALSE");
        assert_eq!(sql_literal(&json!(42)).unwrap(), "42");
        assert_eq!(sql_literal(&json!(3.5)).unwrap(), "3.5");
    }

    #[test]
    fn sql_literal_rejects_non_finite() {
        assert!(sql_literal_float(f64::INFINITY).is_err());
        assert!(sql_literal_float(f64::NAN).is_err());
    }

    #[test]
    fn comparison_filter() {
        let clause = build_filter_clause(
            Some(&[Filter::new("amount", Some("gte"), Some(json!(100)))]),
            &columns(),
        )
        .unwrap();
        assert_eq!(clause, "\"amount\" >= 100");
    }

    #[test]
    fn contains_filter_escapes_like_metachars() {
        let clause = build_filter_clause(
            Some(&[Filter::new(
                "name",
                Some("contains"),
                Some(json!("50%_off")),
            )]),
            &columns(),
        )
        .unwrap();
        assert_eq!(
            clause,
            "CAST(\"name\" AS TEXT) ILIKE '%50\\%\\_off%' ESCAPE '\\'"
        );
    }

    #[test]
    fn is_empty_filter() {
        let clause = build_filter_clause(
            Some(&[Filter::new("email", Some("is_empty"), None)]),
            &columns(),
        )
        .unwrap();
        assert_eq!(
            clause,
            "(\"email\" IS NULL OR CAST(\"email\" AS TEXT) = '')"
        );
    }

    #[test]
    fn unknown_op_and_column_are_rejected() {
        assert!(
            build_filter_clause(
                Some(&[Filter::new("name", Some("haxx"), Some(json!(1)))]),
                &columns()
            )
            .is_err()
        );
        assert!(
            build_filter_clause(
                Some(&[Filter::new("evil", Some("eq"), Some(json!(1)))]),
                &columns()
            )
            .is_err()
        );
    }

    #[test]
    fn multiple_filters_are_anded() {
        let clause = build_filter_clause(
            Some(&[
                Filter::new("status", Some("eq"), Some(json!("won"))),
                Filter::new("amount", Some("gt"), Some(json!(0))),
            ]),
            &columns(),
        )
        .unwrap();
        assert_eq!(clause, "\"status\" = 'won' AND \"amount\" > 0");
    }

    #[test]
    fn search_spans_all_columns() {
        let clause = build_search_clause(Some(&json!("acme")), &columns()).unwrap();
        for column in columns() {
            assert!(
                clause.contains(&format!("CAST(\"{column}\" AS TEXT) ILIKE")),
                "missing {column}: {clause}"
            );
        }
        assert!(clause.starts_with('(') && clause.ends_with(')'));
        assert!(clause.contains(" OR "));
    }

    #[test]
    fn blank_search_is_empty() {
        assert_eq!(
            build_search_clause(Some(&json!("   ")), &columns()).unwrap(),
            ""
        );
        assert_eq!(build_search_clause(None, &columns()).unwrap(), "");
    }

    #[test]
    fn build_select_full() {
        let filters = [Filter::new("status", Some("eq"), Some(json!("new")))];
        let sql = build_select(
            "leads",
            &columns(),
            &SelectOptions {
                filters: Some(&filters),
                search: None,
                order_by: Some("amount"),
                order_dir: "desc",
                limit: 50,
                offset: 100,
            },
        )
        .unwrap();
        assert_eq!(
            sql,
            "SELECT * FROM \"leads\" WHERE \"status\" = 'new' ORDER BY \"amount\" DESC LIMIT 50 OFFSET 100"
        );
    }

    #[test]
    fn build_select_no_filters() {
        let sql = build_select(
            "leads",
            &columns(),
            &SelectOptions {
                limit: 10,
                offset: 0,
                ..SelectOptions::default()
            },
        )
        .unwrap();
        assert_eq!(sql, "SELECT * FROM \"leads\" LIMIT 10 OFFSET 0");
    }

    #[test]
    fn build_select_clamps_order_dir() {
        let sql = build_select(
            "leads",
            &columns(),
            &SelectOptions {
                order_by: Some("name"),
                order_dir: "; DROP",
                limit: 100,
                offset: 0,
                ..SelectOptions::default()
            },
        )
        .unwrap();
        assert!(sql.ends_with("ORDER BY \"name\" ASC LIMIT 100 OFFSET 0"));
    }

    #[test]
    fn build_count_with_search() {
        let sql = build_count("leads", &columns(), None, Some(&json!("x"))).unwrap();
        assert!(sql.starts_with("SELECT count(*) AS total FROM \"leads\" WHERE ("));
    }

    #[test]
    fn build_group_counts_basic() {
        let sql = build_group_counts("leads", &columns(), "status", None, None, None).unwrap();
        assert_eq!(
            sql,
            "SELECT \"status\" AS value, count(*) AS count FROM \"leads\" GROUP BY \"status\" ORDER BY count(*) DESC, \"status\" ASC"
        );
    }

    #[test]
    fn build_group_counts_with_filters_and_limit() {
        let filters = [Filter::new("email", Some("contains"), Some(json!("rick")))];
        let sql = build_group_counts(
            "leads",
            &columns(),
            "status",
            Some(&filters),
            None,
            Some(200),
        )
        .unwrap();
        assert!(
            sql.starts_with("SELECT \"status\" AS value, count(*) AS count FROM \"leads\" WHERE ")
        );
        assert!(sql.contains("CAST(\"email\" AS TEXT) ILIKE"));
        assert!(
            sql.ends_with("GROUP BY \"status\" ORDER BY count(*) DESC, \"status\" ASC LIMIT 200")
        );
    }

    #[test]
    fn build_group_counts_rejects_unknown_column() {
        assert!(
            build_group_counts(
                "leads",
                &columns(),
                "status; DROP TABLE leads",
                None,
                None,
                None
            )
            .is_err()
        );
    }

    #[test]
    fn build_delete_single_and_composite() {
        let mut pk = serde_json::Map::new();
        pk.insert("lead_id".to_string(), json!("abc'123"));
        assert_eq!(
            build_delete("leads", &pk, &["lead_id".to_string()]).unwrap(),
            "DELETE FROM \"leads\" WHERE \"lead_id\" = 'abc''123'"
        );

        let mut composite = serde_json::Map::new();
        composite.insert("a".to_string(), json!(1));
        composite.insert("b".to_string(), json!(2));
        assert_eq!(
            build_delete("m2m", &composite, &["a".to_string(), "b".to_string()]).unwrap(),
            "DELETE FROM \"m2m\" WHERE \"a\" = 1 AND \"b\" = 2"
        );
    }

    #[test]
    fn build_delete_requires_primary_key() {
        assert!(build_delete("leads", &serde_json::Map::new(), &[]).is_err());
        assert!(build_delete("leads", &serde_json::Map::new(), &["missing".to_string()]).is_err());
    }
}
