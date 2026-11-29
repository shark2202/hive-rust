//! Path resolution and discovery helpers.
//!
//! Trace: RT-23. Parity: `framework/loader/agent_loader.py::AgentLoader.load`
//! (worker config discovery), `framework/server/app.py::validate_agent_path`
//! (allowed roots), and Python's `Path.expanduser()` / `Path.resolve()`
//! (non-strict) semantics. Reference: `go_hive/go-hive/internal/agents/validate.go`,
//! `pathname.go`, `discovery.go`.
//!
//! R-016: every caller-supplied path is resolved (symlinks included) and
//! checked against its allowed roots before the loader opens anything.

use std::ffi::OsStr;
use std::fs;
use std::path::{Component, Component::ParentDir, Path, PathBuf};

use walkdir::WalkDir;

use crate::error::{LoaderError, LoaderResult};

/// Alias kept for callers that only need the path-resolution error surface.
pub type ResolvePathError = LoaderError;

/// Worker-config sidecar stems upstream skips when picking a worker file.
///
/// Parity: `agent_loader.py::AgentLoader.load` (`("agent", "flowchart",
/// "triggers", "configuration", "metadata")`).
pub const WORKER_SIDECAR_STEMS: [&str; 5] = [
    "agent",
    "flowchart",
    "triggers",
    "configuration",
    "metadata",
];

/// Upstream `validate_agent_path` rejection text.
pub const INVALID_AGENT_PATH_MESSAGE: &str = "agent_path must be inside an allowed directory ($HIVE_HOME/colonies/, exports/, examples/, or $HIVE_HOME/agents/)";

/// Lexically normalize `.`/`..` without touching the filesystem.
pub fn clean_path(path: &Path) -> PathBuf {
    let mut output = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Prefix(prefix) => output.push(prefix.as_os_str()),
            Component::RootDir => output.push(Component::RootDir.as_os_str()),
            Component::CurDir => {}
            ParentDir => {
                if output.file_name().is_some() {
                    output.pop();
                } else if !output.is_absolute() {
                    output.push("..");
                }
            }
            Component::Normal(name) => output.push(name),
        }
    }
    output
}

/// Resolve existing ancestors with `fs::canonicalize` and append the
/// non-existing tail unchanged (Go `resolveNonStrict`, Python `resolve(strict=False)`).
pub fn resolve_non_strict(path: &Path) -> PathBuf {
    if let Ok(resolved) = fs::canonicalize(path) {
        return resolved;
    }
    let mut suffix: Vec<std::ffi::OsString> = Vec::new();
    let mut current = path.to_path_buf();
    loop {
        if let Ok(resolved) = fs::canonicalize(&current) {
            let mut output = resolved;
            for part in suffix.iter().rev() {
                output.push(part);
            }
            return output;
        }
        let Some(parent) = current.parent() else {
            return path.to_path_buf();
        };
        if parent == current {
            return path.to_path_buf();
        }
        if let Some(name) = current.file_name() {
            suffix.push(name.to_os_string());
        }
        current = parent.to_path_buf();
    }
}

/// Python `Path.expanduser()` + `Path.absolute()` + non-strict resolution.
///
/// A path containing an embedded NUL is rejected with the upstream
/// `ValueError("embedded null byte")` text.
pub fn resolve_path(path: impl AsRef<Path>) -> LoaderResult<PathBuf> {
    let path = path.as_ref();
    if path.to_string_lossy().contains('\0') {
        return Err(LoaderError::NullByte);
    }
    let expanded = hive_home::expand_user(&path.to_string_lossy())?;
    let absolute = if expanded.is_absolute() {
        expanded
    } else {
        std::env::current_dir()?.join(expanded)
    };
    Ok(resolve_non_strict(&clean_path(&absolute)))
}

/// Python `Path.is_relative_to` / Go `IsRelativeTo` (component-wise).
pub fn is_relative_to(path: &Path, root: &Path) -> bool {
    path.starts_with(root)
}

fn path_equal(left: &Path, right: &Path) -> bool {
    left == right
}

/// Roots `validate_agent_path` accepts.
///
/// Parity: `framework/server/app.py::_get_allowed_agent_roots`:
/// `$HIVE_HOME/colonies/`, `<repo>/exports/`, `<repo>/examples/`,
/// `$HIVE_HOME/agents/`.
#[derive(Clone, Debug)]
pub struct AllowedRoots {
    pub colonies_dir: PathBuf,
    pub repo_root: PathBuf,
    pub agents_dir: PathBuf,
}

