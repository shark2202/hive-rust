//! `hive skill ...` — skill management.
//!
//! Trace: CLI-03. Parity: `framework/skills/cli.py`; reference
//! `go_hive/go-hive/internal/cli/skill.go`. Discovery, validation, writing,
//! install/remove/fork and the trust store are the ported
//! `hive-skills` crate; this module wires the upstream CLI surface and output
//! text. Commands that need the LLM (`skill test`) return an explicit
//! not-implemented error.

use std::io::IsTerminal;
use std::path::{Path, PathBuf};

use hive_home::Home;
use hive_skills::bundled;
use hive_skills::defaults::DEFAULT_SKILL_REGISTRY;
use hive_skills::discovery::{DiscoveryConfig, SkillDiscovery};
use hive_skills::installer::{
    fork_skill, install_from_git, install_from_registry, remove_installed_skill,
};
use hive_skills::models::ParsedSkill;
use hive_skills::parser::parse_skill_md;
use hive_skills::registry::RegistryClient;
use hive_skills::trust::{TrustedRepoStore, normalize_remote_url};
use hive_skills::validator::validate_strict;
use serde_json::{Map, Value, json};

use crate::CliError;
use crate::util::{Output, http_get, py_str, py_truthy};

const SKILL_MD_TEMPLATE: &str = r#"---
name: {name}
description: <One-sentence description of what this skill does and when to use it.>
version: 0.1.0
license: MIT
author: ""
compatibility:
  - claude-code
  - hive
metadata:
  tags: []
# allowed-tools:
#   - tool_name
---

## Instructions

Describe what the agent should do when this skill is activated.

### When to Use This Skill

Describe the conditions under which the agent should activate this skill.

### Step-by-Step Protocol

1. First, ...
2. Then, ...
3. Finally, ...

### Output Format

Describe the expected output format or deliverable.
"#;

fn user_home() -> Option<PathBuf> {
    for key in ["HOME", "USERPROFILE"] {
        if let Some(value) = std::env::var_os(key).filter(|value| !value.is_empty()) {
            return Some(PathBuf::from(value));
        }
    }
    None
}

fn discovery(
    home: &Home,
    project_dir: Option<&Path>,
    user_home: Option<PathBuf>,
) -> SkillDiscovery {
    let project_root = project_dir
        .map(|path| path.canonicalize().unwrap_or_else(|_| path.to_path_buf()))
        .or_else(|| std::env::current_dir().ok());
    SkillDiscovery::new(DiscoveryConfig {
        project_root,
        home_dir: user_home,
        hive_home: Some(home.root.clone()),
        ..DiscoveryConfig::default()
    })
}

fn discover(
    home: &Home,
    project_dir: Option<&Path>,
    user_home: Option<PathBuf>,
) -> Vec<ParsedSkill> {
    discovery(home, project_dir, user_home).discover()
}

fn user_skills_dir(home: &Home) -> PathBuf {
    home.root.join("skills")
}

fn compact_json(value: &Value) -> String {
    serde_json::to_string(value).unwrap_or_else(|_| "null".to_string())
}

fn json_error(error: &str) -> Output {
    Output {
        stdout: format!("{}\n", compact_json(&json!({ "error": error }))),
        stderr: String::new(),
        code: 1,
    }
}

fn skill_error(error: hive_skills::errors::SkillError) -> Output {
    Output::error(
        format!(
            "Error: {}\n  Why: {}\n  Fix: {}\n",
            error.what, error.why, error.fix
        ),
        1,
    )
}

fn registry_client(home: &Home) -> RegistryClient {
    RegistryClient::new(None, Some(home.root.join("registry_cache"))).with_fetcher(Box::new(
        |url: &str| {
            http_get(url)
                .ok()
                .map(|response| response.body.into_bytes())
        },
    ))
}

fn sub_files(base_dir: &Path) -> Map<String, Value> {
    let mut out = Map::new();
    for sub in ["scripts", "references", "assets"] {
        let Ok(entries) = std::fs::read_dir(base_dir.join(sub)) else {
            continue;
        };
        let mut files: Vec<String> = entries
            .flatten()
            .filter(|entry| {
                entry
                    .file_type()
                    .map(|kind| kind.is_file())
                    .unwrap_or(false)
            })
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        files.sort();
        if !files.is_empty() {
            out.insert(
                sub.to_string(),
                Value::Array(files.into_iter().map(Value::String).collect()),
            );
        }
    }
    out
}

/// `hive skill list [--project-dir PATH] [--json]`.
pub fn list(home: &Home, project_dir: Option<&Path>, as_json: bool) -> Result<Output, CliError> {
    list_with(home, project_dir, user_home(), as_json)
}

fn list_with(
    home: &Home,
    project_dir: Option<&Path>,
    user_home: Option<PathBuf>,
    as_json: bool,
) -> Result<Output, CliError> {
    let skills = discover(home, project_dir, user_home);
    if as_json {
        let items: Vec<Value> = skills
            .iter()
            .map(|skill| {
                json!({
                    "name": skill.name,
                    "description": skill.description,
                    "scope": skill.source_scope,
                    "location": skill.location,
                })
            })
            .collect();
        return Ok(Output::ok(format!(
            "{}\n",
            compact_json(&json!({ "skills": items }))
        )));
    }
    if skills.is_empty() {
        return Ok(Output::ok("No skills discovered.\n"));
    }
    let headers = [
        ("project", "PROJECT SKILLS"),
        ("user", "USER SKILLS"),
        ("framework", "FRAMEWORK SKILLS"),
    ];
    let mut out = String::new();
    for (scope, header) in headers {
        let scope_skills: Vec<&ParsedSkill> = skills
            .iter()
            .filter(|skill| skill.source_scope == scope)
            .collect();
        if scope_skills.is_empty() {
            continue;
        }
        out.push_str(&format!("\n{header}\n"));
        out.push_str(&format!("{}\n", "─".repeat(40)));
        for skill in scope_skills {
            out.push_str(&format!("  • {}\n", skill.name));
            out.push_str(&format!("    {}\n", skill.description));
            out.push_str(&format!("    {}\n", skill.location));
        }
    }
    Ok(Output::ok(out))
}

