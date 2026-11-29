//! `hive colony list|info|delete`.
//!
//! Trace: CLI-02. Parity: `framework/loader/cli.py` colony handlers; reference
//! `go_hive/go-hive/internal/cli/loader.go`. Colonies live under
//! `$HIVE_HOME/colonies/<name>/`; worker configs are the top-level JSON files
//! that aren't reserved metadata.

use std::path::{Path, PathBuf};

use hive_home::Home;
use serde_json::{Map, Value, json};

use crate::CliError;
use crate::util::{Output, json_pretty, pad_right, py_str, read_json_object, truncate_chars};

/// Top-level JSON files inside a colony directory that are NOT worker configs.
const RESERVED_JSON_STEMS: [&str; 5] = [
    "agent",
    "flowchart",
    "triggers",
    "configuration",
    "metadata",
];

fn is_worker_file(path: &Path) -> bool {
    path.extension().and_then(|ext| ext.to_str()) == Some("json")
        && path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .is_some_and(|stem| !RESERVED_JSON_STEMS.contains(&stem))
}

fn count_workers(colony_path: &Path) -> usize {
    let Ok(entries) = std::fs::read_dir(colony_path) else {
        return 0;
    };
    entries
        .flatten()
        .filter(|entry| {
            entry
                .file_type()
                .map(|kind| kind.is_file())
                .unwrap_or(false)
        })
        .filter(|entry| is_worker_file(&entry.path()))
        .count()
}

/// `hive colony list [--json]`.
pub fn list(home: &Home, as_json: bool) -> Result<Output, CliError> {
    let colonies_dir = home.colonies_dir();
    if !colonies_dir.is_dir() {
        return Ok(if as_json {
            Output::ok("[]\n")
        } else {
            Output::ok("No colonies found.\n")
        });
    }
    let Ok(entries) = std::fs::read_dir(&colonies_dir) else {
        return Ok(if as_json {
            Output::ok("[]\n")
        } else {
            Output::ok("No colonies found.\n")
        });
    };

    let mut paths: Vec<PathBuf> = entries
        .flatten()
        .filter(|entry| entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false))
        .map(|entry| entry.path())
        .collect();
    paths.sort();

    let mut rows: Vec<Map<String, Value>> = Vec::new();
    for path in paths {
        let meta = read_json_object(&path.join("metadata.json")).unwrap_or_default();
        let mut row = Map::new();
        row.insert(
            "name".into(),
            Value::String(
                path.file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_default(),
            ),
        );
        for (key, field) in [
            ("queen_name", "queen_name"),
            ("queen_session_id", "queen_session_id"),
        ] {
            row.insert(
                key.into(),
                meta.get(field)
                    .cloned()
                    .unwrap_or(Value::String(String::new())),
            );
        }
        row.insert("workers".into(), Value::from(count_workers(&path)));
        row.insert(
            "created_at".into(),
            meta.get("created_at")
                .cloned()
                .unwrap_or(Value::String(String::new())),
        );
        row.insert(
            "path".into(),
            Value::String(path.to_string_lossy().into_owned()),
        );
        rows.push(row);
    }

    if as_json {
        let value = Value::Array(rows.into_iter().map(Value::Object).collect());
        return Ok(Output::ok(format!("{}\n", json_pretty(&value))));
    }
    if rows.is_empty() {
        return Ok(Output::ok("No colonies found.\n"));
    }
    let mut out = format!(
        "{}  {}  {}  CREATED\n",
        pad_right("NAME", 24),
        pad_right("QUEEN", 28),
        pad_right("WORKERS", 8)
    );
    out.push_str(&format!("{}\n", "-".repeat(90)));
    for row in rows {
        let created = truncate_chars(&py_str(row.get("created_at").unwrap_or(&Value::Null)), 19);
        out.push_str(&format!(
            "{}  {}  {}  {}\n",
            pad_right(&py_str(row.get("name").unwrap_or(&Value::Null)), 24),
            pad_right(&py_str(row.get("queen_name").unwrap_or(&Value::Null)), 28),
            pad_right(&py_str(row.get("workers").unwrap_or(&Value::Null)), 8),
            created
        ));
    }
    Ok(Output::ok(out))
}

/// Resolve the colony argument: an existing directory, else a name under the
/// colonies root (Python `_resolve_colony_path`).
pub fn resolve_colony_path(home: &Home, name_or_path: &str) -> Option<PathBuf> {
    let candidate = hive_home::expand_user(name_or_path).ok()?;
    if candidate.is_dir() {
        return Some(candidate);
    }
    let by_name = home.colonies_dir().join(name_or_path);
    if by_name.is_dir() {
        return Some(by_name);
    }
    None
}

