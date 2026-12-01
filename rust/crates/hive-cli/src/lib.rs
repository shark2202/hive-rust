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

pub mod chat;
pub mod colony;
pub mod cred;
pub mod debugger;
pub mod janitor;
pub mod mcp;
pub mod queen;
pub mod serve;
pub mod session;
pub mod skill;
pub mod util;

use util::Output;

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
            let id = key.trim_start_matches('-');
            command = command.arg(build_flag(
                key,
                flag,
                spec.positionals.iter().any(|p| p == id),
            ));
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

fn build_flag(key: &str, flag: &FlagSpec, rename_id: bool) -> Arg {
    let long = flag
        .names
        .iter()
        .find(|name| name.starts_with("--"))
        .map(|name| name.trim_start_matches("--"))
        .unwrap_or_else(|| key.trim_start_matches('-'));
    let raw_id = key.trim_start_matches('-');
    // A flag may share its argparse dest with a positional (e.g. `skill fork
    // <name> --name NEW`); prefix that flag's clap id so both survive.
    let id = if rename_id {
        format!("flag-{raw_id}")
    } else {
        raw_id.to_string()
    };
    let mut arg = Arg::new(id).long(long.to_string());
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
    } else if flag.help.contains("[KEY=VAL ...]") {
        // argparse nargs="+" with append (--env/--set/--set-header).
        arg = arg
            .num_args(1..)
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
        // `default_in_help` is display text ("current directory", "<name>-fork",
        // "~/.hive/llm_logs"), not a value; the handlers apply the real Python
        // defaults. Injecting it here would turn help text into a path.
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
    let json = || {
        Arg::new("json")
            .long("json")
            .action(ArgAction::SetTrue)
            .help("emit a JSON envelope on stdout")
    };
    Command::new("hive-cred")
        .version(hive_foundation::version::VERSION)
        .about("Fresh credential values through the same store as the tools")
        .subcommand_required(true)
        .arg_required_else_help(true)
        .subcommand(
            Command::new("token")
                .about("Print a fresh credential token")
                .arg(Arg::new("credential_id").required(true))
                .arg(Arg::new("account").long("account").value_name("ALIAS"))
                .arg(Arg::new("key").long("key").value_name("NAME"))
                .arg(json()),
        )
        .subcommand(
            Command::new("browse")
                .about("Browse credential providers")
                .arg(Arg::new("query"))
                .arg(json()),
        )
        .subcommand(
            Command::new("inspect")
                .about("Inspect a stored credential")
                .arg(Arg::new("credential_id").required(true))
                .arg(Arg::new("account").long("account").value_name("ALIAS"))
                .arg(json()),
        )
}

// Safe accessors: `get_one`/`get_flag` panic when the id is not defined for
// this subcommand; `try_*` returns `None` instead (dispatch passes shared ids
// such as `project-dir` to subcommands that may not declare them).
fn flag<'a>(matches: &'a ArgMatches, id: &str) -> Option<&'a str> {
    matches
        .try_get_one::<String>(id)
        .ok()
        .flatten()
        .map(String::as_str)
}

fn flag_bool(matches: &ArgMatches, id: &str) -> bool {
    matches
        .try_get_one::<bool>(id)
        .ok()
        .flatten()
        .copied()
        .unwrap_or(false)
}

fn flag_many(matches: &ArgMatches, id: &str) -> Option<Vec<String>> {
    matches
        .try_get_many::<String>(id)
        .ok()
        .flatten()
        .map(|values| values.cloned().collect())
}

fn finish(output: Output) -> Result<i32, CliError> {
    print!("{}", output.stdout);
    eprint!("{}", output.stderr);
    Ok(output.code)
}

fn home() -> Result<hive_home::Home, CliError> {
    util::resolve_home()
}

fn not_implemented(tool: &str, task: &str) -> Result<i32, CliError> {
    Err(CliError::NotImplemented(format!(
        "hive: '{tool}' is not implemented in this build; see MAP.md {task}"
    )))
}

