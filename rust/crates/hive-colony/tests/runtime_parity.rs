//! End-to-end parity tests for the colony runtime: scheduling, the bounded
//! concurrency queue, cancellation/stop sweeps, dispatch blocking, spawn
//! metadata, resume derivation, the overseer, triggers and report collection.
//!
//! All model work is a fake [`WorkerRun`]; nothing here opens a socket.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use hive_colony::{
    BatchTask, BrowserCloser, BrowserReaper, COLONY_SHUTDOWN_REASON, ColonyConfig, ColonyRuntime,
    RunFactory, RunOutcome, RuntimeOptions, SpawnBatchOptions, SpawnOptions, Worker, WorkerRun,
    WorkerSpec, WorkerStatus,
};
use hive_eventbus::{AgentEvent, EventBus, EventType, HistoryQuery};
use hive_home::Home;
use serde_json::{Map, Value};
use tempfile::TempDir;

struct Control {
    gated: bool,
    permits: tokio::sync::Semaphore,
    injected: Mutex<Vec<(String, String)>>,
    caps: Mutex<BTreeMap<String, i64>>,
}

impl Control {
    fn new(gated: bool) -> Self {
        Self {
            gated,
            permits: tokio::sync::Semaphore::new(0),
            injected: Mutex::new(Vec::new()),
            caps: Mutex::new(BTreeMap::new()),
        }
    }

    fn release_all(&self, count: usize) {
        self.permits.add_permits(count);
    }

    fn injected(&self) -> Vec<(String, String)> {
        self.injected
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .clone()
    }
}

struct FakeRun {
    id: String,
    control: Arc<Control>,
    outcome: RunOutcome,
    cap: AtomicI64,
}

#[async_trait]
impl WorkerRun for FakeRun {
    async fn run(&self) -> RunOutcome {
        if self.control.gated {
            let _permit = self
                .control
                .permits
                .acquire()
                .await
                .unwrap_or_else(|error| panic!("permit: {error}"));
        }
        self.outcome.clone()
    }

    fn apply_lifetime_budget_cap(&self, cap: i64) {
        self.cap.store(cap, Ordering::SeqCst);
        self.control
            .caps
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .insert(self.id.clone(), cap);
    }

    fn effective_budget(&self) -> i64 {
        self.cap.load(Ordering::SeqCst)
    }

    fn tool_calls_used(&self) -> i64 {
        self.outcome.tool_calls_used
    }

    fn budget_limited(&self) -> bool {
        self.outcome.budget_limited
    }

    fn tokens_used(&self) -> i64 {
        self.outcome.tokens_used
    }

    fn inject(&self, message: &str) -> bool {
        self.control
            .injected
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .push((self.id.clone(), message.to_string()));
        true
    }
}

struct Factory {
    control: Arc<Control>,
    outcome: RunOutcome,
    initial_cap: i64,
}

impl RunFactory for Factory {
    fn create(&self, spec: &WorkerSpec) -> Arc<dyn WorkerRun> {
        Arc::new(FakeRun {
            id: spec.worker_id.clone(),
            control: Arc::clone(&self.control),
            outcome: self.outcome.clone(),
            cap: AtomicI64::new(self.initial_cap),
        })
    }
}

#[derive(Default)]
struct RecordingCloser {
    calls: Mutex<Vec<(String, String, String)>>,
}

#[async_trait]
impl BrowserCloser for RecordingCloser {
    async fn close(
        &self,
        profile: &str,
        reason: &str,
        browser_profile: &str,
    ) -> Result<(), String> {
        self.calls
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .push((
                profile.to_string(),
                reason.to_string(),
                browser_profile.to_string(),
            ));
        Ok(())
    }
}

fn success_outcome() -> RunOutcome {
    RunOutcome {
        success: true,
        output: Map::from_iter([("ok".to_string(), Value::Bool(true))]),
        tokens_used: 5,
        tool_calls_used: 10,
        ..RunOutcome::default()
    }
}

struct Harness {
    _temp: TempDir,
    runtime: Arc<ColonyRuntime>,
    control: Arc<Control>,
    bus: Arc<EventBus>,
}

