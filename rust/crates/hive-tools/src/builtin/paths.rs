//! Sandbox path resolution for the file tools.
//!
//! Trace: RT-07. Parity: `tools/src/aden_tools/file_ops.py` path policy, via
//! `go_hive/internal/tools/builtin/paths.go`.
//!
//! Rules:
//!
//! * Relative paths anchor to the sandbox root; absolute paths are accepted
//!   only when they resolve inside it.
//! * A leading `~` / `~/` expands to the OS home directory.
//! * Symlinks are followed and rejected when their target leaves the root.
//!   For a path that does not exist yet, the deepest existing ancestor is
//!   checked so a symlinked parent cannot redirect the later create.
//! * An optional `write_safe_root` ceiling widens writes (not reads) beyond
//!   the sandbox root; anything outside every configured root is denied.

use std::fmt;
use std::path::{Component, Path, PathBuf};

use crate::error::ToolError;

/// A rejected path, with the upstream-facing message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PathError {
    /// Empty path.
    Empty,
    /// Embedded NUL byte.
    Nul,
    /// Resolved outside the sandbox root.
    Escape(String),
    /// Outside every configured `write_safe_root`.
    WriteSafeRoot {
        /// The caller-supplied path.
        raw: String,
        /// The configured roots, in configured order.
        roots: Vec<String>,
    },
    /// Filesystem resolution failed.
    Resolve {
        /// The caller-supplied path.
        raw: String,
        /// Underlying error text.
        message: String,
    },
}

impl fmt::Display for PathError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => write!(f, "path is required"),
            Self::Nul => write!(f, "path contains a NUL byte"),
            Self::Escape(raw) => write!(f, "path escapes the sandbox root: {raw}"),
            Self::WriteSafeRoot { raw, roots } => write!(
                f,
                "write denied: '{raw}' is outside the configured write_safe_root(s) ({})",
                roots.join(", ")
            ),
            Self::Resolve { raw, message } => write!(f, "resolve {raw:?}: {message}"),
        }
    }
}

impl std::error::Error for PathError {}

impl From<PathError> for ToolError {
    fn from(value: PathError) -> Self {
        ToolError::invalid(value.to_string())
    }
}

/// Resolve the sandbox root to a clean, symlink-free absolute directory.
pub fn resolve_root(raw: &Path) -> Result<PathBuf, ToolError> {
    let text = raw.to_string_lossy();
    let trimmed = text.trim();
    let candidate = if trimmed.is_empty() {
        std::env::current_dir().map_err(|error| {
            ToolError::invalid(format!("builtin: resolve working directory: {error}"))
        })?
    } else {
        absolute_candidate(
            &std::env::current_dir().map_err(|error| {
                ToolError::invalid(format!("builtin: resolve working directory: {error}"))
            })?,
            trimmed,
        )
        .map_err(ToolError::from)?
    };
    let real = std::fs::canonicalize(&candidate).map_err(|error| {
        ToolError::invalid(format!(
            "builtin: resolve sandbox root {trimmed:?}: {error}"
        ))
    })?;
    let metadata = std::fs::metadata(&real).map_err(|error| {
        ToolError::invalid(format!(
            "builtin: stat sandbox root {:?}: {error}",
            real.display()
        ))
    })?;
    if !metadata.is_dir() {
        return Err(ToolError::invalid(format!(
            "builtin: sandbox root {:?} is not a directory",
            real.display()
        )));
    }
    Ok(lexical_clean(&real))
}

/// Validate a read path and return the canonical path to use on disk.
pub fn resolve_path(root: &Path, raw: &str) -> Result<PathBuf, PathError> {
    let abs = absolute_candidate(root, raw)?;
    resolve_under(root, raw, &abs)
}

/// `resolve_path` plus the optional `write_safe_root` ceiling.
pub fn resolve_write_path(
    root: &Path,
    raw: &str,
    safe_roots: &[PathBuf],
) -> Result<PathBuf, PathError> {
    if safe_roots.is_empty() {
        return resolve_path(root, raw);
    }
    let abs = absolute_candidate(root, raw)?;
    match resolve_under(root, raw, &abs) {
        Ok(path) => Ok(path),
        Err(PathError::Escape(_)) => {
            for safe_root in safe_roots {
                let normalized =
                    std::fs::canonicalize(safe_root).unwrap_or_else(|_| lexical_clean(safe_root));
                if let Ok(path) = resolve_under(&normalized, raw, &abs) {
                    return Ok(path);
                }
            }
            Err(PathError::WriteSafeRoot {
                raw: raw.to_string(),
                roots: safe_roots
                    .iter()
                    .map(|path| path.display().to_string())
                    .collect(),
            })
        }
        Err(other) => Err(other),
    }
}

