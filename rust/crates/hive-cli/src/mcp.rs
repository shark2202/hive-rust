//! `hive mcp ...` — MCP server registry management.
//!
//! Trace: CLI-04. Parity: `framework/loader/mcp_registry_cli.py`; reference
//! `go_hive/go-hive/internal/cli` MCP commands. The registry state, install
//! and health checks live in `hive-mcp`; this module renders the CLI.
//!
//! `hive mcp run` delegates to `mcp2cli`, which is not part of the Rust
//! deliverable, so it returns an explicit not-implemented error (exit 2).

use std::collections::BTreeMap;
use std::path::Path;

use hive_home::Home;
use hive_mcp::registry::{AddLocalOptions, HealthReport, InstallOptions, McpRegistry};
use serde_json::{Map, Value, json};

use crate::CliError;
use crate::util::{Output, block_on, json_pretty, py_str, py_truthy};

fn registry(home: &Home) -> Result<McpRegistry, CliError> {
    let registry = McpRegistry::at_home(home);
    registry
        .initialize()
        .map_err(|error| CliError::Message(error.to_string()))?;
    Ok(registry)
}

fn mask_overrides(overrides: Option<&Value>) -> Value {
    let mut masked = Map::new();
    for bucket in ["env", "headers"] {
        let mut merged = Map::new();
        if let Some(map) = overrides
            .and_then(|value| value.get(bucket))
            .and_then(Value::as_object)
        {
            for key in map.keys() {
                merged.insert(key.clone(), Value::String("<set>".into()));
            }
        }
        masked.insert(bucket.to_string(), Value::Object(merged));
    }
    Value::Object(masked)
}

fn safe_entry(entry: &Value) -> Value {
    let mut safe = entry.clone();
    if let Value::Object(map) = &mut safe {
        let overrides = mask_overrides(map.get("overrides"));
        map.insert("overrides".into(), overrides);
    }
    safe
}

fn ensure_index(registry: &McpRegistry) -> (bool, String) {
    let cache_exists = registry.cache_dir().join("registry_index.json").exists();
    if registry.is_index_stale() {
        let mut stderr = String::from("Updating registry index...\n");
        match block_on(registry.update_index()) {
            Ok(count) => {
                stderr.push_str(&format!(
                    "Registry index updated ({count} servers available).\n"
                ));
                (true, stderr)
            }
            Err(error) => {
                if cache_exists {
                    stderr.push_str(&format!(
                        "Warning: failed to update registry index: {error}\nUsing cached index.\n"
                    ));
                    (true, stderr)
                } else {
                    stderr.push_str(&format!(
                        "Error: no registry index available and refresh failed: {error}\n\
                         Check your network connection and try: hive mcp update\n"
                    ));
                    (false, stderr)
                }
            }
        }
    } else {
        (cache_exists, String::new())
    }
}

fn render_installed_table(entries: &[Value]) -> String {
    if entries.is_empty() {
        return "No servers installed.\nRun 'hive mcp install <name>' or 'hive mcp add' to get started.\n".to_string();
    }
    let name_w = entries
        .iter()
        .map(|entry| {
            entry
                .get("name")
                .map(py_str)
                .unwrap_or_default()
                .chars()
                .count()
        })
        .max()
        .unwrap_or(0)
        .max(4);
    let transport_w = entries
        .iter()
        .map(|entry| {
            entry
                .get("transport")
                .map(py_str)
                .unwrap_or_default()
                .chars()
                .count()
        })
        .max()
        .unwrap_or(0)
        .max(9);
    let header = format!(
        "  {}  {}  MODE   ENABLED  HEALTH   TOOLS  TRUST       SOURCE",
        crate::util::pad_right("NAME", name_w),
        crate::util::pad_right("TRANSPORT", transport_w)
    );
    let mut out = format!(
        "{header}\n  {}\n",
        "─".repeat(header.chars().count().saturating_sub(2))
    );
    for entry in entries {
        let enabled = if entry.get("enabled").is_none_or(py_truthy) {
            "yes"
        } else {
            "no"
        };
        let health = entry
            .get("last_health_status")
            .and_then(Value::as_str)
            .unwrap_or("unknown");
        let health_sym = match health {
            "healthy" => "✓",
            "unhealthy" => "✗",
            _ => "●",
        };
        let manifest = entry.get("manifest");
        let tools_count = manifest
            .and_then(|manifest| manifest.get("tools"))
            .and_then(Value::as_array)
            .map(|tools| tools.len())
            .filter(|count| *count > 0)
            .unwrap_or_else(|| {
                entry
                    .get("last_tool_count")
                    .and_then(Value::as_i64)
                    .unwrap_or(0) as usize
            });
        let trust = manifest
            .and_then(|manifest| manifest.get("status"))
            .map(py_str)
            .unwrap_or_default();
        let source = entry.get("source").map(py_str).unwrap_or_default();
        let mode = entry
            .get("mode")
            .map(py_str)
            .unwrap_or_else(|| "tools".to_string());
        out.push_str(&format!(
            "  {}  {}  {}  {}  {health_sym} {}  {}  {}  {source}\n",
            crate::util::pad_right(&entry.get("name").map(py_str).unwrap_or_default(), name_w),
            crate::util::pad_right(
                &entry.get("transport").map(py_str).unwrap_or_default(),
                transport_w
            ),
            crate::util::pad_right(&mode, 5),
            crate::util::pad_right(enabled, 7),
            crate::util::pad_right(health, 7),
            crate::util::pad_right(&tools_count.to_string(), 5),
            crate::util::pad_right(&trust, 10),
        ));
    }
    out
}

