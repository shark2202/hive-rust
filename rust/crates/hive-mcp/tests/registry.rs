//! Registry CRUD, file shapes, selection, install and health behaviour.

mod common;

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use hive_mcp::registry::{
    DEFAULT_INDEX_URL, DEFAULT_REFRESH_INTERVAL_HOURS, HARNESS_GROUPS, IndexFetcher,
};
use hive_mcp::{
    AddLocalOptions, ConnectionManager, HealthReport, InstallOptions, McpError, McpRegistry,
    ResolveOptions,
};
use serde_json::{Value, json};

fn fixed_now() -> DateTime<Utc> {
    DateTime::parse_from_rfc3339("2026-11-30T00:00:00+00:00")
        .expect("timestamp")
        .with_timezone(&Utc)
}

struct FakeFetcher {
    body: Vec<u8>,
    calls: Mutex<Vec<String>>,
}

impl FakeFetcher {
    fn new(body: Value) -> Arc<Self> {
        Arc::new(Self {
            body: serde_json::to_vec(&body).expect("body"),
            calls: Mutex::new(Vec::new()),
        })
    }

    fn calls(&self) -> Vec<String> {
        self.calls.lock().expect("calls").clone()
    }
}

#[async_trait]
impl IndexFetcher for FakeFetcher {
    async fn fetch(&self, url: &str, _timeout: Duration) -> Result<Vec<u8>, McpError> {
        self.calls.lock().expect("calls").push(url.to_string());
        Ok(self.body.clone())
    }
}

fn registry(dir: &tempfile::TempDir) -> McpRegistry {
    McpRegistry::new(dir.path())
        .with_clock(fixed_now)
        .with_fetcher(FakeFetcher::new(json!({"servers": {}})))
}

fn registry_with(dir: &tempfile::TempDir, fetcher: Arc<FakeFetcher>) -> McpRegistry {
    McpRegistry::new(dir.path())
        .with_clock(fixed_now)
        .with_fetcher(fetcher)
        .with_manager(Arc::new(ConnectionManager::with_options(
            common::fast_options(),
        )))
}

fn stdio_options(command: &str) -> AddLocalOptions {
    AddLocalOptions {
        transport: Some("stdio".into()),
        command: Some(command.into()),
        ..AddLocalOptions::default()
    }
}

fn inline_manifest(manifest: Value) -> AddLocalOptions {
    AddLocalOptions {
        manifest: Some(manifest),
        ..AddLocalOptions::default()
    }
}

fn write_cache(dir: &tempfile::TempDir, value: Value) {
    std::fs::write(
        dir.path().join("cache").join("registry_index.json"),
        serde_json::to_vec_pretty(&value).expect("index"),
    )
    .expect("write cache");
}

#[test]
fn initialize_creates_default_files() {
    let dir = tempfile::tempdir().expect("dir");
    let registry = registry(&dir);
    registry.initialize().expect("initialize");
    assert!(registry.installed_path().exists());
    assert!(registry.config_path().exists());
    assert!(registry.cache_dir().is_dir());

    let config: Value =
        serde_json::from_slice(&std::fs::read(registry.config_path()).expect("read"))
            .expect("json");
    assert_eq!(config["index_url"], DEFAULT_INDEX_URL);
    assert_eq!(
        config["refresh_interval_hours"],
        DEFAULT_REFRESH_INTERVAL_HOURS
    );

    let installed_text = std::fs::read_to_string(registry.installed_path()).expect("read");
    assert!(
        installed_text.ends_with('\n'),
        "atomic JSON keeps a newline"
    );
    assert!(installed_text.contains("\n  "), "JSON is pretty-printed");
    let installed: Value = serde_json::from_str(&installed_text).expect("json");
    assert_eq!(installed, json!({"servers": {}}));

    // Idempotent: user edits survive a second initialize.
    std::fs::write(
        registry.config_path(),
        serde_json::to_vec_pretty(
            &json!({"index_url": "https://example.invalid", "refresh_interval_hours": 5}),
        )
        .expect("json"),
    )
    .expect("write");
    registry.initialize().expect("second initialize");
    let config: Value =
        serde_json::from_slice(&std::fs::read(registry.config_path()).expect("read"))
            .expect("json");
    assert_eq!(config["index_url"], "https://example.invalid");
}

