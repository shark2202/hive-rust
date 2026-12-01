//! `hive queen list|show|sessions`.
//!
//! Trace: CLI-02. Parity: `framework/agents/queen/queen_profiles.py` and the
//! handlers in `framework/loader/cli.py`; reference
//! `go_hive/go-hive/internal/queen/profiles.go`. The built-in queen catalog is
//! embedded from the shipped `queen_defaults/*.yaml` files so a fresh
//! `HIVE_HOME` lists the same queens upstream does.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::OnceLock;

use hive_home::Home;
use serde_json::{Map, Value};

use crate::CliError;
use crate::util::{Output, json_pretty, pad_right, py_str, py_truthy, read_json_object};

const DEFAULTS: &[(&str, &str)] = &[
    (
        "queen_brand_design",
        include_str!("queen_defaults/queen_brand_design.yaml"),
    ),
    (
        "queen_content_creation",
        include_str!("queen_defaults/queen_content_creation.yaml"),
    ),
    (
        "queen_finance_fundraising",
        include_str!("queen_defaults/queen_finance_fundraising.yaml"),
    ),
    (
        "queen_growth",
        include_str!("queen_defaults/queen_growth.yaml"),
    ),
    (
        "queen_lead_gen",
        include_str!("queen_defaults/queen_lead_gen.yaml"),
    ),
    (
        "queen_legal",
        include_str!("queen_defaults/queen_legal.yaml"),
    ),
    (
        "queen_market_research",
        include_str!("queen_defaults/queen_market_research.yaml"),
    ),
    (
        "queen_operations",
        include_str!("queen_defaults/queen_operations.yaml"),
    ),
    (
        "queen_outbound",
        include_str!("queen_defaults/queen_outbound.yaml"),
    ),
    (
        "queen_product_strategy",
        include_str!("queen_defaults/queen_product_strategy.yaml"),
    ),
    (
        "queen_sales",
        include_str!("queen_defaults/queen_sales.yaml"),
    ),
    (
        "queen_talent",
        include_str!("queen_defaults/queen_talent.yaml"),
    ),
    (
        "queen_technology",
        include_str!("queen_defaults/queen_technology.yaml"),
    ),
];

const CAPABILITY_KEYS: [&str; 2] = ["default_tool_categories", "default_preset_skills"];

fn defaults() -> &'static BTreeMap<String, Map<String, Value>> {
    static DEFAULTS_CACHE: OnceLock<BTreeMap<String, Map<String, Value>>> = OnceLock::new();
    DEFAULTS_CACHE.get_or_init(|| {
        let mut parsed = BTreeMap::new();
        for (id, text) in DEFAULTS {
            if let Ok(Value::Object(profile)) = serde_yaml::from_str::<Value>(text) {
                parsed.insert((*id).to_string(), profile);
            }
        }
        parsed
    })
}

fn persona_only(profile: &Map<String, Value>) -> Map<String, Value> {
    profile
        .iter()
        .filter(|(key, _)| !CAPABILITY_KEYS.contains(&key.as_str()))
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect()
}

/// Upstream `_SUPERSEDED_TITLES`.
fn superseded_title(queen_id: &str, on_disk: &Value) -> Value {
    if queen_id != "queen_sales" || on_disk.as_str() != Some("Head of Sales") {
        return on_disk.clone();
    }
    defaults()
        .get(queen_id)
        .and_then(|profile| profile.get("title"))
        .filter(|title| title.as_str().is_some_and(|text| !text.is_empty()))
        .cloned()
        .unwrap_or_else(|| on_disk.clone())
}

/// Guard against path traversal in a queen id (Go `ValidQueenID`).
pub fn valid_queen_id(id: &str) -> bool {
    !id.is_empty() && id != "." && id != ".." && !id.contains(['/', '\\', '\0'])
}

fn queen_has_avatar(queens_dir: &Path, queen_id: &str) -> bool {
    if !valid_queen_id(queen_id) {
        return false;
    }
    let Ok(entries) = std::fs::read_dir(queens_dir.join(queen_id)) else {
        return false;
    };
    entries.flatten().any(|entry| {
        entry.file_name().to_string_lossy().starts_with("avatar.")
            && entry
                .file_type()
                .map(|kind| kind.is_file())
                .unwrap_or(false)
    })
}

fn removed_queen_ids(home: &Home) -> BTreeSet<String> {
    let Some(catalog) = read_json_object(&home.queens_dir().join("catalog.json")) else {
        return BTreeSet::new();
    };
    match catalog.get("removed") {
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_string)
            .collect(),
        _ => BTreeSet::new(),
    }
}

