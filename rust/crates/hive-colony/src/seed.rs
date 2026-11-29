//! Seed a freshly-created colony's queen.
//!
//! Trace: RT-11. Parity: `framework/server/session_manager.py` colony seeding
//! (see `go_hive/go-hive/internal/colony/seed.go` and
//! `core/tests/test_colony_seed.py`).
//!
//! Once a colony's queen loop is live, inject either the user's goal (as a
//! client turn plus a `CLIENT_INPUT_RECEIVED` event) or the "carry on" note.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use hive_eventbus::{AgentEvent, EventBus, EventType};
use serde_json::{Map, Value};

/// Default wait for the queen loop to come up.
pub const DEFAULT_SEED_WAIT: Duration = Duration::from_secs(30);
/// Default poll cadence while waiting.
pub const DEFAULT_SEED_POLL: Duration = Duration::from_millis(200);

/// The queen's message-injection seam.
#[async_trait]
pub trait QueenNode: Send + Sync {
    async fn inject_event(&self, content: &str, is_client_input: bool) -> Result<(), String>;
}

/// The session a colony is being seeded into.
pub trait SeedSession {
    fn session_id(&self) -> String;
    fn event_bus(&self) -> Arc<EventBus>;
    fn live_queen_node(&self) -> Option<Arc<dyn QueenNode>>;
}

/// Warning sink (`Warnf` upstream).
pub type WarnFn = Arc<dyn Fn(&str) + Send + Sync>;

/// Seed options.
#[derive(Clone)]
pub struct SeedOptions {
    pub wait: Duration,
    pub poll: Duration,
    pub warn: Option<WarnFn>,
}

impl Default for SeedOptions {
    fn default() -> Self {
        Self {
            wait: DEFAULT_SEED_WAIT,
            poll: DEFAULT_SEED_POLL,
            warn: None,
        }
    }
}

impl SeedOptions {
    fn resolved(&self) -> Self {
        let mut options = self.clone();
        if options.wait.is_zero() {
            options.wait = DEFAULT_SEED_WAIT;
        }
        if options.poll.is_zero() {
            options.poll = DEFAULT_SEED_POLL;
        }
        options
    }

    fn warn(&self, message: &str) {
        if let Some(warn) = &self.warn {
            warn(message);
        }
    }
}