fn render_available_table(entries: &[Value]) -> String {
    if entries.is_empty() {
        return "No servers in registry index.\nRun 'hive mcp update' to refresh the index.\n"
            .to_string();
    }
    let name_w = entries
        .iter()
        .map(|entry| {
            entry
                .get("name")
                .map(py_str)
                .unwrap_or_default()
                .chars()
                .count()
        })
        .max()
        .unwrap_or(0)
        .max(4);
    let header = format!(
        "  {}  {}  {}  DESCRIPTION",
        crate::util::pad_right("NAME", name_w),
        crate::util::pad_right("VERSION", 9),
        crate::util::pad_right("STATUS", 10)
    );
    let mut out = format!(
        "{header}\n  {}\n",
        "─".repeat(header.chars().count().saturating_sub(2))
    );
    for entry in entries {
        let mut description = entry.get("description").map(py_str).unwrap_or_default();
        if description.chars().count() > 60 {
            description = format!("{}...", crate::util::truncate_chars(&description, 57));
        }
        out.push_str(&format!(
            "  {}  {}  {}  {description}\n",
            crate::util::pad_right(&entry.get("name").map(py_str).unwrap_or_default(), name_w),
            crate::util::pad_right(&entry.get("version").map(py_str).unwrap_or_default(), 9),
            crate::util::pad_right(
                &entry
                    .get("status")
                    .map(py_str)
                    .unwrap_or_else(|| "community".to_string()),
                10
            ),
        ));
    }
    out
}

fn mcp_error(error: impl std::fmt::Display) -> Output {
    Output::error(format!("Error: {error}\n"), 1)
}

fn parse_pairs(values: &[String]) -> Result<BTreeMap<String, String>, String> {
    let mut result = BTreeMap::new();
    for item in values {
        let Some((key, value)) = item.split_once('=') else {
            return Err(format!(
                "Invalid format: '{item}'. Expected KEY=VALUE.\nExample: --set JIRA_API_TOKEN=abc123"
            ));
        };
        if key.is_empty() {
            return Err(format!("Invalid format: '{item}'. Key cannot be empty."));
        }
        result.insert(key.to_string(), value.to_string());
    }
    Ok(result)
}

/// `hive mcp list [--available] [--json]`.
pub fn list(home: &Home, available: bool, as_json: bool) -> Result<Output, CliError> {
    let registry = registry(home)?;
    if available {
        let (ok, stderr) = ensure_index(&registry);
        if !ok {
            return Ok(Output {
                stdout: String::new(),
                stderr,
                code: 1,
            });
        }
        let entries = registry
            .list_available()
            .map_err(|error| CliError::Message(error.to_string()))?;
        let stdout = if as_json {
            format!("{}\n", json_pretty(&Value::Array(entries)))
        } else {
            render_available_table(&entries)
        };
        return Ok(Output {
            stdout,
            stderr,
            code: 0,
        });
    }
    let entries = registry
        .list_installed()
        .map_err(|error| CliError::Message(error.to_string()))?;
    let stdout = if as_json {
        let safe: Vec<Value> = entries.iter().map(safe_entry).collect();
        format!("{}\n", json_pretty(&Value::Array(safe)))
    } else {
        render_installed_table(&entries)
    };
    Ok(Output::ok(stdout))
}

