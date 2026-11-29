//! Stall and doom-loop detection.
//!
//! Parity: `framework/agent_loop/internals/stall_detector.py`. Pure
//! functions, no class dependencies. String indexing is by characters (R-013).

use std::collections::HashSet;

use serde_json::{Map, Value};

/// Jaccard similarity of character n-gram sets (0.0–1.0).
///
/// Parity: `stall_detector.py::ngram_similarity`.
pub fn ngram_similarity(left: &str, right: &str, n: usize) -> f64 {
    if left.is_empty() || right.is_empty() || n == 0 {
        return 0.0;
    }
    let left_grams = ngrams(&left.to_lowercase(), n);
    let right_grams = ngrams(&right.to_lowercase(), n);
    if left_grams.is_empty() || right_grams.is_empty() {
        return 0.0;
    }
    let intersection = left_grams.intersection(&right_grams).count();
    let union = left_grams.union(&right_grams).count();
    if union == 0 {
        0.0
    } else {
        intersection as f64 / union as f64
    }
}

fn ngrams(text: &str, n: usize) -> HashSet<String> {
    let chars: Vec<char> = text.chars().collect();
    let mut grams = HashSet::new();
    if chars.len() < n {
        return grams;
    }
    for window in chars.windows(n) {
        let gram: String = window.iter().collect();
        if !gram.trim().is_empty() {
            grams.insert(gram);
        }
    }
    grams
}

/// Detect a stall: every consecutive pair in the window is mutually similar.
///
/// Parity: `stall_detector.py::is_stalled`.
pub fn is_stalled(
    recent_responses: &[String],
    threshold: usize,
    similarity_threshold: f64,
) -> bool {
    if recent_responses.len() < threshold {
        return false;
    }
    if recent_responses[0].is_empty() {
        return false;
    }
    for index in 1..recent_responses.len() {
        if ngram_similarity(&recent_responses[index], &recent_responses[index - 1], 2)
            < similarity_threshold
        {
            return false;
        }
    }
    true
}

/// Deterministic fingerprints for a turn's tool calls: `(name, canonical args)`.
///
/// Parity: `stall_detector.py::fingerprint_tool_calls`.
pub fn fingerprint_tool_calls(tool_results: &[Map<String, Value>]) -> Vec<(String, String)> {
    tool_results
        .iter()
        .map(|result| {
            let name = result
                .get("tool_name")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let args = result.get("tool_input").cloned().unwrap_or(Value::Null);
            (name, canonical_json(&args))
        })
        .collect()
}

/// Detect a doom loop via exact fingerprint match over consecutive turns.
///
/// Returns `(is_doom_loop, description)`.
///
/// Parity: `stall_detector.py::is_tool_doom_loop`.
pub fn is_tool_doom_loop(
    recent_tool_fingerprints: &[Vec<(String, String)>],
    threshold: usize,
    enabled: bool,
) -> (bool, String) {
    if !enabled {
        return (false, String::new());
    }
    if recent_tool_fingerprints.len() < threshold {
        return (false, String::new());
    }
    let Some(first) = recent_tool_fingerprints.first() else {
        return (false, String::new());
    };
    if first.is_empty() {
        return (false, String::new());
    }
    if recent_tool_fingerprints[1..]
        .iter()
        .all(|fingerprints| fingerprints == first)
    {
        let names: Vec<&str> = first.iter().map(|(name, _)| name.as_str()).collect();
        let description = format!(
            "Doom loop detected: {} identical consecutive tool calls ({})",
            recent_tool_fingerprints.len(),
            names.join(", ")
        );
        return (true, description);
    }
    (false, String::new())
}

/// Canonical JSON with object keys sorted recursively (Python
/// `json.dumps(..., sort_keys=True)`).
pub fn canonical_json(value: &Value) -> String {
    serde_json::to_string(&sorted(value)).unwrap_or_else(|_| value.to_string())
}

fn sorted(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            let mut out = Map::new();
            for key in keys {
                out.insert(key.clone(), sorted(&map[key]));
            }
            Value::Object(out)
        }
        Value::Array(items) => Value::Array(items.iter().map(sorted).collect()),
        other => other.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    // Parity: stall_detector.py::ngram_similarity
    #[test]
    fn ngram_similarity_examples() {
        assert_eq!(ngram_similarity("", "x", 2), 0.0);
        assert_eq!(ngram_similarity("abc", "abc", 2), 1.0);
        let similar = ngram_similarity("I'm still stuck", "I'm stuck", 2);
        assert!(similar > 0.5, "similarity was {similar}");
        assert_eq!(ngram_similarity("ab", "cd", 2), 0.0);
        // Whitespace-only windows are excluded.
        assert_eq!(ngram_similarity("  ", "  ", 2), 0.0);
    }

    #[test]
    fn similarity_is_unicode_aware() {
        assert_eq!(ngram_similarity("你好", "你好", 2), 1.0);
        assert!(ngram_similarity("你好世界", "你好世界", 2) > 0.9);
    }

    // Parity: stall_detector.py::is_stalled
    #[test]
    fn stall_detection_requires_all_pairs_similar() {
        let repeated = vec![
            "I'm stuck".to_string(),
            "I'm still stuck".to_string(),
            "I'm stuck again".to_string(),
        ];
        assert!(is_stalled(&repeated, 3, 0.4));
        let varied = vec![
            "attempt 1".to_string(),
            "attempt 2".to_string(),
            "attempt 3".to_string(),
        ];
        assert!(!is_stalled(&varied, 3, 0.85));
        assert!(!is_stalled(&repeated[..2], 3, 0.5));
        assert!(!is_stalled(&["".into(), "".into(), "".into()], 3, 0.0));
    }

    // Parity: stall_detector.py::fingerprint_tool_calls
    #[test]
    fn fingerprints_canonicalize_key_order() {
        let first = json!({"tool_name":"search","tool_input":{"b":2,"a":1}});
        let second = json!({"tool_name":"search","tool_input":{"a":1,"b":2}});
        let fingerprints = fingerprint_tool_calls(&[
            first.as_object().unwrap().clone(),
            second.as_object().unwrap().clone(),
        ]);
        assert_eq!(fingerprints[0], fingerprints[1]);
        assert_eq!(fingerprints[0].0, "search");
        assert_eq!(fingerprints[0].1, r#"{"a":1,"b":2}"#);
    }

    #[test]
    fn nested_key_order_is_sorted() {
        let value = json!({"z": {"b": 1, "a": 2}, "a": 0});
        assert_eq!(canonical_json(&value), r#"{"a":0,"z":{"a":2,"b":1}}"#);
    }

    // Parity: stall_detector.py::is_tool_doom_loop
    #[test]
    fn doom_loop_detection() {
        let fingerprint = vec![("search".to_string(), "{}".to_string())];
        let window = vec![
            fingerprint.clone(),
            fingerprint.clone(),
            fingerprint.clone(),
        ];
        let (is_loop, description) = is_tool_doom_loop(&window, 3, true);
        assert!(is_loop);
        assert_eq!(
            description,
            "Doom loop detected: 3 identical consecutive tool calls (search)"
        );

        let (is_loop, _) = is_tool_doom_loop(&window, 3, false);
        assert!(!is_loop);
        assert!(!is_tool_doom_loop(&window[..2], 3, true).0);

        let different = vec![("fetch".to_string(), "{}".to_string())];
        let mixed = vec![fingerprint.clone(), different, fingerprint];
        assert!(!is_tool_doom_loop(&mixed, 3, true).0);
        assert!(!is_tool_doom_loop(&[Vec::new(), Vec::new(), Vec::new()], 3, true).0);
    }
}
