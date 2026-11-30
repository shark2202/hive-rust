//! CSV tools (read / write / append / info).
//!
//! Trace: TOOL-06. Upstream:
//! `tools/src/aden_tools/tools/csv_tool/csv_tool.py`. The DuckDB-backed
//! `csv_sql` action is excluded from the contract (no native DuckDB
//! dependency, ADR-019) and therefore not ported.
//!
//! Parity: `csv.DictReader`/`DictWriter` semantics (header row, `None` for
//! missing cells, `""` for missing columns on write, non-empty-row counting),
//! path policy from [`crate::security::resolve_safe_path`], and the upstream
//! error dictionaries.

use std::collections::BTreeMap;
use std::path::Path;

use csv::{ReaderBuilder, WriterBuilder};
use serde_json::{Map, Value, json};

use crate::catalog::{
    ParamDef, RegisteredTool, ToolContext, ToolDef, error_object, optional_i64, required_str,
};
use crate::security::resolve_safe_path;
use crate::tools::ToolFuture;

/// Upstream module name.
pub const MODULE: &str = "csv_tool";

fn read_definition() -> ToolDef {
    ToolDef::new(
        MODULE,
        "csv_read",
        "Read a CSV file and return its contents.",
        vec![
            ParamDef::required("path", "string"),
            ParamDef::optional("limit", "integer", Value::Null),
            ParamDef::optional("offset", "integer", json!(0)),
        ],
    )
}

fn write_definition() -> ToolDef {
    ToolDef::new(
        MODULE,
        "csv_write",
        "Write data to a new CSV file.",
        vec![
            ParamDef::required("path", "string"),
            ParamDef::required("columns", "array"),
            ParamDef::required("rows", "array"),
        ],
    )
}

fn append_definition() -> ToolDef {
    ToolDef::new(
        MODULE,
        "csv_append",
        "Append rows to an existing CSV file.",
        vec![
            ParamDef::required("path", "string"),
            ParamDef::required("rows", "array"),
        ],
    )
}

fn info_definition() -> ToolDef {
    ToolDef::new(
        MODULE,
        "csv_info",
        "Get metadata about a CSV file without reading all data.",
        vec![ParamDef::required("path", "string")],
    )
}

fn handler_read(args: Map<String, Value>, _ctx: &ToolContext) -> ToolFuture {
    Box::pin(async move { read(&args) })
}

fn handler_write(args: Map<String, Value>, _ctx: &ToolContext) -> ToolFuture {
    Box::pin(async move { write(&args) })
}

fn handler_append(args: Map<String, Value>, _ctx: &ToolContext) -> ToolFuture {
    Box::pin(async move { append(&args) })
}

fn handler_info(args: Map<String, Value>, _ctx: &ToolContext) -> ToolFuture {
    Box::pin(async move { info(&args) })
}

fn utf8_text(path: &Path) -> Result<String, Value> {
    std::fs::read_to_string(path).map_err(|error| {
        if error.kind() == std::io::ErrorKind::InvalidData {
            error_object("File encoding error: unable to decode as UTF-8")
        } else {
            error_object(format!("Failed to read CSV: {error}"))
        }
    })
}

fn ensure_csv(path: &str) -> Result<(), Value> {
    if path.to_lowercase().ends_with(".csv") {
        Ok(())
    } else {
        Err(error_object("File must have .csv extension"))
    }
}

/// Python `str(value)` for a CSV cell.
fn cell(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::String(text) => text.clone(),
        Value::Bool(flag) => {
            if *flag {
                "True".to_string()
            } else {
                "False".to_string()
            }
        }
        Value::Number(number) => number.to_string(),
        other => other.to_string(),
    }
}

/// Count rows that contain at least one non-empty cell (upstream's `any(row)`),
/// then subtract the header row.
fn non_empty_rows_minus_header(text: &str) -> Result<usize, csv::Error> {
    let mut reader = ReaderBuilder::new()
        .has_headers(false)
        .flexible(true)
        .from_reader(text.as_bytes());
    let mut count = 0usize;
    for record in reader.records() {
        let record = record?;
        if record.iter().any(|field| !field.is_empty()) {
            count += 1;
        }
    }
    Ok(count.saturating_sub(1))
}