#[test]
fn add_local_stdio_builds_the_documented_entry() {
    let dir = tempfile::tempdir().expect("dir");
    let registry = registry(&dir);
    registry.initialize().expect("init");
    let mut env = BTreeMap::new();
    env.insert("TOKEN".to_string(), "secret".to_string());
    let entry = registry
        .add_local(
            "demo",
            AddLocalOptions {
                transport: Some("stdio".into()),
                command: Some("/usr/bin/demo".into()),
                args: Some(vec!["--serve".into()]),
                env: Some(env),
                cwd: Some("/tmp".into()),
                description: "Demo server".into(),
                ..AddLocalOptions::default()
            },
        )
        .expect("add");
    assert_eq!(entry["source"], "local");
    assert_eq!(entry["manifest_version"], "0.0.0");
    assert_eq!(entry["installed_by"], "hive mcp add");
    assert_eq!(entry["transport"], "stdio");
    assert_eq!(entry["mode"], "tools");
    assert_eq!(entry["enabled"], true);
    assert_eq!(entry["pinned"], false);
    assert_eq!(entry["auto_update"], false);
    assert_eq!(entry["resolved_package_version"], Value::Null);
    assert_eq!(entry["installed_at"], "2026-11-30T00:00:00.000000+00:00");
    assert_eq!(entry["overrides"], json!({"env": {}, "headers": {}}));
    assert_eq!(entry["manifest"]["name"], "demo");
    assert_eq!(entry["manifest"]["stdio"]["command"], "/usr/bin/demo");
    assert_eq!(entry["manifest"]["stdio"]["args"], json!(["--serve"]));
    assert_eq!(entry["manifest"]["stdio"]["env"]["TOKEN"], "secret");
    assert_eq!(entry["manifest"]["stdio"]["cwd"], "/tmp");
    assert_eq!(entry["manifest"]["description"], "Demo server");

    let fetched = registry.get_server("demo").expect("get").expect("present");
    assert_eq!(fetched["name"], "demo");
    // name is first key in list rows, as upstream's {"name": name, **entry}.
    assert_eq!(
        fetched
            .as_object()
            .expect("object")
            .keys()
            .next()
            .map(String::as_str),
        Some("name")
    );
}

#[test]
fn add_local_rejects_duplicates_and_invalid_transports() {
    let dir = tempfile::tempdir().expect("dir");
    let registry = registry(&dir);
    registry.initialize().expect("init");
    registry
        .add_local("dupe", stdio_options("run"))
        .expect("first add");
    let error = registry
        .add_local("dupe", stdio_options("run"))
        .unwrap_err();
    assert!(error.to_string().contains("MCP_INSTALL_FAILED"));
    assert!(error.to_string().contains("already exists"));

    assert!(
        registry
            .add_local("x", AddLocalOptions::default())
            .unwrap_err()
            .to_string()
            .contains("transport is required")
    );

    let cases = [
        ("http", "url is required for http transport."),
        ("stdio", "command is required for stdio transport."),
        ("unix", "socket_path is required for unix transport."),
        ("sse", "url is required for sse transport."),
    ];
    for (transport, reason) in cases {
        let error = registry
            .add_local(
                &format!("bad-{transport}"),
                AddLocalOptions {
                    transport: Some(transport.into()),
                    ..AddLocalOptions::default()
                },
            )
            .unwrap_err();
        assert!(
            error.to_string().contains(reason),
            "{transport}: unexpected error {error}"
        );
    }

    let error = registry
        .add_local(
            "ws",
            AddLocalOptions {
                transport: Some("websocket".into()),
                ..AddLocalOptions::default()
            },
        )
        .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("Unsupported transport: 'websocket'.")
    );
}

#[test]
fn add_local_transport_manifests_match_upstream() {
    let dir = tempfile::tempdir().expect("dir");
    let registry = registry(&dir);
    registry.initialize().expect("init");

    let http = registry
        .add_local(
            "web",
            AddLocalOptions {
                transport: Some("http".into()),
                url: Some("https://mcp.example".into()),
                headers: Some(BTreeMap::from([(
                    "Authorization".into(),
                    "Bearer x".into(),
                )])),
                ..AddLocalOptions::default()
            },
        )
        .expect("http");
    assert_eq!(http["manifest"]["http"]["url"], "https://mcp.example");
    assert_eq!(
        http["manifest"]["http"]["headers"]["Authorization"],
        "Bearer x"
    );

    let unix = registry
        .add_local(
            "sock",
            AddLocalOptions {
                transport: Some("unix".into()),
                socket_path: Some("/tmp/mcp.sock".into()),
                ..AddLocalOptions::default()
            },
        )
        .expect("unix");
    assert_eq!(unix["manifest"]["unix"]["socket_path"], "/tmp/mcp.sock");
    assert_eq!(unix["manifest"]["http"]["url"], "http://localhost");

    let sse = registry
        .add_local(
            "events",
            AddLocalOptions {
                transport: Some("sse".into()),
                url: Some("https://sse.example".into()),
                ..AddLocalOptions::default()
            },
        )
        .expect("sse");
    assert_eq!(sse["manifest"]["sse"]["url"], "https://sse.example");
}