/// `hive skill info <name> [--project-dir PATH] [--json]`.
pub fn info(
    home: &Home,
    name: &str,
    project_dir: Option<&Path>,
    as_json: bool,
) -> Result<Output, CliError> {
    info_with(home, name, project_dir, user_home(), as_json)
}

fn info_with(
    home: &Home,
    name: &str,
    project_dir: Option<&Path>,
    user_home: Option<PathBuf>,
    as_json: bool,
) -> Result<Output, CliError> {
    let skills = discover(home, project_dir, user_home);
    if let Some(skill) = skills.into_iter().find(|skill| skill.name == name) {
        let files = sub_files(Path::new(&skill.base_dir));
        if as_json {
            let mut body = Map::new();
            body.insert("name".into(), Value::String(skill.name.clone()));
            body.insert(
                "description".into(),
                Value::String(skill.description.clone()),
            );
            body.insert("scope".into(), Value::String(skill.source_scope.clone()));
            body.insert("location".into(), Value::String(skill.location.clone()));
            body.insert("installed".into(), Value::Bool(true));
            body.insert(
                "license".into(),
                skill
                    .license
                    .clone()
                    .map(Value::String)
                    .unwrap_or(Value::Null),
            );
            body.insert(
                "compatibility".into(),
                Value::Array(
                    skill
                        .compatibility
                        .clone()
                        .unwrap_or_default()
                        .into_iter()
                        .map(Value::String)
                        .collect(),
                ),
            );
            body.insert(
                "allowed_tools".into(),
                Value::Array(
                    skill
                        .allowed_tools
                        .clone()
                        .unwrap_or_default()
                        .into_iter()
                        .map(Value::String)
                        .collect(),
                ),
            );
            let tags = skill
                .metadata
                .as_ref()
                .and_then(|metadata| metadata.get("tags"))
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            body.insert("tags".into(), Value::Array(tags));
            for (key, value) in files {
                body.insert(key, value);
            }
            return Ok(Output::ok(format!(
                "{}\n",
                compact_json(&Value::Object(body))
            )));
        }

        let mut out = format!("\n{}\n", skill.name);
        out.push_str(&format!("{}\n", "─".repeat(40)));
        out.push_str(&format!("  Description:   {}\n", skill.description));
        out.push_str(&format!("  Scope:         {}\n", skill.source_scope));
        out.push_str(&format!("  Location:      {}\n", skill.location));
        if let Some(license) = &skill.license {
            out.push_str(&format!("  License:       {license}\n"));
        }
        if let Some(compatibility) = &skill.compatibility
            && !compatibility.is_empty()
        {
            out.push_str(&format!("  Compatibility: {}\n", compatibility.join(", ")));
        }
        if let Some(allowed) = &skill.allowed_tools
            && !allowed.is_empty()
        {
            out.push_str(&format!("  Allowed tools: {}\n", allowed.join(", ")));
        }
        if let Some(tags) = skill
            .metadata
            .as_ref()
            .and_then(|metadata| metadata.get("tags"))
            .and_then(Value::as_array)
            .filter(|tags| !tags.is_empty())
        {
            let rendered: Vec<String> = tags.iter().map(py_str).collect();
            out.push_str(&format!("  Tags:          {}\n", rendered.join(", ")));
        }
        for (sub, files) in sub_files(Path::new(&skill.base_dir)) {
            let rendered: Vec<String> = files
                .as_array()
                .map(|items| items.iter().map(py_str).collect())
                .unwrap_or_default();
            let mut chars = sub.chars();
            let label = match chars.next() {
                Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
                None => sub.clone(),
            };
            out.push_str(&format!("  {label:<13}: {}\n", rendered.join(", ")));
        }
        return Ok(Output::ok(out));
    }

    let entry = registry_client(home).get_skill_entry(name);
    if let Some(entry) = entry {
        if as_json {
            return Ok(Output::ok(format!(
                "{}\n",
                compact_json(&json!({
                    "name": entry.get("name").cloned().unwrap_or_else(|| Value::String(name.to_string())),
                    "description": entry.get("description").cloned().unwrap_or_else(|| Value::String(String::new())),
                    "installed": false,
                    "version": entry.get("version").cloned().unwrap_or_else(|| Value::String("unknown".into())),
                    "author": entry.get("author").cloned().unwrap_or_else(|| Value::String("unknown".into())),
                    "trust_tier": entry.get("trust_tier").cloned().unwrap_or_else(|| Value::String("community".into())),
                    "license": entry.get("license").cloned().unwrap_or(Value::Null),
                    "tags": entry.get("tags").cloned().unwrap_or_else(|| Value::Array(Vec::new())),
                }))
            )));
        }
        let mut out = format!(
            "\n{}  (not installed)\n",
            entry
                .get("name")
                .map(py_str)
                .unwrap_or_else(|| name.to_string())
        );
        out.push_str(&format!("{}\n", "─".repeat(40)));
        out.push_str(&format!(
            "  Description:   {}\n",
            entry.get("description").map(py_str).unwrap_or_default()
        ));
        out.push_str(&format!(
            "  Version:       {}\n",
            entry
                .get("version")
                .map(py_str)
                .unwrap_or_else(|| "unknown".into())
        ));
        out.push_str(&format!(
            "  Author:        {}\n",
            entry
                .get("author")
                .map(py_str)
                .unwrap_or_else(|| "unknown".into())
        ));
        out.push_str(&format!(
            "  Trust tier:    {}\n",
            entry
                .get("trust_tier")
                .map(py_str)
                .unwrap_or_else(|| "community".into())
        ));
        if let Some(license) = entry.get("license").filter(|value| py_truthy(value)) {
            out.push_str(&format!("  License:       {}\n", py_str(license)));
        }
        if let Some(Value::Array(tags)) = entry.get("tags").filter(|value| py_truthy(value)) {
            let rendered: Vec<String> = tags.iter().map(py_str).collect();
            out.push_str(&format!("  Tags:          {}\n", rendered.join(", ")));
        }
        out.push_str(&format!("\n  Install with: hive skill install {name}\n"));
        return Ok(Output::ok(out));
    }

    Ok(if as_json {
        json_error(&format!("skill '{name}' not found locally or in registry"))
    } else {
        Output::error(
            format!("Error: skill '{name}' not found locally or in registry.\n"),
            1,
        )
    })
}

