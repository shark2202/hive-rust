//! `hive-global-db` CLI dispatcher.
//!
//! Trace: DATA-04 (CLI surface finalized under CLI-08). Parity:
//! `framework/global_db/cli.py`; reference `go_hive/go-hive/internal/globaldb`,
//! which keeps the command logic in the package.
//!
//! The dispatcher is transport-independent: it takes a [`Client`] and returns
//! stdout/stderr/exit code, so tests can drive it with a fake transport and the
//! `hive` binary can wire the real one.

use std::collections::BTreeMap;

use serde_json::{Map, Value};

use crate::error::StorageError;
use crate::global_db::client::Client;

/// Bulk import batch size (upstream `_IMPORT_BATCH`).
pub const IMPORT_BATCH: usize = 1000;
/// Export page size (upstream `_EXPORT_PAGE`).
pub const EXPORT_PAGE: usize = 500;

/// Result of one CLI invocation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CliOutcome {
    /// Process exit code.
    pub exit_code: i32,
    /// Captured stdout.
    pub stdout: String,
    /// Captured stderr.
    pub stderr: String,
}

impl CliOutcome {
    fn failure(exit_code: i32, stderr: String) -> Self {
        Self {
            exit_code,
            stdout: String::new(),
            stderr,
        }
    }
}

/// Run `hive-global-db` with arguments excluding the program name.
pub fn run(argv: &[String], client: &Client) -> CliOutcome {
    let Some((command, rest)) = argv.split_first() else {
        return CliOutcome::failure(2, usage_error("the following arguments are required: cmd"));
    };
    match execute(command, rest, client) {
        Ok((stdout, stderr)) => CliOutcome {
            exit_code: 0,
            stdout,
            stderr,
        },
        Err((code, message)) => CliOutcome::failure(code, message),
    }
}

type CommandResult = Result<(String, String), (i32, String)>;

fn execute(command: &str, args: &[String], client: &Client) -> CommandResult {
    match command {
        "tables" => {
            let parsed = parse_args(args, &[])?;
            if !parsed.positional.is_empty() {
                return Err(arg_error(&format!(
                    "unrecognized arguments: {}",
                    parsed.positional.join(" ")
                )));
            }
            let value = run_call(client.list_tables())?;
            Ok((dump(&value), String::new()))
        }
        "query" | "sql" => {
            let parsed = parse_args(args, &["row-cap"])?;
            let Some(sql_text) = parsed.positional.first() else {
                return Err(arg_error("the following arguments are required: sql"));
            };
            if parsed.positional.len() > 1 {
                return Err(arg_error(&format!(
                    "unrecognized arguments: {}",
                    parsed.positional[1..].join(" ")
                )));
            }
            let row_cap = optional_int(&parsed, "row-cap")?;
            let value = if command == "query" {
                run_call(client.query(sql_text, row_cap))?
            } else {
                run_call(client.sql(sql_text, row_cap))?
            };
            Ok((dump(&value), String::new()))
        }
        "upsert" => {
            let parsed = parse_args(args, &["table", "row", "source-colony"])?;
            reject_positional(&parsed)?;
            let table = required(&parsed, "table")?;
            let row_json = required(&parsed, "row")?;
            let row: Value = serde_json::from_str(&row_json)
                .map_err(|error| (1, format!("error: --row is not valid JSON: {error}\n")))?;
            let Value::Object(row) = row else {
                return Err((1, "error: --row must be a JSON object\n".to_string()));
            };
            let value = run_call(client.upsert(
                &table,
                &row,
                parsed.options.get("source-colony").map(String::as_str),
                None,
            ))?;
            Ok((dump(&value), String::new()))
        }
        "import" => {
            let parsed = parse_args(args, &["table", "file", "source-colony"])?;
            reject_positional(&parsed)?;
            let table = required(&parsed, "table")?;
            let file = required(&parsed, "file")?;
            let rows = read_rows(&file).map_err(|error| (1, format!("error: {error}\n")))?;
            let (total, progress) =
                import_rows(client, &table, &rows, parsed.options.get("source-colony"))?;
            Ok((
                dump(&serde_json::json!({"success": true, "count": total})),
                progress,
            ))
        }
        "export" => {
            let parsed = parse_args(args, &["table", "format"])?;
            reject_positional(&parsed)?;
            let table = required(&parsed, "table")?;
            let format = parsed
                .options
                .get("format")
                .map(String::as_str)
                .unwrap_or("csv");
            if format != "csv" && format != "json" {
                return Err(arg_error(&format!(
                    "argument --format: invalid choice: '{format}' (choose from 'csv', 'json')"
                )));
            }
            let (columns, rows) = export_rows(client, &table)?;
            if format == "csv" {
                let mut out = String::new();
                out.push_str(&csv_write_row(&columns));
                for row in &rows {
                    let cells: Vec<String> = columns
                        .iter()
                        .map(|column| csv_cell(row.get(column).unwrap_or(&Value::Null)))
                        .collect();
                    out.push_str(&csv_write_row(&cells));
                }
                Ok((out, String::new()))
            } else {
                let rows: Vec<Value> = rows.into_iter().map(Value::Object).collect();
                Ok((dump(&Value::Array(rows)), String::new()))
            }
        }
        other => Err(arg_error(&format!(
            "argument cmd: invalid choice: '{other}'"
        ))),
    }
}

