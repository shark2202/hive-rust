//! Path resolution helpers.
//!
//! Trace: DATA-03. Upstream `Path.resolve()` + `Path.is_relative_to()`;
//! structural reference `go_hive`'s `resolveExistingPath`/`isRelativeTo`.
//! Resolution is non-strict: missing components are appended to the resolved
//! existing prefix, matching `Path.resolve()` on Python 3.11.

use std::path::{Path, PathBuf};

/// Resolve symlinks and make `path` absolute, tolerating missing components.
pub fn resolve_existing(path: &Path) -> PathBuf {
    let mut rest = PathBuf::new();
    let mut current = path.to_path_buf();
    loop {
        if let Ok(resolved) = current.canonicalize() {
            return resolved.join(&rest);
        }
        let Some(parent) = current.parent() else {
            return current.join(&rest);
        };
        if parent == current {
            return current.join(&rest);
        }
        let Some(name) = current.file_name() else {
            return current.join(&rest);
        };
        rest = Path::new(name).join(&rest);
        current = parent.to_path_buf();
    }
}

/// Python `Path.is_relative_to`: component-wise containment.
pub fn is_relative_to(child: &Path, base: &Path) -> bool {
    child.starts_with(base)
}

/// String-prefix containment over resolved paths, matching upstream
/// `str(candidate.resolve()).startswith(str(root.resolve()))` in the v3
/// migration.
pub fn resolved_prefix_matches(candidate: &Path, root: &Path) -> bool {
    let candidate = resolve_existing(candidate);
    let root = resolve_existing(root);
    candidate
        .to_string_lossy()
        .starts_with(&*root.to_string_lossy())
}

#[cfg(test)]
mod tests {
    // Parity: Path.resolve()/is_relative_to(), go_hive resolveExistingPath
    use super::*;

    #[test]
    fn resolves_missing_components_below_an_existing_cwd() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("missing").join("file.json");
        let resolved = resolve_existing(&target);
        assert!(resolved.is_absolute());
        assert!(resolved.ends_with("missing/file.json"));
    }

    #[test]
    fn containment_rejects_parent_traversal() {
        let dir = tempfile::tempdir().unwrap();
        let base = resolve_existing(dir.path());
        assert!(is_relative_to(&base.join("child"), &base));
        assert!(is_relative_to(&base, &base));
        assert!(!is_relative_to(
            &resolve_existing(&base.join("..").join("escape")),
            &base
        ));
    }

    #[test]
    fn prefix_matching_is_component_agnostic_like_python_startswith() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("colonies");
        std::fs::create_dir_all(root.join("c1")).unwrap();
        assert!(resolved_prefix_matches(&root.join("c1"), &root));
        assert!(!resolved_prefix_matches(
            &dir.path().join("elsewhere"),
            &root
        ));
    }
}