fn harness(gated: bool, config: ColonyConfig, reaper: BrowserReaper) -> Harness {
    let temp = TempDir::new().unwrap_or_else(|error| panic!("temp: {error}"));
    let home = Home::new(temp.path().to_path_buf());
    let storage = temp.path().join("session");
    let control = Arc::new(Control::new(gated));
    let factory = Arc::new(Factory {
        control: Arc::clone(&control),
        outcome: success_outcome(),
        initial_cap: 150,
    });
    let bus = Arc::new(EventBus::with_max_history(256));
    let mut options = RuntimeOptions::new("colony_test", &storage, home, factory);
    options.config = config;
    options.event_bus = Some(Arc::clone(&bus));
    options.reaper = reaper;
    let runtime = Arc::new(ColonyRuntime::new(options));
    Harness {
        _temp: temp,
        runtime,
        control,
        bus,
    }
}

async fn wait_until(condition: impl Fn() -> bool, seconds: f64) -> bool {
    let deadline = Instant::now() + Duration::from_secs_f64(seconds);
    while Instant::now() < deadline {
        if condition() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(3)).await;
    }
    condition()
}

fn read_meta(worker: &Worker) -> Map<String, Value> {
    let path = worker
        .storage_path()
        .unwrap_or_else(|| panic!("storage"))
        .join("meta.json");
    let text = std::fs::read_to_string(path).unwrap_or_else(|error| panic!("meta: {error}"));
    serde_json::from_str(&text).unwrap_or_else(|error| panic!("meta json: {error}"))
}

#[tokio::test]
async fn spawn_runs_and_collects_success() {
    let harness = harness(false, ColonyConfig::default(), BrowserReaper::disabled());
    harness
        .runtime
        .start()
        .await
        .unwrap_or_else(|error| panic!("start: {error}"));
    let before = hive_foundation::clock::epoch_seconds();
    let ids = harness
        .runtime
        .spawn("do work", SpawnOptions::default())
        .await
        .unwrap_or_else(|error| panic!("spawn: {error}"));
    assert_eq!(ids.len(), 1);
    let result = harness
        .runtime
        .wait_for_worker(&ids[0], Some(Duration::from_secs(2)))
        .await
        .unwrap_or_else(|| panic!("result"));
    assert_eq!(result.status, "partial");
    let worker = harness
        .runtime
        .get_worker(&ids[0])
        .unwrap_or_else(|| panic!("worker"));
    let info = worker.info();
    assert_eq!(info.status, WorkerStatus::Completed);
    assert!(info.started_at >= before);
    assert!(
        info.started_at > 1_000_000_000.0,
        "wall-clock epoch seconds"
    );
    assert_eq!(result.tokens_used, 5);
    assert_eq!(result.tool_calls_used, 10);

    let stats = harness.runtime.get_stats();
    assert_eq!(stats.get("running"), Some(&Value::Bool(true)));
    assert_eq!(stats.get("colony_id"), Some(&Value::from("colony_test")));
    assert_eq!(stats.get("total_workers"), Some(&Value::from(1)));
}

#[tokio::test]
async fn concurrency_cap_queues_excess_then_drains() {
    let config = ColonyConfig {
        max_concurrent_workers: 1,
        ..ColonyConfig::default()
    };
    let harness = harness(true, config, BrowserReaper::disabled());
    harness
        .runtime
        .start()
        .await
        .unwrap_or_else(|error| panic!("start: {error}"));
    let tasks = vec![
        BatchTask {
            task: "a".to_string(),
            ..BatchTask::default()
        },
        BatchTask {
            task: "b".to_string(),
            ..BatchTask::default()
        },
        BatchTask {
            task: "c".to_string(),
            ..BatchTask::default()
        },
    ];
    let ids = harness
        .runtime
        .spawn_batch(&tasks, SpawnBatchOptions::default())
        .await
        .unwrap_or_else(|error| panic!("spawn: {error}"));
    assert_eq!(ids.len(), 3);
    assert!(
        wait_until(
            || harness
                .runtime
                .list_workers()
                .iter()
                .filter(|worker| worker.status == WorkerStatus::Running)
                .count()
                == 1
                && harness.runtime.queue_depth() == 2,
            2.0
        )
        .await,
        "running={} queue={}",
        harness
            .runtime
            .list_workers()
            .iter()
            .filter(|worker| worker.status == WorkerStatus::Running)
            .count(),
        harness.runtime.queue_depth()
    );

    harness.control.release_all(10);
    let reports = harness
        .runtime
        .wait_for_worker_reports(&ids, Duration::from_secs(3))
        .await;
    assert_eq!(reports.len(), 3);
    for report in &reports {
        assert_eq!(report.get("status"), Some(&Value::from("partial")));
    }
    assert_eq!(harness.runtime.queue_depth(), 0);
    assert_eq!(harness.runtime.active_worker_count(), 0);
}

