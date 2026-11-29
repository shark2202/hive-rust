//! The `hive` and `hive-cred` command-line surfaces.
//!
//! Trace: CLI-01, CLI-07, CLI-10. Contract: `contracts/cli-surface.json`.
//! Upstream: `framework/cli.py`, `framework/credentials/cli.py`.
//!
//! The `hive` tree is built from the frozen CLI surface contract, so every
//! recorded command/flag exists; handlers are wired wave by wave. Commands
//! that are not ported yet return an explicit error and exit 2 (R-021).

#![forbid(unsafe_code)]

use std::collections::HashMap;

use clap::{Arg, ArgAction, ArgMatches, Command};
use serde::Deserialize;
use thiserror::Error;

/// Default model, matching upstream's root `--model` default.
pub const DEFAULT_MODEL: &str = "claude-haiku-4-5-20251001";

const CLI_SURFACE: &str = include_str!("../../../../contracts/cli-surface.json");

/// CLI failures with a process exit code.
#[derive(Debug, Error)]
pub enum CliError {
    #[error("{0}")]
    NotImplemented(String),
    #[error("{0}")]
    Message(String),
}

impl CliError {
    pub fn exit_code(&self) -> i32 {
        match self {
            Self::NotImplemented(_) => 2,
            Self::Message(_) => 1,
        }
    }
}

#[derive(Debug, Deserialize)]
struct Surface {
    clis: HashMap<String, CliEntry>,
}

#[derive(Debug, Deserialize)]
struct CliEntry {
    python: PythonSide,
}

#[derive(Debug, Deserialize)]
struct PythonSide {
    commands: HashMap<String, CommandSpec>,
}

#[derive(Clone, Debug, Deserialize)]
struct CommandSpec {
    #[serde(default)]
    description: String,
    #[serde(default)]
    text_block: String,
    #[serde(default)]
    subcommands: Vec<String>,
    #[serde(default)]
    flags: HashMap<String, FlagSpec>,
    #[serde(default)]
    positionals: Vec<String>,
    #[serde(default)]
    required_positionals: Vec<String>,
}

#[derive(Clone, Debug, Deserialize)]
struct FlagSpec {
    #[serde(default)]
    names: Vec<String>,
    #[serde(default)]
    takes_value: bool,
    #[serde(default)]
    placeholder: Option<String>,
    #[serde(default)]
    choices: Option<Vec<String>>,
    #[serde(default)]
    default_in_help: Option<String>,
    #[serde(default)]
    help: String,
}

fn load_commands() -> HashMap<String, CommandSpec> {
    let surface: Surface =
        serde_json::from_str(CLI_SURFACE).expect("contracts/cli-surface.json is valid");
    surface
        .clis
        .get("hive")
        .map(|entry| entry.python.commands.clone())
        .unwrap_or_default()
}

fn is_direct_child(parent: &str, candidate: &str) -> bool {
    if parent.is_empty() {
        !candidate.is_empty() && !candidate.contains(' ')
    } else {
        candidate
            .strip_prefix(parent)
            .and_then(|rest| rest.strip_prefix(' '))
            .is_some_and(|rest| !rest.is_empty() && !rest.contains(' '))
    }
}

