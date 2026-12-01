//! Bundled framework skills, embedded at compile time.
//!
//! Trace: DATA-07. Upstream: `framework/skills/_default_skills/` and
//! `_preset_skills/`, discovered via `Path(__file__).parent`. The Go port
//! embeds the same trees and extracts them under `<HIVE_HOME>/cache/skills`;
//! this crate embeds them with `include_str!` and materializes them under
//! `<HIVE_HOME>/cache/skills/bundled`.
//!
//! Materialization is idempotent: a file is only rewritten when its bytes
//! differ. Writes go through `hive-foundation`'s atomic writer, so a concurrent
//! reader never sees a partially written SKILL.md (R-016).

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use hive_foundation::atomicfs;

include!("assets_manifest.rs");

/// Prefer the checkout source path for a bundled skill when it exists.
///
/// Upstream reports `core/framework/skills/_default_skills/...` when running
/// from a checkout; the standalone binary only has the extracted cache. When
/// `cwd/core/framework/skills/<rel>` (or `../core/...`) exists, report that
/// path so a migrating checkout matches upstream byte for byte (MIG-05).
pub fn checkout_location(bundled_root: &Path, location: &Path) -> Option<PathBuf> {
    checkout_location_in(
        bundled_root,
        location,
        &[
            Path::new("core/framework/skills"),
            Path::new("../core/framework/skills"),
        ],
    )
}

/// [`checkout_location`] with explicit candidate roots (tests avoid cwd).
pub fn checkout_location_in(
    bundled_root: &Path,
    location: &Path,
    bases: &[&Path],
) -> Option<PathBuf> {
    let relative = location.strip_prefix(bundled_root).ok()?;
    for base in bases {
        let candidate = base.join(relative);
        if candidate.is_file() {
            return candidate.canonicalize().ok();
        }
    }
    None
}

/// The two bundled trees extracted for one cache root.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BundledDirs {
    /// The extraction root (parent of `_default_skills`).
    pub root: PathBuf,
    /// Always-on framework skills.
    pub default_skills: PathBuf,
    /// Capability packs that ship off by default.
    pub preset_skills: PathBuf,
}

/// `<HIVE_HOME>/cache/skills/bundled`, or `None` when no home resolves.
pub fn cache_root() -> Option<PathBuf> {
    hive_home::resolve()
        .ok()
        .map(|home| home.cache_dir().join("skills").join("bundled"))
}

/// Materialize the embedded trees under `root` and return their paths.
///
/// Upstream reads the package directory directly; the extracted root is an
/// environment-dependent absolute path in both ports, so `<location>` values
/// remain environment-dependent and are not a frozen contract.
pub fn ensure_bundled(root: &Path) -> io::Result<BundledDirs> {
    for (rel_path, content) in BUNDLED_FILES {
        // The manifest is compile-time data, but keep the boundary check so a
        // future generator cannot escape the cache root.
        if Path::new(rel_path)
            .components()
            .any(|component| matches!(component, std::path::Component::ParentDir))
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("bundled path escapes the cache root: {rel_path}"),
            ));
        }
        let path = root.join(rel_path);
        if let Ok(existing) = fs::read_to_string(&path)
            && existing == *content
        {
            continue;
        }
        atomicfs::write_file(&path, content.as_bytes(), Some(0o644))?;
    }
    Ok(BundledDirs {
        root: root.to_path_buf(),
        default_skills: root.join("_default_skills"),
        preset_skills: root.join("_preset_skills"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manifest_contains_default_and_preset_skills() {
        assert!(
            BUNDLED_FILES
                .iter()
                .any(|(path, _)| *path == "_default_skills/writing-hive-skills/SKILL.md")
        );
        assert!(
            BUNDLED_FILES
                .iter()
                .any(|(path, _)| *path == "_preset_skills/chart-creation-foundations/SKILL.md")
        );
        assert!(
            BUNDLED_FILES
                .iter()
                .any(|(path, _)| *path == "_default_skills/pdf/REFERENCE.md")
        );
    }

    #[test]
    fn ensure_materializes_all_embedded_files() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("cache/skills/bundled");
        let dirs = ensure_bundled(&root).unwrap();
        assert!(
            dirs.default_skills
                .join("browser-automation/SKILL.md")
                .is_file()
        );
        assert!(
            dirs.preset_skills
                .join("chart-creation-foundations/SKILL.md")
                .is_file()
        );
        assert!(dirs.default_skills.join("pdf/REFERENCE.md").is_file());
        // Idempotent second pass leaves an identical tree.
        ensure_bundled(&root).unwrap();
        let text =
            fs::read_to_string(dirs.default_skills.join("browser-automation/SKILL.md")).unwrap();
        assert!(text.contains("GCU Browser Automation"));
    }
}

#[cfg(test)]
mod checkout_tests {
    use super::*;

    #[test]
    fn prefers_existing_checkout_source() {
        let temp = tempfile::tempdir().expect("temp dir");
        let bundled = temp.path().join("cache/skills/bundled");
        let source = temp.path().join("core/framework/skills");
        std::fs::create_dir_all(source.join("_default_skills/demo")).expect("source dir");
        std::fs::write(source.join("_default_skills/demo/SKILL.md"), "x").expect("skill");
        let location = bundled.join("_default_skills/demo/SKILL.md");

        let found =
            checkout_location_in(&bundled, &location, &[source.as_path()]).expect("checkout path");
        assert!(found.ends_with("_default_skills/demo/SKILL.md"));

        let missing = checkout_location_in(
            &bundled,
            &bundled.join("_default_skills/other/SKILL.md"),
            &[source.as_path()],
        );
        assert!(missing.is_none());
        assert!(
            checkout_location_in(&bundled, &location, &[temp.path().join("nope").as_path()])
                .is_none()
        );
    }
}
