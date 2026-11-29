//! `hive debugger`.
//!
//! Trace: CLI-05. Parity: `framework/debugger/cli.py`. Upstream shells out to
//! `scripts/llm_debug_log_visualizer.py` (a Python script that is not part of
//! the Rust deliverable). The Rust binary keeps the same observable behaviour
//! for the two offline cases: no logs (exit 0) and no visualizer (exit 1,
//! pointing at the server-side datalog). It never fakes a running viewer.

use std::path::{Path, PathBuf};

use hive_home::Home;

use crate::CliError;
use crate::util::Output;

fn has_jsonl_logs(logs_dir: &Path) -> bool {
    let Ok(entries) = std::fs::read_dir(logs_dir) else {
        return false;
    };
    entries.flatten().any(|entry| {
        entry
            .file_type()
            .map(|kind| kind.is_file())
            .unwrap_or(false)
            && entry.path().extension().and_then(|ext| ext.to_str()) == Some("jsonl")
    })
}

fn visualizer_script() -> PathBuf {
    std::env::current_dir()
        .unwrap_or_else(|_| PathBuf::from("."))
        .join("scripts")
        .join("llm_debug_log_visualizer.py")
}

/// `hive debugger [--logs-dir PATH] ...`.
pub fn run(home: &Home, logs_dir: Option<&str>) -> Result<Output, CliError> {
    let logs_dir = match logs_dir {
        Some(path) => PathBuf::from(path),
        None => home.llm_logs_dir(),
    };
    if !logs_dir.is_dir() || !has_jsonl_logs(&logs_dir) {
        return Ok(Output::ok(format!(
            "No LLM debug logs found in {}.\n\
             LLM turn logging is now server-side (LLM proxy datalog); \
             set HIVE_ENABLE_LLM_LOGS=1 to capture local debug logs.\n",
            logs_dir.display()
        )));
    }

    let script = visualizer_script();
    if !script.is_file() {
        return Ok(Output::error_stdout(
            format!(
                "Visualizer script missing: {}\n\
                 It ships with the OSS hive repo (scripts/llm_debug_log_visualizer.py); \
                 for proxy traffic, use the server-side datalog \
                 (llm/scripts/datalog_replay.py in hive-backend) instead.\n",
                script.display()
            ),
            1,
        ));
    }

    // The script exists, but running it would require a Python interpreter —
    // forbidden for the standalone Rust binary. Report it instead of faking a
    // viewer (R-021).
    Ok(Output::error_stdout(
        format!(
            "Visualizer script found at {}, but the standalone Rust binary does not embed a \
             Python interpreter. Use the server-side datalog instead \
             (llm/scripts/datalog_replay.py in hive-backend).\n",
            script.display()
        ),
        1,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn home() -> (tempfile::TempDir, Home) {
        let dir = tempfile::tempdir().unwrap();
        let home = Home::new(dir.path().join("hive"));
        (dir, home)
    }

    #[test]
    fn no_logs_is_success_with_guidance() {
        let (_dir, home) = home();
        let output = run(&home, None).unwrap();
        assert_eq!(output.code, 0);
        assert!(output.stdout.contains("No LLM debug logs found in"));
        assert!(output.stdout.contains("HIVE_ENABLE_LLM_LOGS=1"));
    }

    #[test]
    fn custom_logs_dir_with_jsonl_but_no_script_exits_one() {
        let (dir, home) = home();
        let logs = dir.path().join("logs");
        std::fs::create_dir_all(&logs).unwrap();
        std::fs::write(logs.join("turn.jsonl"), "{}\n").unwrap();
        let output = run(&home, Some(logs.to_str().unwrap())).unwrap();
        assert_eq!(output.code, 1);
        assert!(output.stdout.contains("Visualizer script missing:"));
    }
}