#[test]
fn add_local_inline_manifest_defaults_transport() {
    let dir = tempfile::tempdir().expect("dir");
    let registry = registry(&dir);
    registry.initialize().expect("init");

    let entry = registry
        .add_local(
            "inline",
            inline_manifest(json!({
                "stdio": {"command": "run"},
            })),
        )
        .expect("inline");
    assert_eq!(entry["transport"], "stdio");
    assert_eq!(
        entry["manifest"]["transport"],
        json!({"supported": ["stdio"], "default": "stdio"})
    );

    let entry = registry
        .add_local(
            "explicit",
            AddLocalOptions {
                manifest: Some(json!({"transport": {"default": "http", "supported": ["http"]}})),
                transport: Some("http".into()),
                ..AddLocalOptions::default()
            },
        )
        .expect("explicit");
    assert_eq!(entry["transport"], "http");
}

#[test]
fn remove_enable_disable_and_mode_are_persisted() {
    let dir = tempfile::tempdir().expect("dir");
    let registry = registry(&dir);
    registry.initialize().expect("init");
    registry
        .add_local("srv", stdio_options("run"))
        .expect("add");

    registry.disable("srv").expect("disable");
    assert_eq!(
        registry.get_server("srv").expect("get").expect("present")["enabled"],
        false
    );
    registry.enable("srv").expect("enable");
    assert_eq!(
        registry.get_server("srv").expect("get").expect("present")["enabled"],
        true
    );

    registry.set_mode("srv", "cli").expect("mode");
    assert_eq!(
        registry.get_server("srv").expect("get").expect("present")["mode"],
        "cli"
    );
    let error = registry.set_mode("srv", "batch").unwrap_err();
    assert!(error.to_string().contains("Mode must be 'tools' or 'cli'."));

    registry.remove("srv").expect("remove");
    assert!(registry.get_server("srv").expect("get").is_none());
    let error = registry.remove("srv").unwrap_err();
    assert!(error.to_string().contains("Cannot remove server 'srv'"));
    assert!(error.to_string().contains("Server is not installed."));

    let error = registry.disable("srv").unwrap_err();
    assert!(error.to_string().contains("Cannot disable server 'srv'"));
    let error = registry.set_mode("srv", "tools").unwrap_err();
    assert!(
        error
            .to_string()
            .contains("Cannot set the mode of server 'srv'")
    );
}

#[test]
fn overrides_apply_to_server_config() {
    let dir = tempfile::tempdir().expect("dir");
    let registry = registry(&dir);
    registry.initialize().expect("init");
    let mut env = BTreeMap::new();
    env.insert("BASE".to_string(), "1".to_string());
    env.insert("SHARED".to_string(), "manifest".to_string());
    registry
        .add_local(
            "srv",
            AddLocalOptions {
                transport: Some("stdio".into()),
                command: Some("run".into()),
                env: Some(env),
                ..AddLocalOptions::default()
            },
        )
        .expect("add");

    registry
        .set_override("srv", "env", "SHARED", "override")
        .expect("env override");
    registry
        .set_override("srv", "headers", "X-Token", "abc")
        .expect("header override");
    let config = registry
        .server_config("srv")
        .expect("config")
        .expect("some");
    assert_eq!(config.command.as_deref(), Some("run"));
    assert_eq!(config.env["BASE"], "1");
    assert_eq!(config.env["SHARED"], "override");

    let error = registry
        .set_override("srv", "cookies", "a", "b")
        .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("Override type must be 'env' or 'headers'.")
    );

    // Header overrides apply to an http server.
    registry
        .add_local(
            "web",
            AddLocalOptions {
                transport: Some("http".into()),
                url: Some("https://x".into()),
                headers: Some(BTreeMap::from([("X-Base".into(), "1".into())])),
                ..AddLocalOptions::default()
            },
        )
        .expect("http");
    registry
        .set_override("web", "headers", "X-Extra", "2")
        .expect("override");
    let config = registry
        .server_config("web")
        .expect("config")
        .expect("some");
    assert_eq!(config.headers["X-Base"], "1");
    assert_eq!(config.headers["X-Extra"], "2");
}

