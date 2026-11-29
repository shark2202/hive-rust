//! Small text helpers shared across the framework.
//!
//! Trace: FND-03. Parity: `framework/utils/text.py`.

/// Turn an on-disk slug into a human-readable display name.
///
/// Reproduces Python `str.title()`: the first cased letter of every word is
/// uppercased and the rest lowercased; non-letters start a new word (so
/// `"09_hubspot_parteners"` → `"09 Hubspot Parteners"`).
pub fn humanize_slug(slug: &str) -> String {
    let mut out = String::with_capacity(slug.len());
    let mut word_start = true;
    for ch in slug.replace('_', " ").chars() {
        if ch.is_alphabetic() {
            if word_start {
                out.extend(ch.to_uppercase());
            } else {
                out.extend(ch.to_lowercase());
            }
            word_start = false;
        } else {
            out.push(ch);
            word_start = true;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn humanizes_slug_like_python_title() {
        assert_eq!(
            humanize_slug("09_hubspot_parteners"),
            "09 Hubspot Parteners"
        );
        assert_eq!(humanize_slug("queen_default"), "Queen Default");
        assert_eq!(humanize_slug("ALLCAPS"), "Allcaps");
    }

    #[test]
    fn non_letters_start_a_new_word() {
        assert_eq!(humanize_slug("they're here"), "They'Re Here");
        assert_eq!(humanize_slug("a1b2"), "A1B2");
        assert_eq!(humanize_slug("café_au_lait"), "Café Au Lait");
    }

    #[test]
    fn empty_stays_empty() {
        assert_eq!(humanize_slug(""), "");
    }
}
