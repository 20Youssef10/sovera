// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

//! Fuzzy matching for SOVERA's filter boxes and command palette.
//!
//! The matcher is deliberately small and allocation-light: it walks the
//! haystack once, greedily, and scores the first subsequence it finds. That is
//! the behaviour users expect from a live filter — results appear as they type
//! — and it keeps the per-keystroke cost linear in the candidate name.

#![forbid(unsafe_code)]

/// Scores `needle` against `haystack` as a case-insensitive subsequence.
///
/// # Scoring
///
/// Matching is greedy and left to right: every character of `needle` must
/// appear in `haystack` in the same order, but matched characters need not be
/// adjacent. The score is additive:
///
/// - `+1` for every matched character;
/// - `+10` extra for every matched character that directly follows the previous
///   match in `haystack`, that is, for each character continuing a contiguous
///   run.
///
/// A run of `n` contiguous characters therefore scores `n + 10 * (n - 1)`.
/// Because contiguity is worth ten times as much as length, a tight match
/// always outranks a scattered one of the same length.
///
/// Case folding is a per-character lowercase mapping, which covers ASCII and
/// the common scripts; it is not full Unicode case folding.
///
/// # Returns
///
/// `None` when `needle` is not a subsequence of `haystack`. An empty `needle`
/// matches everything and scores `0`.
///
/// # Examples
///
/// ```
/// use sovera_search::fuzzy_score;
///
/// assert_eq!(fuzzy_score("alpha", "alpha"), Some(45));
/// assert_eq!(fuzzy_score("a-l-p-h-a", "alpha"), Some(5));
/// assert_eq!(fuzzy_score("abc", "cba"), None);
/// ```
pub fn fuzzy_score(haystack: &str, needle: &str) -> Option<u32> {
    if needle.is_empty() {
        return Some(0);
    }

    let mut pending = needle.chars().map(fold);
    let mut target = match pending.next() {
        Some(first) => first,
        None => return Some(0),
    };

    let mut score: u32 = 0;
    let mut previous_match: Option<usize> = None;

    for (index, raw) in haystack.chars().enumerate() {
        if fold(raw) != target {
            continue;
        }

        score = score.saturating_add(1);
        if index > 0 && previous_match == Some(index - 1) {
            score = score.saturating_add(10);
        }
        previous_match = Some(index);

        match pending.next() {
            Some(next) => target = next,
            None => return Some(score),
        }
    }

    None
}

/// Lowercases a character with the simple one-to-one mapping.
fn fold(c: char) -> char {
    c.to_lowercase().next().unwrap_or(c)
}

#[cfg(test)]
mod tests {
    use super::fuzzy_score;

    #[test]
    fn exact_match_beats_scattered_match() {
        let exact = fuzzy_score("alpha", "alpha").expect("exact match");
        let scattered = fuzzy_score("a-l-p-h-a", "alpha").expect("scattered match");

        assert_eq!(exact, 45);
        assert_eq!(scattered, 5);
        assert!(
            exact > scattered,
            "exact {exact} should beat scattered {scattered}"
        );
    }

    #[test]
    fn non_subsequence_does_not_match() {
        assert_eq!(fuzzy_score("abc", "xyz"), None);
        assert_eq!(fuzzy_score("abc", "cba"), None);
        assert_eq!(fuzzy_score("", "a"), None);
        assert_eq!(fuzzy_score("alp", "alpha"), None);
    }

    #[test]
    fn empty_needle_matches_everything() {
        assert_eq!(fuzzy_score("anything", ""), Some(0));
        assert_eq!(fuzzy_score("", ""), Some(0));
    }

    #[test]
    fn matching_is_case_insensitive() {
        assert_eq!(fuzzy_score("README.md", "readme"), Some(56));
        assert_eq!(fuzzy_score("readme", "README"), Some(56));
    }

    #[test]
    fn contiguous_runs_score_higher_than_the_same_letters_split() {
        let run = fuzzy_score("abcdef", "abc").expect("contiguous");
        let split = fuzzy_score("axbxcx", "abc").expect("split");

        assert_eq!(run, 23);
        assert_eq!(split, 3);
    }
}
