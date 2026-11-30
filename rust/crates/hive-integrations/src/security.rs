//! Path policy shared by the file-oriented integration tools.
//!
//! Trace: TOOL-06. Upstream:
//! `tools/src/aden_tools/tools/file_system_toolkits/security.py`
//! (`resolve_safe_path`, `get_sandboxed_path`).
//!
//! Parity: paths are expanded (`~`), resolved through symlinks, and must fall
//! inside `~/.hive/` or `~/aden/hive/exports/`; anything else returns the
//! upstream `ValueError` text (surfaced as `{"error": ...}` by the tools).
//! Non-existent paths resolve through their deepest existing ancestor, matching
//! `os.path.realpath`.

use std::path::{Component, Path, PathBuf};

/// `os.path.expanduser` for the `~` and `~/...` forms.
pub fn expand_user(path: &str) -> String {
    if path == "~" {
        return home_dir().to_string_lossy().into_owned();
    }
    if let Some(rest) = path.strip_prefix("~/") {
        return home_dir().join(rest).to_string_lossy().into_owned();
    }
    path.to_string()
}

/// The process home directory (`HOME`, falling back to an empty path).
pub fn home_dir() -> PathBuf {
    std::env::var_os("HOME").map_or_else(PathBuf::new, PathBuf::from)
}

/// Directories tools may read and write within.
pub fn allowed_roots() -> Vec<PathBuf> {
    let home = home_dir();
    vec![
        home.join(".hive"),
        home.join("aden").join("hive").join("exports"),
    ]
}

/// Lexically normalise an absolute path (`.`/`..` components removed).
///
/// Test-only helper documenting the lexical rule; production resolution uses
/// [`realpath`] (symlinks first, then `..`).
#[cfg(test)]
fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other),
        }
    }
    out
}

/// `os.path.realpath`: resolve components left to right, following symlinks
/// as they are encountered, so `..` applies to the *resolved* path (a symlink
/// followed by `..` leaves the link's target, exactly like Python).
fn realpath(path: &Path) -> PathBuf {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir().map_or_else(|_| path.to_path_buf(), |cwd| cwd.join(path))
    };
    let mut resolved = PathBuf::new();
    for component in absolute.components() {
        match component {
            Component::Prefix(_) | Component::RootDir => resolved.push(component.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                resolved.pop();
            }
            Component::Normal(part) => {
                let candidate = resolved.join(part);
                // Resolve the symlink when this component exists; keep the
                // lexical component when it does not (realpath semantics).
                resolved = candidate.canonicalize().unwrap_or(candidate);
            }
        }
    }
    resolved
}

/// Resolve a tool path and enforce the allowed roots.
///
/// Returns the resolved path, or the upstream `ValueError` message.
pub fn resolve_safe_path(path: &str) -> Result<PathBuf, String> {
    let path = path.trim();
    if path.is_empty() {
        return Err("Path cannot be empty.".to_string());
    }
    let resolved = realpath(Path::new(&expand_user(path)));
    for root in allowed_roots() {
        let real_root = realpath(&root);
        if resolved == real_root || resolved.starts_with(&real_root) {
            return Ok(resolved);
        }
    }
    Err(format!(
        "Access denied: '{path}' is outside allowed directories. Use absolute paths under ~/.hive/ or exports/."
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expands_home_prefixes() {
        let home = home_dir();
        assert_eq!(expand_user("~"), home.to_string_lossy());
        assert_eq!(
            expand_user("~/x/y"),
            home.join("x").join("y").to_string_lossy()
        );
        assert_eq!(expand_user("/abs/path"), "/abs/path");
        assert_eq!(expand_user("relative"), "relative");
    }

    #[test]
    fn rejects_empty_and_outside_paths() {
        assert_eq!(
            resolve_safe_path("   ").unwrap_err(),
            "Path cannot be empty."
        );
        assert!(resolve_safe_path("/etc/passwd").is_err());
        assert!(resolve_safe_path("/tmp/outside.csv").is_err());
    }

    #[test]
    fn accepts_paths_under_allowed_roots() {
        let inside = home_dir().join(".hive").join("exports").join("x.csv");
        let resolved = resolve_safe_path(&inside.to_string_lossy()).expect("inside ~/.hive");
        assert!(resolved.ends_with("x.csv"));
    }

    #[test]
    fn normalises_dot_segments() {
        assert_eq!(normalize(Path::new("/a/./b/../c")), PathBuf::from("/a/c"));
    }

    #[cfg(unix)]
    #[test]
    fn symlink_then_parent_uses_realpath_semantics() {
        let hive = home_dir().join(".hive");
        std::fs::create_dir_all(&hive).expect("create ~/.hive");
        let dir = tempfile::tempdir_in(&hive).expect("temp dir under ~/.hive");
        let link = dir.path().join("link");
        std::os::unix::fs::symlink("/etc", &link).expect("create symlink");

        // `link` resolves to /etc, so `link/../x.csv` resolves to /x.csv —
        // outside the allowed roots (Python realpath behaves the same).
        let path = format!("{}/../x.csv", link.to_string_lossy());
        let error = resolve_safe_path(&path).expect_err("symlink+.. must be denied");
        assert!(error.starts_with("Access denied:"), "{error}");

        // A plain symlink escape is denied too.
        let escaped = format!("{}/passwd", link.to_string_lossy());
        assert!(resolve_safe_path(&escaped).is_err());
    }
}
