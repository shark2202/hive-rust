//! The `hive` and `hive-cred` command-line surfaces.
//!
//! Trace: CLI-01, CLI-07. Contract: `contracts/cli-surface.json`. Upstream:
//! `framework/cli.py`, `framework/credentials/cli.py`.
//!
//! Scaffolding phase: the command tree, version and global options are real;
//! subcommands that are not ported yet return an explicit error and exit 2
//! (R-021: never fake success). Each subcommand is filled in its MAP task.

#![forbid(unsafe_code)]

use clap::{Arg, ArgMatches, Command};
use thiserror::Error;

/// Default model, matching upstream's root `--model` default.
pub const DEFAULT_MODEL: &str = "claude-haiku-4-5-20251001";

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

fn global_model_arg() -> Arg {
    Arg::new("model")
        .long("model")
        .value_name("MODEL")
        .default_value(DEFAULT_MODEL)
        .help("Default LLM model (Anthropic ID)")
}

/// The root `hive` command.
pub fn hive_command() -> Command {
    Command::new("hive")
        .version(hive_foundation::version::VERSION)
        .about("Aden Hive — Queens, colonies, and live agent sessions")
        .arg(global_model_arg())
        .subcommand_required(true)
        .arg_required_else_help(true)
        .subcommand(
            Command::new("serve")
                .about("Start the HTTP API server")
                .arg(
                    Arg::new("port")
                        .long("port")
                        .value_name("PORT")
                        .value_parser(clap::value_parser!(u16))
                        .help("Port to listen on"),
                ),
        )
        .subcommand(Command::new("open").about("Start the server and open the dashboard"))
        .subcommand(
            Command::new("queen")
                .about("Manage Queen profiles and sessions")
                .subcommand_required(true)
                .subcommand(Command::new("list").about("List queen profiles"))
                .subcommand(
                    Command::new("show")
                        .about("Inspect a queen profile")
                        .arg(Arg::new("queen_id").required(true)),
                )
                .subcommand(
                    Command::new("sessions")
                        .about("List a queen's sessions")
                        .arg(Arg::new("queen_id").required(true)),
                ),
        )
        .subcommand(
            Command::new("colony")
                .about("Manage colonies on disk")
                .subcommand_required(true)
                .subcommand(Command::new("list").about("List colonies on disk"))
                .subcommand(
                    Command::new("info")
                        .about("Inspect a colony")
                        .arg(Arg::new("name").required(true)),
                )
                .subcommand(
                    Command::new("delete")
                        .about("Delete a colony")
                        .arg(Arg::new("name").required(true)),
                ),
        )
        .subcommand(
            Command::new("session")
                .about("Inspect and control sessions")
                .subcommand_required(true)
                .subcommand(
                    Command::new("list").about("List live sessions").arg(
                        Arg::new("cold")
                            .long("cold")
                            .action(clap::ArgAction::SetTrue),
                    ),
                )
                .subcommand(
                    Command::new("stop")
                        .about("Stop a live session")
                        .arg(Arg::new("session_id").required(true)),
                ),
        )
        .subcommand(
            Command::new("chat")
                .about("Send a message to a live queen")
                .arg(Arg::new("session_id").required(true))
                .arg(Arg::new("message").required(true)),
        )
        .subcommand(Command::new("skill").about("Manage skills"))
        .subcommand(Command::new("mcp").about("Manage MCP servers"))
        .subcommand(Command::new("debugger").about("LLM debug log viewer"))
        .subcommand(Command::new("janitor").about("Data-retention janitor"))
}

/// The `hive-cred` command.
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

    #[test]
    fn root_command_has_expected_subcommands() {
        let names: Vec<String> = hive_command()
            .get_subcommands()
            .map(|c| c.get_name().to_string())
            .collect();
        for expected in [
            "serve", "open", "queen", "colony", "session", "chat", "skill", "mcp", "debugger",
            "janitor",
        ] {
            assert!(names.iter().any(|n| n == expected), "missing {expected}");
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
