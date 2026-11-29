//! Byte-exact golden tests for the composed phase prompts.
//!
//! Trace: RT-10. The fixtures under `tests/fixtures/phase_prompts/` are
//! generated from the upstream Python module by `generate.py` (same folder):
//! `finalize_queen_prompt` over the composition in
//! `queen_orchestrator.create_queen`, for all four `(has_vision, crm)`
//! combinations. Upstream currently has no `<!-- vision-only -->` markers, so
//! the has_vision pairs are identical by construction.

use std::path::{Path, PathBuf};

fn fixture_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/phase_prompts")
}

fn read_fixture(name: &str) -> Vec<u8> {
    std::fs::read(fixture_dir().join(name)).unwrap_or_else(|error| panic!("{name}: {error}"))
}

fn assert_bytes_equal(actual: &str, expected: &[u8], label: &str) {
    if actual.as_bytes() == expected {
        return;
    }
    let actual = actual.as_bytes();
    let at = actual
        .iter()
        .zip(expected)
        .position(|(left, right)| left != right)
        .unwrap_or(actual.len().min(expected.len()));
    let start = at.saturating_sub(120);
    let end_actual = (at + 200).min(actual.len());
    let end_expected = (at + 200).min(expected.len());
    panic!(
        "{label}: first difference at byte {at} (actual {}B, expected {}B)\nactual:   {:?}\nexpected: {:?}",
        actual.len(),
        expected.len(),
        String::from_utf8_lossy(&actual[start..end_actual]),
        String::from_utf8_lossy(&expected[start..end_expected]),
    );
}

#[test]
fn phase_prompts_are_byte_equal_to_python_golden_fixtures() {
    for (has_vision, crm) in [(false, false), (false, true), (true, false), (true, true)] {
        let prompts = hive_queen::build_phase_prompts(has_vision, crm);
        let suffix = format!("hv{}_crm{}.txt", u8::from(has_vision), u8::from(crm));
        assert_bytes_equal(
            &prompts.independent,
            &read_fixture(&format!("independent_{suffix}")),
            &format!("independent {suffix}"),
        );
        assert_bytes_equal(
            &prompts.colony,
            &read_fixture(&format!("colony_{suffix}")),
            &format!("colony {suffix}"),
        );
    }
}
