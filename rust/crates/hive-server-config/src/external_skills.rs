//! External skill-source configuration.
//!
//! Trace: SRV-05. Upstream: `framework/server/routes_config.py`
//! (`handle_get_external_skills`, `handle_put_external_skills`).
//!
//! `configuration.json`'s `external_skills` is a verbatim list of extra skill
//! roots from other agent ecosystems. The GET resolves each path and counts
//! its parseable `SKILL.md` files, and suggests well-known agent roots that
//! exist but are not configured yet. Skill *execution* belongs to the skills
//! subsystem; this module only performs the same directory walk.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::Response;
use serde_json::{Value, json};

use crate::py;
use crate::responses::{bad_request, json as json_response, parse_json};
use crate::state::{EnvLayer, GroupState};

/// Directories skipped by the upstream scanner.
const SKIP_DIRS: &[&str] = &[
    ".git",
    "node_modules",
    "__pycache__",
    ".venv",
    "venv",
    ".mypy_cache",
    ".pytest_cache",
    ".ruff_cache",
];

/// Discovery defaults (`SkillDiscoveryConfig`).
const MAX_DEPTH: usize = 4;
const MAX_DIRS: usize = 2000;

/// Well-known per-agent skill roots, probed for suggestions.
const KNOWN_AGENT_SKILL_DIRS: &[&str] = &[
    "~/.claude/skills",
    "~/.codex/skills",
    "~/.cursor/skills",
    "~/.openclaw/skills",
    "~/.gemini/skills",
];

/// `os.path.expandvars` over `$NAME` / `${NAME}` plus `~` expansion.
fn expand_path(raw: &str, env: &EnvLayer) -> String {
    let mut expanded = String::with_capacity(raw.len());
    let mut chars = raw.char_indices().peekable();
    while let Some((index, ch)) = chars.next() {
        if ch != '$' {
            expanded.push(ch);
            continue;
        }
        let rest = &raw[index + 1..];
        if let Some(stripped) = rest.strip_prefix('{')
            && let Some(end) = stripped.find('}')
        {
            let name = &stripped[..end];
            if let Some(value) = env.get(name) {
                expanded.push_str(&value);
            } else {
                expanded.push_str(&raw[index..index + 2 + end + 1]);
            }
            // Skip the consumed `{NAME}` characters.
            for _ in 0..=end {
                chars.next();
            }
            chars.next();
            continue;
        }
        let name_len = rest
            .find(|character: char| !(character.is_ascii_alphanumeric() || character == '_'))
            .unwrap_or(rest.len());
        if name_len == 0 {
            expanded.push('$');
            continue;
        }
        let name = &rest[..name_len];
        if let Some(value) = env.get(name) {
            expanded.push_str(&value);
        } else {
            expanded.push('$');
            expanded.push_str(name);
        }
        for _ in 0..name_len {
            chars.next();
        }
    }
    match hive_home::expand_user(&expanded) {
        Ok(path) => path.to_string_lossy().into_owned(),
        Err(_) => expanded,
    }
}

fn has_parseable_frontmatter(path: &Path) -> bool {
    let Ok(content) = std::fs::read_to_string(path) else {
        return false;
    };
    if content.trim().is_empty() {
        return false;
    }
    let parts: Vec<&str> = content.splitn(3, "---").collect();
    if parts.len() < 3 {
        return false;
    }
    let frontmatter = parts[1].trim();
    frontmatter.contains("description:")
        || frontmatter.contains("description :")
        || frontmatter
            .lines()
            .any(|line| line.trim_start().starts_with("description"))
}

fn find_skill_files(directory: &Path, depth: usize, out: &mut Vec<PathBuf>) {
    if depth > MAX_DEPTH || out.len() >= MAX_DIRS || !directory.is_dir() {
        return;
    }
    let Ok(entries) = std::fs::read_dir(directory) else {
        return;
    };
    let mut paths: Vec<PathBuf> = entries.flatten().map(|entry| entry.path()).collect();
    paths.sort();
    for path in paths {
        if !path.is_dir() {
            continue;
        }
        let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        if SKIP_DIRS.contains(&name) {
            continue;
        }
        let skill = path.join("SKILL.md");
        if skill.is_file() {
            out.push(skill);
        } else {
            find_skill_files(&path, depth + 1, out);
        }
    }
}

fn skill_count(directory: &Path) -> usize {
    let mut files = Vec::new();
    find_skill_files(directory, 0, &mut files);
    files
        .iter()
        .filter(|path| has_parseable_frontmatter(path))
        .count()
}

