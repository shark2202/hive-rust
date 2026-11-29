//! Prompt composition for agent loops.
//!
//! Parity: `framework/agent_loop/prompting.py`. Builds the cache-stable
//! static system-prompt prefix and the per-turn dynamic suffix from
//! [`AgentContext`] fields.

use chrono::Local;
use serde_json::{Map, Value};

use crate::types::AgentContext;

/// Resolved prompt pieces.
///
/// Parity: `prompting.py::PromptSpec`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PromptSpec {
    pub identity_prompt: String,
    pub focus_prompt: String,
    pub narrative: String,
    pub accounts_prompt: String,
    pub skills_catalog_prompt: String,
    pub protocols_prompt: String,
    pub memory_prompt: String,
    pub binding_prompt: String,
    pub agent_type: String,
    pub output_keys: Vec<String>,
    pub report_schema_instruction: String,
}

/// Day-resolution date stamp.
///
/// Parity: `prompting.py::stamp_prompt_datetime`.
pub fn stamp_prompt_datetime(prompt: &str) -> String {
    let local = Local::now();
    let stamp = format!("Current date: {}", local.format("%Y-%m-%d %Z (UTC%z)"));
    if prompt.is_empty() {
        stamp
    } else {
        format!("{prompt}\n\n{stamp}")
    }
}

/// Render a tracker-binding block, or `""` when no binding is present.
///
/// Parity: `prompting.py::build_binding_prompt`.
pub fn build_binding_prompt(tracker_db: Option<&str>) -> String {
    match tracker_db {
        Some(path) if !path.is_empty() => format!(
            "Tracker DB: {path}\n(Your tracker_* tools target this automatically — never pass the path to them. Use it directly only when you script a batch operation on the DB, e.g. bulk-loading rows from other files.)"
        ),
        _ => String::new(),
    }
}

fn structured_output_instruction(schema: &Map<String, Value>) -> String {
    if schema.is_empty() {
        return String::new();
    }
    let rendered = serde_json::to_string_pretty(schema).unwrap_or_default();
    format!(
        "Structured output: when you report to the parent, `data` must conform to this JSON Schema:\n{rendered}"
    )
}

/// Resolve the prompt pieces from an [`AgentContext`].
///
/// Parity: `prompting.py::build_prompt_spec` (the skills-catalog tool
/// augmentation and binding provider are caller-side seams here).
pub fn build_prompt_spec(ctx: &AgentContext) -> PromptSpec {
    PromptSpec {
        identity_prompt: ctx.identity_prompt.clone(),
        focus_prompt: ctx.agent_spec.system_prompt.clone().unwrap_or_default(),
        narrative: ctx.narrative.clone(),
        accounts_prompt: ctx.accounts_prompt.clone(),
        skills_catalog_prompt: ctx.skills_catalog_prompt.clone(),
        protocols_prompt: ctx.protocols_prompt.clone(),
        memory_prompt: ctx.memory_prompt.clone(),
        binding_prompt: String::new(),
        agent_type: ctx.agent_spec.agent_type.clone(),
        output_keys: ctx.agent_spec.output_keys.clone(),
        report_schema_instruction: structured_output_instruction(&ctx.agent_spec.report_schema),
    }
}

/// Build the cache-stable static prefix.
///
/// Parity: `prompting.py::build_system_prompt_static`.
pub fn build_system_prompt_static(spec: &PromptSpec) -> String {
    let mut parts: Vec<String> = Vec::new();
    if !spec.identity_prompt.is_empty() {
        parts.push(spec.identity_prompt.clone());
    }
    if !spec.binding_prompt.is_empty() {
        parts.push(format!("\n{}", spec.binding_prompt));
    }
    if !spec.accounts_prompt.is_empty() {
        parts.push(format!("\n{}", spec.accounts_prompt));
    }
    if !spec.skills_catalog_prompt.is_empty() {
        parts.push(format!("\n{}", spec.skills_catalog_prompt));
    }
    if !spec.protocols_prompt.is_empty() {
        parts.push(format!("\n{}", spec.protocols_prompt));
    }
    if !spec.memory_prompt.is_empty() {
        parts.push(format!("\n{}", spec.memory_prompt));
    }
    if !spec.focus_prompt.is_empty() {
        parts.push(format!("\n{}", spec.focus_prompt));
    }
    if !spec.report_schema_instruction.is_empty() {
        parts.push(format!("\n{}", spec.report_schema_instruction));
    }
    parts.join("\n")
}