fn worker_summary(data: &Map<String, Value>, stem: &str) -> Option<Map<String, Value>> {
    let tools = data
        .get("tools")
        .cloned()
        .unwrap_or_else(|| Value::Array(Vec::new()));
    let tool_count = match tools {
        Value::Array(items) => items.len(),
        Value::String(text) => text.chars().count(),
        Value::Object(map) => map.len(),
        _ => return None,
    };
    let goal = match data.get("goal") {
        None => Value::String(String::new()),
        Some(Value::Object(goal)) => goal
            .get("description")
            .cloned()
            .unwrap_or(Value::String(String::new())),
        Some(_) => return None,
    };
    let mut worker = Map::new();
    worker.insert(
        "name".into(),
        data.get("name")
            .cloned()
            .unwrap_or_else(|| Value::String(stem.to_string())),
    );
    worker.insert(
        "description".into(),
        data.get("description")
            .cloned()
            .unwrap_or(Value::String(String::new())),
    );
    worker.insert("tools".into(), Value::from(tool_count));
    worker.insert("goal".into(), goal);
    worker.insert(
        "spawned_from".into(),
        data.get("spawned_from")
            .cloned()
            .unwrap_or(Value::String(String::new())),
    );
    Some(worker)
}

/// `hive colony info <name> [--json]`.
pub fn info(home: &Home, name: &str, as_json: bool) -> Result<Output, CliError> {
    let Some(colony_path) = resolve_colony_path(home, name) else {
        return Ok(Output::error_stdout(
            format!("Colony not found: {name}\n"),
            1,
        ));
    };
    let metadata = read_json_object(&colony_path.join("metadata.json")).unwrap_or_default();

    let mut workers: Map<String, Value> = Map::new();
    let mut stems: Vec<String> = Vec::new();
    if let Ok(entries) = std::fs::read_dir(&colony_path) {
        let mut files: Vec<PathBuf> = entries
            .flatten()
            .filter(|entry| {
                entry
                    .file_type()
                    .map(|kind| kind.is_file())
                    .unwrap_or(false)
            })
            .map(|entry| entry.path())
            .filter(|path| is_worker_file(path))
            .collect();
        files.sort();
        for path in files {
            let Some(stem) = path
                .file_stem()
                .map(|stem| stem.to_string_lossy().into_owned())
            else {
                continue;
            };
            let Some(data) = read_json_object(&path) else {
                continue;
            };
            if let Some(worker) = worker_summary(&data, &stem) {
                workers.insert(stem.clone(), Value::Object(worker));
                stems.push(stem);
            }
        }
    }

    if as_json {
        let body = json!({
            "path": colony_path.to_string_lossy(),
            "metadata": Value::Object(metadata),
            "workers": Value::Object(workers),
        });
        return Ok(Output::ok(format!("{}\n", json_pretty(&body))));
    }

    let mut out = String::new();
    out.push_str(&format!(
        "Colony:           {}\n",
        colony_path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default()
    ));
    out.push_str(&format!("Path:             {}\n", colony_path.display()));
    let metadata_field = |key: &str| {
        metadata
            .get(key)
            .map(py_str)
            .unwrap_or_else(|| "?".to_string())
    };
    out.push_str(&format!(
        "Queen:            {}\n",
        metadata_field("queen_name")
    ));
    out.push_str(&format!(
        "Queen Session:    {}\n",
        metadata_field("queen_session_id")
    ));
    out.push_str(&format!(
        "Source Session:   {}\n",
        metadata_field("source_session_id")
    ));
    out.push_str(&format!(
        "Created:          {}\n",
        metadata_field("created_at")
    ));
    out.push('\n');
    out.push_str(&format!("Workers ({}):\n", workers.len()));
    for stem in stems {
        let Some(worker) = workers.get(&stem) else {
            continue;
        };
        out.push_str(&format!("  • {stem}\n"));
        let goal = worker.get("goal").map(py_str).unwrap_or_default();
        if !goal.is_empty() {
            out.push_str(&format!("      goal:  {}\n", truncate_chars(&goal, 80)));
        }
        out.push_str(&format!(
            "      tools: {}\n",
            worker.get("tools").map(py_str).unwrap_or_default()
        ));
        let spawned_from = worker.get("spawned_from").map(py_str).unwrap_or_default();
        if !spawned_from.is_empty() {
            out.push_str(&format!("      from:  {spawned_from}\n"));
        }
    }
    Ok(Output::ok(out))
}