impl AllowedRoots {
    /// Build the root set from the state home and repository root.
    pub fn new(
        colonies_dir: impl Into<PathBuf>,
        repo_root: impl Into<PathBuf>,
        agents_dir: impl Into<PathBuf>,
    ) -> Self {
        Self {
            colonies_dir: colonies_dir.into(),
            repo_root: repo_root.into(),
            agents_dir: agents_dir.into(),
        }
    }

    /// Resolve every root (symlinks included).
    pub fn resolve(&self) -> LoaderResult<Vec<PathBuf>> {
        let candidates = [
            self.colonies_dir.clone(),
            self.repo_root.join("exports"),
            self.repo_root.join("examples"),
            self.agents_dir.clone(),
        ];
        candidates.into_iter().map(resolve_path).collect()
    }

    /// Resolve `agent_path` and require it to be strictly inside one root.
    pub fn validate(&self, agent_path: impl AsRef<Path>) -> LoaderResult<PathBuf> {
        let roots = self.resolve()?;
        validate_agent_path(agent_path, &roots)
    }
}

/// Require `agent_path` to be strictly inside one of `roots`.
///
/// Parity: `framework/server/app.py::validate_agent_path` (equal to the root
/// itself is rejected too).
pub fn validate_agent_path(
    agent_path: impl AsRef<Path>,
    roots: &[PathBuf],
) -> LoaderResult<PathBuf> {
    let resolved = resolve_path(agent_path)?;
    for root in roots {
        let Ok(resolved_root) = resolve_path(root) else {
            continue;
        };
        if is_relative_to(&resolved, &resolved_root) && !path_equal(&resolved, &resolved_root) {
            return Ok(resolved);
        }
    }
    Err(LoaderError::InvalidAgentPath)
}

/// Worker config JSON files in `dir`, sorted by filename.
///
/// Parity: `AgentLoader.load` — regular files with the `.json` suffix whose
/// stem is not one of [`WORKER_SIDECAR_STEMS`]. A missing/unreadable directory
/// is an error (upstream `iterdir()` raises).
pub fn find_worker_config_files(dir: &Path) -> LoaderResult<Vec<PathBuf>> {
    let mut configs = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        let metadata = fs::metadata(&path)?;
        if !metadata.is_file() {
            continue;
        }
        if path.extension() != Some(OsStr::new("json")) {
            continue;
        }
        let stem = path
            .file_stem()
            .map(|stem| stem.to_string_lossy().into_owned())
            .unwrap_or_default();
        if WORKER_SIDECAR_STEMS.contains(&stem.as_str()) {
            continue;
        }
        configs.push(path);
    }
    configs.sort();
    Ok(configs)
}

/// Agent directories directly under `root` that hold at least one worker
/// config, sorted by name.
///
/// Reference: `go_hive/internal/agents::DiscoverAgentDirs`.
pub fn discover_agent_dirs(root: impl AsRef<Path>) -> Vec<PathBuf> {
    let root = root.as_ref();
    let Ok(metadata) = fs::metadata(root) else {
        return Vec::new();
    };
    if !metadata.is_dir() {
        return Vec::new();
    }
    let mut dirs = Vec::new();
    for entry in WalkDir::new(root)
        .min_depth(1)
        .max_depth(1)
        .sort_by_file_name()
    {
        let Ok(entry) = entry else {
            continue;
        };
        if !entry.file_type().is_dir() {
            continue;
        }
        let path = entry.path();
        if find_worker_config_files(path)
            .map(|configs| configs.is_empty())
            .unwrap_or(true)
        {
            continue;
        }
        dirs.push(resolve_path(path).unwrap_or_else(|_| path.to_path_buf()));
    }
    dirs.sort();
    dirs
}