fn dispatch_queen(matches: &ArgMatches, home: &hive_home::Home) -> Result<i32, CliError> {
    let (name, sub) = matches
        .subcommand()
        .ok_or_else(|| CliError::Message("queen: no subcommand given".into()))?;
    let as_json = flag_bool(sub, "json");
    let output = match name {
        "list" => queen::list(home, as_json)?,
        "show" => {
            let queen_id = flag(sub, "queen_id").unwrap_or_default();
            queen::show(home, queen_id, as_json)?
        }
        "sessions" => {
            let queen_id = flag(sub, "queen_id").unwrap_or_default();
            queen::sessions(home, queen_id, as_json)?
        }
        other => return not_implemented(&format!("queen {other}"), "CLI-02"),
    };
    finish(output)
}

fn dispatch_colony(matches: &ArgMatches, home: &hive_home::Home) -> Result<i32, CliError> {
    let (name, sub) = matches
        .subcommand()
        .ok_or_else(|| CliError::Message("colony: no subcommand given".into()))?;
    let output = match name {
        "list" => colony::list(home, flag_bool(sub, "json"))?,
        "info" => {
            let colony_name = flag(sub, "name").unwrap_or_default();
            colony::info(home, colony_name, flag_bool(sub, "json"))?
        }
        "delete" => {
            let colony_name = flag(sub, "name").unwrap_or_default();
            let mut confirm = colony::read_confirmation;
            colony::delete(
                home,
                colony_name,
                flag_bool(sub, "purge-storage"),
                flag_bool(sub, "yes"),
                &mut confirm,
            )?
        }
        other => return not_implemented(&format!("colony {other}"), "CLI-02"),
    };
    finish(output)
}

fn dispatch_session(matches: &ArgMatches, home: &hive_home::Home) -> Result<i32, CliError> {
    let (name, sub) = matches
        .subcommand()
        .ok_or_else(|| CliError::Message("session: no subcommand given".into()))?;
    let server = flag(sub, "server").unwrap_or(session::DEFAULT_SERVER);
    let output = match name {
        "list" => session::list(home, flag_bool(sub, "cold"), server, flag_bool(sub, "json"))?,
        "stop" => session::stop(server, flag(sub, "session_id").unwrap_or_default())?,
        other => return not_implemented(&format!("session {other}"), "CLI-02"),
    };
    finish(output)
}

fn dispatch_skill(matches: &ArgMatches, home: &hive_home::Home) -> Result<i32, CliError> {
    let (name, sub) = matches
        .subcommand()
        .ok_or_else(|| CliError::Message("skill: no subcommand given".into()))?;
    let project_dir = flag(sub, "project-dir").map(std::path::Path::new);
    let as_json = flag_bool(sub, "json");
    let output = match name {
        "list" => skill::list(home, project_dir, as_json)?,
        "info" => skill::info(
            home,
            flag(sub, "name").unwrap_or_default(),
            project_dir,
            as_json,
        )?,
        "init" => skill::init(
            home,
            flag(sub, "name"),
            flag(sub, "dir").map(std::path::Path::new),
        )?,
        "validate" => skill::validate(
            std::path::Path::new(flag(sub, "path").unwrap_or_default()),
            as_json,
        )?,
        "remove" => skill::remove(home, flag(sub, "name").unwrap_or_default(), as_json)?,
        "fork" => skill::fork(
            home,
            flag(sub, "name").unwrap_or_default(),
            flag(sub, "flag-name"),
            flag(sub, "dir").map(std::path::Path::new),
            flag_bool(sub, "yes"),
            as_json,
            project_dir,
        )?,
        "search" => skill::search(home, flag(sub, "query").unwrap_or_default(), as_json)?,
        "update" => skill::update(home, flag(sub, "name"), as_json)?,
        "doctor" => skill::doctor(
            home,
            flag(sub, "name"),
            flag_bool(sub, "defaults"),
            project_dir,
            as_json,
        )?,
        "trust" => skill::trust(
            home,
            std::path::Path::new(flag(sub, "project_path").unwrap_or_default()),
        )?,
        "install" => skill::install(
            home,
            flag(sub, "name_or_url"),
            flag(sub, "version"),
            flag(sub, "from"),
            flag(sub, "pack"),
            flag(sub, "name"),
            as_json,
        )?,
        "test" => return not_implemented("skill test", "CLI-03 (CLI-9 eval suite)"),
        other => return not_implemented(&format!("skill {other}"), "CLI-03"),
    };
    finish(output)
}