/// `hive colony delete <name> [--purge-storage] [--yes]`.
///
/// `confirm` reads one line of user input; it is only called when `--yes` is
/// absent, mirroring upstream's `input()` prompt.
pub fn delete(
    home: &Home,
    name: &str,
    purge_storage: bool,
    yes: bool,
    confirm: &mut dyn FnMut() -> Option<String>,
) -> Result<Output, CliError> {
    let colony_path = home.colonies_dir().join(name);
    if !colony_path.is_dir() {
        return Ok(Output::error_stdout(
            format!("Colony not found: {name}\n"),
            1,
        ));
    }
    let storage_path = home.root.join("agents").join(name);
    let purge_storage = purge_storage && storage_path.is_dir();

    let mut out = String::new();
    if !yes {
        out.push_str(&format!(
            "This will permanently delete: {}\n",
            colony_path.display()
        ));
        if purge_storage {
            out.push_str(&format!(
                "And worker storage at:        {}\n",
                storage_path.display()
            ));
        }
        let answer = confirm().unwrap_or_default();
        if answer.trim() != name {
            out.push_str("Cancelled.\n");
            return Ok(Output::ok(out));
        }
    }

    if let Err(error) = std::fs::remove_dir_all(&colony_path) {
        out.push_str(&format!("Error: {error}\n"));
        return Ok(Output::ok(out));
    }
    out.push_str(&format!("Deleted {}\n", colony_path.display()));
    if purge_storage {
        if let Err(error) = std::fs::remove_dir_all(&storage_path) {
            out.push_str(&format!("Error: {error}\n"));
            return Ok(Output::ok(out));
        }
        out.push_str(&format!("Deleted {}\n", storage_path.display()));
    }
    Ok(Output::ok(out))
}

/// Read one line from stdin, for interactive confirmation.
pub fn read_confirmation() -> Option<String> {
    use std::io::Write;
    let _ = std::io::stdout().flush();
    let mut buffer = String::new();
    match std::io::stdin().read_line(&mut buffer) {
        Ok(0) => None,
        Ok(_) => Some(buffer),
        Err(_) => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn home() -> (tempfile::TempDir, Home) {
        let dir = tempfile::tempdir().unwrap();
        let home = Home::new(dir.path().join("hive"));
        std::fs::create_dir_all(home.colonies_dir()).unwrap();
        (dir, home)
    }

    fn write_colony(home: &Home, name: &str) -> PathBuf {
        let path = home.colonies_dir().join(name);
        std::fs::create_dir_all(&path).unwrap();
        std::fs::write(
            path.join("metadata.json"),
            r#"{"queen_name":"queen_technology","queen_session_id":"s1","source_session_id":"src","created_at":"2026-01-02T03:04:05.123456"}"#,
        )
        .unwrap();
        std::fs::write(
            path.join("worker_one.json"),
            r#"{"name":"worker_one","description":"does work","tools":["a","b"],"goal":{"description":"ship it"},"spawned_from":"src"}"#,
        )
        .unwrap();
        path
    }

    #[test]
    fn list_json_shape_and_counts() {
        let (_dir, home) = home();
        write_colony(&home, "acme");
        let output = list(&home, true).unwrap();
        let parsed: Value = serde_json::from_str(output.stdout.trim()).unwrap();
        assert_eq!(parsed[0]["name"], "acme");
        assert_eq!(parsed[0]["queen_name"], "queen_technology");
        assert_eq!(parsed[0]["workers"], 1);
        assert_eq!(parsed[0]["created_at"], "2026-01-02T03:04:05.123456");
    }

    #[test]
    fn list_empty_renders_json_array() {
        let (_dir, home) = home();
        assert_eq!(list(&home, true).unwrap().stdout, "[]\n");
        assert_eq!(list(&home, false).unwrap().stdout, "No colonies found.\n");
    }

    #[test]
    fn info_renders_worker_details() {
        let (_dir, home) = home();
        write_colony(&home, "acme");
        let output = info(&home, "acme", false).unwrap();
        assert!(output.stdout.contains("Colony:           acme"));
        assert!(output.stdout.contains("Workers (1):"));
        assert!(output.stdout.contains("  • worker_one"));
        assert!(output.stdout.contains("      tools: 2"));
        assert!(output.stdout.contains("      goal:  ship it"));
        assert!(output.stdout.contains("      from:  src"));
    }

    #[test]
    fn info_unknown_exits_one() {
        let (_dir, home) = home();
        let output = info(&home, "nope", false).unwrap();
        assert_eq!(output.code, 1);
        assert_eq!(output.stdout, "Colony not found: nope\n");
    }

    #[test]
    fn delete_requires_matching_confirmation() {
        let (_dir, home) = home();
        let path = write_colony(&home, "acme");
        let mut cancelled = || Some("wrong".to_string());
        let output = delete(&home, "acme", false, false, &mut cancelled).unwrap();
        assert_eq!(output.code, 0);
        assert!(output.stdout.contains("Cancelled."));
        assert!(path.is_dir());

        let mut confirmed = || Some("acme".to_string());
        let output = delete(&home, "acme", false, false, &mut confirmed).unwrap();
        assert_eq!(output.code, 0);
        assert!(!path.exists());
    }

    #[test]
    fn delete_yes_purges_storage() {
        let (_dir, home) = home();
        let path = write_colony(&home, "acme");
        let storage = home.root.join("agents").join("acme");
        std::fs::create_dir_all(&storage).unwrap();
        let output = delete(&home, "acme", true, true, &mut || None).unwrap();
        assert!(output.stdout.contains("Deleted"));
        assert!(!path.exists());
        assert!(!storage.exists());
    }
}