fn catalog_entry(
    queen_id: &str,
    profile: &Map<String, Value>,
    home: &Home,
    on_disk: bool,
) -> Map<String, Value> {
    let mut entry = Map::new();
    entry.insert("id".into(), Value::String(queen_id.to_string()));
    entry.insert(
        "name".into(),
        profile
            .get("name")
            .cloned()
            .unwrap_or(Value::String(String::new())),
    );
    let title = profile
        .get("title")
        .cloned()
        .unwrap_or(Value::String(String::new()));
    entry.insert(
        "title".into(),
        if on_disk {
            superseded_title(queen_id, &title)
        } else {
            title
        },
    );
    entry.insert(
        "has_avatar".into(),
        Value::Bool(queen_has_avatar(&home.queens_dir(), queen_id)),
    );
    // Upstream order for on-disk profiles: id, name, title, has_avatar,
    // custom, [portrait].
    if on_disk {
        entry.insert(
            "custom".into(),
            Value::Bool(!defaults().contains_key(queen_id)),
        );
    }
    if let Some(portrait) = profile.get("portrait").filter(|value| py_truthy(value)) {
        entry.insert("portrait".into(), portrait.clone());
    }
    entry
}

fn known_queens(home: &Home) -> Vec<Map<String, Value>> {
    let mut results: BTreeMap<String, Map<String, Value>> = BTreeMap::new();
    for (queen_id, profile) in defaults() {
        results.insert(
            queen_id.clone(),
            catalog_entry(queen_id, profile, home, false),
        );
    }

    let queens_dir = home.queens_dir();
    let Ok(entries) = std::fs::read_dir(&queens_dir) else {
        return results.into_values().collect();
    };
    let mut profile_paths: Vec<_> = entries
        .flatten()
        .map(|entry| entry.path().join("profile.yaml"))
        .filter(|path| path.is_file())
        .collect();
    profile_paths.sort();
    for profile_path in profile_paths {
        let Some(queen_id) = profile_path
            .parent()
            .and_then(Path::file_name)
            .map(|name| name.to_string_lossy().into_owned())
        else {
            continue;
        };
        let Ok(text) = std::fs::read_to_string(&profile_path) else {
            continue;
        };
        let Ok(Value::Object(profile)) = serde_yaml::from_str::<Value>(&text) else {
            continue;
        };
        results.insert(
            queen_id.clone(),
            catalog_entry(&queen_id, &profile, home, true),
        );
    }
    results.into_values().collect()
}

fn materialize_default(home: &Home, queen_id: &str) -> Option<std::path::PathBuf> {
    let profile = defaults().get(queen_id)?;
    let persona = persona_only(profile);
    let text = serde_yaml::to_string(&Value::Object(persona)).ok()?;
    let path = home.queen_dir(queen_id).join("profile.yaml");
    hive_foundation::atomicfs::write_file(&path, text.as_bytes(), Some(0o644)).ok()?;
    Some(path)
}

/// Load a queen profile (materializing a built-in default when needed).
pub fn load_queen_profile(home: &Home, queen_id: &str) -> Result<Map<String, Value>, String> {
    if !valid_queen_id(queen_id) {
        return Err(format!("Queen profile not found: {queen_id}"));
    }
    let mut path = home.queen_dir(queen_id).join("profile.yaml");
    if !path.exists() {
        path = materialize_default(home, queen_id)
            .ok_or_else(|| format!("Queen profile not found: {queen_id}"))?;
    }
    let text = std::fs::read_to_string(&path).map_err(|error| error.to_string())?;
    let parsed = serde_yaml::from_str::<Value>(&text).map_err(|error| error.to_string())?;
    let Value::Object(mut profile) = parsed else {
        return Err("queen profile is empty".to_string());
    };
    if let Some(title) = profile.get("title").cloned() {
        profile.insert("title".into(), superseded_title(queen_id, &title));
    }
    Ok(profile)
}

