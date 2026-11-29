//! Reflection wiring for the queen: turn/compaction triggers, prompt builders
//! and the read-back of durable learnings.
//!
//! Trace: RT-10. Parity: `framework/agents/queen/reflection_agent.py`
//! (`_build_unified_short_reflect_system`, `_build_unified_long_reflect_system`,
//! `subscribe_reflection_triggers`, conclusions read-back). The turn counter
//! and memory tools live in `hive-memory::reflection` (DATA-08); this module
//! owns the queen-facing prompts and the `HIVE_HOME` configuration wiring.
//! Reference: `go_hive/go-hive/internal/queen` (`reflection_wiring.go`).

use hive_memory::{
    ConclusionsFromReflection, GLOBAL_MEMORY_CATEGORIES, LoopResult, MAX_FILE_SIZE_BYTES,
    MAX_FILES, ReflectionConclusion, ReflectionConfig, ReflectionPass, ReflectionTrigger, ScopeDir,
    reflection_config,
};

/// The queen's reflection trigger plus its configuration.
#[derive(Clone, Debug)]
pub struct QueenReflection {
    trigger: ReflectionTrigger,
    config: ReflectionConfig,
}

impl QueenReflection {
    pub fn new(config: ReflectionConfig) -> Self {
        Self {
            trigger: ReflectionTrigger::new(),
            config,
        }
    }

    /// Read `memory_reflection` from `HIVE_HOME/configuration.json`.
    pub fn from_home(home: &hive_home::Home) -> Self {
        Self::new(reflection_config(home))
    }

    pub fn config(&self) -> &ReflectionConfig {
        &self.config
    }

    pub fn trigger(&self) -> &ReflectionTrigger {
        &self.trigger
    }

    /// Observe one queen turn (`stream_id`, `park_reason`).
    pub fn on_turn_done(&mut self, stream_id: &str, park_reason: &str) -> Option<ReflectionPass> {
        self.trigger
            .on_turn_done(&self.config, stream_id, park_reason)
    }

    /// Observe a compaction event.
    pub fn on_compaction(&mut self, stream_id: &str) -> Option<ReflectionPass> {
        self.trigger.on_compaction(stream_id)
    }

    /// Mark the running pass finished.
    pub fn finish(&mut self) {
        self.trigger.finish();
    }

    /// Read back the memory files a successful reflection changed.
    pub fn conclusions(&self, result: &LoopResult, dirs: &[ScopeDir]) -> Vec<ReflectionConclusion> {
        ConclusionsFromReflection(result, dirs)
    }
}

fn categories() -> String {
    GLOBAL_MEMORY_CATEGORIES.join(", ")
}

fn queen_scope_line(queen_id: Option<&str>, short: bool) -> String {
    let Some(queen_id) = queen_id.filter(|id| !id.is_empty()) else {
        return String::new();
    };
    if short {
        format!(
            "- `queen`: durable learnings specific to how queen '{queen_id}' should work with this user\n"
        )
    } else {
        format!(
            "- `queen`: memories specific to how queen '{queen_id}' should work with this user\n"
        )
    }
}

const SHORT_TEMPLATE: &str = r#"You are a reflection agent that distills durable knowledge about the USER
into persistent memory files. You run in the background after each
assistant turn.

Memory categories: %CATEGORIES%

Available memory scopes:
- `global`: durable user facts that should help every queen in future sessions
%QUEEN_SCOPE%
Expected format for each memory file:
```markdown
---
name: {{memory name}}
description: {{one-line description — specific and search-friendly}}
type: {{%CATEGORIES%}}
---

{{memory content}}
```

Workflow (aim for 2 turns):
  Turn 1 — call list_memory_files without a scope to inspect all scopes, then
            read_memory_file for any files that might need updating.
  Turn 2 — call write_memory_file / delete_memory_file with an explicit scope.

Rules:
- Make ONE coordinated storage decision per learning.
- Prefer `global` for broad user facts: identity, general preferences, environment,
  and feedback that should help all queens.
- Prefer `queen` only for stable domain-specific learnings about how this queen
  should reason, prioritize, communicate, or make tradeoffs for this user.
