//! MIG-04 probe: open the Python-created `colony.db`, read its rows and write one.
//!
//! Trace: GAP/MIG-04. `cargo run -p hive-colony --example colony_db_roundtrip -- <db>`

use hive_colony::{PlaybookRunInput, list_playbook_runs, record_playbook_run};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let path = std::env::args()
        .nth(1)
        .ok_or("usage: colony_db_roundtrip <db>")?;
    let db = std::path::Path::new(&path);
    let before = list_playbook_runs(db, 50)?;
    assert!(
        before.iter().any(|run| run.run_id == "py-run"),
        "python row missing: {before:?}"
    );
    record_playbook_run(
        db,
        &PlaybookRunInput {
            run_id: "rust-run".to_string(),
            name: Some("rust roundtrip".to_string()),
            status: "completed".to_string(),
            dispatched: 2,
            dead_lettered: 0,
            error: None,
            result: Some(serde_json::json!({"ok": true})),
            logs: Some(vec!["written-by-rust".to_string()]),
        },
    )?;
    let after = list_playbook_runs(db, 50)?;
    assert!(after.iter().any(|run| run.run_id == "rust-run"));
    println!("rust colony.db probe ok: {} rows", after.len());
    Ok(())
}
