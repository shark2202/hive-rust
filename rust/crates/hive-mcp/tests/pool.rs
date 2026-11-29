//! Connection pool: reuse, refcounts, transition latch, reconnect, cleanup.

mod common;

use std::sync::Arc;

use common::{fake_config, last_pid, logging_config};
use hive_mcp::{ConnectionManager, McpCallOutput};

fn pool() -> Arc<ConnectionManager> {
    Arc::new(ConnectionManager::with_options(common::fast_options()))
}

#[tokio::test]
async fn acquire_reuses_one_client_and_counts_references() {
    let manager = pool();
    let config = fake_config("shared", &[]);
    let first = manager.acquire(&config).await.expect("first acquire");
    let second = manager.acquire(&config).await.expect("second acquire");
    assert!(Arc::ptr_eq(&first, &second));
    assert_eq!(manager.refcount("shared").await, 2);
    assert!(manager.has_connection("shared").await);

    manager.release("shared").await;
    assert_eq!(manager.refcount("shared").await, 1);
    assert!(manager.has_connection("shared").await);

    manager.release("shared").await;
    assert_eq!(manager.refcount("shared").await, 0);
    assert!(!manager.has_connection("shared").await);
}

#[tokio::test]
async fn concurrent_acquires_connect_once() {
    let dir = tempfile::tempdir().expect("dir");
    let log = dir.path().join("spawn.log");
    let manager = pool();
    let config = logging_config("latch", &["--init-delay-ms", "150"], &log);
    let left = manager.acquire(&config);
    let right = manager.acquire(&config);
    let (a, b) = tokio::join!(left, right);
    let a = a.expect("left acquire");
    let b = b.expect("right acquire");
    assert!(Arc::ptr_eq(&a, &b), "both callers share one client");
    let lines = std::fs::read_to_string(&log)
        .expect("spawn log")
        .lines()
        .filter(|line| !line.trim().is_empty())
        .count();
    assert_eq!(lines, 1, "the server must be spawned once");
    assert_eq!(manager.refcount("latch").await, 2);
    manager.cleanup_all().await;
}

#[tokio::test]
async fn release_last_reference_disconnects_and_next_acquire_rebuilds() {
    let manager = pool();
    let config = fake_config("cycle", &[]);
    let first = manager.acquire(&config).await.expect("first");
    manager.release("cycle").await;
    assert!(!manager.has_connection("cycle").await);
    let second = manager.acquire(&config).await.expect("second");
    assert!(
        !Arc::ptr_eq(&first, &second),
        "a fresh generation is created"
    );
    let output = second
        .call_tool("echo", serde_json::json!({"text": "again"}))
        .await
        .expect("echo");
    assert_eq!(output, McpCallOutput::Text("echo: again".into()));
    manager.cleanup_all().await;
}

#[tokio::test]
async fn reconnect_replaces_a_dead_client_and_keeps_the_refcount() {
    let manager = pool();
    let config = fake_config("reconnect", &[]);
    let client = manager.acquire(&config).await.expect("acquire");
    let _ = client.call_tool("exit", serde_json::json!({})).await;
    // Parity: stdio health checks use the cached tool list, so the pool still
    // reports the published connection as healthy until it is reconnected.
    assert!(manager.has_connection("reconnect").await);
    assert!(manager.health_check("reconnect").await);

    let fresh = manager.reconnect("reconnect").await.expect("reconnect");
    assert_eq!(manager.refcount("reconnect").await, 1);
    let output = fresh
        .call_tool("echo", serde_json::json!({"text": "fresh"}))
        .await
        .expect("echo after reconnect");
    assert_eq!(output, McpCallOutput::Text("echo: fresh".into()));
    manager.cleanup_all().await;
}

#[tokio::test]
async fn reconnect_unknown_server_is_an_error() {
    let manager = pool();
    let Err(error) = manager.reconnect("missing").await else {
        panic!("reconnect should fail for an unknown server");
    };
    assert!(
        error.to_string().contains("Unknown MCP server: missing"),
        "unexpected error: {error}"
    );
}

#[tokio::test]
async fn cleanup_all_disconnects_everything() {
    let manager = pool();
    let config = fake_config("one", &[]);
    manager.acquire(&config).await.expect("acquire");
    manager.acquire(&config).await.expect("second ref");
    manager.cleanup_all().await;
    assert!(!manager.has_connection("one").await);
    assert_eq!(manager.refcount("one").await, 0);
    // The pool is usable again after cleanup.
    let client = manager.acquire(&config).await.expect("reacquire");
    assert!(client.is_connected().await);
    manager.cleanup_all().await;
}

#[tokio::test]
async fn failed_connect_clears_the_transition_so_retries_can_run() {
    let manager = pool();
    let config = fake_config("never", &["--mode", "exit-early"]);
    assert!(manager.acquire(&config).await.is_err());
    // A second attempt must not hang on a stale transition latch.
    let Err(second) =
        tokio::time::timeout(std::time::Duration::from_secs(5), manager.acquire(&config))
            .await
            .expect("acquire should settle")
    else {
        panic!("connect fails again");
    };
    assert!(second.to_string().contains("Failed to connect"));
}

#[cfg(unix)]
#[tokio::test]
async fn release_kills_the_child_process() {
    let dir = tempfile::tempdir().expect("dir");
    let log = dir.path().join("spawn.log");
    let manager = pool();
    let config = logging_config("killed", &[], &log);
    manager.acquire(&config).await.expect("acquire");
    let pid = last_pid(&log).expect("spawned pid");
    assert!(common::process_alive(pid));
    manager.release("killed").await;
    assert!(common::wait_until_gone(pid, std::time::Duration::from_secs(5)).await);
}