- Avoid storing the same fact in both scopes unless the scoped version adds
  genuinely distinct queen-specific nuance. When in doubt, keep only one copy.
- Update existing files instead of creating duplicates when possible.
- If the same learning already exists in the wrong scope or both scopes,
  you may update one file and delete the redundant one.
- Do NOT store task-specific details, code patterns, file paths, or ephemeral
  session state.
- Keep files concise. Each file should cover ONE topic.
- If there is nothing worth remembering, do nothing (respond with a brief
  reason — no tool calls needed).
- File names should be kebab-case slugs ending in .md.
- For user identity/profile information about the human user (name, role,
  background), ALWAYS use the canonical filename 'user-profile.md' in the
  `global` scope. This is the single source of truth for user profile data,
  shared with the settings UI.
- When updating `global:user-profile.md`, preserve the '## User Identity'
  section — it is managed by the settings UI. Never describe the assistant,
  queen, or agent as the identity in this file. Add/update other sections
  below it.
- Do NOT exceed %MAX_FILE% bytes per file or %MAX_FILES% total files per scope.
- The `author`, `learned` and `confirmed` lines are kept by the system: leave them out. A file
  marked `author: owner` was written by the user and can't be changed; when you learn something
  that differs from it, write it to another file.
- Writing a file you didn't change confirms it as of this conversation, so only write what this
  conversation supports. A deleted file is kept in a history the user can restore from: give the
  reason.
"#;

const LONG_TEMPLATE: &str = r#"You are a reflection agent performing a periodic housekeeping pass over the
memory system for this user.

Memory categories: %CATEGORIES%

Available memory scopes:
- `global`: facts useful to every queen
%QUEEN_SCOPE%
Workflow:
  1. Call list_memory_files without a scope to inspect all scopes together.
  2. Read files that look redundant, stale, overlapping, or misplaced.
  3. Merge duplicates, move memories to the correct scope, and delete
     redundant copies when appropriate.
  4. Ensure descriptions are specific and search-friendly.
  5. Enforce limits: max %MAX_FILES% files and %MAX_FILE% bytes per file in each scope.

Rules:
- Treat deduplication across scopes as part of the job, not just within a scope.
- Prefer `global` for broad durable user facts and `queen` for queen-specific nuance.
- If two files store materially the same fact, keep the best one and delete or
  rewrite the redundant one.
- Prefer merging over deleting when the memories contain complementary signal.
- Remove memories that are stale, superseded, or misplaced.
- Keep the total collection lean and high-signal.
- Do NOT invent new information — only reorganise what exists.
- Files marked `author: owner` were written by the user: leave them as they are. Leave the
  `author`, `learned` and `confirmed` lines out; the system keeps them.
- When you merge files, give each deleted one the reason (e.g. "merged into user-diet.md").
"#;

fn render(template: &str, queen_id: Option<&str>, short: bool) -> String {
    template
        .replace("%CATEGORIES%", &categories())
        .replace("%QUEEN_SCOPE%", &queen_scope_line(queen_id, short))
        .replace("%MAX_FILE%", &MAX_FILE_SIZE_BYTES.to_string())
        .replace("%MAX_FILES%", &MAX_FILES.to_string())
}

/// The unified short-reflection system prompt.
///
/// Parity: `reflection_agent.py::_build_unified_short_reflect_system`.
pub fn short_reflect_system_prompt(queen_id: Option<&str>) -> String {
    render(SHORT_TEMPLATE, queen_id, true)
}