#[test]
fn list_cli_servers_and_filters() {
    let dir = tempfile::tempdir().expect("dir");
    let registry = registry(&dir);
    registry.initialize().expect("init");
    registry
        .add_local(
            "cli-srv",
            inline_manifest(json!({
                "description": "CLI server",
                "transport": {"default": "stdio"},
                "tools": [{"name": "a"}, {"name": "b"}],
                "stdio": {"command": "run"},
            })),
        )
        .expect("add");
    registry.set_mode("cli-srv", "cli").expect("mode");
    registry
        .add_local("tools-srv", stdio_options("run"))
        .expect("add");
    registry.disable("tools-srv").expect("disable");

    let rows = registry.cli_servers().expect("cli servers");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["name"], "cli-srv");
    assert_eq!(rows[0]["description"], "CLI server");
    assert_eq!(rows[0]["tool_count"], 2);

    let installed = registry.list_installed().expect("list");
    let names: Vec<&str> = installed
        .iter()
        .map(|row| row["name"].as_str().unwrap_or_default())
        .collect();
    assert_eq!(names, ["cli-srv", "tools-srv"]);
}

#[test]
fn cached_index_search_and_availability() {
    let dir = tempfile::tempdir().expect("dir");
    let registry = registry(&dir);
    registry.initialize().expect("init");
    write_cache(
        &dir,
        json!({
            "servers": {
                "Search-Server": {
                    "description": "Web Search 🚀",
                    "tags": ["research", "web"],
                    "tools": [{"name": "web_search"}, "plain_tool"],
                },
                "Other": {"description": "unrelated", "tags": ["db"]},
            }
        }),
    );
    let available = registry.list_available().expect("available");
    let names: Vec<&str> = available
        .iter()
        .map(|row| row["name"].as_str().unwrap_or_default())
        .collect();
    assert_eq!(names, ["Search-Server", "Other"], "file order is preserved");

    for query in ["search", "SEARCH", "research", "web", "plain"] {
        let hits = registry.search(query).expect("search");
        assert_eq!(hits.len(), 1, "query {query} should hit once");
        assert_eq!(hits[0]["name"], "Search-Server");
    }
    assert!(
        registry
            .search("nothing-matches")
            .expect("search")
            .is_empty()
    );

    // Non-ASCII names and descriptions round-trip and search case-insensitively.
    write_cache(
        &dir,
        json!({"servers": {"服务器-日本": {"description": "工具 🚀", "tags": ["研究"]}}}),
    );
    let hits = registry.search("研究").expect("search");
    assert_eq!(hits[0]["name"], "服务器-日本");
}

#[test]
fn install_from_cached_index_honours_versions_and_transports() {
    let dir = tempfile::tempdir().expect("dir");
    let registry = registry(&dir);
    registry.initialize().expect("init");
    write_cache(
        &dir,
        json!({
            "servers": {
                "weather": {
                    "version": "1.2.3",
                    "description": "Weather",
                    "transport": {"supported": ["stdio", "http"], "default": "stdio"},
                    "stdio": {"command": "weather-mcp"},
                }
            }
        }),
    );

    let entry = registry
        .install("weather", InstallOptions::default())
        .expect("install");
    assert_eq!(entry["source"], "registry");
    assert_eq!(entry["manifest_version"], "1.2.3");
    assert_eq!(entry["pinned"], false);
    assert_eq!(entry["auto_update"], true);
    assert_eq!(entry["resolved_package_version"], "1.2.3");
    assert_eq!(entry["manifest"]["name"], "weather");

    registry.remove("weather").expect("remove");
    let pinned = registry
        .install(
            "weather",
            InstallOptions {
                version: Some("1.2.3".into()),
                transport: Some("http".into()),
            },
        )
        .expect("pinned install");
    assert_eq!(pinned["pinned"], true);
    assert_eq!(pinned["auto_update"], false);
    assert_eq!(pinned["transport"], "http");

    registry.remove("weather").expect("remove");
    let error = registry
        .install(
            "weather",
            InstallOptions {
                version: Some("9.9.9".into()),
                transport: None,
            },
        )
        .unwrap_err();
    assert!(error.to_string().contains("MCP_VERSION_CONFLICT"));
    assert!(
        error
            .to_string()
            .contains("Requested 9.9.9 but index has 1.2.3.")
    );

    let error = registry
        .install(
            "weather",
            InstallOptions {
                transport: Some("sse".into()),
                version: None,
            },
        )
        .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("Transport 'sse' not supported by 'weather'")
    );
    assert!(
        error
            .to_string()
            .contains("Server supports: ['stdio', 'http'].")
    );

    let error = registry
        .install("nope", InstallOptions::default())
        .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("Server 'nope' not found in registry index.")
    );

    registry
        .install("weather", InstallOptions::default())
        .expect("install again");
    let error = registry
        .install("weather", InstallOptions::default())
        .unwrap_err();
    assert!(error.to_string().contains("already exists in the registry"));
}

