//! Compaction pipeline primitives.
//!
//! Parity: `framework/agent_loop/internals/compaction.py`. Ported here:
//! microcompaction (count-based tool-result clearing), oversized user-message
//! truncation, image stripping before summarisation, the window-derived char
//! limits, and a deterministic emergency summary. The LLM-summary path itself
//! is injected by the caller (`loop_runner::Compactor` seam); the full
//! recursive splitting/conversation-inventory machinery is reported as not
//! ported.

use serde_json::Value;

use crate::conversation::{Message, MessageRole};

/// Max output tokens for one compaction summary call.
pub const LLM_COMPACT_SUMMARY_MAX_TOKENS: i64 = 8_192;
/// Recursion ceiling for the LLM-summary splitter.
pub const LLM_COMPACT_MAX_DEPTH: i64 = 10;

/// Tools whose old results can be safely cleared from context.
pub static COMPACTABLE_TOOLS: &[&str] = &[
    "pdf_read",
    "terminal_exec",
    "terminal_rg",
    "terminal_glob",
    "terminal_output_get",
    "terminal_job_logs",
    "web_scrape",
    "search_papers",
    "download_paper",
    "search_wikipedia",
];

/// Keep at most this many compactable tool results; clear older ones.
pub const MICROCOMPACT_KEEP_RECENT: usize = 6;

/// Group-chat guard: cap the verbatim client-input tail during compaction.
pub const MAX_VERBATIM_CLIENT_MESSAGES: Option<usize> = Some(40);

/// Stop auto-compacting after this many consecutive failures.
pub const MAX_CONSECUTIVE_FAILURES: i32 = 3;

/// A user message longer than this is clipped before summarisation.
pub const USER_MESSAGE_MAX_CHARS: usize = 100_000;
pub const USER_MESSAGE_HEAD_CHARS: usize = 4_000;
pub const USER_MESSAGE_TAIL_CHARS: usize = 4_000;

/// Summary length to ask for: half the window, never more than half the
/// input, floored at 2,000 chars.
///
/// Parity: `compaction.py::compaction_target_chars`.
pub fn compaction_target_chars(formatted_chars: usize, max_context_tokens: i64) -> usize {
    let window = ((max_context_tokens / 2) * 4).max(0) as usize;
    window.min((formatted_chars / 2).max(2_000))
}

/// Input-size ceiling (chars) for one compaction-summary call.
///
/// Parity: `compaction.py::llm_compact_char_limit`.
pub fn llm_compact_char_limit(max_context_tokens: i64) -> usize {
    let scaled = (max_context_tokens * 4) / 3;
    scaled.max(20_000) as usize
}

/// Clip user messages over [`USER_MESSAGE_MAX_CHARS`], keeping head + tail.
///
/// Parity: `compaction.py::truncate_oversized_user_messages`.
pub fn truncate_oversized_user_messages(
    conversation: &mut crate::conversation::NodeConversation,
) -> usize {
    let messages = conversation.messages_mut();
    let mut truncated = 0usize;
    for message in messages.iter_mut() {
        if message.role != MessageRole::User
            || message.is_system_reminder
            || message.is_skill_content
        {
            continue;
        }
        let chars: Vec<char> = message.content.chars().collect();
        if chars.len() <= USER_MESSAGE_MAX_CHARS {
            continue;
        }
        let original_len = chars.len();
        let head: String = chars[..USER_MESSAGE_HEAD_CHARS].iter().collect();
        let tail: String = chars[original_len - USER_MESSAGE_TAIL_CHARS..]
            .iter()
            .collect();
        let cut = original_len - USER_MESSAGE_HEAD_CHARS - USER_MESSAGE_TAIL_CHARS;
        let notice = format!(
            "\n\n<system-reminder>\n[{} chars truncated to keep compaction safe; original message was {} chars. If an attachment path appears in the tail below, read it selectively via pdf_read.]\n</system-reminder>\n\n",
            comma_group(cut as i64),
            comma_group(original_len as i64)
        );
        message.content = format!("{head}{notice}{tail}");
        truncated += 1;
    }
    if truncated > 0 {
        conversation.invalidate_token_count();
    }
    truncated
}