/// The final path component (Python `Path.name`).
pub fn path_name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clean_path_collapses_cur_and_parent_components() {
        assert_eq!(clean_path(Path::new("/a/./b/../c")), PathBuf::from("/a/c"));
        assert_eq!(clean_path(Path::new("/../a")), PathBuf::from("/a"));
    }

    #[test]
    fn resolve_path_rejects_embedded_nul() {
        let error = resolve_path("/tmp/bad\0name").unwrap_err();
        assert_eq!(error.to_string(), "embedded null byte");
    }

    #[test]
    fn resolve_path_expands_tilde() {
        let home = std::env::var("HOME").unwrap_or_default();
        let resolved = resolve_path("~/agent").unwrap();
        assert_eq!(
            resolved,
            resolve_non_strict(&PathBuf::from(home).join("agent"))
        );
    }

    #[test]
    fn resolve_path_traversal_reaches_parent() {
        let base = std::env::temp_dir();
        let resolved = resolve_path(base.join("inside").join("..").join("outside")).unwrap();
        assert_eq!(resolved, resolve_non_strict(&base.join("outside")));
    }

    #[test]
    fn validate_agent_path_accepts_inside_and_rejects_outside_and_root() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("colonies");
        fs::create_dir_all(root.join("colony-a")).unwrap();
        let roots = vec![resolve_path(&root).unwrap()];
        let inside = validate_agent_path(root.join("colony-a"), &roots).unwrap();
        assert!(inside.starts_with(resolve_path(&root).unwrap()));
        assert!(matches!(
            validate_agent_path(root.join(".."), &roots),
            Err(LoaderError::InvalidAgentPath)
        ));
        assert!(matches!(
            validate_agent_path(&root, &roots),
            Err(LoaderError::InvalidAgentPath)
        ));
    }

    #[test]
    fn allowed_roots_include_exports_examples_and_agents() {
        let temp = tempfile::tempdir().unwrap();
        let roots = AllowedRoots::new(
            temp.path().join("colonies"),
            temp.path(),
            temp.path().join("agents"),
        );
        let resolved = roots.resolve().unwrap();
        assert_eq!(resolved.len(), 4);
        assert!(resolved.contains(&resolve_path(temp.path().join("exports")).unwrap()));
        assert!(resolved.contains(&resolve_path(temp.path().join("examples")).unwrap()));
    }

    #[cfg(unix)]
    #[test]
    fn validate_agent_path_rejects_symlink_escape() {
        use std::os::unix::fs::symlink;
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("colonies");
        let outside = temp.path().join("outside");
        fs::create_dir_all(&root).unwrap();
        fs::create_dir_all(&outside).unwrap();
        let link = root.join("escape");
        symlink(&outside, &link).unwrap();
        let roots = vec![resolve_path(&root).unwrap()];
        assert!(matches!(
            validate_agent_path(&link, &roots),
            Err(LoaderError::InvalidAgentPath)
        ));
    }

    fn write(path: &Path, contents: &str) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, contents).unwrap();
    }

    #[test]
    fn worker_config_discovery_skips_sidecars_and_sorts() {
        let temp = tempfile::tempdir().unwrap();
        write(&temp.path().join("zeta.json"), "{}");
        write(&temp.path().join("alpha.json"), "{}");
        write(&temp.path().join("metadata.json"), "{}");
        write(&temp.path().join("agent.json"), "{}");
        write(&temp.path().join("flowchart.json"), "{}");
        write(&temp.path().join("triggers.json"), "{}");
        write(&temp.path().join("configuration.json"), "{}");
        write(&temp.path().join("notes.txt"), "x");
        fs::create_dir_all(temp.path().join("nested.json")).unwrap();

        let files: Vec<String> = find_worker_config_files(temp.path())
            .unwrap()
            .into_iter()
            .map(|path| path.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(files, vec!["alpha.json", "zeta.json"]);
    }

    #[test]
    fn worker_config_discovery_errors_on_missing_directory() {
        let temp = tempfile::tempdir().unwrap();
        let error = find_worker_config_files(&temp.path().join("missing")).unwrap_err();
        assert!(matches!(error, LoaderError::Io(_)));
    }

    #[test]
    fn discover_agent_dirs_only_lists_directories_with_workers() {
        let temp = tempfile::tempdir().unwrap();
        write(&temp.path().join("one").join("worker.json"), "{}");
        write(&temp.path().join("two").join("metadata.json"), "{}");
        fs::create_dir_all(temp.path().join("three")).unwrap();
        let dirs: Vec<String> = discover_agent_dirs(temp.path())
            .into_iter()
            .map(|path| path.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(dirs, vec!["one"]);
    }

    #[test]
    fn non_ascii_agent_directory_loads() {
        let temp = tempfile::tempdir().unwrap();
        write(
            &temp.path().join("殖民地").join("工人.json"),
            "{\"name\":\"工人\"}",
        );
        let dirs = discover_agent_dirs(temp.path());
        assert_eq!(dirs.len(), 1);
        assert_eq!(path_name(&dirs[0]), "殖民地");
    }
}