/// `hive mcp info <name> [--json]`.
pub fn info(home: &Home, name: &str, as_json: bool) -> Result<Output, CliError> {
    let registry = registry(home)?;
    let server = registry
        .get_server(name)
        .map_err(|error| CliError::Message(error.to_string()))?;
    let Some(server) = server else {
        return Ok(Output::error(
            format!(
                "Error: server '{name}' is not installed.\nRun 'hive mcp list' to see installed servers.\nRun 'hive mcp install {name}' to install from registry.\n"
            ),
            1,
        ));
    };
    if as_json {
        return Ok(Output::ok(format!(
            "{}\n",
            json_pretty(&safe_entry(&server))
        )));
    }

    let manifest = server.get("manifest").cloned().unwrap_or(Value::Null);
    let overrides = mask_overrides(server.get("overrides"));
    let tools = manifest
        .get("tools")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let status = manifest
        .get("status")
        .map(py_str)
        .unwrap_or_else(|| "community".to_string());
    let hive_block = manifest.get("hive").cloned().unwrap_or(Value::Null);

    let mut out = format!("{}\n", server.get("name").map(py_str).unwrap_or_default());
    out.push_str(&format!("{}\n", "=".repeat(50)));
    out.push_str(&format!(
        "  Source:     {}\n",
        server.get("source").map(py_str).unwrap_or_default()
    ));
    out.push_str(&format!(
        "  Transport:  {}\n",
        server.get("transport").map(py_str).unwrap_or_default()
    ));
    out.push_str(&format!(
        "  Version:    {}\n",
        server
            .get("manifest_version")
            .map(py_str)
            .unwrap_or_else(|| "unknown".to_string())
    ));
    out.push_str(&format!("  Trust tier: {status}\n"));
    out.push_str(&format!(
        "  Enabled:    {}\n",
        if server.get("enabled").is_none_or(py_truthy) {
            "yes"
        } else {
            "no"
        }
    ));
    let description = manifest.get("description").map(py_str).unwrap_or_default();
    if !description.is_empty() {
        out.push_str(&format!("  Description: {description}\n"));
    }
    if let Some(health) = server.get("last_health_status").and_then(Value::as_str) {
        let sym = match health {
            "healthy" => "✓",
            "unhealthy" => "✗",
            _ => "●",
        };
        out.push_str(&format!("  Health:     {sym} {health}\n"));
        if let Some(last_check) = server.get("last_health_check_at").and_then(Value::as_str) {
            out.push_str(&format!("  Last check: {last_check}\n"));
        }
    }
    if let Some(last_error) = server.get("last_error").and_then(Value::as_str) {
        out.push_str(&format!("  Last error: {last_error}\n"));
    }
    if !tools.is_empty() {
        out.push_str(&format!("\n  Tools ({}):\n", tools.len()));
        for tool in tools {
            if let Value::Object(tool) = &tool {
                let tool_name = tool.get("name").map(py_str).unwrap_or_default();
                let tool_desc = tool.get("description").map(py_str).unwrap_or_default();
                if tool_desc.is_empty() {
                    out.push_str(&format!("    • {tool_name}\n"));
                } else {
                    out.push_str(&format!("    • {tool_name}: {tool_desc}\n"));
                }
            } else {
                out.push_str(&format!("    • {}\n", py_str(&tool)));
            }
        }
    }
    let env_overrides = overrides
        .get("env")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let header_overrides = overrides
        .get("headers")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    if !env_overrides.is_empty() || !header_overrides.is_empty() {
        out.push_str("\n  Overrides:\n");
        for key in env_overrides.keys() {
            out.push_str(&format!("    env.{key} = <set>\n"));
        }
        for key in header_overrides.keys() {
            out.push_str(&format!("    header.{key} = <set>\n"));
        }
    }
    if let Some(profiles) = hive_block.get("profiles").and_then(Value::as_array)
        && !profiles.is_empty()
    {
        let rendered: Vec<String> = profiles.iter().map(py_str).collect();
        out.push_str(&format!("\n  Profiles: {}\n", rendered.join(", ")));
    }
    if let Some(min_version) = hive_block.get("min_version").and_then(Value::as_str)
        && !min_version.is_empty()
    {
        out.push_str(&format!("  Min Hive version: {min_version}\n"));
    }
    out.push_str(&format!(
        "\n  Installed:  {}\n",
        server
            .get("installed_at")
            .map(py_str)
            .unwrap_or_else(|| "unknown".to_string())
    ));
    out.push_str(&format!(
        "  Installed by: {}\n",
        server
            .get("installed_by")
            .map(py_str)
            .unwrap_or_else(|| "unknown".to_string())
    ));
    Ok(Output::ok(out))
}

