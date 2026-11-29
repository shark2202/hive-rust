//! Shell-config lookup used by credential bootstrap.
//!
//! Trace: DATA-09. Upstream: `aden_tools.credentials.shell_config` (called by
//! `framework/credentials/key_storage.py`); reference
//! `go_hive/go-hive/internal/credentials/shell.go`. Only reading is ported
//! here; the shell-config writers belong to the setup/CLI task.

use std::path::{Path, PathBuf};

/// Shell family whose rc files are searched.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShellType {
    Bash,
    Zsh,
    Unknown,
}

fn file_exists(path: &Path) -> bool {
    path.is_file()
}

/// Home directory (`HIVE_HOME`'s parent is not necessarily the user's home).
pub fn user_home() -> Option<PathBuf> {
    hive_home::expand_user("~").ok()
}

/// Detect the shell from `SHELL`, then from rc-file presence.
pub fn detect_shell() -> ShellType {
    detect_shell_with(
        std::env::var("SHELL").ok().as_deref(),
        user_home().as_deref(),
    )
}

/// Detect with injected inputs (tests).
pub fn detect_shell_with(shell_env: Option<&str>, home: Option<&Path>) -> ShellType {
    if let Some(shell) = shell_env {
        if shell.contains("zsh") {
            return ShellType::Zsh;
        }
        if shell.contains("bash") {
            return ShellType::Bash;
        }
    }
    let Some(home) = home else {
        return ShellType::Unknown;
    };
    if file_exists(&home.join(".zshrc")) || file_exists(&home.join(".zshenv")) {
        return ShellType::Zsh;
    }
    if file_exists(&home.join(".bashrc")) || file_exists(&home.join(".bash_profile")) {
        return ShellType::Bash;
    }
    ShellType::Unknown
}

/// Candidate rc files in upstream order.
pub fn shell_candidates(home: &Path, shell: ShellType) -> Vec<PathBuf> {
    match shell {
        ShellType::Zsh => vec![home.join(".zshrc"), home.join(".zshenv")],
        ShellType::Bash => {
            if cfg!(windows) {
                vec![
                    home.join(".bash_profile"),
                    home.join(".bashrc"),
                    home.join(".profile"),
                ]
            } else {
                vec![
                    home.join(".bashrc"),
                    home.join(".bash_profile"),
                    home.join(".profile"),
                ]
            }
        }
        ShellType::Unknown => vec![home.join(".profile"), home.join(".bashrc")],
    }
}

/// First existing rc file, else the first candidate (`GetShellConfigPath`).
pub fn get_shell_config_path(home: &Path, shell: ShellType) -> PathBuf {
    let candidates = shell_candidates(home, shell);
    for candidate in &candidates {
        if file_exists(candidate) {
            return candidate.clone();
        }
    }
    candidates
        .into_iter()
        .next()
        .unwrap_or_else(|| home.join(".profile"))
}

/// `source <rc>` for the resolved shell config.
pub fn get_shell_source_command(home: &Path, shell: ShellType) -> String {
    format!("source {}", get_shell_config_path(home, shell).display())
}

/// Find `export VAR=value` in the shell's candidate rc files.
///
/// Mirrors the upstream regex `(?m)^export\\s+VAR=(.+)$`: the line must start
/// at column zero, value must be non-empty, and surrounding quotes are
/// stripped.
pub fn check_env_var_in_shell_config(
    home: &Path,
    env_var: &str,
    shell: ShellType,
) -> (bool, String) {
    let needle = format!("{env_var}=");
    for candidate in shell_candidates(home, shell) {
        if !file_exists(&candidate) {
            continue;
        }
        let Ok(content) = std::fs::read_to_string(&candidate) else {
            continue;
        };
        for line in content.lines() {
            let Some(rest) = line.strip_prefix("export") else {
                continue;
            };
            if !rest.starts_with([' ', '\t']) {
                continue;
            }
            let rest = rest.trim_start_matches([' ', '\t']);
            let Some(value) = rest.strip_prefix(&needle) else {
                continue;
            };
            let value = value.trim();
            if value.is_empty() {
                continue;
            }
            let value = strip_matching_quotes(value);
            return (true, value.to_string());
        }
    }
    (false, String::new())
}

