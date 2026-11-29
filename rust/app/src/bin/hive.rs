//! `hive` binary entry point.
//!
//! Trace: CLI-01. The front door grows here; the library owns the command tree.

#![forbid(unsafe_code)]

fn main() {
    let matches = hive_cli::hive_command().get_matches();
    match hive_cli::run_hive(&matches) {
        Ok(code) => std::process::exit(code),
        Err(err) => {
            eprintln!("{err}");
            std::process::exit(err.exit_code());
        }
    }
}
