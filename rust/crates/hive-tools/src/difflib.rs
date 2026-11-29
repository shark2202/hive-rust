//! Python `difflib.get_close_matches` for the unknown-tool suggestion.
//!
//! Trace: RT-07. Parity: `tool_registry.get_executor` uses
//! `difflib.get_close_matches(name, keys, n=1, cutoff=0.6)` so an unknown tool
//! suggests the nearest registered name. The metric here is a faithful port of
//! the Go reference (`internal/tools/difflib.go`), which implements
//! `SequenceMatcher.ratio` with the same matching-block algorithm.

/// Length of the longest matching block of `a` and `b` inside the regions.
fn longest_match(
    a: &[char],
    b: &[char],
    alo: usize,
    ahi: usize,
    blo: usize,
    bhi: usize,
    b2j: &std::collections::HashMap<char, Vec<usize>>,
) -> (usize, usize, usize) {
    let mut best = (alo, blo, 0usize);
    let mut j2len: std::collections::HashMap<usize, usize> = std::collections::HashMap::new();
    for (offset, &ach) in a[alo..ahi].iter().enumerate() {
        let i = alo + offset;
        let mut newj2len: std::collections::HashMap<usize, usize> =
            std::collections::HashMap::new();
        if let Some(indices) = b2j.get(&ach) {
            for &j in indices {
                if j < blo {
                    continue;
                }
                if j >= bhi {
                    break;
                }
                let k = j2len.get(&j.wrapping_sub(1)).copied().unwrap_or(0) + 1;
                newj2len.insert(j, k);
                if k > best.2 {
                    best = (i + 1 - k, j + 1 - k, k);
                }
            }
        }
        j2len = newj2len;
    }
    while best.0 > alo && best.1 > blo && a[best.0 - 1] == b[best.1 - 1] {
        best = (best.0 - 1, best.1 - 1, best.2 + 1);
    }
    while best.0 + best.2 < ahi && best.1 + best.2 < bhi && a[best.0 + best.2] == b[best.1 + best.2]
    {
        best.2 += 1;
    }
    best
}

fn matching_block_total(a: &[char], b: &[char]) -> usize {
    let mut b2j: std::collections::HashMap<char, Vec<usize>> = std::collections::HashMap::new();
    for (index, ch) in b.iter().enumerate() {
        b2j.entry(*ch).or_default().push(index);
    }
    let mut total = 0;
    let mut regions = vec![(0usize, a.len(), 0usize, b.len())];
    while let Some((alo, ahi, blo, bhi)) = regions.pop() {
        let (ai, bi, size) = longest_match(a, b, alo, ahi, blo, bhi, &b2j);
        if size == 0 {
            continue;
        }
        total += size;
        if alo < ai && blo < bi {
            regions.push((alo, ai, blo, bi));
        }
        if ai + size < ahi && bi + size < bhi {
            regions.push((ai + size, ahi, bi + size, bhi));
        }
    }
    total
}

fn ratio(a: &str, b: &str) -> f64 {
    let ar: Vec<char> = a.chars().collect();
    let br: Vec<char> = b.chars().collect();
    let total = ar.len() + br.len();
    if total == 0 {
        return 1.0;
    }
    2.0 * matching_block_total(&ar, &br) as f64 / total as f64
}

fn real_quick_ratio(a: &str, b: &[char]) -> f64 {
    let left = a.chars().count();
    let right = b.len();
    let total = left + right;
    if total == 0 {
        return 1.0;
    }
    2.0 * left.min(right) as f64 / total as f64
}

fn quick_ratio(a: &str, b: &[char]) -> f64 {
    let a_set: std::collections::HashSet<char> = a.chars().collect();
    let b_set: std::collections::HashSet<char> = b.iter().copied().collect();
    let common = a_set.intersection(&b_set).count();
    let total = a_set.len() + b_set.len();
    if total == 0 {
        return 1.0;
    }
    2.0 * common as f64 / total as f64
}

/// Return up to `n` names at least `cutoff` similar to `word`.
///
/// Parity: `difflib.get_close_matches(word, possibilities, n, cutoff)`.
pub fn get_close_matches(
    word: &str,
    possibilities: &[String],
    n: usize,
    cutoff: f64,
) -> Vec<String> {
    if n == 0 || !(0.0..=1.0).contains(&cutoff) {
        return Vec::new();
    }
    let word_chars: Vec<char> = word.chars().collect();
    let mut hits: Vec<(f64, String)> = Vec::new();
    for candidate in possibilities {
        if real_quick_ratio(candidate, &word_chars) < cutoff {
            continue;
        }
        if quick_ratio(candidate, &word_chars) < cutoff {
            continue;
        }
        let score = ratio(candidate, word);
        if score >= cutoff {
            hits.push((score, candidate.clone()));
        }
    }
    // Python sorts by score descending, then by the sequence's original order
    // (stable). Sorting by name for ties keeps output deterministic (R-012).
    hits.sort_by(|left, right| {
        right
            .0
            .partial_cmp(&left.0)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| left.1.cmp(&right.1))
    });
    hits.truncate(n);
    hits.into_iter().map(|(_, name)| name).collect()
}

#[cfg(test)]
mod tests {
    // Parity: tool_registry.py uses difflib.get_close_matches(name, keys, 1, 0.6).
    use super::*;

    fn names(list: &[&str]) -> Vec<String> {
        list.iter().map(|name| (*name).to_string()).collect()
    }

    #[test]
    fn close_tool_name_is_suggested() {
        let got = get_close_matches(
            "existant_tool",
            &names(&["existent_tool", "read_file"]),
            1,
            0.6,
        );
        assert_eq!(got, vec!["existent_tool".to_string()]);
    }

    #[test]
    fn unrelated_name_gets_no_suggestion() {
        assert!(get_close_matches("zzzzzz", &names(&["read_file"]), 1, 0.6).is_empty());
    }

    #[test]
    fn identical_names_match_perfectly() {
        assert_eq!(
            get_close_matches("read_file", &names(&["read_file"]), 1, 0.6),
            vec!["read_file".to_string()]
        );
    }

    #[test]
    fn non_ascii_names_are_compared_by_char() {
        assert_eq!(
            get_close_matches("执行工具", &names(&["执行工具"]), 1, 0.6),
            vec!["执行工具".to_string()]
        );
        assert!(get_close_matches("数字", &names(&["执行工具"]), 1, 0.6).is_empty());
    }
}