/// `hive queen list [--json]`.
pub fn list(home: &Home, as_json: bool) -> Result<Output, CliError> {
    let removed = removed_queen_ids(home);
    let queens: Vec<Map<String, Value>> = known_queens(home)
        .into_iter()
        .filter(|entry| {
            !entry
                .get("id")
                .and_then(Value::as_str)
                .is_some_and(|id| removed.contains(id))
        })
        .collect();

    if as_json {
        let value = Value::Array(queens.into_iter().map(Value::Object).collect());
        return Ok(Output::ok(format!("{}\n", json_pretty(&value))));
    }
    if queens.is_empty() {
        return Ok(Output::ok("No queen profiles found.\n"));
    }
    let mut out = format!(
        "{}  {}  TITLE\n",
        pad_right("ID", 32),
        pad_right("NAME", 24)
    );
    out.push_str(&format!("{}\n", "-".repeat(80)));
    for queen in queens {
        let id = queen.get("id").map(py_str).unwrap_or_default();
        let name = queen.get("name").map(py_str).unwrap_or_default();
        let title = queen.get("title").map(py_str).unwrap_or_default();
        out.push_str(&format!(
            "{}  {}  {}\n",
            pad_right(&id, 32),
            pad_right(&name, 24),
            title
        ));
    }
    Ok(Output::ok(out))
}

/// `hive queen show <id> [--json]`.
pub fn show(home: &Home, queen_id: &str, as_json: bool) -> Result<Output, CliError> {
    let profile = match load_queen_profile(home, queen_id) {
        Ok(profile) => profile,
        Err(error) => return Ok(Output::error_stdout(format!("Error: {error}\n"), 1)),
    };
    if as_json {
        return Ok(Output::ok(format!(
            "{}\n",
            json_pretty(&Value::Object(profile))
        )));
    }

    let mut out = String::new();
    out.push_str(&format!("Queen ID:  {queen_id}\n"));
    out.push_str(&format!(
        "Name:      {}\n",
        profile.get("name").map(py_str).unwrap_or_default()
    ));
    out.push_str(&format!(
        "Title:     {}\n",
        profile.get("title").map(py_str).unwrap_or_default()
    ));
    let mut description = profile
        .get("description")
        .filter(|value| py_truthy(value))
        .or_else(|| profile.get("core_traits").filter(|value| py_truthy(value)))
        .cloned()
        .unwrap_or(Value::String(String::new()));
    if let Value::Array(items) = &description {
        description = Value::String(crate::util::join_values(items, ", "));
    }
    let description = py_str(&description);
    if !description.is_empty() {
        out.push_str(&format!("Traits:    {description}\n"));
    }
    if let Some(skills) = profile.get("skills").filter(|value| py_truthy(value)) {
        let rendered = match skills {
            Value::Array(items) => crate::util::join_values(items, ", "),
            other => py_str(other),
        };
        out.push_str(&format!("Skills:    {rendered}\n"));
    }
    Ok(Output::ok(out))
}

/// `hive queen sessions <id> [--json]`.
pub fn sessions(home: &Home, queen_id: &str, as_json: bool) -> Result<Output, CliError> {
    // Python resolves QUEENS_DIR directly without validating the id; keep the
    // upstream "missing means empty" behaviour, guarded against traversal.
    let sessions_dir = if valid_queen_id(queen_id) {
        home.queen_sessions_dir(queen_id)
    } else {
        std::path::PathBuf::new()
    };
    if !sessions_dir.is_dir() {
        return Ok(Output::ok(format!("No sessions for queen '{queen_id}'\n")));
    }

    let mut rows: Vec<Map<String, Value>> = Vec::new();
    if let Ok(entries) = std::fs::read_dir(&sessions_dir) {
        let mut dirs: Vec<_> = entries
            .flatten()
            .filter(|entry| entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false))
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        dirs.sort();
        for session_id in dirs {
            let meta = read_json_object(&sessions_dir.join(&session_id).join("meta.json"))
                .unwrap_or_default();
            let mut row = Map::new();
            row.insert("session_id".into(), Value::String(session_id));
            row.insert(
                "phase".into(),
                meta.get("phase")
                    .cloned()
                    .unwrap_or(Value::String("?".into())),
            );
            row.insert(
                "agent_path".into(),
                meta.get("agent_path")
                    .cloned()
                    .unwrap_or(Value::String(String::new())),
            );
            row.insert(
                "colony_fork".into(),
                Value::Bool(meta.get("colony_fork").map(py_truthy).unwrap_or(false)),
            );
            rows.push(row);
        }
    }

    if as_json {
        let value = Value::Array(rows.into_iter().map(Value::Object).collect());
        return Ok(Output::ok(format!("{}\n", json_pretty(&value))));
    }
    if rows.is_empty() {
        return Ok(Output::ok(format!("No sessions for queen '{queen_id}'\n")));
    }
    let mut out = format!(
        "{}  {}  {}  FLAGS\n",
        pad_right("SESSION", 40),
        pad_right("PHASE", 10),
        pad_right("COLONY", 20)
    );
    out.push_str(&format!("{}\n", "-".repeat(90)));
    for row in rows {
        let flags = if row.get("colony_fork") == Some(&Value::Bool(true)) {
            "fork"
        } else {
            ""
        };
        let colony = row
            .get("agent_path")
            .and_then(Value::as_str)
            .filter(|path| !path.is_empty())
            .map(|path| {
                Path::new(path)
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_default()
            })
            .unwrap_or_default();
        out.push_str(&format!(
            "{}  {}  {}  {}\n",
            pad_right(
                row.get("session_id")
                    .map(py_str)
                    .unwrap_or_default()
                    .as_str(),
                40
            ),
            pad_right(
                row.get("phase").map(py_str).unwrap_or_default().as_str(),
                10
            ),
            pad_right(colony.as_str(), 20),
            flags
        ));
    }
    Ok(Output::ok(out))
}