/// Clear old compactable tool results, keeping the most recent
/// `keep_recent`. Returns the number cleared.
///
/// Parity: `compaction.py::microcompact`.
pub fn microcompact(
    conversation: &mut crate::conversation::NodeConversation,
    keep_recent: usize,
) -> usize {
    let messages = conversation.messages();
    let mut compactable: Vec<(usize, String)> = Vec::new();
    for index in (0..messages.len()).rev() {
        let message = &messages[index];
        if message.role != MessageRole::Tool || message.is_error || message.is_skill_content {
            continue;
        }
        if message.content.starts_with("Pruned tool result")
            || message.content.starts_with("[Pruned tool result")
            || message.content.starts_with("[Old tool result")
        {
            continue;
        }
        if message.content.chars().count() < 100 {
            continue;
        }
        let Some(tool_name) = find_tool_name_for_result(&messages, message) else {
            continue;
        };
        if !COMPACTABLE_TOOLS.contains(&tool_name.as_str()) {
            continue;
        }
        // Recoverability invariant: only clear results we can point back to.
        let spillover = message
            .spillover_path
            .clone()
            .or_else(|| crate::conversation::extract_spillover_filename(&message.content));
        let Some(spillover) = spillover else {
            continue;
        };
        compactable.push((index, spillover));
    }

    let to_clear: Vec<(usize, String)> = compactable.into_iter().skip(keep_recent).collect();
    if to_clear.is_empty() {
        return 0;
    }
    let mut cleared = 0usize;
    {
        let messages = conversation.messages_mut();
        for (index, spillover) in to_clear {
            let original_len = messages[index].content.chars().count();
            messages[index].content = format!(
                "Old tool result ({} chars) at {spillover}. Use terminal_rg with a pattern against this path to recover specifics.",
                comma_group(original_len as i64)
            );
            cleared += 1;
        }
    }
    if cleared > 0 {
        conversation.invalidate_token_count();
    }
    cleared
}

fn find_tool_name_for_result(messages: &[Message], tool_message: &Message) -> Option<String> {
    let tool_use_id = tool_message.tool_use_id.as_deref()?;
    for message in messages {
        let Some(tool_calls) = &message.tool_calls else {
            continue;
        };
        for call in tool_calls {
            if call.get("id").and_then(Value::as_str) == Some(tool_use_id) {
                return call
                    .get("function")
                    .and_then(Value::as_object)
                    .and_then(|function| function.get("name"))
                    .and_then(Value::as_str)
                    .map(str::to_string);
            }
        }
    }
    None
}

/// Replace image blocks with `[image]` markers before summarisation.
///
/// Parity: `compaction.py::strip_images_from_messages`.
pub fn strip_images_from_messages(messages: &[Message]) -> Vec<Message> {
    messages
        .iter()
        .map(|message| {
            let Some(images) = &message.image_content else {
                return message.clone();
            };
            let marker = std::iter::repeat_n("[image]", images.len())
                .collect::<Vec<&str>>()
                .join(" ");
            let content = if message.content.is_empty() {
                marker
            } else {
                format!("{}\n{marker}", message.content)
            };
            let mut stripped = message.clone();
            stripped.content = content;
            stripped.image_content = None;
            stripped
        })
        .collect()
}

/// Deterministic emergency summary (no LLM).
///
/// Used by the loop when no [`crate::loop_runner::Compactor`] is configured.
/// Preserves the task framing, the tool history (so the model does not repeat
/// calls) and the most recent user/assistant text.
pub fn deterministic_summary(messages: &[Message]) -> String {
    let history = crate::conversation::extract_tool_call_history(messages, 30);
    let mut parts = vec![
        "[Conversation compacted — deterministic summary]".to_string(),
        format!("Earlier messages: {}", messages.len()),
    ];

    // Keep the first user message (the task frame) and the last few messages.
    if let Some(first_user) = messages
        .iter()
        .find(|message| message.role == MessageRole::User)
    {
        let preview: String = first_user.content.chars().take(1_000).collect();
        parts.push(format!("Initial request:\n{preview}"));
    }

    let start = messages.len().saturating_sub(8);
    let mut recent = Vec::new();
    for message in &messages[start..] {
        let preview: String = message.content.chars().take(400).collect();
        recent.push(format!("[{}] {preview}", message.role.as_str()));
    }
    if !recent.is_empty() {
        parts.push(format!("Most recent messages:\n{}", recent.join("\n")));
    }
    if !history.is_empty() {
        parts.push(history);
    }
    parts.join("\n\n")
}

/// Compact with the deterministic summary at the default keep-recent.
pub async fn compact_deterministic(
    conversation: &mut crate::conversation::NodeConversation,
    keep_recent: usize,
) {
    let summary = deterministic_summary(&conversation.messages());
    conversation
        .compact(&summary, keep_recent, false, None)
        .await;
}