#[tokio::test]
async fn stop_all_cancels_running_and_queued_workers() {
    let config = ColonyConfig {
        max_concurrent_workers: 1,
        ..ColonyConfig::default()
    };
    let harness = harness(true, config, BrowserReaper::disabled());
    harness
        .runtime
        .start()
        .await
        .unwrap_or_else(|error| panic!("start: {error}"));
    let tasks = vec![
        BatchTask {
            task: "a".to_string(),
            ..BatchTask::default()
        },
        BatchTask {
            task: "b".to_string(),
            ..BatchTask::default()
        },
    ];
    let ids = harness
        .runtime
        .spawn_batch(&tasks, SpawnBatchOptions::default())
        .await
        .unwrap_or_else(|error| panic!("spawn: {error}"));
    assert!(
        wait_until(|| harness.runtime.queue_depth() == 1, 2.0).await,
        "queue never filled"
    );

    let held: Vec<Arc<Worker>> = ids
        .iter()
        .map(|id| {
            harness
                .runtime
                .get_worker(id)
                .unwrap_or_else(|| panic!("worker"))
        })
        .collect();
    let summary = harness.runtime.stop_all_workers().await;
    assert_eq!(summary.queued_cancelled, 1);
    assert_eq!(summary.stopped.len(), 1);
    for worker in &held {
        assert!(worker.status().is_terminal());
    }
}

#[tokio::test]
async fn dispatch_block_refuses_new_workers() {
    let harness = harness(false, ColonyConfig::default(), BrowserReaper::disabled());
    harness
        .runtime
        .start()
        .await
        .unwrap_or_else(|error| panic!("start: {error}"));
    harness.runtime.block_dispatch();
    let ids = harness
        .runtime
        .spawn("refused", SpawnOptions::default())
        .await
        .unwrap_or_else(|error| panic!("spawn: {error}"));
    let worker = harness
        .runtime
        .get_worker(&ids[0])
        .unwrap_or_else(|| panic!("worker"));
    assert_eq!(worker.status(), WorkerStatus::Stopped);
    // Upstream synthesises the report event but leaves `_result` None.
    assert!(worker.result().is_none());
    assert_eq!(harness.runtime.active_worker_count(), 0);
}

#[tokio::test]
async fn solo_spawn_has_no_batch_coordinates_but_batch_does() {
    let harness = harness(false, ColonyConfig::default(), BrowserReaper::disabled());
    harness
        .runtime
        .start()
        .await
        .unwrap_or_else(|error| panic!("start: {error}"));

    let solo = harness
        .runtime
        .spawn("solo", SpawnOptions::default())
        .await
        .unwrap_or_else(|error| panic!("spawn: {error}"));
    let solo_worker = harness
        .runtime
        .get_worker(&solo[0])
        .unwrap_or_else(|| panic!("worker"));
    let meta = read_meta(&solo_worker);
    assert_eq!(meta.get("batch_id"), Some(&Value::Null));
    assert_eq!(meta.get("batch_index"), Some(&Value::from(0)));
    assert_eq!(meta.get("batch_size"), Some(&Value::from(0)));
    assert_eq!(
        meta.get("queen_session_id"),
        Some(&Value::from("colony_test"))
    );

    let tasks: Vec<BatchTask> = (0..3)
        .map(|index| BatchTask {
            task: format!("task-{index}"),
            worker_seq: (index == 2).then_some(7),
            ..BatchTask::default()
        })
        .collect();
    let ids = harness
        .runtime
        .spawn_batch(&tasks, SpawnBatchOptions::default())
        .await
        .unwrap_or_else(|error| panic!("spawn: {error}"));
    let mut batch_ids = Vec::new();
    for (index, id) in ids.iter().enumerate() {
        let worker = harness
            .runtime
            .get_worker(id)
            .unwrap_or_else(|| panic!("worker"));
        let meta = read_meta(&worker);
        let batch_id = meta
            .get("batch_id")
            .and_then(Value::as_str)
            .unwrap_or_else(|| panic!("batch id"));
        assert!(batch_id.starts_with("rpw_"), "batch_id = {batch_id}");
        assert_eq!(
            batch_id.len(),
            "rpw_".len() + "20060102T150405Z".len() + 1 + 8
        );
        batch_ids.push(batch_id.to_string());
        assert_eq!(
            meta.get("batch_index"),
            Some(&Value::from((index + 1) as i64))
        );
        assert_eq!(meta.get("batch_size"), Some(&Value::from(3)));
        let expected_seq = if index == 2 { 7 } else { 0 };
        assert_eq!(meta.get("worker_seq"), Some(&Value::from(expected_seq)));
    }
    assert_eq!(batch_ids.len(), 3);
    assert!(batch_ids.iter().all(|id| *id == batch_ids[0]));
}

