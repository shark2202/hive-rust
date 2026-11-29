//! `EventType` — the complete upstream `StrEnum`, plus lookups and serde.
//!
//! Parity: `framework/host/event_bus.py::EventType` and
//! `go_hive/go-hive/internal/eventbus/event_type*.go`. The table keeps both
//! the wire value (`execution_started`) and the Python member name
//! (`EXECUTION_STARTED`) so `EventType["EXECUTION_STARTED"]` lookups and
//! `EventType("execution_started")` lookups stay distinct and exhaustive.

use std::fmt;

use serde::de::{self, Deserializer};
use serde::{Deserialize, Serialize, Serializer};

macro_rules! define_event_types {
    ($(($variant:ident, $value:literal, $name:literal)),+ $(,)?) => {
        /// A type of event that can be published on the bus.
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
        pub enum EventType {
            $($variant,)+
        }

        impl EventType {
            /// Every member, in upstream declaration order.
            pub const ALL: &'static [EventType] = &[$(EventType::$variant,)+];

            /// Wire value (`execution_started`).
            pub const fn as_str(self) -> &'static str {
                match self {
                    $(Self::$variant => $value,)+
                }
            }

            /// Python member name (`EXECUTION_STARTED`).
            pub const fn python_name(self) -> &'static str {
                match self {
                    $(Self::$variant => $name,)+
                }
            }

            /// `EventType(value)` lookup.
            pub fn from_value(value: &str) -> Option<Self> {
                match value {
                    $($value => Some(Self::$variant),)+
                    _ => None,
                }
            }

            /// `EventType["NAME"]` lookup.
            pub fn from_python_name(name: &str) -> Option<Self> {
                match name {
                    $($name => Some(Self::$variant),)+
                    _ => None,
                }
            }
        }
    };
}