/// `hive skill init [--name NAME] [--dir PATH]`.
pub fn init(
    home: &Home,
    name: Option<&str>,
    target_dir: Option<&Path>,
) -> Result<Output, CliError> {
    let _ = home;
    let name = match name {
        Some(name) if !name.is_empty() => name.to_string(),
        _ => {
            if std::io::stdin().is_terminal() {
                let mut buffer = String::new();
                eprint!("Skill name (e.g. my-research-skill): ");
                if std::io::stdin().read_line(&mut buffer).is_err() {
                    String::new()
                } else {
                    buffer.trim().to_string()
                }
            } else {
                String::new()
            }
        }
    };
    if name.is_empty() {
        return Ok(Output::error(
            "Error: provide a skill name with --name <name>.\n",
            1,
        ));
    }
    let parent = target_dir
        .map(|path| path.canonicalize().unwrap_or_else(|_| path.to_path_buf()))
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));
    let skill_dir = parent.join(&name);
    if skill_dir.exists() {
        return Ok(Output::error(
            format!(
                "Error: directory already exists: {}\n  Choose a different --name or use --dir to place it elsewhere.\n",
                skill_dir.display()
            ),
            1,
        ));
    }
    if let Err(error) = std::fs::create_dir_all(&skill_dir) {
        return Ok(Output::error(format!("Error: {error}\n"), 1));
    }
    let skill_md = skill_dir.join("SKILL.md");
    if let Err(error) = std::fs::write(&skill_md, SKILL_MD_TEMPLATE.replace("{name}", &name)) {
        return Ok(Output::error(format!("Error: {error}\n"), 1));
    }
    Ok(Output::ok(format!(
        "✓ Created: {}\n  Next steps:\n  1. Edit SKILL.md — fill in description and instructions\n  2. Run: hive skill validate {}\n  3. Move to ~/.hive/skills/{name}/ to make it available to all agents\n",
        skill_md.display(),
        skill_md.display()
    )))
}

/// `hive skill validate <path> [--json]`.
pub fn validate(path: &Path, as_json: bool) -> Result<Output, CliError> {
    let path = if path.is_dir() {
        path.join("SKILL.md")
    } else {
        path.to_path_buf()
    };
    let result = validate_strict(&path);
    if as_json {
        let body = json!({
            "path": path.to_string_lossy(),
            "passed": result.passed,
            "errors": result.errors,
            "warnings": result.warnings,
        });
        return Ok(Output {
            stdout: format!("{}\n", compact_json(&body)),
            stderr: String::new(),
            code: if result.passed { 0 } else { 1 },
        });
    }
    let mut out = String::new();
    for warning in &result.warnings {
        out.push_str(&format!("  [WARN]  {warning}\n"));
    }
    for error in &result.errors {
        out.push_str(&format!("  [ERROR] {error}\n"));
    }
    if result.passed {
        if result.warnings.is_empty() {
            out.push_str(&format!("✓ {} — valid\n", path.display()));
        } else {
            out.push_str(&format!(
                "✓ {} — valid ({} warning(s))\n",
                path.display(),
                result.warnings.len()
            ));
        }
        Ok(Output::ok(out))
    } else {
        out.push_str(&format!(
            "✗ {} — invalid ({} error(s), {} warning(s))\n",
            path.display(),
            result.errors.len(),
            result.warnings.len()
        ));
        Ok(Output {
            stdout: out,
            stderr: String::new(),
            code: 1,
        })
    }
}

/// `hive skill remove <name> [--json]`.
pub fn remove(home: &Home, name: &str, as_json: bool) -> Result<Output, CliError> {
    let skills_dir = user_skills_dir(home);
    let removed = match remove_installed_skill(name, Some(&skills_dir)) {
        Ok(removed) => removed,
        Err(error) => return Ok(skill_error(error)),
    };
    if !removed {
        return Ok(if as_json {
            json_error(&format!("skill '{name}' not found"))
        } else {
            Output::error(
                format!(
                    "Error: skill '{name}' not found in ~/.hive/skills/.\n  Use 'hive skill list' to see installed skills.\n"
                ),
                1,
            )
        });
    }
    if as_json {
        return Ok(Output::ok(format!(
            "{}\n",
            compact_json(&json!({"name": name, "removed": true}))
        )));
    }
    Ok(Output::ok(format!("✓ Removed: {name}\n")))
}

/// `hive skill fork <name> [--name NEW] [--dir PATH] [--yes] [--project-dir PATH] [--json]`.
#[allow(clippy::too_many_arguments)]
pub fn fork(
    home: &Home,
    name: &str,
    new_name: Option<&str>,
    target_dir: Option<&Path>,
    yes: bool,
    as_json: bool,
    project_dir: Option<&Path>,
) -> Result<Output, CliError> {
    fork_with(
        home,
        name,
        new_name,
        target_dir,
        yes,
        as_json,
        project_dir,
        user_home(),
    )
}