#[tokio::test]
async fn spawn_errors_when_not_running() {
    let harness = harness(false, ColonyConfig::default(), BrowserReaper::disabled());
    let error = harness
        .runtime
        .spawn("x", SpawnOptions::default())
        .await
        .unwrap_err();
    assert_eq!(error.to_string(), "ColonyRuntime is not running");
    let error = harness
        .runtime
        .spawn_batch(&[], SpawnBatchOptions::default())
        .await
        .unwrap_err();
    assert_eq!(error.to_string(), "ColonyRuntime is not running");
}

fn write_saved_worker(runtime: &ColonyRuntime, worker_id: &str, colony: Option<&str>) -> PathBuf {
    let path = if let Some(colony) = colony {
        runtime.home().colony_workers_dir(colony).join(worker_id)
    } else {
        runtime.storage_path().join("workers").join(worker_id)
    };
    std::fs::create_dir_all(path.join("conversations").join("parts"))
        .unwrap_or_else(|error| panic!("mkdir: {error}"));
    std::fs::write(
        path.join("conversations")
            .join("parts")
            .join("0000000000.json"),
        "{\"role\": \"user\", \"content\": \"hi\"}",
    )
    .unwrap_or_else(|error| panic!("part: {error}"));
    let mut meta = Map::new();
    meta.insert("worker_id".to_string(), Value::from(worker_id));
    meta.insert("task".to_string(), Value::from("saved task"));
    meta.insert(
        "colony_id".to_string(),
        colony.map(Value::from).unwrap_or(Value::Null),
    );
    meta.insert("profile_name".to_string(), Value::from(""));
    std::fs::write(
        path.join("meta.json"),
        serde_json::to_string(&Value::Object(meta)).unwrap_or_default(),
    )
    .unwrap_or_else(|error| panic!("meta: {error}"));
    path
}

#[tokio::test]
async fn resume_rejects_unknown_workers() {
    let harness = harness(false, ColonyConfig::default(), BrowserReaper::disabled());
    harness
        .runtime
        .start()
        .await
        .unwrap_or_else(|error| panic!("start: {error}"));
    let error = harness
        .runtime
        .resume_worker("missing", None, None, None, "", 0, 0)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("no saved state"));
}

#[tokio::test]
async fn resume_active_worker_is_refused() {
    let config = ColonyConfig::default();
    let harness = harness(true, config, BrowserReaper::disabled());
    harness
        .runtime
        .start()
        .await
        .unwrap_or_else(|error| panic!("start: {error}"));
    let ids = harness
        .runtime
        .spawn("active", SpawnOptions::default())
        .await
        .unwrap_or_else(|error| panic!("spawn: {error}"));
    assert!(
        wait_until(
            || harness
                .runtime
                .get_worker(&ids[0])
                .map(|worker| worker.status() == WorkerStatus::Running)
                .unwrap_or(false),
            2.0
        )
        .await
    );
    let error = harness
        .runtime
        .resume_worker(&ids[0], None, None, None, "", 0, 0)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("still active"));
}