/// `hive mcp install <name> [--version V] [--transport T]`.
pub fn install(
    home: &Home,
    name: &str,
    version: Option<&str>,
    transport: Option<&str>,
) -> Result<Output, CliError> {
    let registry = registry(home)?;
    let mut stderr = String::new();
    let sentinel = registry.base().join(".security_notice_shown");
    if !sentinel.exists() {
        stderr.push_str(
            "\n  Registry servers run code on your machine. Only install servers you trust.\n\
             Learn more: https://github.com/aden-hive/hive-mcp-registry\n\n",
        );
    }
    let (ok, index_stderr) = ensure_index(&registry);
    stderr.push_str(&index_stderr);
    if !ok {
        return Ok(Output {
            stdout: String::new(),
            stderr,
            code: 1,
        });
    }
    let entry = match registry.install(
        name,
        InstallOptions {
            transport: transport.map(str::to_string),
            version: version.map(str::to_string),
        },
    ) {
        Ok(entry) => entry,
        Err(error) => {
            stderr.push_str(&format!("Error: {error}\n"));
            return Ok(Output {
                stdout: String::new(),
                stderr,
                code: 1,
            });
        }
    };
    let _ = std::fs::write(&sentinel, []);
    let version_str = entry
        .get("manifest_version")
        .map(py_str)
        .unwrap_or_default();
    let transport = entry.get("transport").map(py_str).unwrap_or_default();
    Ok(Output {
        stdout: format!(
            "✓ Installed {name} v{version_str} ({transport})\n\nNext steps:\n  hive mcp health {name}    Check that the server is reachable\n  hive mcp info {name}      View server details\n"
        ),
        stderr,
        code: 0,
    })
}

/// `hive mcp add ...`.
#[allow(clippy::too_many_arguments)]
pub fn add(
    home: &Home,
    name: Option<&str>,
    transport: Option<&str>,
    url: Option<&str>,
    command: Option<&str>,
    args: Option<Vec<String>>,
    socket_path: Option<&str>,
    description: &str,
    env: Option<Vec<String>>,
    cwd: Option<&str>,
    as_cli: bool,
    from_manifest: Option<&Path>,
) -> Result<Output, CliError> {
    let registry = registry(home)?;

    if let Some(manifest_path) = from_manifest {
        if !manifest_path.exists() {
            return Ok(Output::error(
                format!(
                    "Error: manifest file not found: {}\nCheck the path and try again.\n",
                    manifest_path.display()
                ),
                1,
            ));
        }
        let manifest = match std::fs::read_to_string(manifest_path)
            .ok()
            .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        {
            Some(manifest) => manifest,
            None => {
                return Ok(Output::error(
                    format!(
                        "Error: invalid JSON in {}\nValidate with: python -m json.tool {}\n",
                        manifest_path.display(),
                        manifest_path.display()
                    ),
                    1,
                ));
            }
        };
        let Some(manifest_name) = manifest
            .get("name")
            .and_then(Value::as_str)
            .map(str::to_string)
        else {
            return Ok(Output::error(
                format!(
                    "Error: manifest missing 'name' field.\nAdd a 'name' field to {}.\n",
                    manifest_path.display()
                ),
                1,
            ));
        };
        return match registry.add_local(
            &manifest_name,
            AddLocalOptions {
                manifest: Some(manifest),
                ..AddLocalOptions::default()
            },
        ) {
            Ok(entry) => Ok(Output::ok(format!(
                "✓ Registered {manifest_name} from {} ({})\n",
                manifest_path.display(),
                entry.get("transport").map(py_str).unwrap_or_default()
            ))),
            Err(error) => Ok(mcp_error(error)),
        };
    }

    let Some(name) = name.filter(|value| !value.is_empty()) else {
        return Ok(Output::error(
            "Error: --name is required.\nUsage: hive mcp add --name my-server --transport http --url http://localhost:8080\n   or: hive mcp add --from manifest.json\n",
            1,
        ));
    };
    let Some(transport) = transport.filter(|value| !value.is_empty()) else {
        return Ok(Output::error(
            format!(
                "Error: --transport is required.\nSupported transports: stdio, http, unix, sse\nExample: hive mcp add --name {name} --transport http --url http://localhost:8080\n"
            ),
            1,
        ));
    };
    let env = match env {
        Some(values) => match parse_pairs(&values) {
            Ok(env) => env,
            Err(message) => return Ok(Output::error(format!("Error: {message}\n"), 1)),
        },
        None => BTreeMap::new(),
    };
    let options = AddLocalOptions {
        transport: Some(transport.to_string()),
        manifest: None,
        url: url.map(str::to_string),
        command: command.map(str::to_string),
        args,
        env: if env.is_empty() { None } else { Some(env) },
        headers: None,
        cwd: cwd.map(str::to_string),
        socket_path: socket_path.map(str::to_string),
        description: description.to_string(),
        mode: Some(if as_cli { "cli" } else { "tools" }.to_string()),
    };
    match registry.add_local(name, options) {
        Ok(entry) => {
            let reached = if as_cli {
                format!("; agents run it with: hive mcp run {name} --list")
            } else {
                String::new()
            };
            Ok(Output::ok(format!(
                "✓ Registered {name} ({}{reached})\n",
                entry.get("transport").map(py_str).unwrap_or_default()
            )))
        }
        Err(error) => Ok(mcp_error(error)),
    }
}