#[test]
fn registry_entries_prefer_the_cached_manifest() {
    let dir = tempfile::tempdir().expect("dir");
    let registry = registry(&dir);
    registry.initialize().expect("init");
    // Persisted snapshot has the old description; the cached index is newer.
    let entry = json!({
        "source": "registry",
        "manifest_version": "1.0.0",
        "manifest": {
            "name": "srv",
            "description": "old",
            "transport": {"default": "stdio"},
            "stdio": {"command": "run"},
        },
        "transport": "stdio",
        "overrides": {"env": {}, "headers": {}},
    });
    std::fs::write(
        registry.installed_path(),
        serde_json::to_vec_pretty(&json!({"servers": {"srv": entry}})).expect("json"),
    )
    .expect("write");
    write_cache(
        &dir,
        json!({"servers": {"srv": {
            "name": "srv",
            "description": "new",
            "transport": {"default": "stdio"},
            "stdio": {"command": "run"},
        }}}),
    );
    let config = registry
        .server_config("srv")
        .expect("config")
        .expect("some");
    assert_eq!(config.description, "new");

    // With the cache gone, the persisted snapshot is the fallback.
    std::fs::remove_file(dir.path().join("cache").join("registry_index.json")).expect("remove");
    let config = registry
        .server_config("srv")
        .expect("config")
        .expect("some");
    assert_eq!(config.description, "old");
}