/// Test seam: the built-in catalog ids, sorted.
pub fn default_queen_ids() -> Vec<String> {
    defaults().keys().cloned().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn home() -> (tempfile::TempDir, Home) {
        let dir = tempfile::tempdir().unwrap();
        let home = Home::new(dir.path().join("hive"));
        std::fs::create_dir_all(home.queens_dir()).unwrap();
        (dir, home)
    }

    #[test]
    fn list_returns_builtin_catalog_when_empty() {
        let (_dir, home) = home();
        let output = list(&home, true).unwrap();
        assert_eq!(output.code, 0);
        let parsed: Value = serde_json::from_str(output.stdout.trim()).unwrap();
        let items = parsed.as_array().unwrap();
        assert_eq!(items.len(), 13);
        assert!(items.iter().any(|item| item["id"] == "queen_technology"));
        let sales = items
            .iter()
            .find(|item| item["id"] == "queen_sales")
            .unwrap();
        assert_eq!(sales["title"], "Head of RevOps");
        assert!(sales.get("custom").is_none());
        assert!(
            items
                .windows(2)
                .all(|pair| pair[0]["id"].as_str() <= pair[1]["id"].as_str())
        );
    }

    #[test]
    fn list_hides_removed_queens() {
        let (_dir, home) = home();
        std::fs::create_dir_all(home.queens_dir()).unwrap();
        std::fs::write(
            home.queens_dir().join("catalog.json"),
            r#"{"removed":["queen_legal"]}"#,
        )
        .unwrap();
        let output = list(&home, true).unwrap();
        let parsed: Value = serde_json::from_str(output.stdout.trim()).unwrap();
        assert!(
            !parsed
                .as_array()
                .unwrap()
                .iter()
                .any(|item| item["id"] == "queen_legal")
        );
    }

    #[test]
    fn show_materializes_default_profile() {
        let (_dir, home) = home();
        let output = show(&home, "queen_technology", true).unwrap();
        assert_eq!(output.code, 0);
        assert!(
            home.queen_dir("queen_technology")
                .join("profile.yaml")
                .is_file()
        );
        let parsed: Value = serde_json::from_str(output.stdout.trim()).unwrap();
        assert_eq!(parsed["title"], "Head of Technology");
        assert!(parsed.get("default_tool_categories").is_none());
    }

    #[test]
    fn show_unknown_queen_exits_one() {
        let (_dir, home) = home();
        let output = show(&home, "queen_missing", true).unwrap();
        assert_eq!(output.code, 1);
        assert_eq!(
            output.stdout,
            "Error: Queen profile not found: queen_missing\n"
        );
        assert!(output.stderr.is_empty());
    }

    #[test]
    fn sessions_empty_and_populated() {
        let (_dir, home) = home();
        let empty = sessions(&home, "queen_technology", false).unwrap();
        assert_eq!(empty.stdout, "No sessions for queen 'queen_technology'\n");

        let session_dir = home
            .queen_sessions_dir("queen_technology")
            .join("session_1");
        std::fs::create_dir_all(&session_dir).unwrap();
        std::fs::write(
            session_dir.join("meta.json"),
            r#"{"phase":"planning","agent_path":"/tmp/agents/acme","colony_fork":true}"#,
        )
        .unwrap();
        let output = sessions(&home, "queen_technology", true).unwrap();
        let parsed: Value = serde_json::from_str(output.stdout.trim()).unwrap();
        assert_eq!(parsed[0]["session_id"], "session_1");
        assert_eq!(parsed[0]["phase"], "planning");
        assert_eq!(parsed[0]["colony_fork"], Value::Bool(true));
    }
}
