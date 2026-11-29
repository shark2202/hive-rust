//! Cursor persistence: checkpoint/resume state.
//!
//! Parity: `framework/agent_loop/internals/cursor_persistence.py`
//! (`RestoredState`, `restore`, `write_cursor`). The cursor is an open dict;
//! it rides the conversation store's `cursor` document.

use std::sync::Arc;

use serde_json::{Map, Value};

use crate::config::LoopConfig;
use crate::conversation::NodeConversation;
use crate::output::OutputAccumulator;
use crate::store::{ConversationStore, StoreResult};
use crate::types::AgentContext;

/// State recovered from a previous checkpoint.
///
/// Parity: `cursor_persistence.py::RestoredState`.
#[derive(Clone)]
pub struct RestoredState {
    pub conversation: NodeConversation,
    pub accumulator: OutputAccumulator,
    pub start_iteration: i64,
    pub recent_responses: Vec<String>,
    pub recent_tool_fingerprints: Vec<Vec<(String, String)>>,
    pub pending_input: Option<Map<String, Value>>,
    pub user_stopped: bool,
    pub tool_calls_used: i64,
}

/// Attempt to restore from a previous checkpoint.
///
/// Returns `None` when there is no store or the store holds no messages
/// (an intentional fresh start, not a crash recovery).
///
/// Parity: `cursor_persistence.py::restore`.
pub async fn restore(
    conversation_store: Option<Arc<dyn ConversationStore>>,
    ctx: &AgentContext,
    config: &LoopConfig,
) -> StoreResult<Option<RestoredState>> {
    let Some(store) = conversation_store else {
        return Ok(None);
    };
    // The queen stores messages with phase_id=None; only non-queen workers
    // get the phase filter. Continuous-mode filtering is caller-owned; this
    // crate keeps upstream's non-continuous behaviour.
    let phase_filter = if ctx.agent_id == "queen" {
        None
    } else {
        Some(ctx.agent_id.as_str())
    };
    let run_id = ctx.effective_run_id();
    let Some(mut conversation) =
        NodeConversation::restore(store.clone(), phase_filter, run_id).await?
    else {
        return Ok(None);
    };
    if conversation.message_count() == 0 {
        return Ok(None);
    }

    let mut accumulator = OutputAccumulator::restore(
        store.clone(),
        run_id.map(str::to_string),
        config.spillover_dir.clone(),
        config.max_output_value_chars,
    )
    .await;

    let cursor = store.read_cursor().await?.unwrap_or_default();
    let start_iteration = cursor.get("iteration").and_then(Value::as_i64).unwrap_or(0) + 1;
    let recent_responses: Vec<String> = cursor
        .get("recent_responses")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    let recent_tool_fingerprints: Vec<Vec<(String, String)>> = cursor
        .get("recent_tool_fingerprints")
        .and_then(Value::as_array)
        .map(|turns| {
            turns
                .iter()
                .map(|turn| {
                    turn.as_array()
                        .map(|pairs| {
                            pairs
                                .iter()
                                .filter_map(|pair| {
                                    let pair = pair.as_array()?;
                                    let name = pair.first()?.as_str()?.to_string();
                                    let args = pair.get(1)?.as_str()?.to_string();
                                    Some((name, args))
                                })
                                .collect()
                        })
                        .unwrap_or_default()
                })
                .collect()
        })
        .unwrap_or_default();
    let pending_input = cursor
        .get("pending_input")
        .and_then(Value::as_object)
        .cloned();
    let user_stopped = cursor
        .get("user_stopped")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let tool_calls_used = cursor
        .get("tool_calls_used")
        .and_then(Value::as_i64)
        .unwrap_or(0);

    // Refresh meta fields that may differ across runs.
    conversation.set_max_context_tokens(config.max_context_tokens);
    if !ctx.agent_spec.output_keys.is_empty() {
        conversation.set_output_keys(Some(ctx.agent_spec.output_keys.clone()));
    }
    accumulator.spillover_dir = config.spillover_dir.clone();
    accumulator.max_value_chars = config.max_output_value_chars;

    Ok(Some(RestoredState {
        conversation,
        accumulator,
        start_iteration,
        recent_responses,
        recent_tool_fingerprints,
        pending_input,
        user_stopped,
        tool_calls_used,
    }))
}