#[test]
fn index_staleness_follows_the_marker() {
    let dir = tempfile::tempdir().expect("dir");
    let registry = registry(&dir);
    registry.initialize().expect("init");
    assert!(registry.is_index_stale(), "missing marker means stale");

    let cache = dir.path().join("cache");
    std::fs::create_dir_all(&cache).expect("cache");
    let marker = cache.join("last_fetched");
    std::fs::write(
        &marker,
        r#"{"timestamp":"2026-11-30T00:00:00.000000+00:00"}"#,
    )
    .expect("write");
    assert!(!registry.is_index_stale(), "fresh marker");

    std::fs::write(
        &marker,
        r#"{"timestamp":"2026-11-28T00:00:00.000000+00:00"}"#,
    )
    .expect("write");
    assert!(registry.is_index_stale(), "48h old at a 24h interval");

    // The legacy filename is accepted.
    std::fs::remove_file(&marker).expect("remove");
    std::fs::write(
        cache.join("last_fetched.json"),
        r#"{"timestamp":"2026-11-30T00:00:00.000000+00:00"}"#,
    )
    .expect("legacy");
    assert!(!registry.is_index_stale());

    // A naive timestamp is treated as UTC and repaired with an explicit
    // offset (Go parity; Python would raise TypeError).
    std::fs::write(
        cache.join("last_fetched"),
        r#"{"timestamp":"2026-11-30T00:00:00"}"#,
    )
    .expect("naive");
    assert!(!registry.is_index_stale());
    let repaired = std::fs::read_to_string(cache.join("last_fetched")).expect("read");
    assert!(repaired.contains("+00:00"), "repaired marker: {repaired}");

    std::fs::write(cache.join("last_fetched"), "not json").expect("damaged");
    assert!(registry.is_index_stale());
    std::fs::write(cache.join("last_fetched"), r#"{"timestamp":"soon"}"#).expect("bad stamp");
    assert!(registry.is_index_stale());
}

#[test]
fn update_index_writes_cache_and_timestamp() {
    let dir = tempfile::tempdir().expect("dir");
    let fetcher = FakeFetcher::new(json!({"servers": {"a": {}, "b": {}}}));
    let registry = registry_with(&dir, fetcher.clone());
    registry.initialize().expect("init");

    let runtime = tokio::runtime::Runtime::new().expect("runtime");
    let count = runtime.block_on(registry.update_index()).expect("update");
    assert_eq!(count, 2);
    assert_eq!(fetcher.calls(), vec![DEFAULT_INDEX_URL.to_string()]);
    let index: Value = serde_json::from_slice(
        &std::fs::read(dir.path().join("cache").join("registry_index.json")).expect("read"),
    )
    .expect("json");
    assert_eq!(index["servers"]["a"], json!({}));
    let marker: Value = serde_json::from_slice(
        &std::fs::read(dir.path().join("cache").join("last_fetched")).expect("read"),
    )
    .expect("json");
    assert_eq!(marker["timestamp"], "2026-11-30T00:00:00.000000+00:00");
    assert!(!registry.is_index_stale());
}

#[test]
fn update_index_uses_the_configured_url() {
    let dir = tempfile::tempdir().expect("dir");
    let fetcher = FakeFetcher::new(json!({"servers": {}}));
    let registry = registry_with(&dir, fetcher.clone());
    registry.initialize().expect("init");
    std::fs::write(
        registry.config_path(),
        serde_json::to_vec_pretty(&json!({
            "index_url": "https://example.invalid/index.json",
            "refresh_interval_hours": 1,
        }))
        .expect("json"),
    )
    .expect("write");

    let runtime = tokio::runtime::Runtime::new().expect("runtime");
    assert_eq!(
        runtime.block_on(registry.update_index()).expect("update"),
        0
    );
    assert_eq!(
        fetcher.calls(),
        vec!["https://example.invalid/index.json".to_string()]
    );
}

#[test]
fn initialize_retires_only_bundled_entries() {
    let dir = tempfile::tempdir().expect("dir");
    let registry = registry(&dir);
    registry.initialize().expect("init");
    let entry = |args: Value| {
        json!({
            "source": "local",
            "manifest": {"name": "x", "stdio": {"command": "python", "args": args}},
            "transport": "stdio",
            "overrides": {"env": {}, "headers": {}},
        })
    };
    std::fs::write(
        registry.installed_path(),
        serde_json::to_vec_pretty(&json!({"servers": {
            "hive_tools": entry(json!(["mcp_server.py"])),
            "hive-tools": entry(json!(["/home/user/custom.py"])),
            "keep-tools": entry(json!(["other.py"])),
        }}))
        .expect("json"),
    )
    .expect("write");

    let retired = registry.ensure_defaults().expect("defaults");
    assert_eq!(retired, vec!["hive_tools".to_string()]);
    let servers =
        serde_json::from_slice::<Value>(&std::fs::read(registry.installed_path()).expect("read"))
            .expect("json")
            .get("servers")
            .cloned()
            .expect("servers");
    assert!(servers.get("hive_tools").is_none());
    assert!(servers.get("hive-tools").is_some(), "user entry survives");
    assert!(servers.get("keep-tools").is_some());
}

#[test]
fn non_ascii_names_and_descriptions_round_trip() {
    let dir = tempfile::tempdir().expect("dir");
    let registry = registry(&dir);
    registry.initialize().expect("init");
    registry
        .add_local(
            "服务器-日本",
            AddLocalOptions {
                transport: Some("stdio".into()),
                command: Some("/bin/echo".into()),
                description: "工具 🚀 description".into(),
                ..AddLocalOptions::default()
            },
        )
        .expect("add");
    let value = registry
        .get_server("服务器-日本")
        .expect("get")
        .expect("present");
    assert_eq!(value["manifest"]["description"], "工具 🚀 description");
    let config = registry
        .server_config("服务器-日本")
        .expect("config")
        .expect("some");
    assert_eq!(config.description, "工具 🚀 description");
}

#[test]
fn damaged_installed_json_surfaces_as_a_json_error() {
    let dir = tempfile::tempdir().expect("dir");
    let registry = registry(&dir);
    registry.initialize().expect("init");
    std::fs::write(registry.installed_path(), "{not-json").expect("write");
    let error = registry.list_installed().unwrap_err();
    assert!(
        matches!(error, McpError::Json(_)),
        "unexpected error: {error}"
    );
    let error = registry.add_local("x", stdio_options("run")).unwrap_err();
    assert!(matches!(error, McpError::Json(_)));
}

#[test]
fn resolve_for_agent_orders_and_filters() {
    let dir = tempfile::tempdir().expect("dir");
    let registry = registry(&dir);
    registry.initialize().expect("init");
    let manifest = |description: &str, tags: Value, profiles: Value, tools: usize| {
        let tools: Vec<Value> = (0..tools)
            .map(|i| json!({"name": format!("t{i}")}))
            .collect();
        json!({
            "description": description,
            "transport": {"default": "stdio"},
            "stdio": {"command": "run"},
            "tags": tags,
            "hive": {"profiles": profiles},
            "tools": tools,
        })
    };
    registry
        .add_local(
            "alpha",
            inline_manifest(manifest("Alpha", json!(["web"]), json!(["research"]), 2)),
        )
        .expect("alpha");
    registry
        .add_local(
            "beta",
            inline_manifest(manifest("Beta", json!(["web"]), json!([]), 3)),
        )
        .expect("beta");
    registry
        .add_local(
            "gamma",
            inline_manifest(manifest("Gamma", json!(["db"]), json!(["research"]), 1)),
        )
        .expect("gamma");
    registry
        .add_local(
            "delta",
            inline_manifest(manifest("Delta", json!(["web"]), json!([]), 4)),
        )
        .expect("delta");
    registry.disable("delta").expect("disable");
    registry
        .add_local(
            "epsilon",
            inline_manifest(manifest("Epsilon", json!(["web"]), json!([]), 5)),
        )
        .expect("epsilon");
    registry.set_mode("epsilon", "cli").expect("cli mode");

    let configs = registry
        .resolve_for_agent(&ResolveOptions {
            include: vec!["zeta".into(), "alpha".into(), "alpha".into()],
            tags: vec!["web".into()],
            exclude: vec!["beta".into()],
            profile: Some("research".into()),
            ..ResolveOptions::default()
        })
        .expect("resolve");
    let names: Vec<&str> = configs.iter().map(|config| config.name.as_str()).collect();
    assert_eq!(names, ["alpha", "gamma"]);
    assert_eq!(configs[0].command.as_deref(), Some("run"));

    // exclude always wins, even over include.
    let configs = registry
        .resolve_for_agent(&ResolveOptions {
            include: vec!["alpha".into(), "beta".into()],
            exclude: vec!["alpha".into()],
            ..ResolveOptions::default()
        })
        .expect("resolve");
    let names: Vec<&str> = configs.iter().map(|config| config.name.as_str()).collect();
    assert!(!names.contains(&"alpha"));
    assert!(names.contains(&"beta"));

    // profile=all expands harness groups first (sorted), then servers.
    let configs = registry
        .resolve_for_agent(&ResolveOptions {
            profile: Some("all".into()),
            max_tools: Some(3),
            ..ResolveOptions::default()
        })
        .expect("resolve");
    let names: Vec<&str> = configs.iter().map(|config| config.name.as_str()).collect();
    let mut groups: Vec<&str> = HARNESS_GROUPS.iter().map(|(name, _)| *name).collect();
    groups.sort_unstable();
    assert_eq!(&names[..groups.len()], groups.as_slice());
    assert!(names.contains(&"alpha"));
    assert!(names.contains(&"gamma"));
    assert!(!names.contains(&"beta"), "3 tools would exceed max_tools=3");
    assert!(!names.contains(&"delta"), "disabled");
    assert!(!names.contains(&"epsilon"), "cli mode");
    let terminal = configs
        .iter()
        .find(|config| config.name == "terminal-tools")
        .expect("harness group");
    assert_eq!(terminal.transport, hive_mcp::McpTransport::Harness);
    assert!(terminal.description.starts_with("Terminal:"));

    // Version pins skip mismatched servers.
    let configs = registry
        .resolve_for_agent(&ResolveOptions {
            include: vec!["alpha".into(), "beta".into()],
            versions: BTreeMap::from([
                ("alpha".into(), "0.0.0".into()),
                ("beta".into(), "9.9.9".into()),
            ]),
            ..ResolveOptions::default()
        })
        .expect("resolve");
    let names: Vec<&str> = configs.iter().map(|config| config.name.as_str()).collect();
    assert_eq!(names, ["alpha"]);

    // A zero cap skips every server with a declared tool list.
    let configs = registry
        .resolve_for_agent(&ResolveOptions {
            profile: Some("all".into()),
            max_tools: Some(0),
            ..ResolveOptions::default()
        })
        .expect("resolve");
    assert!(
        configs
            .iter()
            .all(|config| config.transport == hive_mcp::McpTransport::Harness)
    );
}

#[test]
fn load_agent_selection_validates_types() {
    let dir = tempfile::tempdir().expect("dir");
    let registry = registry(&dir);
    registry.initialize().expect("init");
    registry
        .add_local("alpha", stdio_options("run"))
        .expect("add");

    let agent = dir.path().join("agent");
    std::fs::create_dir_all(&agent).expect("agent");
    assert_eq!(
        hive_mcp::load_agent_selection(&registry, &agent).expect("missing"),
        (Vec::new(), None)
    );

    std::fs::write(
        agent.join("mcp_registry.json"),
        serde_json::to_vec(&json!({
            "include": ["alpha"],
            "tags": "not-a-list",
            "profile": 7,
            "max_tools": "10",
            "versions": {"alpha": "0.0.0"},
        }))
        .expect("json"),
    )
    .expect("write");
    let (rows, max_tools) = hive_mcp::load_agent_selection(&registry, &agent).expect("load");
    assert_eq!(max_tools, None, "a string max_tools is dropped");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["name"], "alpha");
    assert_eq!(rows[0]["transport"], "stdio");

    std::fs::write(
        agent.join("mcp_registry.json"),
        serde_json::to_vec(&json!([1, 2])).expect("json"),
    )
    .expect("write");
    assert!(hive_mcp::load_agent_selection(&registry, &agent).is_err());
}