#[tokio::test]
async fn resume_rejects_missing_transcript_and_janitor_tombstone() {
    let harness = harness(false, ColonyConfig::default(), BrowserReaper::disabled());
    harness
        .runtime
        .start()
        .await
        .unwrap_or_else(|error| panic!("start: {error}"));
    let path = write_saved_worker(&harness.runtime, "saved_worker", None);

    // Remove the transcript: resume must refuse.
    let parts = path.join("conversations").join("parts");
    std::fs::remove_dir_all(&parts).unwrap_or_else(|error| panic!("rm: {error}"));
    std::fs::create_dir_all(&parts).unwrap_or_else(|error| panic!("mkdir: {error}"));
    let error = harness
        .runtime
        .resume_worker("saved_worker", None, None, None, "", 0, 0)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("no saved conversation"));

    std::fs::write(parts.join("0000000000.json"), "{}")
        .unwrap_or_else(|error| panic!("part: {error}"));
    std::fs::write(
        path.join("result.json"),
        "{\"_janitor\": {\"pruned_at\": 1}}",
    )
    .unwrap_or_else(|error| panic!("result: {error}"));
    let error = harness
        .runtime
        .resume_worker("saved_worker", None, None, None, "", 0, 0)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("retention janitor"));
}

#[tokio::test]
async fn resume_rejects_cross_colony_worker() {
    let temp = TempDir::new().unwrap_or_else(|error| panic!("temp: {error}"));
    let home = Home::new(temp.path().to_path_buf());
    let storage = temp.path().join("session");
    let control = Arc::new(Control::new(false));
    let factory = Arc::new(Factory {
        control,
        outcome: success_outcome(),
        initial_cap: 150,
    });
    let mut options = RuntimeOptions::new("colony_test", &storage, home, factory);
    options.binding = Some(hive_colony::ColonyBinding {
        name: "colony_a".to_string(),
        dir: temp.path().join("colonies").join("colony_a"),
        tracker_db: temp
            .path()
            .join("colonies")
            .join("colony_a")
            .join("tracker")
            .join("tracker.db"),
    });
    let runtime = Arc::new(ColonyRuntime::new(options));
    runtime
        .start()
        .await
        .unwrap_or_else(|error| panic!("start: {error}"));

    // Colony-bound worker storage lives under home/colonies/<name>/workers.
    let path = runtime.home().colony_workers_dir("colony_a").join("cross");
    std::fs::create_dir_all(path.join("conversations").join("parts"))
        .unwrap_or_else(|error| panic!("mkdir: {error}"));
    std::fs::write(
        path.join("conversations")
            .join("parts")
            .join("0000000000.json"),
        "{}",
    )
    .unwrap_or_else(|error| panic!("part: {error}"));
    std::fs::write(
        path.join("meta.json"),
        "{\"worker_id\": \"cross\", \"colony_id\": \"colony_b\", \"task\": \"t\"}",
    )
    .unwrap_or_else(|error| panic!("meta: {error}"));

    let error = runtime
        .resume_worker("cross", None, None, None, "", 0, 0)
        .await
        .unwrap_err();
    assert_eq!(
        error.to_string(),
        "worker cross belongs to colony 'colony_b', not 'colony_a'"
    );
}

#[tokio::test]
async fn resume_saves_worker_and_runs_again() {
    let harness = harness(false, ColonyConfig::default(), BrowserReaper::disabled());
    harness
        .runtime
        .start()
        .await
        .unwrap_or_else(|error| panic!("start: {error}"));
    write_saved_worker(&harness.runtime, "resume_me", None);

    let id = harness
        .runtime
        .resume_worker(
            "resume_me",
            Some(10),
            Some(300),
            Some("finish it"),
            "rpw_batch",
            1,
            1,
        )
        .await
        .unwrap_or_else(|error| panic!("resume: {error}"));
    assert_eq!(id, "resume_me");
    let result = harness
        .runtime
        .wait_for_worker("resume_me", Some(Duration::from_secs(2)))
        .await
        .unwrap_or_else(|| panic!("result"));
    assert!(result.duration_seconds >= 0.0);
    let worker = harness
        .runtime
        .get_worker("resume_me")
        .unwrap_or_else(|| panic!("worker"));
    assert!(worker.budget_pinned(), "resumed workers are budget-pinned");
    // Guidance was injected before the loop started.
    let injected = harness.control.injected();
    assert!(injected.iter().any(|(worker_id, message)| {
        worker_id == "resume_me" && message.contains("[Resume guidance from the queen]: finish it")
    }));
}

