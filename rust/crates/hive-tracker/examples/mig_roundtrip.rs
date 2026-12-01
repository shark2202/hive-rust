//! MIG-04 probe: open a Python-created tracker DB, verify schema, then write.
//!
//! Trace: GAP/MIG-04. Usage: `cargo run -p hive-tracker --example mig_roundtrip -- <db>`

use rusqlite::{Connection, params};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let path = std::env::args().nth(1).ok_or("usage: mig_roundtrip <db>")?;
    let connection = Connection::open(&path)?;
    let version: i64 = connection.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    assert_eq!(version, 3, "user_version must match upstream");
    let tables: Vec<String> = {
        let mut statement = connection
            .prepare("SELECT name FROM sqlite_master WHERE type='table' ORDER BY name")?;
        let rows = statement.query_map([], |row| row.get(0))?;
        rows.collect::<rusqlite::Result<_>>()?
    };
    assert!(
        tables.iter().any(|name| name == "_tracker_meta"),
        "tables: {tables:?}"
    );
    let python_key: Option<String> = connection
        .query_row(
            "SELECT value FROM _tracker_meta WHERE key = 'mig_python_key'",
            [],
            |row| row.get(0),
        )
        .ok();
    assert_eq!(
        python_key.as_deref(),
        Some("python-value"),
        "python meta readable"
    );

    connection.execute(
        "INSERT OR REPLACE INTO _tracker_meta(key, value, updated_at) VALUES('mig_rust_key', ?1, ?2)",
        params!["rust-value", "2026-12-01T00:00:01+00:00"],
    )?;
    connection.execute(
        "CREATE TABLE IF NOT EXISTS mig_probe(id INTEGER PRIMARY KEY, note TEXT NOT NULL)",
        [],
    )?;
    connection.execute(
        "INSERT INTO mig_probe(note) VALUES(?1)",
        params!["written-by-rust"],
    )?;
    println!("rust probe ok: version={version} tables={tables:?}");
    Ok(())
}