fn absolute_candidate(root: &Path, raw: &str) -> Result<PathBuf, PathError> {
    if raw.trim().is_empty() {
        return Err(PathError::Empty);
    }
    if raw.contains('\0') {
        return Err(PathError::Nul);
    }
    let candidate = expand_tilde(raw)?;
    let joined = if candidate.is_absolute() {
        candidate
    } else {
        root.join(candidate)
    };
    Ok(lexical_clean(&joined))
}

fn expand_tilde(raw: &str) -> Result<PathBuf, PathError> {
    if raw != "~" && !raw.starts_with("~/") && !raw.starts_with("~\\") {
        return Ok(PathBuf::from(raw));
    }
    let home = home_dir().ok_or_else(|| PathError::Resolve {
        raw: raw.to_string(),
        message: "could not determine the user home directory".to_string(),
    })?;
    if raw == "~" {
        return Ok(home);
    }
    Ok(home.join(&raw[2..]))
}

fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .filter(|path| !path.as_os_str().is_empty())
}

/// Enforce one containment ceiling. `abs` must live under `root` once
/// symlinks are resolved; when it does not exist yet, its deepest existing
/// ancestor must.
fn resolve_under(root: &Path, raw: &str, abs: &Path) -> Result<PathBuf, PathError> {
    match std::fs::canonicalize(abs) {
        Ok(real) => {
            if is_within(root, &real) {
                Ok(real)
            } else {
                Err(PathError::Escape(raw.to_string()))
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            let ancestor = deepest_existing(abs).map_err(|message| PathError::Resolve {
                raw: raw.to_string(),
                message,
            })?;
            let real_ancestor =
                std::fs::canonicalize(&ancestor).map_err(|error| PathError::Resolve {
                    raw: raw.to_string(),
                    message: error.to_string(),
                })?;
            if !is_within(root, &real_ancestor) {
                return Err(PathError::Escape(raw.to_string()));
            }
            let remainder = abs
                .strip_prefix(&ancestor)
                .map_err(|error| PathError::Resolve {
                    raw: raw.to_string(),
                    message: error.to_string(),
                })?;
            // The spelling is the realpath of the ancestor plus the remaining
            // components, so a path has one canonical form before and after it
            // is created (macOS reports /var and /private/var for the same
            // directory).
            Ok(lexical_clean(&real_ancestor.join(remainder)))
        }
        Err(error) => Err(PathError::Resolve {
            raw: raw.to_string(),
            message: error.to_string(),
        }),
    }
}

fn deepest_existing(path: &Path) -> Result<PathBuf, String> {
    let mut current = path.to_path_buf();
    loop {
        match std::fs::symlink_metadata(&current) {
            Ok(_) => return Ok(current),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                if !current.pop() {
                    return Err(format!("no existing ancestor for {}", path.display()));
                }
            }
            Err(error) => return Err(error.to_string()),
        }
    }
}

/// Whether `path` is `root` or a descendant of it (component-wise).
pub fn is_within(root: &Path, path: &Path) -> bool {
    path == root || path.strip_prefix(root).is_ok()
}

/// Lexically remove `.` and `..` components without touching the filesystem.
///
/// `// Parity: filepath.Abs` cleans the joined path before symlink resolution;
/// a `..` that walks above the filesystem root stays at the root.
fn lexical_clean(path: &Path) -> PathBuf {
    let mut out: Vec<Component<'_>> = Vec::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => match out.last() {
                Some(Component::Normal(_)) => {
                    out.pop();
                }
                Some(Component::RootDir) | Some(Component::Prefix(_)) => {}
                _ => out.push(component),
            },
            other => out.push(other),
        }
    }
    if out.is_empty() {
        PathBuf::from(".")
    } else {
        out.into_iter().collect()
    }
}

/// Normalize one configured `write_safe_root`: expand `~`, make absolute, and
/// realpath it when it exists.
pub fn normalize_write_root(raw: &str) -> Result<PathBuf, PathError> {
    let expanded = expand_tilde(raw.trim())?;
    let absolute = if expanded.is_absolute() {
        expanded
    } else {
        let cwd = std::env::current_dir().map_err(|error| PathError::Resolve {
            raw: raw.to_string(),
            message: error.to_string(),
        })?;
        cwd.join(expanded)
    };
    let cleaned = lexical_clean(&absolute);
    Ok(std::fs::canonicalize(&cleaned).unwrap_or(cleaned))
}