/// Inject the goal (or carry-on note) into a live colony queen.
///
/// Returns `false` when the queen never came up or the injection failed.
pub async fn seed_colony_queen(
    session: &dyn SeedSession,
    colony_id: &str,
    user_goal: Option<&str>,
    options: SeedOptions,
) -> bool {
    let options = options.resolved();
    let goal = user_goal.map(str::trim).unwrap_or("").to_string();

    let deadline = tokio::time::Instant::now() + options.wait;
    let node = loop {
        if let Some(node) = session.live_queen_node() {
            break node;
        }
        if tokio::time::Instant::now() >= deadline {
            options.warn(&format!(
                "colony '{colony_id}' queen never came up; not seeded"
            ));
            return false;
        }
        tokio::time::sleep(options.poll).await;
    };

    if !goal.is_empty() {
        let mut data = Map::new();
        data.insert("content".to_string(), Value::String(goal.clone()));
        data.insert("image_count".to_string(), Value::from(0));
        let mut event = AgentEvent::new(EventType::ClientInputReceived, "queen");
        event.node_id = Some("queen".to_string());
        event.execution_id = Some(session.session_id());
        event.data = data;
        session.event_bus().publish(event).await;
        if let Err(error) = node.inject_event(&goal, true).await {
            options.warn(&format!("failed to seed colony '{colony_id}': {error}"));
            return false;
        }
        return true;
    }

    let note = format!(
        "[Colony '{colony_id}' is ready and you are its queen. \
         Carry on with the work agreed in the conversation above.]"
    );
    if let Err(error) = node.inject_event(&note, false).await {
        options.warn(&format!("failed to seed colony '{colony_id}': {error}"));
        return false;
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    #[derive(Default)]
    struct RecordingQueen {
        injected: Mutex<Vec<(String, bool)>>,
        fail: bool,
    }

    #[async_trait]
    impl QueenNode for RecordingQueen {
        async fn inject_event(&self, content: &str, is_client_input: bool) -> Result<(), String> {
            self.injected
                .lock()
                .unwrap_or_else(|poison| poison.into_inner())
                .push((content.to_string(), is_client_input));
            if self.fail {
                Err("inject failed".to_string())
            } else {
                Ok(())
            }
        }
    }

    impl RecordingQueen {
        fn injections(&self) -> Vec<(String, bool)> {
            self.injected
                .lock()
                .unwrap_or_else(|poison| poison.into_inner())
                .clone()
        }
    }

    struct TestSession {
        id: String,
        bus: Arc<EventBus>,
        node: Mutex<Option<Arc<dyn QueenNode>>>,
    }

    impl TestSession {
        fn new(bus: Arc<EventBus>, node: Option<Arc<dyn QueenNode>>) -> Self {
            Self {
                id: "session_colony".to_string(),
                bus,
                node: Mutex::new(node),
            }
        }

        fn set_node(&self, node: Option<Arc<dyn QueenNode>>) {
            *self
                .node
                .lock()
                .unwrap_or_else(|poison| poison.into_inner()) = node;
        }
    }

    impl SeedSession for TestSession {
        fn session_id(&self) -> String {
            self.id.clone()
        }
        fn event_bus(&self) -> Arc<EventBus> {
            Arc::clone(&self.bus)
        }
        fn live_queen_node(&self) -> Option<Arc<dyn QueenNode>> {
            self.node
                .lock()
                .unwrap_or_else(|poison| poison.into_inner())
                .clone()
        }
    }

    // Parity: test_dialog_goal_reaches_the_colony_queen_as_the_users_message
    #[tokio::test]
    async fn dialog_goal_reaches_queen() {
        let bus = Arc::new(EventBus::with_max_history(16));
        let received = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&received);
        bus.subscribe(
            [EventType::ClientInputReceived],
            Arc::new(move |event: AgentEvent| {
                let sink = Arc::clone(&sink);
                Box::pin(async move {
                    sink.lock()
                        .unwrap_or_else(|poison| poison.into_inner())
                        .push(event);
                })
            }),
            Default::default(),
        );

        let queen = Arc::new(RecordingQueen::default());
        let session = TestSession::new(Arc::clone(&bus), Some(queen.clone()));

        let goal = "Goal: refresh all six repos";
        assert!(seed_colony_queen(&session, "watchlist", Some(goal), SeedOptions::default()).await);

        let injections = queen.injections();
        assert_eq!(injections.len(), 1);
        assert_eq!(injections[0], (goal.to_string(), true));

        let events = received
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .clone();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].data.get("content"), Some(&Value::from(goal)));
        assert_eq!(events[0].stream_id, "queen");
        assert_eq!(events[0].execution_id.as_deref(), Some("session_colony"));
    }

    // Parity: test_without_a_goal_the_queen_is_told_to_carry_on
    #[tokio::test]
    async fn without_goal_carries_on() {
        let bus = Arc::new(EventBus::with_max_history(16));
        let received = Arc::new(Mutex::new(0usize));
        let sink = Arc::clone(&received);
        bus.subscribe(
            [EventType::ClientInputReceived],
            Arc::new(move |_event: AgentEvent| {
                let sink = Arc::clone(&sink);
                Box::pin(async move {
                    *sink.lock().unwrap_or_else(|poison| poison.into_inner()) += 1;
                })
            }),
            Default::default(),
        );

        let queen = Arc::new(RecordingQueen::default());
        let session = TestSession::new(Arc::clone(&bus), Some(queen.clone()));

        assert!(
            seed_colony_queen(&session, "watchlist", Some("   "), SeedOptions::default()).await
        );
        let injections = queen.injections();
        assert_eq!(injections.len(), 1);
        assert!(injections[0].0.contains("Carry on with the work agreed"));
        assert!(!injections[0].1);
        assert_eq!(
            *received.lock().unwrap_or_else(|poison| poison.into_inner()),
            0
        );
    }

    // Parity: test_waits_for_the_queen_loop_to_come_up
    #[tokio::test]
    async fn waits_for_loop() {
        let bus = Arc::new(EventBus::with_max_history(16));
        let queen = Arc::new(RecordingQueen::default());
        let session = Arc::new(TestSession::new(Arc::clone(&bus), None));

        let booted = {
            let session = Arc::clone(&session);
            let queen = queen.clone();
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(20)).await;
                session.set_node(Some(queen));
            })
        };

        assert!(
            seed_colony_queen(
                session.as_ref(),
                "watchlist",
                None,
                SeedOptions {
                    wait: Duration::from_secs(2),
                    poll: Duration::from_millis(5),
                    warn: None,
                },
            )
            .await
        );
        booted.await.unwrap_or_else(|error| panic!("boot: {error}"));
        assert_eq!(queen.injections().len(), 1);
    }

    // Parity: test_gives_up_with_a_warning_when_the_queen_never_starts
    #[tokio::test]
    async fn warns_when_queen_never_starts() {
        let bus = Arc::new(EventBus::with_max_history(16));
        let session = TestSession::new(bus, None);
        let warnings = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&warnings);
        let ok = seed_colony_queen(
            &session,
            "watchlist",
            None,
            SeedOptions {
                wait: Duration::from_millis(10),
                poll: Duration::from_millis(2),
                warn: Some(Arc::new(move |message: &str| {
                    sink.lock()
                        .unwrap_or_else(|poison| poison.into_inner())
                        .push(message.to_string());
                })),
            },
        )
        .await;
        assert!(!ok);
        let warnings = warnings.lock().unwrap_or_else(|poison| poison.into_inner());
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].contains("colony 'watchlist' queen never came up; not seeded"));
    }

    #[tokio::test]
    async fn injection_failure_warns_and_returns_false() {
        let bus = Arc::new(EventBus::with_max_history(16));
        let queen = Arc::new(RecordingQueen {
            fail: true,
            ..RecordingQueen::default()
        });
        let session = TestSession::new(bus, Some(queen));
        let warnings = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&warnings);
        let ok = seed_colony_queen(
            &session,
            "c",
            Some("do it"),
            SeedOptions {
                warn: Some(Arc::new(move |message: &str| {
                    sink.lock()
                        .unwrap_or_else(|poison| poison.into_inner())
                        .push(message.to_string());
                })),
                ..SeedOptions::default()
            },
        )
        .await;
        assert!(!ok);
        assert_eq!(
            warnings
                .lock()
                .unwrap_or_else(|poison| poison.into_inner())
                .len(),
            1
        );
    }
}
