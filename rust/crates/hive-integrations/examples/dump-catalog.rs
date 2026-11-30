//! Dump the ported integration catalog as JSON.
//!
//! Trace: TOOL-01. Consumed by `scripts/check-tool-coverage.py`, which diffs
//! it against `contracts/integration-tools.json`.

fn main() {
    let tools: Vec<_> = hive_integrations::tools::registry()
        .iter()
        .map(|registered| registered.definition.contract_shape())
        .collect();
    let output = serde_json::json!({
        "schema": "hive-rust/integration-catalog@1",
        "ported_modules": hive_integrations::tools::PORTED_MODULES,
        "tools": tools,
    });
    // INFALLIBLE: the value is a plain JSON tree; serialization cannot fail.
    println!(
        "{}",
        serde_json::to_string_pretty(&output).expect("catalog serializes")
    );
}
