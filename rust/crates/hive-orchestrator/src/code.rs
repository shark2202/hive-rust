//! Shared code-indicator scanning used by the data buffer and output validator.
//!
//! Trace: RT-13. Upstream: `DataBuffer._contains_code_indicators` and
//! `OutputValidator._contains_code_indicators` in
//! `framework/orchestrator/{node,validator}.py`.
//!
//! Both upstream methods check the whole string below 10 KB and sample five
//! 2 KB windows (0%, 25%, 50%, 75%, tail) above that. Python measures and
//! slices by character, so this implementation does too (R-013).

/// Return whether `value` contains any indicator using upstream's sampling.
pub(crate) fn contains_code_indicator(value: &str, indicators: &[&str]) -> bool {
    let length = value.chars().count();
    if length < 10_000 {
        return any_indicator_in(value, indicators);
    }

    let chars: Vec<char> = value.chars().collect();
    let positions = [
        0,
        length / 4,
        length / 2,
        3 * length / 4,
        length.saturating_sub(2_000),
    ];
    positions.iter().any(|position| {
        let end = position.saturating_add(2_000).min(length);
        let chunk: String = chars[*position..end].iter().collect();
        any_indicator_in(&chunk, indicators)
    })
}

fn any_indicator_in(text: &str, indicators: &[&str]) -> bool {
    indicators
        .iter()
        .any(|indicator| !indicator.is_empty() && text.contains(indicator))
}

/// Python `len(str)` for screening.
pub(crate) fn char_length(value: &str) -> usize {
    value.chars().count()
}