/// `csv_read` implementation (public for the parity tests).
pub fn read(args: &Map<String, Value>) -> Value {
    let Ok(path) = required_str(args, "path") else {
        return error_object("path is required");
    };
    let offset = optional_i64(args, "offset", 0);
    let limit = args.get("limit").and_then(Value::as_i64);
    if offset < 0 || limit.is_some_and(|value| value < 0) {
        return error_object("offset and limit must be non-negative");
    }
    let secure_path = match resolve_safe_path(&path) {
        Ok(resolved) => resolved,
        Err(message) => return error_object(message),
    };
    if !secure_path.exists() {
        return error_object(format!("File not found: {path}"));
    }
    if let Err(value) = ensure_csv(&path) {
        return value;
    }
    let text = match utf8_text(&secure_path) {
        Ok(text) => text,
        Err(value) => return value,
    };

    let mut reader = ReaderBuilder::new()
        .has_headers(true)
        .flexible(true)
        .from_reader(text.as_bytes());
    let headers = match reader.headers() {
        Ok(headers) if !headers.is_empty() => headers.clone(),
        _ => return error_object("CSV file is empty or has no headers"),
    };

    let mut rows = Vec::new();
    let mut index: i64 = 0;
    for record in reader.records() {
        let record = match record {
            Ok(record) => record,
            Err(error) => return error_object(format!("CSV parsing error: {error}")),
        };
        if index < offset {
            index += 1;
            continue;
        }
        if limit.is_some_and(|value| (rows.len() as i64) >= value) {
            break;
        }
        let mut row = Map::new();
        for (position, header) in headers.iter().enumerate() {
            let value = record
                .get(position)
                .map_or(Value::Null, |field| json!(field));
            row.insert(header.to_string(), value);
        }
        rows.push(Value::Object(row));
        index += 1;
    }

    let total_rows = match non_empty_rows_minus_header(&text) {
        Ok(count) => count,
        Err(error) => return error_object(format!("CSV parsing error: {error}")),
    };

    json!({
        "success": true,
        "path": path,
        "columns": headers.iter().map(|header| header.to_string()).collect::<Vec<_>>(),
        "column_count": headers.len(),
        "rows": rows,
        "row_count": rows.len(),
        "total_rows": total_rows,
        "offset": offset,
        "limit": limit.map_or(Value::Null, |value| json!(value)),
    })
}

fn string_list(value: Option<&Value>) -> Option<Vec<String>> {
    value.and_then(Value::as_array).map(|items| {
        items
            .iter()
            .map(|item| item.as_str().unwrap_or_default().to_string())
            .collect()
    })
}

fn row_objects(value: Option<&Value>) -> Option<Vec<BTreeMap<String, Value>>> {
    value.and_then(Value::as_array).map(|items| {
        items
            .iter()
            .map(|item| match item.as_object() {
                Some(object) => object.iter().map(|(k, v)| (k.clone(), v.clone())).collect(),
                None => BTreeMap::new(),
            })
            .collect()
    })
}

fn write_rows(
    path: &Path,
    columns: &[String],
    rows: &[BTreeMap<String, Value>],
    append: bool,
) -> Result<(), Value> {
    let file = if append {
        std::fs::OpenOptions::new()
            .append(true)
            .create(true)
            .open(path)
    } else {
        std::fs::File::create(path)
    }
    .map_err(|error| error_object(format!("Failed to write CSV: {error}")))?;
    // Parity: Python `csv.writer` defaults to CRLF line terminators.
    let mut writer = WriterBuilder::new()
        .terminator(csv::Terminator::CRLF)
        .from_writer(file);
    if !append {
        writer
            .write_record(columns)
            .map_err(|error| error_object(format!("Failed to write CSV: {error}")))?;
    }
    for row in rows {
        let record: Vec<String> = columns
            .iter()
            .map(|column| row.get(column).map_or_else(String::new, cell))
            .collect();
        writer
            .write_record(&record)
            .map_err(|error| error_object(format!("Failed to write CSV: {error}")))?;
    }
    writer
        .flush()
        .map_err(|error| error_object(format!("Failed to write CSV: {error}")))?;
    Ok(())
}