#[allow(clippy::too_many_arguments)]
fn fork_with(
    home: &Home,
    name: &str,
    new_name: Option<&str>,
    target_dir: Option<&Path>,
    yes: bool,
    as_json: bool,
    project_dir: Option<&Path>,
    user_home_dir: Option<PathBuf>,
) -> Result<Output, CliError> {
    let skills = discover(home, project_dir, user_home_dir);
    let Some(source) = skills.into_iter().find(|skill| skill.name == name) else {
        return Ok(if as_json {
            json_error(&format!("skill '{name}' not found"))
        } else {
            Output::error(
                format!(
                    "Error: skill '{name}' not found.\n  Use 'hive skill list' to see available skills.\n"
                ),
                1,
            )
        });
    };
    let new_name = new_name
        .filter(|value| !value.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| format!("{name}-fork"));
    let target_dir = target_dir
        .map(|path| path.canonicalize().unwrap_or_else(|_| path.to_path_buf()))
        .unwrap_or_else(|| user_skills_dir(home));
    let dest = target_dir.join(&new_name);

    if !yes && !as_json {
        if !std::io::stdin().is_terminal() {
            return Ok(Output::ok("Aborted.\n"));
        }
        let mut buffer = String::new();
        eprint!("Fork '{name}' to {}? [y/N] ", dest.display());
        if std::io::stdin().read_line(&mut buffer).is_err()
            || !matches!(buffer.trim().to_ascii_lowercase().as_str(), "y" | "yes")
        {
            return Ok(Output::ok("Aborted.\n"));
        }
    }

    match fork_skill(&source, &new_name, &target_dir) {
        Ok(result) => {
            if as_json {
                Ok(Output::ok(format!(
                    "{}\n",
                    compact_json(&json!({
                        "source": name,
                        "new_name": new_name,
                        "location": result.to_string_lossy(),
                    }))
                )))
            } else {
                Ok(Output::ok(format!(
                    "✓ Forked '{name}' → '{new_name}'\n  Location: {}\n  Edit SKILL.md to customise, then run: hive skill validate\n",
                    result.display()
                )))
            }
        }
        Err(error) => Ok(skill_error(error)),
    }
}

/// `hive skill search <query> [--json]`.
pub fn search(home: &Home, query: &str, as_json: bool) -> Result<Output, CliError> {
    let client = registry_client(home);
    if client.fetch_index(false).is_none() {
        return Ok(if as_json {
            Output::ok(format!(
                "{}\n",
                compact_json(&json!({
                    "error": "registry unavailable",
                    "query": query,
                    "fix": "hive skill install --from <url>",
                }))
            ))
        } else {
            Output::error(
                format!(
                    "Error: registry unavailable — cannot search for '{query}'.\n  Install from a git URL directly: hive skill install --from <url>\n"
                ),
                1,
            )
        });
    }
    let results = client.search(query);
    if as_json {
        let items: Vec<Value> = results
            .iter()
            .map(|entry| {
                json!({
                    "name": entry.get("name").cloned().unwrap_or_else(|| Value::String(String::new())),
                    "description": entry.get("description").cloned().unwrap_or_else(|| Value::String(String::new())),
                    "trust_tier": entry.get("trust_tier").cloned().unwrap_or_else(|| Value::String("community".into())),
                    "tags": entry.get("tags").cloned().unwrap_or_else(|| Value::Array(Vec::new())),
                })
            })
            .collect();
        return Ok(Output::ok(format!(
            "{}\n",
            compact_json(&json!({"query": query, "results": items}))
        )));
    }
    if results.is_empty() {
        return Ok(Output::ok(format!("No skills found matching '{query}'.\n")));
    }
    let mut out = format!("\n{} result(s) for '{query}':\n\n", results.len());
    for entry in results {
        let name = entry.get("name").map(py_str).unwrap_or_default();
        let tier = entry
            .get("trust_tier")
            .map(py_str)
            .unwrap_or_else(|| "community".to_string());
        let description = entry.get("description").map(py_str).unwrap_or_default();
        out.push_str(&format!("  • {name}  [{tier}]\n    {description}\n\n"));
    }
    Ok(Output::ok(out))
}

/// `hive skill update [name] [--json]`.
pub fn update(home: &Home, name: Option<&str>, as_json: bool) -> Result<Output, CliError> {
    let client = registry_client(home);
    let Some(name) = name.filter(|value| !value.is_empty()) else {
        let index = client.fetch_index(true);
        let Some(index) = index else {
            return Ok(if as_json {
                Output::ok(format!(
                    "{}\n",
                    compact_json(&json!({
                        "status": "unavailable",
                        "warning": "registry unavailable — could not refresh cache",
                    }))
                ))
            } else {
                Output::error(
                    "Warning: registry unavailable — could not refresh cache.\n",
                    0,
                )
            });
        };
        let count = index
            .get("skills")
            .and_then(Value::as_array)
            .map(Vec::len)
            .unwrap_or(0);
        return Ok(if as_json {
            Output::ok(format!(
                "{}\n",
                compact_json(&json!({"status": "refreshed", "skill_count": count}))
            ))
        } else {
            Output::ok(format!("✓ Registry cache updated ({count} skills).\n"))
        });
    };

    let entry = match client.get_skill_entry(name) {
        Some(entry) => entry,
        None => {
            return Ok(if as_json {
                json_error(&format!("skill '{name}' not found in registry"))
            } else {
                Output::error(
                    format!(
                        "Error: skill '{name}' not found in registry — cannot update.\n  Check your network connection or verify the skill name.\n"
                    ),
                    1,
                )
            });
        }
    };
    let registry_version = entry.get("version").map(py_str);
    let installed_skill_md = user_skills_dir(home).join(name).join("SKILL.md");
    if installed_skill_md.exists()
        && let Some(installed_version) = read_version(&installed_skill_md)
        && Some(installed_version.clone()) == registry_version
    {
        return Ok(if as_json {
            Output::ok(format!(
                "{}\n",
                compact_json(&json!({
                    "name": name,
                    "status": "up_to_date",
                    "version": registry_version,
                }))
            ))
        } else {
            Output::ok(format!(
                "✓ '{name}' is already at version {}.\n",
                registry_version.unwrap_or_default()
            ))
        });
    }

    let _ = remove_installed_skill(name, Some(&user_skills_dir(home)));
    match install_from_registry(&entry, Some(&user_skills_dir(home)), None) {
        Ok(dest) => {
            let version = registry_version.unwrap_or_else(|| "unknown".to_string());
            let output = if as_json {
                Output::ok(format!(
                    "{}\n",
                    compact_json(&json!({
                        "name": name,
                        "status": "updated",
                        "version": version,
                        "location": dest.to_string_lossy(),
                    }))
                ))
            } else {
                Output::ok(format!(
                    "✓ Updated '{name}' to version {version}.\n  Location: {}\n",
                    dest.display()
                ))
            };
            Ok(output)
        }
        Err(error) => Ok(skill_error(error)),
    }
}

