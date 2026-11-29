//! Shared helpers for `hive-mcp` integration tests.
//!
//! The fake MCP server binary is built by Cargo for the test target
//! (`CARGO_BIN_EXE_fake_mcp_server`); no test touches the network.

#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::time::Duration;

use hive_mcp::config::{McpServerConfig, McpTransport};

/// Path to the fixture server binary.
pub fn fake_binary() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_fake_mcp_server"))
}

/// A stdio config for the fixture server.
pub fn fake_config(name: &str, args: &[&str]) -> McpServerConfig {
    let mut config = McpServerConfig::new(name, McpTransport::Stdio);
    config.command = Some(fake_binary().to_string_lossy().into_owned());
    config.args = args.iter().map(|arg| (*arg).to_string()).collect();
    config
}

/// A config whose child writes its pid to `spawn_log` on startup.
pub fn logging_config(name: &str, args: &[&str], spawn_log: &Path) -> McpServerConfig {
    let mut config = fake_config(name, args);
    config.env.insert(
        "FAKE_MCP_SPAWN_LOG".to_string(),
        spawn_log.to_string_lossy().into_owned(),
    );
    config
}

/// Client policy tuned for fast tests.
pub fn fast_options() -> hive_mcp::ClientOptions {
    hive_mcp::ClientOptions {
        connect_timeout: Duration::from_secs(5),
        call_timeout: Duration::from_secs(5),
        reconnect_cooldown: Duration::from_millis(1),
    }
}

/// Client policy with a short call deadline.
pub fn short_call_options() -> hive_mcp::ClientOptions {
    hive_mcp::ClientOptions {
        connect_timeout: Duration::from_secs(5),
        call_timeout: Duration::from_millis(250),
        reconnect_cooldown: Duration::from_millis(1),
    }
}

/// Read the most recent pid written to a spawn log.
pub fn last_pid(spawn_log: &Path) -> Option<u32> {
    let text = std::fs::read_to_string(spawn_log).ok()?;
    text.lines()
        .filter_map(|line| line.trim().parse().ok())
        .next_back()
}

/// Whether a pid is still alive (unix `kill -0`).
#[cfg(unix)]
pub fn process_alive(pid: u32) -> bool {
    std::process::Command::new("kill")
        .args(["-0", &pid.to_string()])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|status| status.success())
        .unwrap_or(false)
}

/// Wait until `pid` disappears, returning whether it did.
#[cfg(unix)]
pub async fn wait_until_gone(pid: u32, timeout: Duration) -> bool {
    let deadline = std::time::Instant::now() + timeout;
    while std::time::Instant::now() < deadline {
        if !process_alive(pid) {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    !process_alive(pid)
}