#[test]
fn health_check_updates_telemetry_for_healthy_servers() {
    let dir = tempfile::tempdir().expect("dir");
    let fetcher = FakeFetcher::new(json!({"servers": {}}));
    let registry = registry_with(&dir, fetcher);
    registry.initialize().expect("init");
    registry
        .add_local(
            "fixture",
            AddLocalOptions {
                transport: Some("stdio".into()),
                command: Some(common::fake_binary().to_string_lossy().into_owned()),
                ..AddLocalOptions::default()
            },
        )
        .expect("add");

    let runtime = tokio::runtime::Runtime::new().expect("runtime");
    let report = runtime
        .block_on(registry.health_check("fixture"))
        .expect("health");
    assert_eq!(
        report,
        HealthReport {
            name: "fixture".into(),
            status: "healthy".into(),
            tools: 12,
            error: None,
        }
    );
    let entry = registry
        .get_server("fixture")
        .expect("get")
        .expect("present");
    assert_eq!(entry["last_tool_count"], 12);
    assert_eq!(entry["last_health_status"], "healthy");
    assert_eq!(entry["last_error"], Value::Null);
    assert_eq!(
        entry["last_validated_with_hive_version"],
        hive_foundation::version::VERSION
    );
    assert_eq!(
        entry["last_health_check_at"],
        "2026-11-30T00:00:00.000000+00:00"
    );

    let all = runtime.block_on(registry.health_check_all()).expect("all");
    assert_eq!(all.len(), 1);
    assert!(all.contains_key("fixture"));
}