#[tokio::test]
async fn resume_workers_numbers_batch_from_one() {
    let harness = harness(false, ColonyConfig::default(), BrowserReaper::disabled());
    harness
        .runtime
        .start()
        .await
        .unwrap_or_else(|error| panic!("start: {error}"));
    for id in ["r1", "r2"] {
        write_saved_worker(&harness.runtime, id, None);
    }
    let ids = vec!["r1".to_string(), "r2".to_string()];
    let (resumed, failures) = harness.runtime.resume_workers(&ids, None, None).await;
    assert!(failures.is_empty(), "failures: {failures:?}");
    assert_eq!(resumed.len(), 2);
    for (index, id) in resumed.iter().enumerate() {
        let info = harness
            .runtime
            .get_worker(id)
            .unwrap_or_else(|| panic!("worker"))
            .info();
        assert_eq!(info.batch_index, (index + 1) as i64);
        assert_eq!(info.batch_size, 2);
        assert!(info.batch_id.starts_with("rsmw_"));
    }
}

#[tokio::test]
async fn overseer_is_idempotent_seeded_and_injectable() {
    let harness = harness(true, ColonyConfig::default(), BrowserReaper::disabled());
    harness
        .runtime
        .start()
        .await
        .unwrap_or_else(|error| panic!("start: {error}"));
    let seed = vec![
        Map::from_iter([
            ("role".to_string(), Value::from("user")),
            ("content".to_string(), Value::from("prior turn")),
        ]),
        Map::from_iter([
            ("role".to_string(), Value::from("assistant")),
            ("content".to_string(), Value::from("prior reply")),
        ]),
    ];
    let overseer = harness
        .runtime
        .start_overseer(hive_colony::OverseerOptions {
            seed_conversation: Some(seed),
            initial_prompt: Some("hello".to_string()),
            ..hive_colony::OverseerOptions::default()
        })
        .await
        .unwrap_or_else(|error| panic!("overseer: {error}"));
    assert_eq!(overseer.id(), "overseer:colony_test");
    let parts = overseer
        .storage_path()
        .unwrap_or_else(|| panic!("storage"))
        .join("conversations")
        .join("parts");
    assert!(parts.join("0000000000.json").exists());
    assert!(parts.join("0000000001.json").exists());

    let again = harness
        .runtime
        .start_overseer(hive_colony::OverseerOptions::default())
        .await
        .unwrap_or_else(|error| panic!("overseer: {error}"));
    assert_eq!(again.id(), overseer.id());

    assert!(harness.runtime.send_to_worker(overseer.id(), "chat"));
    let injected = harness.control.injected();
    assert!(
        injected
            .iter()
            .any(|(id, message)| id == "overseer:colony_test" && message == "hello")
    );
    assert!(
        injected
            .iter()
            .any(|(id, message)| id == "overseer:colony_test" && message == "chat")
    );
}

#[tokio::test]
async fn triggers_register_and_idempotent_trigger() {
    let harness = harness(false, ColonyConfig::default(), BrowserReaper::disabled());
    harness
        .runtime
        .register_trigger(hive_colony::TriggerSpec::new("api", "API", "api"))
        .unwrap_or_else(|error| panic!("register: {error}"));
    let duplicate = harness
        .runtime
        .register_trigger(hive_colony::TriggerSpec::new("api", "API", "api"))
        .unwrap_err();
    assert_eq!(duplicate.to_string(), "Trigger 'api' already registered");

    harness
        .runtime
        .start()
        .await
        .unwrap_or_else(|error| panic!("start: {error}"));
    let running = harness
        .runtime
        .register_trigger(hive_colony::TriggerSpec::new("x", "X", "api"))
        .unwrap_err();
    assert_eq!(
        running.to_string(),
        "Cannot register triggers while runtime is running"
    );

    let input = Map::from_iter([("task".to_string(), Value::from("go"))]);
    let first = harness
        .runtime
        .trigger("api", input.clone(), Some("key"))
        .await
        .unwrap_or_else(|error| panic!("trigger: {error}"));
    let second = harness
        .runtime
        .trigger("api", input, Some("key"))
        .await
        .unwrap_or_else(|error| panic!("trigger: {error}"));
    assert_eq!(first, second);
    assert_eq!(harness.runtime.list_triggers().len(), 1);
}