fn read_version(skill_md: &Path) -> Option<String> {
    let content = std::fs::read_to_string(skill_md).ok()?;
    let mut parts = content.splitn(3, "---");
    let _ = parts.next()?;
    let frontmatter = parts.next()?;
    let parsed = serde_yaml::from_str::<Value>(frontmatter).ok()?;
    parsed
        .get("version")
        .map(py_str)
        .filter(|value| !value.is_empty())
}

/// `hive skill install ...`.
#[allow(clippy::too_many_arguments)]
pub fn install(
    home: &Home,
    name_or_url: Option<&str>,
    version: Option<&str>,
    from_url: Option<&str>,
    pack: Option<&str>,
    install_name: Option<&str>,
    as_json: bool,
) -> Result<Output, CliError> {
    let target_dir = user_skills_dir(home);

    if let Some(pack) = pack.filter(|value| !value.is_empty()) {
        return install_pack(home, pack, &target_dir, version, as_json);
    }

    if let Some(url) = from_url.filter(|value| !value.is_empty()) {
        let skill_name = install_name
            .filter(|value| !value.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| derive_name_from_url(url));
        match install_from_git(url, &skill_name, None, version, Some(&target_dir)) {
            Ok(dest) => {
                return Ok(if as_json {
                    Output::ok(format!(
                        "{}\n",
                        compact_json(
                            &json!({"name": skill_name, "location": dest.to_string_lossy()})
                        )
                    ))
                } else {
                    Output::ok(format!(
                        "✓ Installed: {skill_name}\n  Location: {}\n",
                        dest.display()
                    ))
                });
            }
            Err(error) => return Ok(skill_error(error)),
        }
    }

    if let Some(name) = name_or_url.filter(|value| !value.is_empty()) {
        let install_name = install_name
            .filter(|value| !value.is_empty())
            .unwrap_or(name);
        let client = registry_client(home);
        let Some(entry) = client.get_skill_entry(name) else {
            return Ok(if as_json {
                Output::ok(format!(
                    "{}\n",
                    compact_json(&json!({
                        "error": format!("skill '{name}' not found in registry"),
                        "why": "Registry may be unavailable or skill name is incorrect.",
                        "fix": "hive skill install --from <url>",
                    }))
                ))
            } else {
                Output::error(
                    format!(
                        "Error: skill '{name}' not found in registry.\n  The registry may be unavailable, or the skill name is incorrect.\n  Install from a git URL directly: hive skill install --from <url>\n"
                    ),
                    1,
                )
            });
        };
        return match install_from_registry(&entry, Some(&target_dir), version) {
            Ok(dest) => Ok(if as_json {
                Output::ok(format!(
                    "{}\n",
                    compact_json(
                        &json!({"name": install_name, "location": dest.to_string_lossy()})
                    )
                ))
            } else {
                Output::ok(format!(
                    "✓ Installed: {install_name}\n  Location: {}\n",
                    dest.display()
                ))
            }),
            Err(error) => Ok(skill_error(error)),
        };
    }

    Ok(if as_json {
        Output::ok(format!(
            "{}\n",
            compact_json(&json!({
                "error": "No install target specified",
                "why": "Provide a skill name, --from <url>, or --pack <name>.",
                "fix": "hive skill install --help",
            }))
        ))
    } else {
        Output::error(
            "Error: specify a skill name, --from <url>, or --pack <name>.\n  Usage: hive skill install <name>\n         hive skill install --from <git-url>\n         hive skill install --pack <pack-name>\n",
            1,
        )
    })
}

fn install_pack(
    home: &Home,
    pack: &str,
    target_dir: &Path,
    version: Option<&str>,
    as_json: bool,
) -> Result<Output, CliError> {
    let client = registry_client(home);
    let Some(skill_names) = client.get_pack(pack) else {
        return Ok(Output::error(
            format!(
                "Error: pack '{pack}' not found in registry.\n  The registry may be unavailable. Check your network connection.\n"
            ),
            1,
        ));
    };
    if skill_names.is_empty() {
        return Ok(Output::error(
            format!("Warning: pack '{pack}' contains no skills.\n"),
            0,
        ));
    }
    let mut out = format!(
        "Installing pack '{pack}' ({} skills) ...\n",
        skill_names.len()
    );
    let mut errors = 0;
    for name in &skill_names {
        let Some(entry) = client.get_skill_entry(name) else {
            out.push_str(&format!("  ✗ {name} — not found in registry, skipping\n"));
            errors += 1;
            continue;
        };
        match install_from_registry(&entry, Some(target_dir), version) {
            Ok(dest) => out.push_str(&format!("  ✓ {name} → {}\n", dest.display())),
            Err(error) => {
                out.push_str(&format!("  ✗ {name} — {error}\n"));
                errors += 1;
            }
        }
    }
    out.push('\n');
    if errors == 0 {
        out.push_str(&format!("✓ Pack '{pack}' installed successfully.\n"));
    } else {
        out.push_str(&format!(
            "✗ Pack install completed with {errors} error(s).\n"
        ));
    }
    let _ = as_json;
    Ok(Output {
        stdout: out,
        stderr: String::new(),
        code: if errors == 0 { 0 } else { 1 },
    })
}