/// Render the compaction summary prompt (parity helper).
///
/// Parity: `compaction.py::build_llm_compaction_prompt` (message formatting
/// simplified; the system/user scaffold is preserved).
pub fn build_llm_compaction_prompt(
    messages: &[Message],
    target_chars: usize,
    preserve_user_messages: bool,
) -> (String, String) {
    let system = if preserve_user_messages {
        "You are compacting a conversation. Keep every user message verbatim and in full. Summarize the assistant's work, tool calls and results precisely enough to continue."
            .to_string()
    } else {
        "You are compacting a conversation so an agent can continue the task. Summarize what was done, decisions made, files/data produced, and what remains. Do not invent facts."
            .to_string()
    };
    let mut body = format!("Target summary length: about {target_chars} characters.\n\n");
    for message in messages {
        body.push_str(&format!(
            "[{}] {}\n",
            message.role.as_str(),
            message.content
        ));
        if let Some(tool_calls) = &message.tool_calls {
            for call in tool_calls {
                let function = call.get("function").and_then(Value::as_object);
                let name = function
                    .and_then(|f| f.get("name"))
                    .and_then(Value::as_str)
                    .unwrap_or("tool");
                body.push_str(&format!("  -> tool call: {name}\n"));
            }
        }
    }
    (system, body)
}

/// Format messages for a summary prompt (parity helper).
///
/// Parity: `compaction.py::format_messages_for_summary`.
pub fn format_messages_for_summary(messages: &[Message]) -> String {
    let mut lines = Vec::new();
    for message in messages {
        lines.push(format!("[{}] {}", message.role.as_str(), message.content));
        if let Some(tool_calls) = &message.tool_calls {
            for call in tool_calls {
                let function = call.get("function").and_then(Value::as_object);
                let name = function
                    .and_then(|f| f.get("name"))
                    .and_then(Value::as_str)
                    .unwrap_or("tool");
                let arguments = function
                    .and_then(|f| f.get("arguments"))
                    .map(|args| match args {
                        Value::String(text) => text.clone(),
                        other => other.to_string(),
                    })
                    .unwrap_or_default();
                lines.push(format!("  tool_call {name}({arguments})"));
            }
        }
    }
    lines.join("\n")
}