fn resolve_entry(raw: &str, env: &EnvLayer) -> Value {
    let mut entry = serde_json::Map::new();
    entry.insert("path".into(), Value::String(raw.to_string()));
    let expanded = expand_path(raw, env);
    entry.insert("resolved".into(), Value::String(expanded.clone()));
    let path = Path::new(&expanded);
    entry.insert("exists".into(), Value::Bool(path.is_dir()));
    entry.insert(
        "skills".into(),
        Value::from(if path.is_dir() { skill_count(path) } else { 0 }),
    );
    Value::Object(entry)
}

fn resolve_all(paths: &[String], env: &EnvLayer) -> Vec<Value> {
    paths.iter().map(|raw| resolve_entry(raw, env)).collect()
}

fn normalized_key(raw: &str, env: &EnvLayer) -> String {
    let expanded = expand_path(raw, env);
    let path = Path::new(&expanded);
    std::fs::canonicalize(path)
        .map(|path| path.to_string_lossy().into_owned())
        .unwrap_or(expanded)
}

fn suggest_external_skills(configured: &[String], env: &EnvLayer) -> Vec<Value> {
    let have: std::collections::BTreeSet<String> = configured
        .iter()
        .map(|path| normalized_key(path, env))
        .collect();
    let mut out = Vec::new();
    for candidate in KNOWN_AGENT_SKILL_DIRS {
        if have.contains(&normalized_key(candidate, env)) {
            continue;
        }
        let entry = resolve_entry(candidate, env);
        let exists = entry.get("exists").is_some_and(py::truthy);
        let skills = entry.get("skills").is_some_and(py::truthy);
        if exists && skills {
            out.push(entry);
        }
    }
    out
}

fn configured_paths(config: &serde_json::Map<String, Value>) -> Vec<String> {
    match config.get("external_skills") {
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_string)
            .collect(),
        _ => Vec::new(),
    }
}

/// Parity: `handle_get_external_skills`.
pub async fn get_external_skills(State(state): State<GroupState>) -> Response {
    let paths = configured_paths(&state.config());
    let env = Arc::clone(state.env());
    let for_resolve = paths.clone();
    let resolved = tokio::task::spawn_blocking(move || resolve_all(&for_resolve, &env))
        .await
        .unwrap_or_default();
    let env = Arc::clone(state.env());
    let for_suggest = paths.clone();
    let suggestions =
        tokio::task::spawn_blocking(move || suggest_external_skills(&for_suggest, &env))
            .await
            .unwrap_or_default();
    json_response(
        StatusCode::OK,
        json!({"paths": paths, "resolved": resolved, "suggestions": suggestions}),
    )
}

/// Parity: `handle_put_external_skills`.
pub async fn put_external_skills(State(state): State<GroupState>, body: Bytes) -> Response {
    let Some(value) = parse_json(&body) else {
        return bad_request("Invalid JSON body");
    };
    let Value::Object(body) = value else {
        // `body.get` on a non-object is upstream's 500.
        return crate::responses::internal();
    };
    let Some(Value::Array(items)) = body.get("paths") else {
        return bad_request("'paths' must be a list of strings");
    };
    if !items.iter().all(Value::is_string) {
        return bad_request("'paths' must be a list of strings");
    }
    let paths: Vec<String> = items
        .iter()
        .filter_map(Value::as_str)
        .map(|path| path.trim().to_string())
        .filter(|path| !path.is_empty())
        .collect();

    let write = state.mutate_config(|config| {
        if paths.is_empty() {
            config.remove("external_skills");
        } else {
            config.insert(
                "external_skills".into(),
                Value::Array(paths.iter().cloned().map(Value::String).collect()),
            );
        }
        Ok(())
    });
    if let Err(response) = write {
        return *response;
    }

    let env = Arc::clone(state.env());
    let for_resolve = paths.clone();
    let resolved = tokio::task::spawn_blocking(move || resolve_all(&for_resolve, &env))
        .await
        .unwrap_or_default();
    json_response(
        StatusCode::OK,
        json!({"paths": paths, "resolved": resolved}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn counts_only_parseable_skill_files() {
        let dir = tempfile::tempdir().unwrap();
        let good = dir.path().join("good");
        fs::create_dir_all(&good).unwrap();
        fs::write(
            good.join("SKILL.md"),
            "---\nname: good\ndescription: works\n---\nbody",
        )
        .unwrap();
        let bad = dir.path().join("bad");
        fs::create_dir_all(&bad).unwrap();
        fs::write(bad.join("SKILL.md"), "no frontmatter").unwrap();
        assert_eq!(skill_count(dir.path()), 1);
    }

    #[test]
    fn expands_vars_and_tilde() {
        let env = EnvLayer::empty();
        env.set("SKILL_TEST_ROOT", "/tmp/skills");
        assert_eq!(expand_path("$SKILL_TEST_ROOT/x", &env), "/tmp/skills/x");
        assert_eq!(expand_path("${SKILL_TEST_ROOT}/x", &env), "/tmp/skills/x");
    }
}