/// `hive mcp mode <name> <cli|tools>`.
pub fn mode(home: &Home, name: &str, mode: &str) -> Result<Output, CliError> {
    let registry = registry(home)?;
    match registry.set_mode(name, mode) {
        Ok(()) => {
            let how = if mode == "cli" {
                format!("from the terminal: hive mcp run {name} --list")
            } else {
                "as tools".to_string()
            };
            Ok(Output::ok(format!(
                "✓ Agents reach {name} {how} (from their next session)\n"
            )))
        }
        Err(error) => Ok(mcp_error(error)),
    }
}

/// `hive mcp run <name> ...` — requires `mcp2cli`.
pub fn run(home: &Home, name: &str) -> Result<Output, CliError> {
    let registry = registry(home)?;
    if registry
        .get_server(name)
        .map_err(|error| CliError::Message(error.to_string()))?
        .is_none()
    {
        return Ok(Output::error(
            format!(
                "Error: no MCP server named '{name}'.\nRun: hive mcp list  — to see installed servers.\n"
            ),
            1,
        ));
    }
    Ok(Output::error(
        "Error: 'hive mcp run' requires mcp2cli, which is not part of the standalone Rust build.\n"
            .to_string(),
        2,
    ))
}

fn simple_action(
    action: impl FnOnce() -> Result<(), hive_mcp::McpError>,
    success: String,
) -> Result<Output, CliError> {
    match action() {
        Ok(()) => Ok(Output::ok(success)),
        Err(error) => Ok(mcp_error(error)),
    }
}

/// `hive mcp remove <name>`.
pub fn remove(home: &Home, name: &str) -> Result<Output, CliError> {
    let registry = registry(home)?;
    simple_action(|| registry.remove(name), format!("✓ Removed {name}\n"))
}

/// `hive mcp enable <name>`.
pub fn enable(home: &Home, name: &str) -> Result<Output, CliError> {
    let registry = registry(home)?;
    simple_action(|| registry.enable(name), format!("✓ Enabled {name}\n"))
}

/// `hive mcp disable <name>`.
pub fn disable(home: &Home, name: &str) -> Result<Output, CliError> {
    let registry = registry(home)?;
    simple_action(|| registry.disable(name), format!("✓ Disabled {name}\n"))
}