/// Python's thousands separator (`f"{n:,}"`).
pub fn comma_group(value: i64) -> String {
    let negative = value < 0;
    let digits = value.unsigned_abs().to_string();
    let mut out = String::new();
    for (index, ch) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    if negative { format!("-{out}") } else { out }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::LoopConfig;
    use serde_json::Map;

    fn tool_result(
        id: &str,
        name: &str,
        content: String,
        spill: Option<&str>,
    ) -> (Message, Message) {
        let mut call = Map::new();
        call.insert("id".into(), Value::String(id.into()));
        call.insert(
            "function".into(),
            serde_json::json!({"name": name, "arguments": "{}"}),
        );
        let mut assistant = Message::new(0, MessageRole::Assistant, "");
        assistant.tool_calls = Some(vec![call]);
        let mut result = Message::new(1, MessageRole::Tool, content);
        result.tool_use_id = Some(id.into());
        result.spillover_path = spill.map(str::to_string);
        (assistant, result)
    }

    // Parity: compaction.py::compaction_target_chars
    #[test]
    fn target_chars_and_char_limit() {
        assert_eq!(compaction_target_chars(100_000, 180_000), 50_000);
        assert_eq!(compaction_target_chars(1_000, 180_000), 2_000);
        assert_eq!(compaction_target_chars(1_000_000, 10_000), 20_000);
        assert_eq!(llm_compact_char_limit(180_000), 240_000);
        assert_eq!(llm_compact_char_limit(1_000), 20_000);
    }

    #[test]
    fn commas_match_python() {
        assert_eq!(comma_group(0), "0");
        assert_eq!(comma_group(999), "999");
        assert_eq!(comma_group(1_000), "1,000");
        assert_eq!(comma_group(44_754), "44,754");
        assert_eq!(comma_group(1_234_567), "1,234,567");
        assert_eq!(comma_group(-1_234), "-1,234");
    }

    // Parity: compaction.py::truncate_oversized_user_messages
    #[tokio::test]
    async fn oversized_user_message_keeps_head_and_tail() {
        let mut conv = crate::conversation::NodeConversation::with_system_prompt("");
        let body = format!("{}MID{}", "a".repeat(120_000), "z".repeat(120_000));
        conv.add_user_message(body).await;
        let clipped = truncate_oversized_user_messages(&mut conv);
        assert_eq!(clipped, 1);
        let content = &conv.messages()[0].content;
        assert!(content.starts_with("aaaa"));
        assert!(content.ends_with("zzzz"));
        assert!(content.contains("chars truncated to keep compaction safe"));
        assert!(content.chars().count() < 10_000);
    }

    #[tokio::test]
    async fn system_reminders_are_not_clipped() {
        let mut conv = crate::conversation::NodeConversation::with_system_prompt("");
        conv.add_user_message_with("x".repeat(200_000), false, false, None, true, false)
            .await;
        assert_eq!(truncate_oversized_user_messages(&mut conv), 0);
    }

    // Parity: compaction.py::microcompact
    #[tokio::test]
    async fn microcompact_keeps_recent_and_requires_recovery_path() {
        let mut conv = crate::conversation::NodeConversation::with_system_prompt("");
        // 3 compactable results with spill paths + 1 without.
        for i in 0..3 {
            let (assistant, result) = tool_result(
                &format!("t{i}"),
                "terminal_exec",
                "x".repeat(200),
                Some(&format!("/tmp/{i}.txt")),
            );
            conv.messages_mut().push(assistant);
            conv.messages_mut().push(result);
        }
        let (assistant, result) = tool_result("no-spill", "terminal_exec", "y".repeat(200), None);
        conv.messages_mut().push(assistant);
        conv.messages_mut().push(result);

        let cleared = microcompact(&mut conv, 1);
        // Only results with a recovery path count; keep the newest 1.
        assert_eq!(cleared, 2);
        let messages = conv.messages();
        assert!(
            messages[1]
                .content
                .starts_with("Old tool result (200 chars) at /tmp/0.txt")
        );
        assert!(
            messages[3]
                .content
                .starts_with("Old tool result (200 chars) at /tmp/1.txt")
        );
        assert_eq!(messages[5].content, "x".repeat(200));
        assert_eq!(messages[7].content, "y".repeat(200));
    }

    #[tokio::test]
    async fn microcompact_skips_short_errors_and_skills() {
        let mut conv = crate::conversation::NodeConversation::with_system_prompt("");
        let (assistant, result) =
            tool_result("t0", "terminal_exec", "short".to_string(), Some("/tmp/a"));
        conv.messages_mut().push(assistant);
        conv.messages_mut().push(result);
        let (assistant, mut error) =
            tool_result("t1", "terminal_exec", "e".repeat(200), Some("/tmp/b"));
        error.is_error = true;
        conv.messages_mut().push(assistant);
        conv.messages_mut().push(error);
        assert_eq!(microcompact(&mut conv, 0), 0);
    }

    #[test]
    fn strip_images_marks_each_image() {
        let mut message = Message::new(0, MessageRole::Tool, "text");
        message.image_content = Some(vec![Map::new(), Map::new()]);
        let stripped = strip_images_from_messages(&[message]);
        assert_eq!(stripped[0].content, "text\n[image] [image]");
        assert!(stripped[0].image_content.is_none());
    }

    #[tokio::test]
    async fn deterministic_summary_keeps_task_and_tool_history() {
        let mut conv = crate::conversation::NodeConversation::with_system_prompt("");
        conv.add_user_message("original task 汉").await;
        for i in 0..10 {
            conv.add_assistant_message(&format!("step {i}"), None).await;
        }
        let summary = deterministic_summary(&conv.messages());
        assert!(summary.contains("original task 汉"));
        assert!(summary.contains("Earlier messages: 11"));
        assert!(summary.contains("Most recent messages"));
    }

    #[test]
    fn compaction_prompt_scaffold() {
        let message = Message::new(0, MessageRole::User, "hello");
        let (system, body) = build_llm_compaction_prompt(&[message], 1_000, false);
        assert!(system.contains("compacting a conversation"));
        assert!(body.contains("Target summary length: about 1000"));
        assert!(body.contains("[user] hello"));
        let (preserve_system, _) = build_llm_compaction_prompt(&[], 1_000, true);
        assert!(preserve_system.contains("verbatim"));
    }

    #[test]
    fn loop_config_defaults_wire_compaction() {
        let config = LoopConfig::default();
        assert_eq!(config.compaction_buffer_tokens, 8_000);
    }
}