#[cfg(test)]
mod tests {
    // Parity: tools/src/aden_tools/file_ops.py path policy and
    // go_hive/internal/tools/builtin/paths.go.
    use super::*;

    fn root(dir: &tempfile::TempDir) -> PathBuf {
        std::fs::canonicalize(dir.path()).expect("canonical root")
    }

    #[test]
    fn relative_paths_anchor_to_root() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = root(&dir);
        let resolved = resolve_path(&root, "nested/file.txt").expect("resolve");
        assert_eq!(resolved, root.join("nested/file.txt"));
    }

    #[test]
    fn traversal_and_absolute_escape_are_rejected() {
        let dir = tempfile::tempdir().expect("tempdir");
        let outside = tempfile::tempdir().expect("outside");
        let root = root(&dir);
        for raw in ["../escape.txt", "../../escape.txt"] {
            let error = resolve_path(&root, raw).expect_err("escape");
            assert!(matches!(error, PathError::Escape(_)));
        }
        let absolute = outside.path().join("escape.txt");
        let error =
            resolve_write_path(&root, &absolute.display().to_string(), &[]).expect_err("absolute");
        assert!(error.to_string().contains("path escapes the sandbox root"));
    }

    #[test]
    fn empty_and_nul_paths_are_rejected() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = root(&dir);
        assert_eq!(resolve_path(&root, "   "), Err(PathError::Empty));
        assert_eq!(resolve_path(&root, "a\0b"), Err(PathError::Nul));
    }

    #[cfg(unix)]
    #[test]
    fn symlink_escape_is_rejected_for_reads_and_new_writes() {
        let dir = tempfile::tempdir().expect("tempdir");
        let outside = tempfile::tempdir().expect("outside");
        let root = root(&dir);
        std::fs::write(outside.path().join("secret.txt"), "secret").expect("write secret");
        std::os::unix::fs::symlink(outside.path().join("secret.txt"), root.join("link.txt"))
            .expect("symlink file");
        std::os::unix::fs::symlink(outside.path(), root.join("outdir")).expect("symlink dir");

        assert!(matches!(
            resolve_path(&root, "link.txt"),
            Err(PathError::Escape(_))
        ));
        assert!(matches!(
            resolve_write_path(&root, "outdir/planted.txt", &[]),
            Err(PathError::Escape(_))
        ));
        assert!(!outside.path().join("planted.txt").exists());
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_parent_of_a_new_file_is_checked() {
        let dir = tempfile::tempdir().expect("tempdir");
        let outside = tempfile::tempdir().expect("outside");
        let root = root(&dir);
        std::fs::create_dir(root.join("inner")).expect("mkdir");
        std::os::unix::fs::symlink(outside.path(), root.join("inner/out")).expect("symlink");
        assert!(matches!(
            resolve_write_path(&root, "inner/out/new.txt", &[]),
            Err(PathError::Escape(_))
        ));
        // Inside the root the deepest-existing ancestor is fine.
        assert!(resolve_write_path(&root, "inner/new.txt", &[]).is_ok());
    }

    #[test]
    fn safe_write_root_widens_writes_but_not_reads() {
        let dir = tempfile::tempdir().expect("tempdir");
        let safe = tempfile::tempdir().expect("safe");
        let root = root(&dir);
        let safe = root_for(&safe);
        let target = safe.join("allowed.txt");
        let resolved = resolve_write_path(
            &root,
            &target.display().to_string(),
            std::slice::from_ref(&safe),
        )
        .expect("allowed by safe root");
        assert_eq!(resolved, target);
        assert!(resolve_path(&root, &target.display().to_string()).is_err());

        let elsewhere = tempfile::tempdir().expect("elsewhere");
        let denied = elsewhere.path().join("denied.txt");
        let error =
            resolve_write_path(&root, &denied.display().to_string(), &[safe]).expect_err("denied");
        assert!(
            error
                .to_string()
                .contains("outside the configured write_safe_root(s)")
        );
    }

    fn root_for(dir: &tempfile::TempDir) -> PathBuf {
        std::fs::canonicalize(dir.path()).expect("canonical")
    }

    #[test]
    fn tilde_expands_to_the_user_home() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = root(&dir);
        let home = normalize_write_root("~").expect("home root");
        let resolved = resolve_write_path(
            &root,
            "~/hive-tools-tilde-probe",
            std::slice::from_ref(&home),
        )
        .expect("home is a configured safe root");
        assert_eq!(resolved, home.join("hive-tools-tilde-probe"));
        // Without the safe root the home path is outside the sandbox.
        assert!(matches!(
            resolve_path(&root, "~/hive-tools-tilde-probe"),
            Err(PathError::Escape(_))
        ));
    }
}