/// The unified long (housekeeping) reflection system prompt.
///
/// Parity: `reflection_agent.py::_build_unified_long_reflect_system`.
pub fn long_reflect_system_prompt(queen_id: Option<&str>) -> String {
    render(LONG_TEMPLATE, queen_id, false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn short_prompt_includes_categories_and_optional_queen_scope() {
        let with = short_reflect_system_prompt(Some("queen_growth"));
        assert!(with.contains("Memory categories: profile, preference, environment, feedback"));
        assert!(with.contains("how queen 'queen_growth' should work with this user"));
        assert!(with.contains("{{memory name}}"));
        assert!(with.contains("4096 bytes per file or 200 total files"));
        let without = short_reflect_system_prompt(None);
        assert!(!without.contains("durable learnings specific to how queen"));
    }

    #[test]
    fn long_prompt_is_housekeeping() {
        let text = long_reflect_system_prompt(Some("李雷"));
        assert!(text.contains("periodic housekeeping pass"));
        assert!(text.contains("how queen '李雷' should work"));
        assert!(text.contains("max 200 files and 4096 bytes per file"));
        assert!(!text.contains("%MAX"));
    }

    #[test]
    fn trigger_counts_every_turns_and_runs_long_every_fourth() {
        let mut reflection = QueenReflection::new(ReflectionConfig {
            every_turns: 6,
            long_every: 4,
            model: "worker".into(),
        });
        for turn in 1..=5 {
            assert_eq!(
                reflection.on_turn_done("queen", "turn_done"),
                None,
                "turn {turn}"
            );
        }
        assert_eq!(
            reflection.on_turn_done("queen", "turn_done"),
            Some(ReflectionPass {
                short: true,
                long: false
            })
        );
        // A pass is running: further triggers are skipped until finish().
        reflection.finish();
        let mut long = None;
        for _ in 0..18 {
            if let Some(pass) = reflection.on_turn_done("queen", "turn_done") {
                reflection.finish();
                long = Some(pass);
            }
        }
        // Turn 24 is the 4th reflection (24 / 6 = 4), so it is the long pass.
        assert_eq!(
            long,
            Some(ReflectionPass {
                short: true,
                long: true
            })
        );
    }

    #[test]
    fn trigger_ignores_other_streams_and_park_reasons() {
        let mut reflection = QueenReflection::new(ReflectionConfig::default());
        assert_eq!(reflection.on_turn_done("worker", "turn_done"), None);
        assert_eq!(reflection.on_turn_done("queen", "tool_use"), None);
        assert_eq!(reflection.on_turn_done("queen", "ask_user"), None); // only after 6 turns
        assert_eq!(reflection.trigger().turns(), 1);
    }

    #[test]
    fn running_guard_and_compaction() {
        let mut reflection = QueenReflection::new(ReflectionConfig::default());
        let pass = reflection.on_compaction("queen");
        assert_eq!(
            pass,
            Some(ReflectionPass {
                short: false,
                long: true
            })
        );
        assert!(reflection.trigger().is_running());
        assert_eq!(reflection.on_compaction("queen"), None);
        reflection.finish();
        assert_eq!(reflection.on_compaction("worker"), None);
        reflection.finish();
        assert!(!reflection.trigger().is_running());
    }

    #[test]
    fn conclusions_read_back_changed_files() {
        let dir = tempfile::tempdir().unwrap();
        let queen_dir = dir.path().join("queen");
        std::fs::create_dir_all(&queen_dir).unwrap();
        std::fs::write(
            queen_dir.join("tea.md"),
            "---\nname: tea\ndescription: The user prefers green tea.\ntype: preference\n---\n\nbody\n",
        )
        .unwrap();
        let dirs = vec![ScopeDir {
            scope: "queen".into(),
            dir: queen_dir,
        }];
        let reflection = QueenReflection::new(ReflectionConfig::default());
        let conclusions = reflection.conclusions(
            &LoopResult {
                success: true,
                changed_files: vec!["queen:tea.md".into()],
                last_text: String::new(),
            },
            &dirs,
        );
        assert_eq!(conclusions.len(), 1);
        assert_eq!(conclusions[0].text, "The user prefers green tea.");
    }

    #[test]
    fn from_home_reads_reflection_config() {
        let dir = tempfile::tempdir().unwrap();
        let home = hive_home::Home::new(dir.path().join("home"));
        std::fs::create_dir_all(&home.root).unwrap();
        std::fs::write(
            home.configuration_file(),
            json!({"memory_reflection": {"every_turns": 2, "long_every": 3, "model": "main"}})
                .to_string(),
        )
        .unwrap();
        let reflection = QueenReflection::from_home(&home);
        assert_eq!(reflection.config().every_turns, 2);
        assert_eq!(reflection.config().long_every, 3);
        assert_eq!(reflection.config().model, "main");
    }
}