fn dispatch_mcp(matches: &ArgMatches, home: &hive_home::Home) -> Result<i32, CliError> {
    let (name, sub) = matches
        .subcommand()
        .ok_or_else(|| CliError::Message("mcp: no subcommand given".into()))?;
    let as_json = flag_bool(sub, "json");
    let output = match name {
        "list" => mcp::list(home, flag_bool(sub, "available"), as_json)?,
        "info" => mcp::info(home, flag(sub, "name").unwrap_or_default(), as_json)?,
        "install" => mcp::install(
            home,
            flag(sub, "name").unwrap_or_default(),
            flag(sub, "version"),
            flag(sub, "transport"),
        )?,
        "add" => mcp::add(
            home,
            flag(sub, "name"),
            flag(sub, "transport"),
            flag(sub, "url"),
            flag(sub, "command"),
            flag_many(sub, "args"),
            flag(sub, "socket-path"),
            flag(sub, "description").unwrap_or_default(),
            flag_many(sub, "env"),
            flag(sub, "cwd"),
            flag_bool(sub, "as-cli"),
            flag(sub, "from").map(std::path::Path::new),
        )?,
        "mode" => mcp::mode(
            home,
            flag(sub, "name").unwrap_or_default(),
            flag(sub, "mode").unwrap_or_default(),
        )?,
        "run" => mcp::run(home, flag(sub, "name").unwrap_or_default())?,
        "remove" => mcp::remove(home, flag(sub, "name").unwrap_or_default())?,
        "enable" => mcp::enable(home, flag(sub, "name").unwrap_or_default())?,
        "disable" => mcp::disable(home, flag(sub, "name").unwrap_or_default())?,
        "config" => mcp::config(
            home,
            flag(sub, "name").unwrap_or_default(),
            flag_many(sub, "set"),
            flag_many(sub, "set-header"),
        )?,
        "search" => mcp::search(home, flag(sub, "query").unwrap_or_default(), as_json)?,
        "health" => mcp::health(home, flag(sub, "name"), as_json)?,
        "init" => mcp::init(home)?,
        "update" => mcp::update(home, flag(sub, "name"))?,
        other => return not_implemented(&format!("mcp {other}"), "CLI-04"),
    };
    finish(output)
}

fn dispatch_janitor(matches: &ArgMatches, home: &hive_home::Home) -> Result<i32, CliError> {
    let (name, sub) = matches
        .subcommand()
        .ok_or_else(|| CliError::Message("janitor: no subcommand given".into()))?;
    let output = match name {
        "run" => janitor::run(
            home,
            flag_bool(sub, "execute"),
            flag(sub, "tiers").unwrap_or("1,2,3"),
            flag_bool(sub, "legacy"),
            flag_bool(sub, "junk"),
            flag_bool(sub, "no-archive"),
            flag(sub, "port")
                .and_then(|value| value.parse().ok())
                .unwrap_or(8787),
        )?,
        "status" => janitor::status(home)?,
        other => return not_implemented(&format!("janitor {other}"), "CLI-06"),
    };
    finish(output)
}

fn dispatch_debugger(matches: &ArgMatches, home: &hive_home::Home) -> Result<i32, CliError> {
    let logs_dir = flag(matches, "logs-dir");
    finish(debugger::run(home, logs_dir)?)
}

/// Run a parsed `hive` invocation. Returns the process exit code.
pub fn run_hive(matches: &ArgMatches) -> Result<i32, CliError> {
    let (name, sub) = matches
        .subcommand()
        .ok_or_else(|| CliError::Message("no command given".into()))?;
    match name {
        "serve" => serve::run(sub, &home()?, false),
        "open" => serve::run(sub, &home()?, true),
        "chat" => chat::run(sub),
        "queen" => dispatch_queen(sub, &home()?),
        "colony" => dispatch_colony(sub, &home()?),
        "session" => dispatch_session(sub, &home()?),
        "skill" => dispatch_skill(sub, &home()?),
        "mcp" => dispatch_mcp(sub, &home()?),
        "janitor" => dispatch_janitor(sub, &home()?),
        "debugger" => dispatch_debugger(sub, &home()?),
        other => not_implemented(other, "MAP.md"),
    }
}