#[tokio::test]
async fn wait_for_reports_times_out_and_stops_worker() {
    let harness = harness(true, ColonyConfig::default(), BrowserReaper::disabled());
    harness
        .runtime
        .start()
        .await
        .unwrap_or_else(|error| panic!("start: {error}"));
    let ids = harness
        .runtime
        .spawn("slow", SpawnOptions::default())
        .await
        .unwrap_or_else(|error| panic!("spawn: {error}"));
    let reports = harness
        .runtime
        .wait_for_worker_reports(&ids, Duration::from_millis(40))
        .await;
    assert_eq!(reports.len(), 1);
    let status = reports[0]
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or("");
    assert!(
        status == "stopped" || status == "timeout",
        "status = {status}"
    );
    let worker = harness
        .runtime
        .get_worker(&ids[0])
        .unwrap_or_else(|| panic!("worker"));
    assert!(worker.status().is_terminal());
}

#[tokio::test]
async fn stop_worker_reaps_browser_group() {
    let closer = Arc::new(RecordingCloser::default());
    let reaper = BrowserReaper::new(closer.clone());
    let harness = harness(true, ColonyConfig::default(), reaper);
    harness
        .runtime
        .start()
        .await
        .unwrap_or_else(|error| panic!("start: {error}"));
    let ids = harness
        .runtime
        .spawn("reap", SpawnOptions::default())
        .await
        .unwrap_or_else(|error| panic!("spawn: {error}"));
    assert!(
        wait_until(
            || harness
                .runtime
                .get_worker(&ids[0])
                .map(|worker| worker.status() == WorkerStatus::Running)
                .unwrap_or(false),
            2.0
        )
        .await
    );
    let summary = harness.runtime.stop_worker(&ids[0]).await;
    assert_eq!(summary.stopped, ids);
    let calls = closer
        .calls
        .lock()
        .unwrap_or_else(|poison| poison.into_inner())
        .clone();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].0, ids[0]);
    assert_eq!(calls[0].1, COLONY_SHUTDOWN_REASON);
    assert_eq!(calls[0].2, "default");
}

#[tokio::test]
async fn reports_publish_on_the_event_bus() {
    let harness = harness(false, ColonyConfig::default(), BrowserReaper::disabled());
    let seen = Arc::new(Mutex::new(0usize));
    let sink = Arc::clone(&seen);
    harness.bus.subscribe(
        [EventType::SubagentReport],
        Arc::new(move |_event: AgentEvent| {
            let sink = Arc::clone(&sink);
            Box::pin(async move {
                *sink.lock().unwrap_or_else(|poison| poison.into_inner()) += 1;
            })
        }),
        Default::default(),
    );
    harness
        .runtime
        .start()
        .await
        .unwrap_or_else(|error| panic!("start: {error}"));
    let ids = harness
        .runtime
        .spawn("report", SpawnOptions::default())
        .await
        .unwrap_or_else(|error| panic!("spawn: {error}"));
    harness
        .runtime
        .wait_for_worker(&ids[0], Some(Duration::from_secs(2)))
        .await
        .unwrap_or_else(|| panic!("result"));
    assert!(
        wait_until(
            || *seen.lock().unwrap_or_else(|poison| poison.into_inner()) >= 1,
            2.0
        )
        .await,
        "no SUBAGENT_REPORT observed"
    );

    // The published payload carries the telemetry fields.
    let history = harness.bus.get_history(&HistoryQuery {
        event_type: Some(EventType::SubagentReport),
        ..HistoryQuery::default()
    });
    let report = history
        .iter()
        .find(|event| event.event_type == EventType::SubagentReport)
        .unwrap_or_else(|| panic!("report event"));
    assert_eq!(
        report.data.get("worker_id"),
        Some(&Value::from(ids[0].clone()))
    );
    assert_eq!(
        report.data.get("colony_id"),
        Some(&Value::from("colony_test"))
    );
    assert_eq!(report.data.get("tool_calls_used"), Some(&Value::from(10)));
    assert_eq!(report.data.get("budget_pinned"), Some(&Value::Bool(false)));
}