fn derive_name_from_url(url: &str) -> String {
    let trimmed = url.trim_end_matches('/');
    let last = trimmed.rsplit('/').next().unwrap_or(trimmed);
    last.strip_suffix(".git").unwrap_or(last).to_string()
}

/// `hive skill trust <project_path>`.
pub fn trust(home: &Home, project_path: &Path) -> Result<Output, CliError> {
    let project_path = project_path
        .canonicalize()
        .unwrap_or_else(|_| project_path.to_path_buf());
    if !project_path.exists() {
        return Ok(Output::error(
            format!("Error: path does not exist: {}\n", project_path.display()),
            1,
        ));
    }
    if !project_path.join(".git").exists() {
        return Ok(Output::error(
            format!(
                "Error: {} is not a git repository (no .git directory).\n",
                project_path.display()
            ),
            1,
        ));
    }
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(&project_path)
        .args(["remote", "get-url", "origin"])
        .output();
    let output = match output {
        Ok(output) if output.status.success() => output,
        Ok(_) => {
            return Ok(Output::error(
                "Error: no remote 'origin' configured in this repository.\n",
                1,
            ));
        }
        Err(error) => {
            return Ok(Output::error(
                format!("Error reading git remote: {error}\n"),
                1,
            ));
        }
    };
    let remote_url = String::from_utf8_lossy(&output.stdout).trim().to_string();
    let repo_key = normalize_remote_url(&remote_url);
    let store = TrustedRepoStore::new(home.trusted_repos_file());
    if let Err(error) = store.trust(&repo_key, &project_path.to_string_lossy()) {
        return Ok(Output::error(
            format!("Error saving trusted repository: {error}\n"),
            1,
        ));
    }
    if let Err(error) = store.save() {
        return Ok(Output::error(
            format!("Error saving trusted repository: {error}\n"),
            1,
        ));
    }
    Ok(Output::ok(format!(
        "✓ Trusted: {repo_key}\n  Stored in ~/.hive/trusted_repos.json\n  Skills from this repository will load without prompting in future runs.\n"
    )))
}

/// `hive skill doctor [name] [--defaults] [--project-dir PATH] [--json]`.
pub fn doctor(
    home: &Home,
    name: Option<&str>,
    defaults_only: bool,
    project_dir: Option<&Path>,
    as_json: bool,
) -> Result<Output, CliError> {
    doctor_with(home, name, defaults_only, project_dir, user_home(), as_json)
}

fn doctor_report(skill_name: &str, skill_md: &Path, scope: &str) -> Map<String, Value> {
    let parsed = parse_skill_md(skill_md, scope);
    let mut errors: Vec<Value> = Vec::new();
    let mut warnings: Vec<Value> = Vec::new();
    let mut report = Map::new();
    report.insert("name".into(), Value::String(skill_name.to_string()));
    report.insert("scope".into(), Value::String(scope.to_string()));
    let Some(parsed) = parsed else {
        errors.push(Value::String(format!(
            "SKILL.md not parseable: {}",
            skill_md.display()
        )));
        report.insert("parseable".into(), Value::Bool(false));
        report.insert("errors".into(), Value::Array(errors));
        report.insert("warnings".into(), Value::Array(warnings));
        return report;
    };
    report.insert("parseable".into(), Value::Bool(true));
    let base_dir = skill_md.parent().unwrap_or(Path::new("."));

    if let Ok(entries) = std::fs::read_dir(base_dir.join("scripts")) {
        let mut scripts: Vec<_> = entries
            .flatten()
            .filter(|entry| {
                entry
                    .file_type()
                    .map(|kind| kind.is_file())
                    .unwrap_or(false)
            })
            .collect();
        scripts.sort_by_key(|entry| entry.file_name());
        for script in scripts {
            if !is_executable(&script.path()) {
                errors.push(Value::String(format!(
                    "Script not executable: {}  (run: chmod +x {})",
                    script.file_name().to_string_lossy(),
                    script.file_name().to_string_lossy()
                )));
            }
        }
    }
    if let Ok(entries) = std::fs::read_dir(base_dir.join("references")) {
        let mut refs: Vec<_> = entries
            .flatten()
            .filter(|entry| {
                entry
                    .file_type()
                    .map(|kind| kind.is_file())
                    .unwrap_or(false)
            })
            .collect();
        refs.sort_by_key(|entry| entry.file_name());
        for reference in refs {
            if std::fs::File::open(reference.path()).is_err() {
                errors.push(Value::String(format!(
                    "Reference not readable: {}",
                    reference.file_name().to_string_lossy()
                )));
            }
        }
    }
    if let Some(tools) = &parsed.allowed_tools {
        for tool in tools {
            let tool_name = tool
                .split('/')
                .next_back()
                .unwrap_or(tool)
                .split('(')
                .next()
                .unwrap_or(tool)
                .trim();
            if !tool_name.is_empty() && !command_exists(tool_name) {
                warnings.push(Value::String(format!(
                    "Tool not found in PATH: {tool_name}  (may be an MCP tool — OK)"
                )));
            }
        }
    }
    report.insert("errors".into(), Value::Array(errors));
    report.insert("warnings".into(), Value::Array(warnings));
    report
}

