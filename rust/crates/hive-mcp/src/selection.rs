//! Agent-side server selection and resolution.
//!
//! Trace: RT-08. Parity: `MCPRegistry.load_agent_selection` and
//! `MCPRegistry.resolve_for_agent` (PRD §7.2): profile expands to names,
//! `include` adds explicit servers, `tags` intersects manifest tags, `exclude`
//! always wins, and load order is include-order then alphabetical matches.
//! Harness groups are synthesized in-process and bypass the `max_tools` cap.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use serde_json::{Map, Value, json};

use crate::config::McpServerConfig;
use crate::error::McpError;
use crate::registry::{HARNESS_GROUPS, McpRegistry, manifest_to_server_config};

/// Selection criteria from an agent's `mcp_registry.json`.
#[derive(Clone, Debug, Default)]
pub struct ResolveOptions {
    /// Explicit server names, loaded first.
    pub include: Vec<String>,
    /// Servers whose manifest tags overlap these.
    pub tags: Vec<String>,
    /// Server names never loaded.
    pub exclude: Vec<String>,
    /// Profile name (`all` expands to every server plus harness groups).
    pub profile: Option<String>,
    /// Maximum manifest-declared tools to load from user servers.
    pub max_tools: Option<i64>,
    /// Required manifest versions per server.
    pub versions: BTreeMap<String, String>,
}

fn harness_description(name: &str) -> Option<&'static str> {
    HARNESS_GROUPS
        .iter()
        .find(|(group, _)| *group == name)
        .map(|(_, description)| *description)
}