fn build_command(
    path: &str,
    name: &str,
    commands: &HashMap<String, CommandSpec>,
    is_root: bool,
) -> Command {
    let spec = commands.get(path);
    let about = spec
        .map(|spec| {
            if spec.description.is_empty() {
                spec.text_block.clone()
            } else {
                spec.description.clone()
            }
        })
        .unwrap_or_default();
    let mut command = Command::new(name.to_string())
        .disable_help_subcommand(true)
        .subcommand_required(spec.is_some_and(|spec| !spec.subcommands.is_empty()))
        .arg_required_else_help(is_root);
    if !about.is_empty() {
        command = command.about(about);
    }
    if is_root {
        command = command
            .disable_version_flag(true)
            .version(hive_foundation::version::VERSION)
            .arg(
                Arg::new("version")
                    .long("version")
                    .action(ArgAction::Version)
                    .help("show program's version number and exit"),
            )
            .arg(
                Arg::new("model")
                    .long("model")
                    .value_name("MODEL")
                    .default_value(DEFAULT_MODEL)
                    .help("Default LLM model (Anthropic ID)"),
            );
    }
    if let Some(spec) = spec {
        for (key, flag) in &spec.flags {
            if key == "--help" || (is_root && (key == "--version" || key == "--model")) {
                continue;
            }
            command = command.arg(build_flag(key, flag));
        }
        for positional in &spec.positionals {
            let mut arg = Arg::new(positional.clone())
                .required(spec.required_positionals.contains(positional));
            if positional == "mcp2cli_args" || positional == "args" {
                arg = arg
                    .num_args(0..)
                    .allow_hyphen_values(true)
                    .action(ArgAction::Append);
            }
            command = command.arg(arg);
        }
    }
    let mut children: Vec<&str> = commands
        .keys()
        .filter(|candidate| is_direct_child(path, candidate))
        .map(String::as_str)
        .collect();
    children.sort_unstable();
    for child in children {
        let child_name = child.rsplit(' ').next().unwrap_or(child);
        command = command.subcommand(build_command(child, child_name, commands, false));
    }
    command
}

fn build_flag(key: &str, flag: &FlagSpec) -> Arg {
    let long = flag
        .names
        .iter()
        .find(|name| name.starts_with("--"))
        .map(|name| name.trim_start_matches("--"))
        .unwrap_or_else(|| key.trim_start_matches('-'));
    let mut arg = Arg::new(key.trim_start_matches('-').to_string()).long(long.to_string());
    if let Some(short) = flag
        .names
        .iter()
        .find(|name| name.starts_with('-') && !name.starts_with("--"))
        .and_then(|name| name.chars().nth(1))
    {
        arg = arg.short(short);
    }
    if flag.help.contains("[ARGS ...]") || key == "--args" {
        // argparse nargs="*" with append; keep hyphenated args as values.
        arg = arg
            .num_args(0..)
            .allow_hyphen_values(true)
            .action(ArgAction::Append);
    } else if !flag.takes_value {
        arg = arg.action(ArgAction::SetTrue);
    } else {
        if let Some(placeholder) = &flag.placeholder {
            arg = arg.value_name(placeholder.clone());
        }
        if let Some(choices) = &flag.choices {
            arg = arg.value_parser(clap::builder::PossibleValuesParser::new(choices.clone()));
        }
        if let Some(default) = &flag.default_in_help {
            arg = arg.default_value(default.clone());
        }
    }
    if !flag.help.is_empty() {
        arg = arg.help(flag.help.clone());
    }
    arg
}

/// The root `hive` command, generated from the frozen contract.
pub fn hive_command() -> Command {
    build_command("", "hive", &load_commands(), true)
}

/// The `hive-cred` command (its surface is authoritative in the credential
/// CLI; not part of `cli-surface.json`).
pub fn hive_cred_command() -> Command {
    Command::new("hive-cred")
        .version(hive_foundation::version::VERSION)
        .about("Fresh credential values through the same store as the tools")
        .subcommand_required(true)
        .arg_required_else_help(true)
        .subcommand(
            Command::new("token")
                .about("Print a fresh credential token")
                .arg(Arg::new("provider").required(true))
                .arg(Arg::new("account").long("account")),
        )
        .subcommand(Command::new("browse").about("Browse credential providers"))
        .subcommand(Command::new("inspect").about("Inspect a stored credential"))
}

/// Run a parsed `hive` invocation. Returns the process exit code.
pub fn run_hive(matches: &ArgMatches) -> Result<i32, CliError> {
    let (name, _sub) = matches
        .subcommand()
        .ok_or_else(|| CliError::Message("no command given".into()))?;
    Err(CliError::NotImplemented(format!(
        "hive: '{name}' is not implemented in this build; see MAP.md for its task id"
    )))
}