fn import_rows(
    client: &Client,
    table: &str,
    rows: &[Map<String, Value>],
    source_colony: Option<&String>,
) -> Result<(i64, String), (i32, String)> {
    let mut total: i64 = 0;
    let mut stderr_progress = String::new();
    for chunk in rows.chunks(IMPORT_BATCH) {
        let response =
            run_call(client.import_rows(table, chunk, source_colony.map(String::as_str)))?;
        let count = response
            .get("count")
            .and_then(Value::as_i64)
            .unwrap_or(chunk.len() as i64);
        total += count;
        stderr_progress.push_str(&format!("imported {total}/{}\n", rows.len()));
    }
    Ok((total, stderr_progress))
}

type ExportRows = (Vec<String>, Vec<Map<String, Value>>);
type ExportResult = Result<ExportRows, (i32, String)>;

fn export_rows(client: &Client, table: &str) -> ExportResult {
    let mut offset = 0usize;
    let mut columns: Option<Vec<String>> = None;
    let mut all_rows = Vec::new();
    loop {
        let limit = EXPORT_PAGE.to_string();
        let offset_text = offset.to_string();
        let response = run_call(
            client.list_rows(table, Some(&[("limit", &limit), ("offset", &offset_text)])),
        )?;
        let rows: Vec<Map<String, Value>> = response
            .get("rows")
            .and_then(Value::as_array)
            .map(|rows| {
                rows.iter()
                    .filter_map(|row| row.as_object().cloned())
                    .collect()
            })
            .unwrap_or_default();
        if columns.is_none() {
            columns = Some(
                response
                    .get("columns")
                    .and_then(Value::as_array)
                    .map(|columns| {
                        columns
                            .iter()
                            .filter_map(|column| {
                                column
                                    .get("name")
                                    .and_then(Value::as_str)
                                    .map(str::to_string)
                            })
                            .collect()
                    })
                    .unwrap_or_default(),
            );
        }
        let row_count = rows.len();
        all_rows.extend(rows);
        if row_count < EXPORT_PAGE {
            break;
        }
        offset += EXPORT_PAGE;
    }
    Ok((columns.unwrap_or_default(), all_rows))
}

fn run_call(result: Result<Value, StorageError>) -> Result<Value, (i32, String)> {
    match result {
        Ok(value) => Ok(value),
        Err(StorageError::NotSignedIn(message)) => Err((2, format!("error: {message}\n"))),
        Err(error) => Err((1, format!("error: {error}\n"))),
    }
}

#[derive(Debug, Default)]
struct ParsedArgs {
    positional: Vec<String>,
    options: BTreeMap<String, String>,
}