/// Write a checkpoint cursor for crash recovery.
///
/// Parity: `cursor_persistence.py::write_cursor`.
#[allow(clippy::too_many_arguments)]
pub async fn write_cursor(
    conversation_store: Option<Arc<dyn ConversationStore>>,
    ctx: &AgentContext,
    accumulator: &OutputAccumulator,
    iteration: i64,
    recent_responses: Option<&[String]>,
    recent_tool_fingerprints: Option<&[Vec<(String, String)>]>,
    pending_input: Option<&Map<String, Value>>,
    user_stopped: bool,
    tool_calls_used: i64,
) -> StoreResult<()> {
    let Some(store) = conversation_store else {
        return Ok(());
    };
    let mut cursor = store.read_cursor().await?.unwrap_or_default();
    cursor.insert("iteration".into(), Value::from(iteration));
    cursor.insert("node_id".into(), Value::String(ctx.agent_id.clone()));
    cursor.insert("outputs".into(), Value::Object(accumulator.to_dict()));
    cursor.insert("tool_calls_used".into(), Value::from(tool_calls_used));
    cursor.insert("user_stopped".into(), Value::Bool(user_stopped));
    if let Some(responses) = recent_responses {
        cursor.insert(
            "recent_responses".into(),
            Value::Array(responses.iter().cloned().map(Value::String).collect()),
        );
    }
    if let Some(fingerprints) = recent_tool_fingerprints {
        let turns: Vec<Value> = fingerprints
            .iter()
            .map(|turn| {
                Value::Array(
                    turn.iter()
                        .map(|(name, args)| {
                            Value::Array(vec![
                                Value::String(name.clone()),
                                Value::String(args.clone()),
                            ])
                        })
                        .collect(),
                )
            })
            .collect();
        cursor.insert("recent_tool_fingerprints".into(), Value::Array(turns));
    }
    if let Some(pending) = pending_input {
        cursor.insert("pending_input".into(), Value::Object(pending.clone()));
    }
    store.write_cursor(cursor).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::conversation::NodeConversation;
    use crate::store::MemoryConversationStore;
    use serde_json::json;

    // Parity: cursor_persistence.py::write_cursor + restore round trip
    #[tokio::test]
    async fn cursor_round_trips_all_fields() {
        let store = Arc::new(MemoryConversationStore::new());
        let mut ctx = AgentContext::new("worker", crate::types::AgentSpec::new("worker", "W", "d"));
        ctx.run_id = "run-1".into();
        let config = LoopConfig::default();

        let mut conversation = NodeConversation::new(
            "sys",
            &config,
            None,
            Some(store.clone()),
            Some("run-1".into()),
        );
        conversation.add_user_message("task").await.unwrap();

        let mut accumulator = OutputAccumulator::new();
        accumulator.set("answer", json!("42")).await;

        let mut pending = Map::new();
        pending.insert("question".into(), json!("which?"));
        let responses = vec!["stuck".to_string(), "stuck again".to_string()];
        let fingerprints = vec![vec![("search".to_string(), "{}".to_string())]];

        write_cursor(
            Some(store.clone()),
            &ctx,
            &accumulator,
            4,
            Some(&responses),
            Some(&fingerprints),
            Some(&pending),
            true,
            9,
        )
        .await
        .unwrap();

        let restored = restore(Some(store), &ctx, &config).await.unwrap().unwrap();
        assert_eq!(restored.start_iteration, 5);
        assert_eq!(restored.conversation.message_count(), 1);
        assert_eq!(restored.accumulator.get("answer"), Some(&json!("42")));
        assert_eq!(restored.recent_responses, responses);
        assert_eq!(restored.recent_tool_fingerprints, fingerprints);
        assert_eq!(restored.pending_input, Some(pending));
        assert!(restored.user_stopped);
        assert_eq!(restored.tool_calls_used, 9);
    }

    #[tokio::test]
    async fn restore_returns_none_for_empty_or_missing_store() {
        let ctx = AgentContext::new("w", crate::types::AgentSpec::new("w", "W", "d"));
        let config = LoopConfig::default();
        assert!(restore(None, &ctx, &config).await.unwrap().is_none());

        let store = Arc::new(MemoryConversationStore::new());
        assert!(restore(Some(store), &ctx, &config).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn restore_returns_none_when_run_filter_removes_all() {
        let store = Arc::new(MemoryConversationStore::new());
        let config = LoopConfig::default();
        let mut conversation = NodeConversation::new(
            "sys",
            &config,
            None,
            Some(store.clone()),
            Some("run-a".into()),
        );
        conversation.add_user_message("task").await.unwrap();

        let mut ctx = AgentContext::new("w", crate::types::AgentSpec::new("w", "W", "d"));
        ctx.run_id = "run-b".into();
        assert!(restore(Some(store), &ctx, &config).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn queen_restore_does_not_apply_phase_filter() {
        let store = Arc::new(MemoryConversationStore::new());
        let config = LoopConfig::default();
        let mut conversation =
            NodeConversation::new("sys", &config, None, Some(store.clone()), None);
        conversation.add_user_message("task").await.unwrap();

        let mut ctx = AgentContext::new("queen", crate::types::AgentSpec::new("queen", "Q", "d"));
        ctx.stream_id = "queen".into();
        let restored = restore(Some(store), &ctx, &config).await.unwrap().unwrap();
        assert_eq!(restored.conversation.message_count(), 1);
    }
}
