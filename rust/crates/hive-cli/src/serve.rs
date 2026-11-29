//! `hive serve` / `hive open`: run the HTTP server.
//!
//! Trace: CLI-01, SRV-24.

use clap::ArgMatches;
use hive_home::Home;

use crate::{CliError, flag, flag_bool};

fn flag_u16(matches: &ArgMatches, id: &str, default: u16) -> u16 {
    flag(matches, id)
        .and_then(|value| value.parse::<u16>().ok())
        .unwrap_or(default)
}

/// Run the server until shutdown.
pub fn run(matches: &ArgMatches, home: &Home, open: bool) -> Result<i32, CliError> {
    let host = flag(matches, "host").unwrap_or("127.0.0.1").to_string();
    let port = flag_u16(matches, "port", 8787);
    let open = open || flag_bool(matches, "open");
    let options = hive_server_app::ServeOptions {
        host,
        port,
        open,
        frontend_dist: None,
    };
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|error| CliError::Message(format!("tokio: {error}")))?;
    runtime
        .block_on(hive_server_app::serve(home.clone(), options))
        .map_err(|error| CliError::Message(error.to_string()))?;
    Ok(0)
}