fn parse_args(args: &[String], allowed: &[&str]) -> Result<ParsedArgs, (i32, String)> {
    let mut parsed = ParsedArgs::default();
    let mut index = 0;
    while index < args.len() {
        let arg = &args[index];
        if let Some(flag) = arg.strip_prefix("--") {
            let (name, inline_value) = match flag.split_once('=') {
                Some((name, value)) => (name, Some(value.to_string())),
                None => (flag, None),
            };
            if !allowed.contains(&name) {
                return Err(arg_error(&format!("unrecognized arguments: {arg}")));
            }
            let value = match inline_value {
                Some(value) => value,
                None => {
                    index += 1;
                    match args.get(index) {
                        Some(value) => value.clone(),
                        None => {
                            return Err(arg_error(&format!(
                                "argument --{name}: expected one argument"
                            )));
                        }
                    }
                }
            };
            parsed.options.insert(name.to_string(), value);
        } else {
            parsed.positional.push(arg.clone());
        }
        index += 1;
    }
    Ok(parsed)
}

fn reject_positional(parsed: &ParsedArgs) -> Result<(), (i32, String)> {
    if parsed.positional.is_empty() {
        Ok(())
    } else {
        Err(arg_error(&format!(
            "unrecognized arguments: {}",
            parsed.positional.join(" ")
        )))
    }
}

fn required(parsed: &ParsedArgs, name: &str) -> Result<String, (i32, String)> {
    parsed
        .options
        .get(name)
        .cloned()
        .ok_or_else(|| arg_error(&format!("the following arguments are required: --{name}")))
}

fn optional_int(parsed: &ParsedArgs, name: &str) -> Result<Option<i64>, (i32, String)> {
    match parsed.options.get(name) {
        None => Ok(None),
        Some(value) => value
            .parse()
            .map(Some)
            .map_err(|_| arg_error(&format!("argument --{name}: invalid int value: '{value}'"))),
    }
}

fn arg_error(message: &str) -> (i32, String) {
    (2, usage_error(message))
}

fn usage_error(message: &str) -> String {
    format!("usage: hive-global-db <command> [options]\nhive-global-db: error: {message}\n")
}

fn dump(value: &Value) -> String {
    let mut text = serde_json::to_string_pretty(value).unwrap_or_else(|_| "null".to_string());
    text.push('\n');
    text
}

/// Read an import file (`.json` array or CSV) into row objects.
pub fn read_rows(path: &str) -> Result<Vec<Map<String, Value>>, String> {
    if path.ends_with(".json") {
        let text = std::fs::read_to_string(path).map_err(|error| error.to_string())?;
        let data: Value = serde_json::from_str(&text).map_err(|error| error.to_string())?;
        let Value::Array(rows) = data else {
            return Err("JSON import file must be an array of row objects".to_string());
        };
        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            match row {
                Value::Object(map) => out.push(map),
                _ => return Err("JSON import file must be an array of row objects".to_string()),
            }
        }
        Ok(out)
    } else {
        let text = std::fs::read_to_string(path).map_err(|error| error.to_string())?;
        Ok(csv_rows(&text))
    }
}

fn csv_rows(text: &str) -> Vec<Map<String, Value>> {
    let records = parse_csv(text);
    let Some((header, rows)) = records.split_first() else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        if row.len() == 1 && row[0].is_empty() {
            continue;
        }
        let mut map = Map::new();
        for (index, column) in header.iter().enumerate() {
            let value = match row.get(index) {
                Some(value) => Value::String(value.clone()),
                None => Value::Null,
            };
            map.insert(column.clone(), value);
        }
        out.push(map);
    }
    out
}

fn parse_csv(text: &str) -> Vec<Vec<String>> {
    let mut records = Vec::new();
    let mut row = Vec::new();
    let mut field = String::new();
    let mut in_quotes = false;
    let mut characters = text.chars().peekable();
    while let Some(character) = characters.next() {
        if in_quotes {
            if character == '"' {
                if characters.peek() == Some(&'"') {
                    field.push('"');
                    characters.next();
                } else {
                    in_quotes = false;
                }
            } else {
                field.push(character);
            }
            continue;
        }
        match character {
            '"' => in_quotes = true,
            ',' => row.push(std::mem::take(&mut field)),
            '\r' => {
                if characters.peek() == Some(&'\n') {
                    characters.next();
                }
                row.push(std::mem::take(&mut field));
                records.push(std::mem::take(&mut row));
            }
            '\n' => {
                row.push(std::mem::take(&mut field));
                records.push(std::mem::take(&mut row));
            }
            _ => field.push(character),
        }
    }
    if !field.is_empty() || !row.is_empty() {
        row.push(field);
        records.push(row);
    }
    records
}