/// `hive mcp config <name> [--set K=V ...] [--set-header K=V ...]`.
pub fn config(
    home: &Home,
    name: &str,
    set_env: Option<Vec<String>>,
    set_header: Option<Vec<String>>,
) -> Result<Output, CliError> {
    let registry = registry(home)?;
    if set_env.is_none() && set_header.is_none() {
        let server = registry
            .get_server(name)
            .map_err(|error| CliError::Message(error.to_string()))?;
        let Some(server) = server else {
            return Ok(Output::error(
                format!(
                    "Error: server '{name}' is not installed.\nRun 'hive mcp list' to see installed servers.\n"
                ),
                1,
            ));
        };
        let masked = mask_overrides(server.get("overrides"));
        let env = masked
            .get("env")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        let headers = masked
            .get("headers")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        if env.is_empty() && headers.is_empty() {
            return Ok(Output::ok(format!(
                "No overrides set for {name}.\nSet one with: hive mcp config {name} --set KEY=VALUE\n"
            )));
        }
        let mut out = format!("Overrides for {name}:\n");
        for key in env.keys() {
            out.push_str(&format!("  env.{key} = <set>\n"));
        }
        for key in headers.keys() {
            out.push_str(&format!("  header.{key} = <set>\n"));
        }
        return Ok(Output::ok(out));
    }

    let mut out = String::new();
    if let Some(values) = set_env {
        let pairs = match parse_pairs(&values) {
            Ok(pairs) => pairs,
            Err(message) => return Ok(Output::error(format!("Error: {message}\n"), 1)),
        };
        for (key, value) in &pairs {
            if let Err(error) = registry.set_override(name, "env", key, value) {
                return Ok(mcp_error(error));
            }
        }
        out.push_str(&format!(
            "✓ Set {} env override(s) for {name}\n",
            pairs.len()
        ));
    }
    if let Some(values) = set_header {
        let pairs = match parse_pairs(&values) {
            Ok(pairs) => pairs,
            Err(message) => return Ok(Output::error(format!("Error: {message}\n"), 1)),
        };
        for (key, value) in &pairs {
            if let Err(error) = registry.set_override(name, "headers", key, value) {
                return Ok(mcp_error(error));
            }
        }
        out.push_str(&format!(
            "✓ Set {} header override(s) for {name}\n",
            pairs.len()
        ));
    }
    Ok(Output::ok(out))
}

/// `hive mcp search <query> [--json]`.
pub fn search(home: &Home, query: &str, as_json: bool) -> Result<Output, CliError> {
    let registry = registry(home)?;
    let (ok, stderr) = ensure_index(&registry);
    if !ok {
        return Ok(Output {
            stdout: String::new(),
            stderr,
            code: 1,
        });
    }
    let results = registry
        .search(query)
        .map_err(|error| CliError::Message(error.to_string()))?;
    let stdout = if as_json {
        format!("{}\n", json_pretty(&Value::Array(results)))
    } else if results.is_empty() {
        format!("No servers matching '{query}'.\n")
    } else {
        format!(
            "Found {} server(s) matching '{query}':\n\n{}",
            results.len(),
            render_available_table(&results)
        )
    };
    Ok(Output {
        stdout,
        stderr,
        code: 0,
    })
}

fn health_value(report: &HealthReport) -> Value {
    let mut value = json!({
        "status": report.status,
        "tools": report.tools,
    });
    if let Some(error) = &report.error {
        value["error"] = Value::String(error.clone());
    }
    value
}

/// `hive mcp health [name] [--json]`.
pub fn health(home: &Home, name: Option<&str>, as_json: bool) -> Result<Output, CliError> {
    let registry = registry(home)?;
    if let Some(name) = name.filter(|value| !value.is_empty()) {
        let report = match block_on(registry.health_check(name)) {
            Ok(report) => report,
            Err(error) => return Ok(mcp_error(error)),
        };
        if as_json {
            let mut map = Map::new();
            map.insert(name.to_string(), health_value(&report));
            return Ok(Output::ok(format!(
                "{}\n",
                json_pretty(&Value::Object(map))
            )));
        }
        return Ok(Output::ok(render_health_line(name, &report)));
    }

    let reports = match block_on(registry.health_check_all()) {
        Ok(reports) => reports,
        Err(error) => return Ok(mcp_error(error)),
    };
    if as_json {
        let mut map = Map::new();
        for (name, report) in &reports {
            map.insert(name.clone(), health_value(report));
        }
        return Ok(Output::ok(format!(
            "{}\n",
            json_pretty(&Value::Object(map))
        )));
    }
    let mut out = String::new();
    for (name, report) in &reports {
        out.push_str(&render_health_line(name, report));
    }
    Ok(Output::ok(out))
}

