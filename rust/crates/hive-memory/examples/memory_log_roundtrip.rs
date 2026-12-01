//! MIG-05 probe: read a Python-written queen memory log and append a Rust entry.
//!
//! Trace: GAP/MIG-05. `cargo run -p hive-memory --example memory_log_roundtrip -- <dir>`

use std::path::Path;

use hive_memory::log::{WriteOptions, history, write};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let dir = std::env::args()
        .nth(1)
        .ok_or("usage: memory_log_roundtrip <dir>")?;
    let dir = Path::new(&dir);

    let entries = history(dir, None);
    assert!(
        entries
            .iter()
            .any(|entry| entry.file == "notes.md" && entry.author == "alice"),
        "python entry missing: {entries:?}"
    );

    write(
        dir,
        "rust.md",
        "# From Rust\nwritten by the rust probe\n",
        &WriteOptions::new("queen").with_reason("roundtrip"),
    )?;

    let entries = history(dir, None);
    assert!(
        entries
            .iter()
            .any(|entry| entry.file == "rust.md" && entry.author == "queen"),
        "rust entry missing: {entries:?}"
    );
    println!("rust memory probe ok: {} entries", entries.len());
    Ok(())
}