#[test]
fn health_check_reports_unhealthy_servers() {
    let dir = tempfile::tempdir().expect("dir");
    let fetcher = FakeFetcher::new(json!({"servers": {}}));
    let registry = registry_with(&dir, fetcher);
    registry.initialize().expect("init");

    // Unsupported transport configuration.
    registry
        .add_local(
            "sse",
            AddLocalOptions {
                transport: Some("sse".into()),
                url: Some("https://nope.invalid".into()),
                ..AddLocalOptions::default()
            },
        )
        .expect("add");
    let runtime = tokio::runtime::Runtime::new().expect("runtime");
    let report = runtime
        .block_on(registry.health_check("sse"))
        .expect("health");
    assert_eq!(report.status, "unhealthy");
    // RT-08 does not implement SSE; the failure is explicit, not silent.
    assert!(
        report
            .error
            .as_deref()
            .unwrap_or_default()
            .contains("Unsupported transport: sse")
    );

    // A server that exits before the handshake.
    registry
        .add_local(
            "gone",
            AddLocalOptions {
                transport: Some("stdio".into()),
                command: Some(common::fake_binary().to_string_lossy().into_owned()),
                args: Some(vec!["--mode".into(), "exit-early".into()]),
                ..AddLocalOptions::default()
            },
        )
        .expect("add");
    let report = runtime
        .block_on(registry.health_check("gone"))
        .expect("health");
    assert_eq!(report.status, "unhealthy");
    assert!(report.error.expect("error").contains("Failed to connect"));

    let error = runtime
        .block_on(registry.health_check("missing"))
        .unwrap_err();
    assert!(error.to_string().contains("MCP_HEALTH_FAILED"));
    assert!(error.to_string().contains("Server is not installed."));
}

#[test]
fn server_config_handles_every_transport_and_missing_servers() {
    let dir = tempfile::tempdir().expect("dir");
    let registry = registry(&dir);
    registry.initialize().expect("init");
    assert!(registry.server_config("missing").expect("config").is_none());
    registry
        .add_local(
            "sse",
            AddLocalOptions {
                transport: Some("sse".into()),
                url: Some("https://sse.example".into()),
                ..AddLocalOptions::default()
            },
        )
        .expect("add");
    let config = registry
        .server_config("sse")
        .expect("config")
        .expect("some");
    assert_eq!(config.transport, hive_mcp::McpTransport::Sse);
    assert_eq!(config.url.as_deref(), Some("https://sse.example"));
    assert_eq!(config.to_value()["url"], "https://sse.example");
}