fn strip_matching_quotes(value: &str) -> &str {
    let bytes = value.as_bytes();
    if bytes.len() >= 2
        && ((bytes[0] == b'"' && bytes[bytes.len() - 1] == b'"')
            || (bytes[0] == b'\'' && bytes[bytes.len() - 1] == b'\''))
    {
        &value[1..value.len() - 1]
    } else {
        value
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Parity: tools/tests/test_shell_config.py::test_get_shell_config_path_falls_back_to_profile_for_unknown_shell
    // and Go shell_test.go::TestShellConfigCandidates
    #[test]
    fn candidate_order_matches_reference() {
        let home = Path::new("/tmp/example-home");
        let zsh = shell_candidates(home, ShellType::Zsh);
        assert_eq!(zsh, [home.join(".zshrc"), home.join(".zshenv")]);
        let bash = shell_candidates(home, ShellType::Bash);
        #[cfg(not(windows))]
        assert_eq!(
            bash,
            [
                home.join(".bashrc"),
                home.join(".bash_profile"),
                home.join(".profile")
            ]
        );
        let unknown = shell_candidates(home, ShellType::Unknown);
        assert_eq!(unknown, [home.join(".profile"), home.join(".bashrc")]);
    }

    // Parity-exempt: Go TestDetectShell; Python takes the shell explicitly.
    #[test]
    fn detects_shell_from_env_then_config_files() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(
            detect_shell_with(Some("/bin/zsh"), Some(dir.path())),
            ShellType::Zsh
        );
        assert_eq!(
            detect_shell_with(Some("/bin/bash"), Some(dir.path())),
            ShellType::Bash
        );
        std::fs::write(dir.path().join(".bashrc"), "").unwrap();
        assert_eq!(
            detect_shell_with(Some("/bin/fish"), Some(dir.path())),
            ShellType::Bash
        );
        assert_eq!(
            detect_shell_with(Some("/bin/fish"), Some(Path::new("/nonexistent"))),
            ShellType::Unknown
        );
        assert_eq!(detect_shell_with(None, None), ShellType::Unknown);
    }

    // Parity: tools/tests/test_shell_config.py::test_check_env_var_in_shell_config_reads_bash_profile
    #[test]
    fn reads_export_lines_in_zshrc() {
        let dir = tempfile::tempdir().unwrap();
        let zshrc = dir.path().join(".zshrc");
        std::fs::write(
            &zshrc,
            "# comment\nexport QUOTED=\"double-value\"\nexport SINGLE='single-value'\nexport BARE=bare-value\nexport SPACED = ignored\n",
        )
        .unwrap();

        for (name, want) in [
            ("QUOTED", "double-value"),
            ("SINGLE", "single-value"),
            ("BARE", "bare-value"),
        ] {
            let (found, value) = check_env_var_in_shell_config(dir.path(), name, ShellType::Zsh);
            assert!(found, "{name} not found");
            assert_eq!(value, want);
        }
        assert_eq!(
            check_env_var_in_shell_config(dir.path(), "MISSING", ShellType::Zsh),
            (false, String::new())
        );

        assert_eq!(get_shell_config_path(dir.path(), ShellType::Zsh), zshrc);
        assert_eq!(
            get_shell_source_command(dir.path(), ShellType::Zsh),
            format!("source {}", zshrc.display())
        );
    }

    // Parity-exempt: reading user files respects only exact `export VAR=` lines.
    #[test]
    fn ignores_comments_and_nonexport_assignments() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join(".bashrc"),
            "# export HIDDEN=no\nHIDDEN=no\nexported=no\nexport OK=yes\n",
        )
        .unwrap();
        assert_eq!(
            check_env_var_in_shell_config(dir.path(), "HIDDEN", ShellType::Bash),
            (false, String::new())
        );
        assert_eq!(
            check_env_var_in_shell_config(dir.path(), "exported", ShellType::Bash),
            (false, String::new())
        );
        assert_eq!(
            check_env_var_in_shell_config(dir.path(), "OK", ShellType::Bash),
            (true, "yes".to_string())
        );
    }

    // Parity-exempt: non-ASCII values survive quoting rules.
    #[test]
    fn strips_quotes_around_non_ascii_values() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join(".zshrc"),
            "export 密钥=\"值 with spaces\"\n",
        )
        .unwrap();
        assert_eq!(
            check_env_var_in_shell_config(dir.path(), "密钥", ShellType::Zsh),
            (true, "值 with spaces".to_string())
        );
    }
}