/// Run a parsed `hive-cred` invocation. Returns the process exit code.
pub fn run_hive_cred(matches: &ArgMatches) -> Result<i32, CliError> {
    let (name, _sub) = matches
        .subcommand()
        .ok_or_else(|| CliError::Message("no command given".into()))?;
    Err(CliError::NotImplemented(format!(
        "hive-cred: '{name}' is not implemented in this build; see MAP.md CLI-07"
    )))
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::error::ErrorKind;

    fn find<'a>(mut command: &'a Command, path: &[&str]) -> Option<&'a Command> {
        for segment in path {
            command = command
                .get_subcommands()
                .find(|sub| sub.get_name() == *segment)?;
        }
        Some(command)
    }

    #[test]
    fn every_contract_command_path_builds() {
        let root = hive_command();
        let commands = load_commands();
        for path in commands.keys().filter(|path| !path.is_empty()) {
            let segments: Vec<&str> = path.split(' ').collect();
            assert!(
                find(&root, &segments).is_some(),
                "missing command path {path}"
            );
        }
    }

    #[test]
    fn every_contract_flag_and_positional_exists() {
        let root = hive_command();
        let commands = load_commands();
        for (path, spec) in &commands {
            let segments: Vec<&str> = if path.is_empty() {
                Vec::new()
            } else {
                path.split(' ').collect()
            };
            let command = find(&root, &segments).expect(path);
            for flag_key in spec.flags.keys() {
                if flag_key == "--help" || (path.is_empty() && flag_key == "--version") {
                    continue;
                }
                let long = flag_key.trim_start_matches('-');
                let exists = command
                    .get_arguments()
                    .any(|arg| arg.get_long() == Some(long));
                assert!(exists, "{path}: missing flag {flag_key}");
            }
            for positional in &spec.positionals {
                let exists = command
                    .get_positionals()
                    .any(|arg| arg.get_id().as_str() == positional);
                assert!(exists, "{path}: missing positional {positional}");
            }
        }
    }

    #[test]
    fn version_flag_is_accepted() {
        let err = hive_command()
            .try_get_matches_from(["hive", "--version"])
            .unwrap_err();
        assert_eq!(err.kind(), ErrorKind::DisplayVersion);
        assert!(err.to_string().contains("1.0.15-rs.1"));
    }

    #[test]
    fn serve_parses_port() {
        let matches = hive_command()
            .try_get_matches_from(["hive", "serve", "--port", "8787"])
            .unwrap();
        assert!(matches.subcommand_matches("serve").is_some());
    }

    #[test]
    fn mcp_add_parses_choices_and_append_args() {
        let matches = hive_command()
            .try_get_matches_from([
                "hive",
                "mcp",
                "add",
                "--transport",
                "stdio",
                "--args",
                "-x",
                "one",
            ])
            .unwrap();
        let add = matches
            .subcommand_matches("mcp")
            .and_then(|mcp| mcp.subcommand_matches("add"))
            .unwrap();
        assert_eq!(
            add.get_one::<String>("transport").map(String::as_str),
            Some("stdio")
        );
        let args: Vec<&String> = add
            .get_many::<String>("args")
            .map(|values| values.collect())
            .unwrap_or_default();
        assert_eq!(args, vec!["-x", "one"]);
    }

    #[test]
    fn unimplemented_commands_do_not_report_success() {
        let matches = hive_command()
            .try_get_matches_from(["hive", "serve"])
            .unwrap();
        let err = run_hive(&matches).unwrap_err();
        assert_eq!(err.exit_code(), 2);
    }

    #[test]
    fn cred_command_has_expected_subcommands() {
        let names: Vec<String> = hive_cred_command()
            .get_subcommands()
            .map(|c| c.get_name().to_string())
            .collect();
        assert_eq!(names, vec!["token", "browse", "inspect"]);
    }
}