fn is_executable(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(path)
            .map(|metadata| metadata.permissions().mode() & 0o111 != 0)
            .unwrap_or(false)
    }
    #[cfg(not(unix))]
    {
        path.exists()
    }
}

fn command_exists(name: &str) -> bool {
    std::env::var_os("PATH").is_some_and(|paths| {
        std::env::split_paths(&paths).any(|dir| {
            let candidate = dir.join(name);
            candidate.is_file()
        })
    })
}

fn doctor_with(
    home: &Home,
    name: Option<&str>,
    defaults_only: bool,
    project_dir: Option<&Path>,
    user_home_dir: Option<PathBuf>,
    as_json: bool,
) -> Result<Output, CliError> {
    if defaults_only {
        let bundled_root = home.cache_dir().join("skills").join("bundled");
        let dirs = bundled::ensure_bundled(&bundled_root)
            .map_err(|error| CliError::Message(error.to_string()))?;
        let mut reports = Vec::new();
        let mut out = String::new();
        if !as_json {
            out.push_str("\nFRAMEWORK DEFAULT SKILLS\n");
            out.push_str(&format!("{}\n", "─".repeat(40)));
        }
        for &(skill_name, dir_name) in DEFAULT_SKILL_REGISTRY {
            let skill_md = dirs.default_skills.join(dir_name).join("SKILL.md");
            let report = doctor_report(skill_name, &skill_md, "framework");
            if !as_json {
                let errors = report
                    .get("errors")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                for error in &errors {
                    out.push_str(&format!("  ✗ {}\n", py_str(error)));
                }
                if errors.is_empty() {
                    out.push_str("  ✓ No issues\n");
                }
            }
            reports.push(Value::Object(report));
        }
        if as_json {
            let total_errors: usize = reports
                .iter()
                .map(|report| {
                    report
                        .get("errors")
                        .and_then(Value::as_array)
                        .map(Vec::len)
                        .unwrap_or(0)
                })
                .sum();
            return Ok(Output {
                stdout: format!(
                    "{}\n",
                    compact_json(&json!({"skills": reports, "total_errors": total_errors}))
                ),
                stderr: String::new(),
                code: if total_errors == 0 { 0 } else { 1 },
            });
        }
        return Ok(Output {
            stdout: out,
            stderr: String::new(),
            code: 0,
        });
    }

    let skills = discover(home, project_dir, user_home_dir);
    let skills: Vec<ParsedSkill> = match name {
        Some(name) => skills
            .into_iter()
            .filter(|skill| skill.name == name)
            .collect(),
        None => skills,
    };
    if skills.is_empty() {
        return Ok(if as_json {
            Output::ok(format!(
                "{}\n",
                compact_json(&json!({"skills": [], "total_errors": 0}))
            ))
        } else {
            Output::ok("No skills discovered.\n")
        });
    }
    let mut reports = Vec::new();
    let mut out = String::new();
    for skill in &skills {
        let report = doctor_report(&skill.name, Path::new(&skill.location), &skill.source_scope);
        if !as_json {
            out.push_str(&format!(
                "\nChecking skill: {}  [{}]\n",
                skill.name, skill.source_scope
            ));
            let errors = report
                .get("errors")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            for error in &errors {
                out.push_str(&format!("  ✗ {}\n", py_str(error)));
            }
            if errors.is_empty() {
                out.push_str("  ✓ SKILL.md parseable\n");
            }
        }
        reports.push(Value::Object(report));
    }
    let total_errors: usize = reports
        .iter()
        .map(|report| {
            report
                .get("errors")
                .and_then(Value::as_array)
                .map(Vec::len)
                .unwrap_or(0)
        })
        .sum();
    if as_json {
        return Ok(Output {
            stdout: format!(
                "{}\n",
                compact_json(&json!({"skills": reports, "total_errors": total_errors}))
            ),
            stderr: String::new(),
            code: if total_errors == 0 { 0 } else { 1 },
        });
    }
    out.push('\n');
    if total_errors == 0 {
        out.push_str("✓ All skills healthy.\n");
    } else {
        out.push_str(&format!("✗ {total_errors} error(s) found.\n"));
    }
    Ok(Output {
        stdout: out,
        stderr: String::new(),
        code: if total_errors == 0 { 0 } else { 1 },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn home() -> (tempfile::TempDir, Home) {
        let dir = tempfile::tempdir().unwrap();
        let home = Home::new(dir.path().join("hive"));
        std::fs::create_dir_all(home.root.join("skills")).unwrap();
        (dir, home)
    }

    fn write_skill(home: &Home, name: &str, description: &str) -> PathBuf {
        let dir = home.root.join("skills").join(name);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("SKILL.md"),
            format!(
                "---\nname: {name}\ndescription: {description}\nversion: 1.0.0\nlicense: MIT\n---\n\n# Body\n"
            ),
        )
        .unwrap();
        dir
    }

    #[test]
    fn list_discovers_user_skills_and_json_shape() {
        let (dir, home) = home();
        write_skill(&home, "alpha-skill", "Alpha description");
        let project = dir.path().join("project");
        std::fs::create_dir_all(&project).unwrap();
        let output =
            list_with(&home, Some(&project), Some(dir.path().to_path_buf()), true).unwrap();
        let parsed: Value = serde_json::from_str(output.stdout.trim()).unwrap();
        let skills = parsed["skills"].as_array().unwrap();
        let alpha = skills
            .iter()
            .find(|skill| skill["name"] == "alpha-skill")
            .unwrap();
        assert_eq!(alpha["description"], "Alpha description");
        assert_eq!(alpha["scope"], "user");
        assert!(alpha["location"].as_str().unwrap().ends_with("SKILL.md"));
    }

    #[test]
    fn info_json_reports_installed_and_subdirectories() {
        let (dir, home) = home();
        let skill_dir = write_skill(&home, "alpha-skill", "Alpha description");
        std::fs::create_dir_all(skill_dir.join("scripts")).unwrap();
        std::fs::write(skill_dir.join("scripts").join("run.sh"), "#!/bin/sh\n").unwrap();
        let project = dir.path().join("project");
        std::fs::create_dir_all(&project).unwrap();
        let output = info_with(
            &home,
            "alpha-skill",
            Some(&project),
            Some(dir.path().to_path_buf()),
            true,
        )
        .unwrap();
        let parsed: Value = serde_json::from_str(output.stdout.trim()).unwrap();
        assert_eq!(parsed["installed"], Value::Bool(true));
        assert_eq!(parsed["license"], "MIT");
        assert_eq!(parsed["scripts"], json!(["run.sh"]));
        assert_eq!(parsed["compatibility"], json!([]));
    }

    #[test]
    fn info_missing_is_error() {
        let (dir, home) = home();
        let project = dir.path().join("project");
        std::fs::create_dir_all(&project).unwrap();
        let output = info_with(
            &home,
            "missing",
            Some(&project),
            Some(dir.path().to_path_buf()),
            true,
        )
        .unwrap();
        assert_eq!(output.code, 1);
        let parsed: Value = serde_json::from_str(output.stdout.trim()).unwrap();
        assert_eq!(
            parsed["error"],
            "skill 'missing' not found locally or in registry"
        );
    }

    #[test]
    fn init_scaffolds_skill_md() {
        let (dir, home) = home();
        let target = dir.path().join("scaffold");
        std::fs::create_dir_all(&target).unwrap();
        let output = init(&home, Some("new-skill"), Some(&target)).unwrap();
        assert_eq!(output.code, 0);
        let skill_md = target.join("new-skill").join("SKILL.md");
        assert!(skill_md.is_file());
        let text = std::fs::read_to_string(skill_md).unwrap();
        assert!(text.contains("name: new-skill"));
    }

    #[test]
    fn init_existing_directory_fails() {
        let (dir, home) = home();
        let target = dir.path().join("scaffold");
        std::fs::create_dir_all(target.join("dup")).unwrap();
        let output = init(&home, Some("dup"), Some(&target)).unwrap();
        assert_eq!(output.code, 1);
        assert!(output.stderr.contains("directory already exists"));
    }

    #[test]
    fn validate_accepts_and_rejects() {
        let (dir, home) = home();
        let skill_dir = write_skill(&home, "alpha-skill", "Alpha description");
        let output = validate(&skill_dir, true).unwrap();
        assert_eq!(output.code, 0);
        let parsed: Value = serde_json::from_str(output.stdout.trim()).unwrap();
        assert_eq!(parsed["passed"], Value::Bool(true));

        let broken = dir.path().join("broken");
        std::fs::create_dir_all(&broken).unwrap();
        std::fs::write(broken.join("SKILL.md"), "no frontmatter").unwrap();
        let output = validate(&broken, false).unwrap();
        assert_eq!(output.code, 1);
        assert!(output.stdout.contains("✗"));
    }

    #[test]
    fn remove_reports_missing_and_removes() {
        let (_dir, home) = home();
        let output = remove(&home, "missing", true).unwrap();
        assert_eq!(output.code, 1);
        let parsed: Value = serde_json::from_str(output.stdout.trim()).unwrap();
        assert_eq!(parsed["error"], "skill 'missing' not found");

        write_skill(&home, "alpha-skill", "Alpha description");
        let output = remove(&home, "alpha-skill", false).unwrap();
        assert_eq!(output.stdout, "✓ Removed: alpha-skill\n");
        assert!(!home.root.join("skills").join("alpha-skill").exists());
    }

    #[test]
    fn fork_copies_skill_with_new_name() {
        let (dir, home) = home();
        write_skill(&home, "alpha-skill", "Alpha description");
        let project = dir.path().join("project");
        std::fs::create_dir_all(&project).unwrap();
        let target = dir.path().join("forks");
        let output = fork_with(
            &home,
            "alpha-skill",
            Some("beta-skill"),
            Some(&target),
            true,
            true,
            Some(&project),
            Some(dir.path().to_path_buf()),
        )
        .unwrap();
        assert_eq!(output.code, 0);
        let parsed: Value = serde_json::from_str(output.stdout.trim()).unwrap();
        assert_eq!(parsed["source"], "alpha-skill");
        assert_eq!(parsed["new_name"], "beta-skill");
        assert!(target.join("beta-skill").join("SKILL.md").is_file());
    }

    #[test]
    fn trust_rejects_non_git_directory() {
        let (dir, home) = home();
        let project = dir.path().join("project");
        std::fs::create_dir_all(&project).unwrap();
        let output = trust(&home, &project).unwrap();
        assert_eq!(output.code, 1);
        assert!(output.stderr.contains("not a git repository"));

        let missing = dir.path().join("missing");
        let output = trust(&home, &missing).unwrap();
        assert_eq!(output.code, 1);
        assert!(output.stderr.contains("path does not exist"));
    }

    #[test]
    fn doctor_defaults_reports_bundled_skills() {
        let (_dir, home) = home();
        let output = doctor(&home, None, true, None, true).unwrap();
        let parsed: Value = serde_json::from_str(output.stdout.trim()).unwrap();
        assert!(!parsed["skills"].as_array().unwrap().is_empty());
        assert!(parsed.get("total_errors").is_some());
    }

    #[test]
    fn derive_name_strips_git_suffix() {
        assert_eq!(
            derive_name_from_url("github.com/org/deep-research.git"),
            "deep-research"
        );
        assert_eq!(derive_name_from_url("github.com/org/skills/"), "skills");
    }
}
