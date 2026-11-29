//! `hive-cred` binary entry point.
//!
//! Trace: CLI-07.

#![forbid(unsafe_code)]

fn main() {
    let matches = hive_cli::hive_cred_command().get_matches();
    match hive_cli::run_hive_cred(&matches) {
        Ok(code) => std::process::exit(code),
        Err(err) => {
            eprintln!("{err}");
            std::process::exit(err.exit_code());
        }
    }
}