/// `csv_write` implementation (public for the parity tests).
pub fn write(args: &Map<String, Value>) -> Value {
    let Ok(path) = required_str(args, "path") else {
        return error_object("path is required");
    };
    let secure_path = match resolve_safe_path(&path) {
        Ok(resolved) => resolved,
        Err(message) => return error_object(message),
    };
    if let Err(value) = ensure_csv(&path) {
        return value;
    }
    let Some(columns) = string_list(args.get("columns")) else {
        return error_object("columns cannot be empty");
    };
    if columns.is_empty() {
        return error_object("columns cannot be empty");
    }
    let Some(rows) = row_objects(args.get("rows")) else {
        return error_object("rows is required");
    };
    if let Some(parent) = secure_path.parent()
        && let Err(error) = std::fs::create_dir_all(parent)
    {
        return error_object(format!("Failed to write CSV: {error}"));
    }
    if let Err(value) = write_rows(&secure_path, &columns, &rows, false) {
        return value;
    }
    json!({
        "success": true,
        "path": path,
        "columns": columns,
        "column_count": columns.len(),
        "rows_written": rows.len(),
    })
}

/// `csv_append` implementation (public for the parity tests).
pub fn append(args: &Map<String, Value>) -> Value {
    let Ok(path) = required_str(args, "path") else {
        return error_object("path is required");
    };
    let secure_path = match resolve_safe_path(&path) {
        Ok(resolved) => resolved,
        Err(message) => return error_object(message),
    };
    if !secure_path.exists() {
        return error_object(format!(
            "File not found: {path}. Use csv_write to create a new file."
        ));
    }
    if let Err(value) = ensure_csv(&path) {
        return value;
    }
    let Some(rows) = row_objects(args.get("rows")) else {
        return error_object("rows cannot be empty");
    };
    if rows.is_empty() {
        return error_object("rows cannot be empty");
    }
    let text = match utf8_text(&secure_path) {
        Ok(text) => text,
        Err(value) => return value,
    };
    let mut reader = ReaderBuilder::new()
        .has_headers(true)
        .flexible(true)
        .from_reader(text.as_bytes());
    let headers = match reader.headers() {
        Ok(headers) if !headers.is_empty() => headers
            .iter()
            .map(|header| header.to_string())
            .collect::<Vec<_>>(),
        _ => return error_object("CSV file is empty or has no headers"),
    };
    if let Err(value) = write_rows(&secure_path, &headers, &rows, true) {
        return value;
    }
    let total_rows = match non_empty_rows_minus_header(&text) {
        Ok(count) => count + rows.len(),
        Err(error) => return error_object(format!("CSV parsing error: {error}")),
    };
    json!({
        "success": true,
        "path": path,
        "rows_appended": rows.len(),
        "total_rows": total_rows,
    })
}

/// `csv_info` implementation (public for the parity tests).
pub fn info(args: &Map<String, Value>) -> Value {
    let Ok(path) = required_str(args, "path") else {
        return error_object("path is required");
    };
    let secure_path = match resolve_safe_path(&path) {
        Ok(resolved) => resolved,
        Err(message) => return error_object(message),
    };
    if !secure_path.exists() {
        return error_object(format!("File not found: {path}"));
    }
    if let Err(value) = ensure_csv(&path) {
        return value;
    }
    let file_size = match std::fs::metadata(&secure_path) {
        Ok(metadata) => metadata.len(),
        Err(error) => return error_object(format!("Failed to get CSV info: {error}")),
    };
    let text = match utf8_text(&secure_path) {
        Ok(text) => text,
        Err(value) => return value,
    };
    let mut reader = ReaderBuilder::new()
        .has_headers(true)
        .flexible(true)
        .from_reader(text.as_bytes());
    let headers = match reader.headers() {
        Ok(headers) if !headers.is_empty() => headers
            .iter()
            .map(|header| header.to_string())
            .collect::<Vec<_>>(),
        _ => return error_object("CSV file is empty or has no headers"),
    };
    let total_rows = reader.records().filter(|record| record.is_ok()).count();
    json!({
        "success": true,
        "path": path,
        "columns": headers,
        "column_count": headers.len(),
        "total_rows": total_rows,
        "file_size_bytes": file_size,
    })
}

/// Every tool in this module.
pub fn tools() -> Vec<RegisteredTool> {
    vec![
        RegisteredTool::new(read_definition(), handler_read),
        RegisteredTool::new(write_definition(), handler_write),
        RegisteredTool::new(append_definition(), handler_append),
        RegisteredTool::new(info_definition(), handler_info),
    ]
}