/// Run a parsed `hive-cred` invocation. Returns the process exit code.
pub fn run_hive_cred(matches: &ArgMatches) -> Result<i32, CliError> {
    let (name, sub) = matches
        .subcommand()
        .ok_or_else(|| CliError::Message("no command given".into()))?;
    let home = home()?;
    let as_json = flag_bool(sub, "json");
    let output = match name {
        "token" => cred::token(
            &home,
            flag(sub, "credential_id").unwrap_or_default(),
            flag(sub, "account").unwrap_or_default(),
            flag(sub, "key").unwrap_or_default(),
            as_json,
        )?,
        "browse" => cred::browse(&home, flag(sub, "query"), as_json)?,
        "inspect" => cred::inspect(
            &home,
            flag(sub, "credential_id").unwrap_or_default(),
            flag(sub, "account").unwrap_or_default(),
            as_json,
        )?,
        other => {
            return Err(CliError::NotImplemented(format!(
                "hive-cred: '{other}' is not implemented in this build; see MAP.md CLI-07"
            )));
        }
    };
    finish(output)
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::ArgAction;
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
    fn flag_access_with_an_undefined_id_is_none() {
        let command =
            Command::new("t").arg(Arg::new("json").long("json").action(ArgAction::SetTrue));
        let matches = command.try_get_matches_from(["t"]).unwrap();
        assert_eq!(flag(&matches, "project-dir"), None);
        assert!(!flag_bool(&matches, "project-dir"));
        assert_eq!(flag_many(&matches, "project-dir"), None);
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
        assert!(err.to_string().contains("1.0.15"));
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
    fn skill_fork_keeps_positional_and_flag_name_distinct() {
        let matches = hive_command()
            .try_get_matches_from(["hive", "skill", "fork", "alpha", "--name", "beta", "--yes"])
            .unwrap();
        let fork = matches
            .subcommand_matches("skill")
            .and_then(|skill| skill.subcommand_matches("fork"))
            .unwrap();
        assert_eq!(
            fork.get_one::<String>("name").map(String::as_str),
            Some("alpha")
        );
        assert_eq!(
            fork.get_one::<String>("flag-name").map(String::as_str),
            Some("beta")
        );
        assert!(fork.get_flag("yes"));
    }

    #[test]
    fn mcp_add_parses_multi_value_env() {
        let matches = hive_command()
            .try_get_matches_from([
                "hive",
                "mcp",
                "add",
                "--name",
                "s",
                "--transport",
                "stdio",
                "--env",
                "A=1",
                "B=2",
            ])
            .unwrap();
        let add = matches
            .subcommand_matches("mcp")
            .and_then(|mcp| mcp.subcommand_matches("add"))
            .unwrap();
        let env: Vec<&String> = add
            .get_many::<String>("env")
            .map(|values| values.collect())
            .unwrap_or_default();
        assert_eq!(env, vec!["A=1", "B=2"]);
    }

    #[test]
    fn cred_command_has_expected_subcommands() {
        let names: Vec<String> = hive_cred_command()
            .get_subcommands()
            .map(|c| c.get_name().to_string())
            .collect();
        assert_eq!(names, vec!["token", "browse", "inspect"]);
    }

    #[test]
    fn cred_leaves_accept_json_and_account() {
        let token = hive_cred_command()
            .try_get_matches_from([
                "hive-cred",
                "token",
                "google",
                "--account",
                "work",
                "--json",
            ])
            .unwrap();
        let token = token.subcommand_matches("token").unwrap();
        assert_eq!(
            token.get_one::<String>("credential_id").map(String::as_str),
            Some("google")
        );
        assert_eq!(
            token.get_one::<String>("account").map(String::as_str),
            Some("work")
        );
        assert!(token.get_flag("json"));

        let browse = hive_cred_command()
            .try_get_matches_from(["hive-cred", "browse", "google"])
            .unwrap();
        assert_eq!(
            browse
                .subcommand_matches("browse")
                .and_then(|browse| browse.get_one::<String>("query"))
                .map(String::as_str),
            Some("google")
        );

        let inspect = hive_cred_command()
            .try_get_matches_from(["hive-cred", "inspect", "google", "--json"])
            .unwrap();
        assert!(
            inspect
                .subcommand_matches("inspect")
                .unwrap()
                .get_flag("json")
        );
    }
}