/// Build the per-turn dynamic suffix (today: the narrative).
///
/// Parity: `prompting.py::build_system_prompt_dynamic_suffix`.
pub fn build_system_prompt_dynamic_suffix(spec: &PromptSpec) -> String {
    if spec.narrative.is_empty() {
        String::new()
    } else {
        spec.narrative.clone()
    }
}

/// Concatenate static prefix + dynamic suffix.
///
/// Parity: `prompting.py::build_system_prompt`.
pub fn build_system_prompt(spec: &PromptSpec) -> String {
    let static_part = build_system_prompt_static(spec);
    let suffix = build_system_prompt_dynamic_suffix(spec);
    if suffix.is_empty() {
        static_part
    } else if static_part.is_empty() {
        suffix
    } else {
        format!("{static_part}\n\n{suffix}")
    }
}

/// Back-compat single-string builder.
///
/// Parity: `prompting.py::build_system_prompt_for_context`.
pub fn build_system_prompt_for_context(ctx: &AgentContext) -> String {
    build_system_prompt(&build_prompt_spec(ctx))
}

/// `(static_prefix, dynamic_suffix)` for a context.
///
/// Parity: `prompting.py::build_system_prompt_parts_for_context`.
pub fn build_system_prompt_parts_for_context(ctx: &AgentContext) -> (String, String) {
    let spec = build_prompt_spec(ctx);
    (
        build_system_prompt_static(&spec),
        build_system_prompt_dynamic_suffix(&spec),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::AgentSpec;
    use serde_json::json;

    // Parity: prompting.py::build_system_prompt_static ordering
    #[test]
    fn static_prefix_order_and_separators_match_upstream() {
        let spec = PromptSpec {
            identity_prompt: "ID".into(),
            accounts_prompt: "ACC".into(),
            skills_catalog_prompt: "SKILLS".into(),
            protocols_prompt: "PROTO".into(),
            memory_prompt: "MEM".into(),
            focus_prompt: "FOCUS".into(),
            ..PromptSpec::default()
        };
        let static_part = build_system_prompt_static(&spec);
        assert_eq!(static_part, "ID\n\nACC\n\nSKILLS\n\nPROTO\n\nMEM\n\nFOCUS");
    }

    #[test]
    fn narrative_is_dynamic_suffix_only() {
        let spec = PromptSpec {
            identity_prompt: "ID".into(),
            narrative: "NAR".into(),
            ..PromptSpec::default()
        };
        assert!(!build_system_prompt_static(&spec).contains("NAR"));
        assert_eq!(build_system_prompt_dynamic_suffix(&spec), "NAR");
        assert!(build_system_prompt(&spec).ends_with("\n\nNAR"));
        let no_suffix = PromptSpec {
            identity_prompt: "ID".into(),
            ..PromptSpec::default()
        };
        assert_eq!(build_system_prompt(&no_suffix), "ID");
    }

    #[test]
    fn empty_prompt_returns_empty() {
        assert_eq!(build_system_prompt_static(&PromptSpec::default()), "");
        assert_eq!(
            build_system_prompt_dynamic_suffix(&PromptSpec::default()),
            ""
        );
        assert_eq!(build_system_prompt(&PromptSpec::default()), "");
    }

    #[test]
    fn context_resolution_reads_all_fields() {
        let mut spec = AgentSpec::new("queen", "Queen", "d");
        spec.system_prompt = Some("FOCUS".into());
        spec.output_keys = vec!["a".into()];
        spec.report_schema = serde_json::from_value(json!({"type":"object"})).unwrap();
        let mut ctx = AgentContext::new("queen", spec);
        ctx.identity_prompt = "ID".into();
        ctx.narrative = "NAR".into();
        ctx.accounts_prompt = "ACC".into();
        ctx.skills_catalog_prompt = "SK".into();
        ctx.protocols_prompt = "PR".into();
        ctx.memory_prompt = "MEM".into();
        let (static_part, suffix) = build_system_prompt_parts_for_context(&ctx);
        assert!(static_part.contains("ID"));
        assert!(static_part.contains("FOCUS"));
        assert!(static_part.contains("Structured output"));
        assert_eq!(suffix, "NAR");
    }

    #[test]
    fn binding_prompt_only_with_tracker_db() {
        assert_eq!(build_binding_prompt(None), "");
        assert_eq!(build_binding_prompt(Some("")), "");
        assert!(build_binding_prompt(Some("/db")).contains("Tracker DB: /db"));
    }

    #[test]
    fn datetime_stamp_has_date() {
        let stamped = stamp_prompt_datetime("P");
        assert!(stamped.starts_with("P\n\nCurrent date: "));
        assert!(stamp_prompt_datetime("").starts_with("Current date: "));
    }
}
