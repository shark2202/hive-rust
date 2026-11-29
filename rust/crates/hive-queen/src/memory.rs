//! Queen memory scope wiring.
//!
//! Trace: RT-10. Parity: `framework/agents/queen/queen_memory_v2.py`
//! (`global_memory_dir`, `colony_memory_dir`, `queen_memory_dir`,
//! `agent_memory_dir`), `recall_selector.py` (`memory_index`,
//! `build_scoped_recall_blocks`). The storage, scanning and selection logic
//! lives in `hive-memory` (DATA-08); this module resolves the queen's scopes
//! under `HIVE_HOME` and names the reminder labels.
//! Reference: `go_hive/go-hive/internal/queen` (`memory_wiring.go`).

use std::path::PathBuf;

use hive_memory::{
    MemoryIndexScope, MemoryIndexScopeListing, MemorySelector, build_scoped_recall_blocks,
    memory_index, scan_memory_files,
};

use crate::{QueenError, QueenResult};

/// The three memory scopes a queen reads.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QueenMemoryScopes {
    /// `memories/global/` — shared by every queen and colony.
    pub global: PathBuf,
    /// `memories/agents/queens/<queen_id>/` — this queen's notes.
    pub queen: PathBuf,
    /// `memories/colonies/<colony_id>/` — present only inside a colony.
    pub colony: Option<PathBuf>,
}

/// Resolve the queen's scope directories.
///
/// R-016: queen and colony names are validated before they become path
/// segments (both are single segments; no separators, `.` or `..`).
pub fn scopes(
    home: &hive_home::Home,
    queen_id: &str,
    colony_id: Option<&str>,
) -> QueenResult<QueenMemoryScopes> {
    hive_types::QueenId::try_new(queen_id.to_string())?;
    let colony = match colony_id {
        Some(colony_id) => {
            hive_types::ColonyId::try_new(colony_id.to_string())?;
            Some(home.memories_dir().join("colonies").join(colony_id))
        }
        None => None,
    };
    Ok(QueenMemoryScopes {
        global: home.memories_dir().join("global"),
        queen: home
            .memories_dir()
            .join("agents")
            .join("queens")
            .join(queen_id),
        colony,
    })
}

/// The directories backing one queen-scope read.
pub fn queen_memory_scopes(
    home: &hive_home::Home,
    queen_id: &str,
    colony_id: Option<&str>,
) -> QueenResult<QueenMemoryScopes> {
    scopes(home, queen_id, colony_id)
}

impl QueenMemoryScopes {
    /// Create the global and queen directories (colony when present).
    pub fn init(&self) -> std::io::Result<()> {
        std::fs::create_dir_all(&self.global)?;
        std::fs::create_dir_all(&self.queen)?;
        if let Some(colony) = &self.colony {
            std::fs::create_dir_all(colony)?;
        }
        Ok(())
    }

    /// The `(label, directory)` scopes for `memory_index`.
    ///
    /// Parity: `recall_selector.py::memory_index` labels.
    pub fn index_scopes(&self, queen_id: &str) -> Vec<MemoryIndexScope> {
        let mut scopes = vec![
            MemoryIndexScope {
                label: "Global Memories".into(),
                dir: Some(self.global.clone()),
            },
            MemoryIndexScope {
                label: format!("Queen Memories: {queen_id}"),
                dir: Some(self.queen.clone()),
            },
        ];
        if let Some(colony) = &self.colony {
            scopes.push(MemoryIndexScope {
                label: "Colony Memories".into(),
                dir: Some(colony.clone()),
            });
        }
        scopes
    }
}

/// Every note in each scope as a manifest line.
///
/// Parity: `recall_selector.py::memory_index`.
pub fn index(scopes: &[MemoryIndexScope]) -> Vec<MemoryIndexScopeListing> {
    memory_index(scopes)
}

/// The notes in the global scope (newest first, capped).
pub fn global_notes(home: &hive_home::Home) -> Vec<hive_memory::MemoryFile> {
    scan_memory_files(&home.memories_dir().join("global"))
}

/// The notes in a queen's scope.
pub fn queen_notes(
    home: &hive_home::Home,
    queen_id: &str,
) -> QueenResult<Vec<hive_memory::MemoryFile>> {
    Ok(scan_memory_files(&scopes(home, queen_id, None)?.queen))
}

/// Build the global and queen recall blocks for one user turn.
///
/// Parity: `recall_selector.py::build_scoped_recall_blocks`. The selector is
/// the model seam; tests use a fake and production wires the LLM.
pub fn recall_blocks(
    selector: &dyn MemorySelector,
    query: &str,
    home: &hive_home::Home,
    queen_id: &str,
    global_max_results: i64,
    queen_max_results: i64,
) -> QueenResult<(String, String)> {
    let scopes = scopes(home, queen_id, None)?;
    Ok(build_scoped_recall_blocks(
        selector,
        query,
        &scopes.global,
        Some(&scopes.queen),
        Some(queen_id),
        global_max_results,
        queen_max_results,
    ))
}