define_event_types![
    (ExecutionStarted, "execution_started", "EXECUTION_STARTED"),
    (
        ExecutionCompleted,
        "execution_completed",
        "EXECUTION_COMPLETED"
    ),
    (ExecutionFailed, "execution_failed", "EXECUTION_FAILED"),
    (ExecutionPaused, "execution_paused", "EXECUTION_PAUSED"),
    (ExecutionResumed, "execution_resumed", "EXECUTION_RESUMED"),
    (PaymentRequired, "payment_required", "PAYMENT_REQUIRED"),
    (StateChanged, "state_changed", "STATE_CHANGED"),
    (StateConflict, "state_conflict", "STATE_CONFLICT"),
    (GoalProgress, "goal_progress", "GOAL_PROGRESS"),
    (GoalAchieved, "goal_achieved", "GOAL_ACHIEVED"),
    (
        ConstraintViolation,
        "constraint_violation",
        "CONSTRAINT_VIOLATION"
    ),
    (StreamStarted, "stream_started", "STREAM_STARTED"),
    (StreamStopped, "stream_stopped", "STREAM_STOPPED"),
    (NodeLoopStarted, "node_loop_started", "NODE_LOOP_STARTED"),
    (
        NodeLoopIteration,
        "node_loop_iteration",
        "NODE_LOOP_ITERATION"
    ),
    (
        NodeLoopCompleted,
        "node_loop_completed",
        "NODE_LOOP_COMPLETED"
    ),
    (LlmTextDelta, "llm_text_delta", "LLM_TEXT_DELTA"),
    (
        LlmReasoningDelta,
        "llm_reasoning_delta",
        "LLM_REASONING_DELTA"
    ),
    (LlmTurnComplete, "llm_turn_complete", "LLM_TURN_COMPLETE"),
    (ToolCallStarted, "tool_call_started", "TOOL_CALL_STARTED"),
    (
        ToolCallCompleted,
        "tool_call_completed",
        "TOOL_CALL_COMPLETED"
    ),
    (
        ClientOutputDelta,
        "client_output_delta",
        "CLIENT_OUTPUT_DELTA"
    ),
    (ClientReasoning, "client_reasoning", "CLIENT_REASONING"),
    (
        ClientInputRequested,
        "client_input_requested",
        "CLIENT_INPUT_REQUESTED"
    ),
    (
        ClientInputReceived,
        "client_input_received",
        "CLIENT_INPUT_RECEIVED"
    ),
    (
        ClientInputCommitted,
        "client_input_committed",
        "CLIENT_INPUT_COMMITTED"
    ),
    (
        ClientCredentialFormRequested,
        "client_credential_form_requested",
        "CLIENT_CREDENTIAL_FORM_REQUESTED"
    ),
    (
        ColonySuggestionRequested,
        "colony_suggestion_requested",
        "COLONY_SUGGESTION_REQUESTED"
    ),
    (
        SkillInstallRequested,
        "skill_install_requested",
        "SKILL_INSTALL_REQUESTED"
    ),
    (
        SkillInstallDecided,
        "skill_install_decided",
        "SKILL_INSTALL_DECIDED"
    ),
    (
        NodeInternalOutput,
        "node_internal_output",
        "NODE_INTERNAL_OUTPUT"
    ),
    (NodeInputBlocked, "node_input_blocked", "NODE_INPUT_BLOCKED"),
    (NodeStalled, "node_stalled", "NODE_STALLED"),
    (
        NodeToolDoomLoop,
        "node_tool_doom_loop",
        "NODE_TOOL_DOOM_LOOP"
    ),
    (JudgeVerdict, "judge_verdict", "JUDGE_VERDICT"),
    (NodeRetry, "node_retry", "NODE_RETRY"),
    (
        StreamTtftExceeded,
        "stream_ttft_exceeded",
        "STREAM_TTFT_EXCEEDED"
    ),
    (StreamInactive, "stream_inactive", "STREAM_INACTIVE"),
    (StreamNudgeSent, "stream_nudge_sent", "STREAM_NUDGE_SENT"),
    (LoopStateChanged, "loop_state_changed", "LOOP_STATE_CHANGED"),
    (ReminderInjected, "reminder_injected", "REMINDER_INJECTED"),
    (
        ToolCallReplayDetected,
        "tool_call_replay_detected",
        "TOOL_CALL_REPLAY_DETECTED"
    ),
    (WorkerCompleted, "worker_completed", "WORKER_COMPLETED"),
    (WorkerFailed, "worker_failed", "WORKER_FAILED"),
    (
        ContextCompactionStarted,
        "context_compaction_started",
        "CONTEXT_COMPACTION_STARTED"
    ),
    (ContextCompacted, "context_compacted", "CONTEXT_COMPACTED"),
    (
        ContextUsageUpdated,
        "context_usage_updated",
        "CONTEXT_USAGE_UPDATED"
    ),
    (WebhookReceived, "webhook_received", "WEBHOOK_RECEIVED"),
    (Custom, "custom", "CUSTOM"),
    (
        EscalationRequested,
        "escalation_requested",
        "ESCALATION_REQUESTED"
    ),
    (
        ExecutionResurrected,
        "execution_resurrected",
        "EXECUTION_RESURRECTED"
    ),
    (
        WorkerColonyLoaded,
        "worker_colony_loaded",
        "WORKER_COLONY_LOADED"
    ),
    (ColonyCreated, "colony_created", "COLONY_CREATED"),
    (
        CredentialsRequired,
        "credentials_required",
        "CREDENTIALS_REQUIRED"
    ),
    (SessionForked, "session_forked", "SESSION_FORKED"),
    (
        SessionTitleUpdated,
        "session_title_updated",
        "SESSION_TITLE_UPDATED"
    ),
    (
        QueenPhaseChanged,
        "queen_phase_changed",
        "QUEEN_PHASE_CHANGED"
    ),
    (
        QueenIdentitySelected,
        "queen_identity_selected",
        "QUEEN_IDENTITY_SELECTED"
    ),
    (SubagentReport, "subagent_report", "SUBAGENT_REPORT"),
    (TriggerAvailable, "trigger_available", "TRIGGER_AVAILABLE"),
    (TriggerActivated, "trigger_activated", "TRIGGER_ACTIVATED"),
    (
        TriggerDeactivated,
        "trigger_deactivated",
        "TRIGGER_DEACTIVATED"
    ),
    (TriggerFired, "trigger_fired", "TRIGGER_FIRED"),
    (TriggerRemoved, "trigger_removed", "TRIGGER_REMOVED"),
    (TriggerUpdated, "trigger_updated", "TRIGGER_UPDATED"),
    (MissedTriggers, "missed_triggers", "MISSED_TRIGGERS"),
    (TaskCreated, "task_created", "TASK_CREATED"),
    (TaskUpdated, "task_updated", "TASK_UPDATED"),
    (TaskDeleted, "task_deleted", "TASK_DELETED"),
    (TaskListReset, "task_list_reset", "TASK_LIST_RESET"),
    (
        TaskListReattachMismatch,
        "task_list_reattach_mismatch",
        "TASK_LIST_REATTACH_MISMATCH"
    ),
    (SessionSnapshot, "session_snapshot", "SESSION_SNAPSHOT"),
    (
        CredentialProviderConnected,
        "credential_provider_connected",
        "CREDENTIAL_PROVIDER_CONNECTED"
    ),
    (
        CredentialProviderDisconnected,
        "credential_provider_disconnected",
        "CREDENTIAL_PROVIDER_DISCONNECTED"
    ),
    (
        ToolCatalogRefreshed,
        "tool_catalog_refreshed",
        "TOOL_CATALOG_REFRESHED"
    ),
    (
        ToolsConfigChanged,
        "tools_config_changed",
        "TOOLS_CONFIG_CHANGED"
    ),
    (CrmChanged, "crm_changed", "CRM_CHANGED"),
];

impl EventType {
    /// True when `self` is a declared upstream member (always true for the
    /// enum, provided for parity with `EventType.Valid()`).
    pub const fn is_valid(self) -> bool {
        true
    }
}

impl fmt::Display for EventType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl Serialize for EventType {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for EventType {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = String::deserialize(deserializer)?;
        Self::from_value(&value)
            .ok_or_else(|| de::Error::custom(format!("unknown event type: {value}")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_members_are_unique_and_valid() {
        // Parity: tests/test_event_bus.py::TestEventType::test_event_types_are_unique
        let mut values = std::collections::BTreeSet::new();
        let mut names = std::collections::BTreeSet::new();
        for member in EventType::ALL {
            assert!(values.insert(member.as_str()));
            assert!(names.insert(member.python_name()));
            assert_eq!(EventType::from_value(member.as_str()), Some(*member));
            assert_eq!(
                EventType::from_python_name(member.python_name()),
                Some(*member)
            );
        }
        assert_eq!(EventType::ALL.len(), 77);
    }

    #[test]
    fn unknown_values_are_rejected() {
        assert_eq!(EventType::from_value("not_an_event"), None);
        assert!(serde_json::from_str::<EventType>("\"not_an_event\"").is_err());
    }
}