fn render_health_line(name: &str, report: &HealthReport) -> String {
    let sym = match report.status.as_str() {
        "healthy" => "✓",
        "unhealthy" => "✗",
        _ => "●",
    };
    let mut line = format!("  {sym} {name}: {}", report.status);
    if report.status == "healthy" && report.tools > 0 {
        line.push_str(&format!(" ({} tools)", report.tools));
    } else if let Some(error) = &report.error {
        line.push_str(&format!("\n    Error: {error}"));
    }
    line.push('\n');
    line
}

/// `hive mcp init`.
pub fn init(home: &Home) -> Result<Output, CliError> {
    let registry = registry(home)?;
    match registry.ensure_defaults() {
        Ok(added) => {
            if added.is_empty() {
                Ok(Output::ok(
                    "✓ MCP registry already initialized (no changes)\n",
                ))
            } else {
                let mut out = String::new();
                for name in added {
                    out.push_str(&format!("✓ Registered {name}\n"));
                }
                Ok(Output::ok(out))
            }
        }
        Err(error) => Ok(Output::error(
            format!("Error: failed to initialize MCP registry: {error}\n"),
            1,
        )),
    }
}

/// `hive mcp update [name]`.
pub fn update(home: &Home, name: Option<&str>) -> Result<Output, CliError> {
    let registry = registry(home)?;
    if let Some(name) = name.filter(|value| !value.is_empty()) {
        return update_server(&registry, name);
    }
    let count = match block_on(registry.update_index()) {
        Ok(count) => count,
        Err(error) => {
            return Ok(Output::error(
                format!(
                    "Error: failed to update registry index: {error}\nCheck your network connection and try again.\n"
                ),
                1,
            ));
        }
    };
    let mut out = format!("✓ Registry index updated ({count} servers available)\n");
    let installed = registry
        .list_installed()
        .map_err(|error| CliError::Message(error.to_string()))?;
    let registry_servers: Vec<&Value> = installed
        .iter()
        .filter(|entry| entry.get("source").and_then(Value::as_str) == Some("registry"))
        .filter(|entry| !entry.get("pinned").is_some_and(py_truthy))
        .collect();
    if registry_servers.is_empty() {
        return Ok(Output::ok(out));
    }
    out.push_str(&format!(
        "\nUpdating {} installed server(s)...\n",
        registry_servers.len()
    ));
    let mut errors = 0;
    for entry in registry_servers {
        let Some(name) = entry.get("name").and_then(Value::as_str) else {
            continue;
        };
        let result = update_server(&registry, name)?;
        out.push_str(&result.stdout);
        out.push_str(&result.stderr);
        if result.code != 0 {
            errors += 1;
        }
    }
    Ok(Output {
        stdout: out,
        stderr: String::new(),
        code: if errors == 0 { 0 } else { 1 },
    })
}