/// Validate a worker/agent memory name before it becomes a path segment.
pub fn validate_agent_name(name: &str) -> QueenResult<()> {
    hive_types::WorkerId::try_new(name.to_string())
        .map(|_| ())
        .map_err(QueenError::from)
}

#[cfg(test)]
mod tests {
    use super::*;
    use hive_memory::MemoryResult;

    fn home(dir: &tempfile::TempDir) -> hive_home::Home {
        hive_home::Home::new(dir.path().join("home"))
    }

    fn write_note(path: &std::path::Path, name: &str, kind: &str, description: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(
            path,
            format!("---\nname: {name}\ndescription: {description}\ntype: {kind}\n---\n\nbody\n"),
        )
        .unwrap();
    }

    struct FakeSelector {
        reply: String,
    }

    impl MemorySelector for FakeSelector {
        fn select(&self, _query: &str, _manifest: &str) -> MemoryResult<String> {
            Ok(self.reply.clone())
        }
    }

    #[test]
    fn scope_paths_match_upstream_layout() {
        let dir = tempfile::tempdir().unwrap();
        let home = home(&dir);
        let scopes = scopes(&home, "queen_growth", Some("morning_digest")).unwrap();
        assert_eq!(scopes.global, home.memories_dir().join("global"));
        assert_eq!(
            scopes.queen,
            home.memories_dir()
                .join("agents")
                .join("queens")
                .join("queen_growth")
        );
        assert_eq!(
            scopes.colony.unwrap(),
            home.memories_dir().join("colonies").join("morning_digest")
        );
    }

    #[test]
    fn traversal_names_are_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let home = home(&dir);
        assert!(scopes(&home, "../etc", None).is_err());
        assert!(scopes(&home, "queen_growth", Some("../etc")).is_err());
        assert!(validate_agent_name("a/b").is_err());
        assert!(validate_agent_name("worker_1").is_ok());
    }

    #[test]
    fn init_creates_scope_directories() {
        let dir = tempfile::tempdir().unwrap();
        let home = home(&dir);
        let scopes = scopes(&home, "queen_growth", Some("c1")).unwrap();
        scopes.init().unwrap();
        assert!(scopes.global.is_dir());
        assert!(scopes.queen.is_dir());
        assert!(scopes.colony.unwrap().is_dir());
    }

    #[test]
    fn index_skips_empty_scopes_and_labels_entries() {
        let dir = tempfile::tempdir().unwrap();
        let home = home(&dir);
        let scopes = scopes(&home, "queen_growth", None).unwrap();
        write_note(
            &scopes.global.join("tea.md"),
            "tea",
            "preference",
            "Green tea 绿茶",
        );
        write_note(
            &scopes.queen.join("plan.md"),
            "plan",
            "environment",
            "Ship the port",
        );
        let listings = index(&scopes.index_scopes("queen_growth"));
        assert_eq!(listings.len(), 2);
        assert_eq!(listings[0].label, "Global Memories");
        assert_eq!(listings[0].entries[0].name, "tea.md");
        assert!(listings[0].entries[0].line.contains("Green tea 绿茶"));
        assert_eq!(listings[1].label, "Queen Memories: queen_growth");
    }

    #[test]
    fn recall_blocks_use_scope_labels_and_filename_aliases() {
        let dir = tempfile::tempdir().unwrap();
        let home = home(&dir);
        let scopes = scopes(&home, "queen_growth", None).unwrap();
        write_note(
            &scopes.global.join("tea.md"),
            "tea",
            "preference",
            "Green tea",
        );
        write_note(&scopes.queen.join("plan.md"), "plan", "environment", "Ship");
        let selector = FakeSelector {
            // Bare stem: the alias must resolve to tea.md.
            reply: r#"{"selected_memories":["tea"]}"#.into(),
        };
        let (global, queen) =
            recall_blocks(&selector, "tea?", &home, "queen_growth", 3, 3).unwrap();
        assert!(global.contains("--- Global Memories ---"));
        assert!(global.contains("### tea.md"));
        assert!(global.contains("Green tea"));
        // The queen scope's pick is empty, so no block is rendered.
        assert_eq!(queen, "");
    }

    #[test]
    fn notes_helpers_scan_the_right_scopes() {
        let dir = tempfile::tempdir().unwrap();
        let home = home(&dir);
        let scopes = scopes(&home, "queen_growth", None).unwrap();
        write_note(&scopes.global.join("g.md"), "g", "profile", "global");
        write_note(&scopes.queen.join("q.md"), "q", "profile", "queen");
        assert_eq!(global_notes(&home).len(), 1);
        let queen = queen_notes(&home, "queen_growth").unwrap();
        assert_eq!(queen.len(), 1);
        assert_eq!(queen[0].filename, "q.md");
    }
}
