//! Binary-level CLI contract tests (ADR-013 V2/V6/V8).
//!
//! Trace: CLI-01/CLI-10. These run the real `hive`/`hive-cred` binaries so a
//! library-only pass cannot hide a broken entry point.

use std::process::Command;

fn hive() -> Command {
    Command::new(env!("CARGO_BIN_EXE_hive"))
}

fn hive_cred() -> Command {
    Command::new(env!("CARGO_BIN_EXE_hive-cred"))
}

fn stdout(command: &mut Command) -> String {
    let output = command.output().expect("binary runs");
    assert!(
        output.status.success(),
        "command failed: {}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).into_owned()
}

#[test]
fn version_is_exact_and_exits_zero() {
    let output = hive().arg("--version").output().unwrap();
    assert!(output.status.success());
    assert_eq!(
        String::from_utf8_lossy(&output.stdout).trim(),
        "hive 1.0.15"
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stderr).trim(),
        "",
        "version must not write to stderr"
    );
}

#[test]
fn root_help_lists_every_contract_command() {
    let text = stdout(hive().arg("--help"));
    for command in [
        "serve", "open", "queen", "colony", "session", "chat", "skill", "debugger", "mcp",
        "janitor",
    ] {
        assert!(
            text.contains(command),
            "root help misses {command}:\n{text}"
        );
    }
    assert!(text.contains("--model"), "root help misses --model");
}

#[test]
fn serve_help_exposes_every_contract_flag() {
    let text = stdout(hive().args(["serve", "--help"]));
    for flag in [
        "--host",
        "--port",
        "--colony",
        "--model",
        "--open",
        "--verbose",
        "--debug",
    ] {
        assert!(text.contains(flag), "serve help misses {flag}:\n{text}");
    }
}

#[test]
fn mcp_add_help_keeps_transport_choices() {
    let text = stdout(hive().args(["mcp", "add", "--help"]));
    for choice in ["stdio", "http", "unix", "sse"] {
        assert!(text.contains(choice), "mcp add misses {choice}:\n{text}");
    }
    assert!(text.contains("--args"), "mcp add misses --args");
}

#[test]
fn missing_subcommand_is_a_usage_error() {
    let output = hive().output().unwrap();
    assert_eq!(output.status.code(), Some(2));
}

#[test]
fn chat_without_a_server_exits_one() {
    let output = hive()
        .args([
            "chat",
            "session_1",
            "hello",
            "--server",
            "http://127.0.0.1:9",
        ])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("Could not reach server"),
        "stdout: {stdout}"
    );
}

#[test]
fn hive_cred_help_lists_its_subcommands() {
    let text = stdout(hive_cred().arg("--help"));
    for command in ["token", "browse", "inspect"] {
        assert!(
            text.contains(command),
            "hive-cred misses {command}:\n{text}"
        );
    }
}

// REG-024: every contract command path must at least render `--help` without
// a clap definition panic (duplicate argument ids are the usual cause).
#[test]
fn every_contract_command_help_succeeds() {
    let surface: serde_json::Value =
        serde_json::from_str(include_str!("../../../contracts/cli-surface.json")).unwrap();
    let commands = surface["clis"]["hive"]["python"]["commands"]
        .as_object()
        .expect("commands object");
    for path in commands.keys().filter(|path| !path.is_empty()) {
        let mut args: Vec<&str> = path.split(' ').collect();
        args.push("--help");
        let output = Command::new(env!("CARGO_BIN_EXE_hive"))
            .args(&args)
            .output()
            .expect("binary runs");
        assert!(
            output.status.success(),
            "`hive {path} --help` failed:\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}
