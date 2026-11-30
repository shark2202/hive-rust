//! Behaviour parity for the CSV batch (TOOL-06): DictReader/DictWriter
//! semantics, the `~/.hive` path policy and the upstream error dictionaries.

use std::path::Path;

use serde_json::{Map, Value, json};

use hive_integrations::security::home_dir;
use hive_integrations::tools::csv;

fn workspace() -> tempfile::TempDir {
    let hive = home_dir().join(".hive");
    std::fs::create_dir_all(&hive).expect("create ~/.hive");
    tempfile::tempdir_in(&hive).expect("temp dir under ~/.hive")
}

fn args(pairs: &[(&str, Value)]) -> Map<String, Value> {
    pairs
        .iter()
        .map(|(name, value)| ((*name).to_string(), value.clone()))
        .collect()
}

fn path_arg(path: &Path) -> Value {
    json!(path.to_string_lossy())
}

#[test]
fn write_read_info_round_trip() {
    let dir = workspace();
    let file = dir.path().join("data.csv");
    let written = csv::write(&args(&[
        ("path", path_arg(&file)),
        ("columns", json!(["name", "age"])),
        ("rows", json!([{"name": "Ada", "age": 36}, {"name": "Bob"}])),
    ]));
    assert_eq!(
        written,
        json!({
            "success": true,
            "path": file.to_string_lossy(),
            "columns": ["name", "age"],
            "column_count": 2,
            "rows_written": 2,
        })
    );

    // Parity: Python csv.writer uses CRLF line terminators.
    let bytes = std::fs::read(&file).expect("read written csv");
    assert_eq!(bytes, b"name,age\r\nAda,36\r\nBob,\r\n");

    let read = csv::read(&args(&[("path", path_arg(&file))]));
    assert_eq!(
        read,
        json!({
            "success": true,
            "path": file.to_string_lossy(),
            "columns": ["name", "age"],
            "column_count": 2,
            "rows": [
                {"name": "Ada", "age": "36"},
                {"name": "Bob", "age": ""}
            ],
            "row_count": 2,
            "total_rows": 2,
            "offset": 0,
            "limit": null,
        })
    );

    let info = csv::info(&args(&[("path", path_arg(&file))]));
    assert_eq!(info["success"], true);
    assert_eq!(info["column_count"], 2);
    assert_eq!(info["total_rows"], 2);
    assert!(info["file_size_bytes"].as_u64().unwrap_or(0) > 0);
}

#[test]
fn append_and_paging() {
    let dir = workspace();
    let file = dir.path().join("page.csv");
    let _ = csv::write(&args(&[
        ("path", path_arg(&file)),
        ("columns", json!(["name", "age"])),
        (
            "rows",
            json!([{"name": "Ada", "age": 36}, {"name": "Bob", "age": 40}]),
        ),
    ]));

    let appended = csv::append(&args(&[
        ("path", path_arg(&file)),
        (
            "rows",
            json!([{"name": "Cy", "age": 25, "extra": "ignored"}]),
        ),
    ]));
    assert_eq!(
        appended,
        json!({
            "success": true,
            "path": file.to_string_lossy(),
            "rows_appended": 1,
            "total_rows": 3,
        })
    );

    let page = csv::read(&args(&[
        ("path", path_arg(&file)),
        ("offset", json!(1)),
        ("limit", json!(1)),
    ]));
    assert_eq!(page["rows"], json!([{"name": "Bob", "age": "40"}]));
    assert_eq!(page["row_count"], 1);
    assert_eq!(page["total_rows"], 3);
    assert_eq!(page["offset"], 1);
    assert_eq!(page["limit"], 1);

    let all = csv::read(&args(&[("path", path_arg(&file)), ("limit", Value::Null)]));
    assert_eq!(all["row_count"], 3);
}

#[test]
fn write_creates_parent_directories() {
    let dir = workspace();
    let file = dir.path().join("nested").join("deeper").join("x.csv");
    let written = csv::write(&args(&[
        ("path", path_arg(&file)),
        ("columns", json!(["a"])),
        ("rows", json!([{"a": 1}])),
    ]));
    assert_eq!(written["success"], true);
    assert_eq!(written["rows_written"], 1);
    assert!(file.exists());
}

#[test]
fn path_policy_and_validation_errors() {
    // Outside the allowed roots.
    let outside = csv::read(&args(&[("path", json!("/etc/passwd.csv"))]));
    let message = outside["error"].as_str().expect("error");
    assert!(
        message.starts_with("Access denied: '/etc/passwd.csv'"),
        "{message}"
    );

    // Wrong extension (inside the roots; the file exists so the extension
    // check is reached — upstream checks existence before the suffix).
    let dir = workspace();
    let txt = dir.path().join("notes.txt");
    std::fs::write(&txt, "hello").expect("seed txt");
    assert_eq!(
        csv::read(&args(&[("path", path_arg(&txt))]))["error"],
        json!("File must have .csv extension")
    );

    // Missing file.
    let missing = dir.path().join("missing.csv");
    assert_eq!(
        csv::read(&args(&[("path", path_arg(&missing))]))["error"],
        json!(format!("File not found: {}", missing.to_string_lossy()))
    );

    // Negative paging.
    let file = dir.path().join("neg.csv");
    std::fs::write(&file, "a\n1\n").expect("seed csv");
    assert_eq!(
        csv::read(&args(&[("path", path_arg(&file)), ("offset", json!(-1))]))["error"],
        json!("offset and limit must be non-negative")
    );
    assert_eq!(
        csv::read(&args(&[("path", path_arg(&file)), ("limit", json!(-2))]))["error"],
        json!("offset and limit must be non-negative")
    );

    // Empty columns / rows.
    assert_eq!(
        csv::write(&args(&[
            ("path", path_arg(&dir.path().join("empty.csv"))),
            ("columns", json!([])),
            ("rows", json!([])),
        ]))["error"],
        json!("columns cannot be empty")
    );
    assert_eq!(
        csv::append(&args(&[
            ("path", path_arg(&missing)),
            ("rows", json!([{"a": 1}])),
        ]))["error"],
        json!(format!(
            "File not found: {}. Use csv_write to create a new file.",
            missing.to_string_lossy()
        ))
    );
    assert_eq!(
        csv::append(&args(&[("path", path_arg(&file)), ("rows", json!([]))]))["error"],
        json!("rows cannot be empty")
    );
}

#[test]
fn empty_file_has_no_headers() {
    let dir = workspace();
    let file = dir.path().join("blank.csv");
    std::fs::write(&file, "").expect("seed empty csv");
    assert_eq!(
        csv::read(&args(&[("path", path_arg(&file))]))["error"],
        json!("CSV file is empty or has no headers")
    );
    assert_eq!(
        csv::info(&args(&[("path", path_arg(&file))]))["error"],
        json!("CSV file is empty or has no headers")
    );
}
