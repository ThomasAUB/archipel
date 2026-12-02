//! Case-insensitive text matching, shared by the find bars (the graph's,
//! an open diff's).

use std::ops::Range;

/// Byte ranges of `needle_lower` (lowercase) in `text`, case-insensitive,
/// not overlapping. Empty for an empty needle.
pub(crate) fn find_ci(text: &str, needle_lower: &str) -> Vec<Range<usize>> {
    let mut out = Vec::new();
    if needle_lower.is_empty() {
        return out;
    }
    let mut from = 0;
    for (start, _) in text.char_indices() {
        if start < from {
            continue;
        }
        if let Some(end) = match_at(text, start, needle_lower) {
            out.push(start..end);
            from = end;
        }
    }
    out
}

/// End of the match of `needle_lower` starting at byte `start` of `text`,
/// comparing lowercase characters.
fn match_at(text: &str, start: usize, needle_lower: &str) -> Option<usize> {
    let mut needle = needle_lower.chars().peekable();
    for (i, c) in text[start..].char_indices() {
        for lower in c.to_lowercase() {
            needle.next_if_eq(&lower)?;
        }
        if needle.peek().is_none() {
            return Some(start + i + c.len_utf8());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::find_ci;

    #[test]
    fn finds_every_match_case_insensitively() {
        assert_eq!(find_ci("Fix bug, then FIX docs", "fix"), vec![0..3, 14..17]);
        assert_eq!(find_ci("aaaa", "aa"), vec![0..2, 2..4]);
        assert_eq!(find_ci("Closes #42", "#42"), vec![7..10]);
        assert!(find_ci("anything", "").is_empty());
        assert!(find_ci("short", "shorter").is_empty());
    }

    #[test]
    fn ranges_fall_on_character_boundaries() {
        let text = "Écrire le Résumé";
        let ranges = find_ci(text, "résumé");
        assert_eq!(ranges.len(), 1);
        assert_eq!(&text[ranges[0].clone()], "Résumé");
        assert_eq!(&text[find_ci(text, "écr")[0].clone()], "Écr");
    }
}