fn update_server(registry: &McpRegistry, name: &str) -> Result<Output, CliError> {
    let Some(server) = registry
        .get_server(name)
        .map_err(|error| CliError::Message(error.to_string()))?
    else {
        return Ok(Output::error(
            format!("Error: server '{name}' is not installed.\n"),
            1,
        ));
    };
    if server.get("pinned").is_some_and(py_truthy) {
        return Ok(Output::ok(format!("  {name} is pinned; skipping.\n")));
    }
    let version = server
        .get("manifest_version")
        .map(py_str)
        .filter(|value| !value.is_empty());
    match registry.install(
        name,
        InstallOptions {
            transport: None,
            version,
        },
    ) {
        Ok(_) => Ok(Output::ok(format!("  ✓ {name} updated\n"))),
        Err(error) if error.to_string().contains("already exists") => {
            let _ = registry.remove(name);
            match registry.install(
                name,
                InstallOptions {
                    transport: None,
                    version: None,
                },
            ) {
                Ok(_) => Ok(Output::ok(format!("  ✓ {name} updated\n"))),
                Err(error) => Ok(Output::error(format!("  ✗ {name} — {error}\n"), 1)),
            }
        }
        Err(error) => Ok(Output::error(format!("  ✗ {name} — {error}\n"), 1)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn home() -> (tempfile::TempDir, Home) {
        let dir = tempfile::tempdir().unwrap();
        let home = Home::new(dir.path().join("hive"));
        std::fs::create_dir_all(home.mcp_registry_dir()).unwrap();
        (dir, home)
    }

    #[test]
    fn init_initializes_empty_registry_and_list_round_trips() {
        let (_dir, home) = home();
        let output = init(&home).unwrap();
        assert_eq!(output.code, 0);
        assert!(output.stdout.contains("already initialized"));
        let output = list(&home, false, true).unwrap();
        let parsed: Value = serde_json::from_str(output.stdout.trim()).unwrap();
        assert_eq!(parsed, Value::Array(Vec::new()));
        assert_eq!(
            list(&home, false, false).unwrap().stdout,
            "No servers installed.\nRun 'hive mcp install <name>' or 'hive mcp add' to get started.\n"
        );
    }

    #[test]
    fn add_registers_http_server() {
        let (_dir, home) = home();
        let output = add(
            &home,
            Some("my-server"),
            Some("http"),
            Some("http://localhost:8080"),
            None,
            None,
            None,
            "",
            None,
            None,
            false,
            None,
        )
        .unwrap();
        assert_eq!(output.code, 0);
        let output = info(&home, "my-server", true).unwrap();
        let parsed: Value = serde_json::from_str(output.stdout.trim()).unwrap();
        assert_eq!(parsed["name"], "my-server");
        assert_eq!(parsed["transport"], "http");
        assert_eq!(parsed["mode"], "tools");
        assert_eq!(parsed["overrides"], json!({"env": {}, "headers": {}}));
    }

    #[test]
    fn add_requires_name_transport_and_valid_env() {
        let (_dir, home) = home();
        let output = add(
            &home, None, None, None, None, None, None, "", None, None, false, None,
        )
        .unwrap();
        assert_eq!(output.code, 1);
        assert!(output.stderr.contains("--name is required"));

        let output = add(
            &home,
            Some("s"),
            None,
            None,
            None,
            None,
            None,
            "",
            None,
            None,
            false,
            None,
        )
        .unwrap();
        assert_eq!(output.code, 1);
        assert!(output.stderr.contains("--transport is required"));

        let output = add(
            &home,
            Some("s"),
            Some("stdio"),
            None,
            Some("echo"),
            None,
            None,
            "",
            Some(vec!["BAD".to_string()]),
            None,
            false,
            None,
        )
        .unwrap();
        assert_eq!(output.code, 1);
        assert!(output.stderr.contains("Invalid format"));
    }

    #[test]
    fn config_masks_and_sets_overrides() {
        let (_dir, home) = home();
        add(
            &home,
            Some("s"),
            Some("http"),
            Some("http://localhost:1"),
            None,
            None,
            None,
            "",
            None,
            None,
            false,
            None,
        )
        .unwrap();
        let output = config(&home, "s", Some(vec!["TOKEN=secret".to_string()]), None).unwrap();
        assert_eq!(output.stdout, "✓ Set 1 env override(s) for s\n");
        let output = config(&home, "s", None, None).unwrap();
        assert_eq!(output.stdout, "Overrides for s:\n  env.TOKEN = <set>\n");
        assert!(!output.stdout.contains("secret"));
    }

    #[test]
    fn remove_enable_disable_round_trip() {
        let (_dir, home) = home();
        add(
            &home,
            Some("s"),
            Some("http"),
            Some("http://localhost:1"),
            None,
            None,
            None,
            "",
            None,
            None,
            false,
            None,
        )
        .unwrap();
        assert_eq!(disable(&home, "s").unwrap().stdout, "✓ Disabled s\n");
        assert_eq!(enable(&home, "s").unwrap().stdout, "✓ Enabled s\n");
        assert_eq!(remove(&home, "s").unwrap().stdout, "✓ Removed s\n");
        let output = info(&home, "s", false).unwrap();
        assert_eq!(output.code, 1);
        assert!(output.stderr.contains("is not installed"));
    }

    #[test]
    fn info_missing_server_exits_one() {
        let (_dir, home) = home();
        let output = info(&home, "nope", false).unwrap();
        assert_eq!(output.code, 1);
        assert!(
            output
                .stderr
                .contains("Error: server 'nope' is not installed.")
        );
    }
}