fn csv_write_row(fields: &[String]) -> String {
    let line = fields
        .iter()
        .map(|field| csv_quote(field))
        .collect::<Vec<_>>()
        .join(",");
    format!("{line}\r\n")
}

fn csv_quote(field: &str) -> String {
    if field.contains([',', '"', '\r', '\n']) {
        format!("\"{}\"", field.replace('"', "\"\""))
    } else {
        field.to_string()
    }
}

fn csv_cell(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::String(text) => text.clone(),
        Value::Bool(true) => "True".to_string(),
        Value::Bool(false) => "False".to_string(),
        Value::Number(number) => number.to_string(),
        other => serde_json::to_string(other).unwrap_or_default(),
    }
}

#[cfg(test)]
mod tests {
    // Parity: framework/global_db/cli.py
    use super::*;
    use crate::global_db::client::{HttpResponse, RecordingTransport};
    use serde_json::json;
    use std::sync::Arc;

    fn client(response: Value) -> Client {
        let transport = Arc::new(RecordingTransport::new(HttpResponse {
            status: 200,
            body: serde_json::to_vec(&response).unwrap(),
        }));
        Client::new("https://api.example.com", "jwt", transport)
    }

    fn args(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| value.to_string()).collect()
    }

    #[test]
    fn tables_pretty_prints() {
        let outcome = run(&args(&["tables"]), &client(json!({"tables": []})));
        assert_eq!(outcome.exit_code, 0);
        assert_eq!(outcome.stdout, "{\n  \"tables\": []\n}\n");
        assert!(outcome.stderr.is_empty());
    }

    #[test]
    fn query_passes_sql_and_row_cap() {
        let transport = Arc::new(RecordingTransport::new(HttpResponse {
            status: 200,
            body: b"{\"rows\":[]}".to_vec(),
        }));
        let client = Client::new("https://api.example.com", "jwt", transport.clone());
        let outcome = run(&args(&["query", "SELECT 1", "--row-cap", "5"]), &client);
        assert_eq!(outcome.exit_code, 0);
        let requests = transport.requests();
        let body: Value = serde_json::from_slice(requests[0].body.as_ref().unwrap()).unwrap();
        assert_eq!(body, json!({"sql": "SELECT 1", "row_cap": 5}));
    }

    #[test]
    fn missing_required_argument_exits_two() {
        let outcome = run(&args(&["query"]), &client(json!({})));
        assert_eq!(outcome.exit_code, 2);
        assert!(
            outcome
                .stderr
                .contains("the following arguments are required: sql")
        );
    }

    #[test]
    fn not_signed_in_exits_two() {
        let transport = Arc::new(RecordingTransport::new(HttpResponse {
            status: 401,
            body: b"{}".to_vec(),
        }));
        let client = Client::new("https://api.example.com", "jwt", transport);
        let outcome = run(&args(&["tables"]), &client);
        assert_eq!(outcome.exit_code, 2);
        assert!(outcome.stderr.starts_with("error: Cloud session rejected"));
    }

    #[test]
    fn backend_error_exits_one() {
        let transport = Arc::new(RecordingTransport::new(HttpResponse {
            status: 500,
            body: b"{\"error\":{\"message\":\"boom\"}}".to_vec(),
        }));
        let client = Client::new("https://api.example.com", "jwt", transport);
        let outcome = run(&args(&["tables"]), &client);
        assert_eq!(outcome.exit_code, 1);
        assert_eq!(outcome.stderr, "error: boom\n");
    }

    #[test]
    fn upsert_rejects_bad_row_json() {
        let outcome = run(
            &args(&["upsert", "--table", "leads", "--row", "{broken"]),
            &client(json!({})),
        );
        assert_eq!(outcome.exit_code, 1);
        assert!(outcome.stderr.contains("--row is not valid JSON"));
    }

    #[test]
    fn upsert_sends_table_row_and_source_colony() {
        let transport = Arc::new(RecordingTransport::new(HttpResponse {
            status: 200,
            body: b"{}".to_vec(),
        }));
        let client = Client::new("https://api.example.com", "jwt", transport.clone());
        let outcome = run(
            &args(&[
                "upsert",
                "--table",
                "leads",
                "--row",
                "{\"id\":\"1\"}",
                "--source-colony",
                "c1",
            ]),
            &client,
        );
        assert_eq!(outcome.exit_code, 0);
        let requests = transport.requests();
        let body: Value = serde_json::from_slice(requests[0].body.as_ref().unwrap()).unwrap();
        assert_eq!(
            body,
            json!({"table": "leads", "row": {"id": "1"}, "source_colony": "c1"})
        );
    }

    #[test]
    fn import_json_batches_and_reports_progress() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("rows.json");
        let rows: Vec<Value> = (0..3).map(|index| json!({"id": index})).collect();
        std::fs::write(&file, serde_json::to_vec(&Value::Array(rows)).unwrap()).unwrap();

        let transport = Arc::new(RecordingTransport::new(HttpResponse {
            status: 200,
            body: b"{\"count\":3}".to_vec(),
        }));
        let client = Client::new("https://api.example.com", "jwt", transport);
        let outcome = run(
            &args(&[
                "import",
                "--table",
                "leads",
                "--file",
                file.to_str().unwrap(),
            ]),
            &client,
        );
        assert_eq!(outcome.exit_code, 0);
        assert_eq!(
            outcome.stdout,
            "{\n  \"success\": true,\n  \"count\": 3\n}\n"
        );
    }

    #[test]
    fn import_csv_parses_quoted_fields() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("rows.csv");
        std::fs::write(
            &file,
            "id,name\r\n1,\"Smith, John\"\r\n2,\"say \"\"hi\"\"\"\r\n",
        )
        .unwrap();
        let rows = read_rows(file.to_str().unwrap()).unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].get("name"), Some(&json!("Smith, John")));
        assert_eq!(rows[1].get("name"), Some(&json!("say \"hi\"")));
    }

    #[test]
    fn import_rejects_non_array_json() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("rows.json");
        std::fs::write(&file, "{\"not\":\"an array\"}").unwrap();
        assert!(read_rows(file.to_str().unwrap()).is_err());
    }

    #[test]
    fn export_csv_writes_header_and_crlf() {
        let transport = Arc::new(RecordingTransport::new(HttpResponse {
            status: 200,
            body: serde_json::to_vec(&json!({
                "columns": [{"name": "id"}, {"name": "name"}],
                "rows": [{"id": 1, "name": "a,b"}]
            }))
            .unwrap(),
        }));
        let client = Client::new("https://api.example.com", "jwt", transport);
        let outcome = run(&args(&["export", "--table", "leads"]), &client);
        assert_eq!(outcome.exit_code, 0);
        assert_eq!(outcome.stdout, "id,name\r\n1,\"a,b\"\r\n");
    }

    #[test]
    fn export_json_prints_rows() {
        let transport = Arc::new(RecordingTransport::new(HttpResponse {
            status: 200,
            body: serde_json::to_vec(&json!({
                "columns": [{"name": "id"}],
                "rows": [{"id": 1}]
            }))
            .unwrap(),
        }));
        let client = Client::new("https://api.example.com", "jwt", transport);
        let outcome = run(
            &args(&["export", "--table", "leads", "--format", "json"]),
            &client,
        );
        assert_eq!(outcome.exit_code, 0);
        assert_eq!(outcome.stdout, "[\n  {\n    \"id\": 1\n  }\n]\n");
    }

    #[test]
    fn csv_quoting_roundtrip() {
        assert_eq!(csv_quote("plain"), "plain");
        assert_eq!(csv_quote("a,b"), "\"a,b\"");
        assert_eq!(csv_quote("say \"hi\""), "\"say \"\"hi\"\"\"");
        let parsed = parse_csv(&csv_write_row(&["a,b".to_string(), "c".to_string()]));
        assert_eq!(parsed, vec![vec!["a,b".to_string(), "c".to_string()]]);
    }
}