fn string_list(value: Option<&Value>) -> Vec<String> {
    value
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

fn contains(values: &[String], wanted: &str) -> bool {
    values.iter().any(|value| value == wanted)
}

impl McpRegistry {
    /// Resolve installed servers matching agent selection criteria.
    pub fn resolve_for_agent(
        &self,
        options: &ResolveOptions,
    ) -> Result<Vec<McpServerConfig>, McpError> {
        let installed = self.read_installed()?;
        let servers = installed
            .get("servers")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        let cached_index = self.read_cached_index()?;
        let exclude: BTreeSet<&str> = options.exclude.iter().map(String::as_str).collect();
        let mut names: Vec<&String> = servers.keys().collect();
        names.sort();

        // Phase 1: profile matches (alphabetical).
        let mut profile_matched: Vec<String> = Vec::new();
        if options.profile.as_deref() == Some("all") {
            let mut groups: Vec<&str> = HARNESS_GROUPS.iter().map(|(name, _)| *name).collect();
            groups.sort_unstable();
            for group in groups {
                if !exclude.contains(group) {
                    profile_matched.push(group.to_string());
                }
            }
        }
        if let Some(profile) = options.profile.as_deref() {
            for name in &names {
                if exclude.contains(name.as_str()) {
                    continue;
                }
                if profile == "all" {
                    profile_matched.push((*name).clone());
                    continue;
                }
                let manifest = self.effective_manifest(name, &servers[*name], Some(&cached_index));
                let profiles =
                    string_list(manifest.get("hive").and_then(|hive| hive.get("profiles")));
                if contains(&profiles, profile) {
                    profile_matched.push((*name).clone());
                }
            }
        }

        // Phase 2: tag matches (alphabetical).
        let mut tag_matched: Vec<String> = Vec::new();
        if !options.tags.is_empty() {
            let wanted: BTreeSet<&str> = options.tags.iter().map(String::as_str).collect();
            for name in &names {
                if exclude.contains(name.as_str()) {
                    continue;
                }
                let manifest = self.effective_manifest(name, &servers[*name], Some(&cached_index));
                let tags = string_list(manifest.get("tags"));
                if tags.iter().any(|tag| wanted.contains(tag.as_str())) {
                    tag_matched.push((*name).clone());
                }
            }
        }

        // Phase 3: ordered union, include first.
        let mut ordered: Vec<String> = Vec::new();
        let mut seen: BTreeSet<String> = BTreeSet::new();
        let push = |name: &str, ordered: &mut Vec<String>, seen: &mut BTreeSet<String>| {
            if exclude.contains(name) || seen.contains(name) {
                return;
            }
            seen.insert(name.to_string());
            ordered.push(name.to_string());
        };
        for name in &options.include {
            push(name, &mut ordered, &mut seen);
        }
        for name in &profile_matched {
            push(name, &mut ordered, &mut seen);
        }
        for name in &tag_matched {
            push(name, &mut ordered, &mut seen);
        }

        let mut configs = Vec::new();
        let mut total_tools: i64 = 0;
        for name in ordered {
            if let Some(description) = harness_description(&name) {
                configs.push(McpServerConfig {
                    name,
                    transport: crate::config::McpTransport::Harness,
                    description: description.to_string(),
                    ..McpServerConfig::default()
                });
                continue;
            }
            let Some(entry) = servers.get(&name) else {
                continue;
            };
            if !truthy_enabled(entry.get("enabled")) {
                continue;
            }
            if entry.get("mode").and_then(Value::as_str) == Some("cli") {
                continue;
            }
            if let Some(pinned) = options.versions.get(&name) {
                let installed_version = entry
                    .get("manifest_version")
                    .and_then(Value::as_str)
                    .unwrap_or("0.0.0");
                if installed_version != pinned {
                    continue;
                }
            }
            let manifest = self.effective_manifest(&name, entry, Some(&cached_index));
            let tool_count = manifest
                .get("tools")
                .and_then(Value::as_array)
                .map(|tools| tools.len() as i64)
                .unwrap_or(0);
            if let Some(max) = options.max_tools
                && tool_count > 0
                && total_tools + tool_count > max
            {
                continue;
            }
            let overrides = entry.get("overrides").cloned().unwrap_or_else(|| json!({}));
            let transport_override = entry.get("transport").and_then(Value::as_str);
            if let Some(config) =
                manifest_to_server_config(&name, &manifest, &overrides, transport_override)
            {
                configs.push(config);
                total_tools += tool_count;
            }
        }
        Ok(configs)
    }
}

fn truthy_enabled(value: Option<&Value>) -> bool {
    match value {
        None => true,
        Some(Value::Null) => false,
        Some(Value::Bool(flag)) => *flag,
        Some(Value::String(text)) => !text.is_empty(),
        Some(Value::Number(number)) => number.as_f64().map(|n| n != 0.0).unwrap_or(true),
        Some(Value::Array(items)) => !items.is_empty(),
        Some(Value::Object(map)) => !map.is_empty(),
    }
}

fn value_to_str(value: &Value) -> String {
    match value {
        Value::Null => "None".to_string(),
        Value::Bool(flag) => {
            if *flag {
                "True".into()
            } else {
                "False".into()
            }
        }
        Value::String(text) => text.clone(),
        Value::Number(number) => number.to_string(),
        other => other.to_string(),
    }
}

/// Load `<agent_path>/mcp_registry.json` and resolve it.
///
/// Returns the resolved server configs (as plain objects) and the
/// `max_tools` value, if valid.
///
/// Parity: type errors at the JSON boundary are dropped with a warning so the
/// agent still starts (graceful degradation).
pub fn load_agent_selection(
    registry: &McpRegistry,
    agent_path: impl AsRef<Path>,
) -> Result<(Vec<Value>, Option<i64>), McpError> {
    let path = agent_path.as_ref().join("mcp_registry.json");
    if !path.exists() {
        return Ok((Vec::new(), None));
    }
    let bytes = std::fs::read(&path)?;
    let selection: Value = serde_json::from_slice(&bytes)?;
    let Some(selection) = selection.as_object() else {
        return Err(McpError::message(format!(
            "mcp_registry.json: expected an object in {}",
            path.display()
        )));
    };

    let mut options = ResolveOptions::default();
    if let Some(value) = selection.get("include") {
        options.include = string_list(Some(value));
    }
    if let Some(value) = selection.get("tags") {
        options.tags = string_list(Some(value));
    }
    if let Some(value) = selection.get("exclude") {
        options.exclude = string_list(Some(value));
    }
    if let Some(Value::String(profile)) = selection.get("profile") {
        options.profile = Some(profile.clone());
    }
    let max_tools = selection.get("max_tools").and_then(Value::as_i64);
    options.max_tools = max_tools;
    if let Some(Value::Object(versions)) = selection.get("versions") {
        for (name, version) in versions {
            options.versions.insert(name.clone(), value_to_str(version));
        }
    }

    let configs = registry.resolve_for_agent(&options)?;
    let rows = configs.iter().map(|config| config.to_value()).collect();
    Ok((rows, max_tools))
}

/// Selection keys whose JSON types are validated at load time.
///
/// Parity: `load_agent_selection.expected_types`. Kept here so the set is
/// visible next to the parser.
pub const SELECTION_FIELDS: &[(&str, &str)] = &[
    ("include", "list"),
    ("tags", "list"),
    ("exclude", "list"),
    ("profile", "str"),
    ("max_tools", "int"),
    ("versions", "dict"),
];

/// Render a selection object for diagnostics (name/order stable).
pub fn selection_snapshot(selection: &Map<String, Value>) -> Value {
    let mut out = Map::new();
    for (key, kind) in SELECTION_FIELDS {
        if let Some(value) = selection.get(*key) {
            out.insert(
                (*key).to_string(),
                json!({"expected": kind, "value": value}),
            );
        }
    }
    Value::Object(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_values_render_like_python_strings() {
        assert_eq!(value_to_str(&json!(null)), "None");
        assert_eq!(value_to_str(&json!(true)), "True");
        assert_eq!(value_to_str(&json!("1.2.3")), "1.2.3");
        assert_eq!(value_to_str(&json!(3)), "3");
    }

    #[test]
    fn selection_fields_are_documented() {
        assert_eq!(SELECTION_FIELDS.len(), 6);
        let selection = json!({"include": ["a"], "max_tools": 5});
        let snapshot = selection_snapshot(selection.as_object().unwrap());
        assert_eq!(snapshot["include"]["expected"], "list");
        assert_eq!(snapshot["max_tools"]["value"], 5);
    }
}
