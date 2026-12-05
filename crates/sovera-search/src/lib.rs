// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

//! Fuzzy matching for SOVERA's filter boxes and command palette.
//!
//! The matcher is deliberately small and allocation-light: it walks the
//! haystack once, greedily, and scores the first subsequence it finds. That is
//! the behaviour users expect from a live filter — results appear as they type
//! — and it keeps the per-keystroke cost linear in the candidate name.
//!
//! On top of that scorer this crate exposes three search primitives:
//! [`fuzzy_filter`] ranks in-memory candidates, [`find_names`] walks a
//! [`sovera_vfs::VfsBackend`] tree by name (glob or fuzzy), and
//! [`grep_content`] searches file contents with a bounded, binary-aware read.

#![forbid(unsafe_code)]

use std::path::Path;

use regex::Regex;
use sovera_vfs::{Entry, EntryKind, VfsBackend, VfsError, VfsPath};
use tokio::io::{AsyncReadExt, BufReader};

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

/// Number of leading bytes inspected for a NUL byte before treating a file as
/// binary. Matches the conventional probe used by grep-like tools.
const BINARY_PROBE_BYTES: usize = 512;

/// One entry returned by [`find_names`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NameMatch {
    /// Full VFS path of the matching entry.
    pub path: VfsPath,
    /// Final path component that was matched.
    pub name: String,
    /// [`fuzzy_score`] result in fuzzy mode; `0` in glob mode, because a glob
    /// is a boolean predicate and carries no ranking.
    pub score: u32,
}

/// One matching line returned by [`grep_content`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContentMatch {
    /// VFS path of the file containing the match.
    pub path: VfsPath,
    /// 1-based line number within the file.
    pub line: usize,
    /// 1-based column of the match start, counted in Unicode scalar values.
    pub column: usize,
    /// Complete text of the matching line, without its trailing newline.
    pub text: String,
}

/// Ranks `names` against `pattern`, best first.
///
/// Every name whose [`fuzzy_score`] is `Some` is returned as
/// `(index, score)`. Results are ordered by descending score, with equal
/// scores broken by ascending index so the output is deterministic and callers
/// can use the index to map back to the original slice.
///
/// # Examples
///
/// ```
/// use sovera_search::fuzzy_filter;
///
/// let names = vec!["a-l-p-h-a".to_owned(), "alpha".to_owned(), "nope".to_owned()];
/// assert_eq!(fuzzy_filter(&names, "alpha"), vec![(1, 45), (0, 5)]);
/// ```
pub fn fuzzy_filter(names: &[String], pattern: &str) -> Vec<(usize, u32)> {
    let mut matches: Vec<(usize, u32)> = names
        .iter()
        .enumerate()
        .filter_map(|(index, name)| fuzzy_score(name, pattern).map(|score| (index, score)))
        .collect();
    matches.sort_by(|left, right| right.1.cmp(&left.1).then_with(|| left.0.cmp(&right.0)));
    matches
}

/// Recursively searches entry names under `root`.
///
/// `max_depth` counts generations of children: `0` examines only the direct
/// children of `root`, `1` also examines their children, and so on. Traversal
/// is depth-first in ascending name order, so results are deterministic
/// despite [`VfsBackend::read_dir`] leaving ordering unspecified.
///
/// When `glob` is `true`, `pattern` is a shell-style name glob: `*` matches any
/// run of characters and `?` matches exactly one. All other characters,
/// including regex metacharacters such as `.`, are matched literally. The
/// match is anchored to the whole name and is case-sensitive. When `glob` is
/// `false`, [`fuzzy_score`] decides membership and supplies the score; glob
/// matches have score `0`.
///
/// Nothing is skipped on the basis of being hidden — callers apply their own
/// hidden-file policy using the `hidden` flag on `Entry`. The sole exception is
/// a `.git` directory, which is never reported or descended into. Symlinks are
/// not followed, so walks cannot loop.
pub async fn find_names(
    backend: &dyn VfsBackend,
    root: &VfsPath,
    pattern: &str,
    glob: bool,
    max_depth: usize,
) -> Result<Vec<NameMatch>, VfsError> {
    let globber = if glob {
        Some(glob_regex(pattern)?)
    } else {
        None
    };
    let entries = walk_entries(backend, root, max_depth).await?;

    let mut results = Vec::new();
    for (_, path, entry) in entries {
        let score = match &globber {
            Some(regex) => {
                if regex.is_match(&entry.name) {
                    0
                } else {
                    continue;
                }
            }
            None => match fuzzy_score(&entry.name, pattern) {
                Some(score) => score,
                None => continue,
            },
        };
        results.push(NameMatch {
            path,
            name: entry.name,
            score,
        });
    }
    Ok(results)
}

/// Searches the contents of regular files under `root` with a regex.
///
/// `pattern` is compiled with [`regex::Regex`]; an invalid expression is
/// reported as [`VfsError::InvalidPath`]. `max_depth` has the same meaning as
/// in [`find_names`]. Files larger than `max_file_bytes` are skipped using the
/// size reported by [`VfsBackend::read_dir`] and are also bounded during
/// reading, so a backend that lies about its size cannot exhaust memory.
/// Files containing a NUL byte in their first 512 bytes are treated as binary
/// and skipped.
///
/// Each match yields one [`ContentMatch`] carrying the whole line, its 1-based
/// line number and the 1-based column of the match start. Multiple matches on
/// one line produce multiple entries.
pub async fn grep_content(
    backend: &dyn VfsBackend,
    root: &VfsPath,
    pattern: &str,
    max_depth: usize,
    max_file_bytes: u64,
) -> Result<Vec<ContentMatch>, VfsError> {
    let regex = Regex::new(pattern).map_err(|error| {
        VfsError::InvalidPath(format!("invalid search pattern '{pattern}': {error}"))
    })?;
    let entries = walk_entries(backend, root, max_depth).await?;

    let mut results = Vec::new();
    for (_, path, entry) in entries {
        if entry.kind != EntryKind::File || entry.size > max_file_bytes {
            continue;
        }
        results.extend(grep_file(backend, &path, &regex, max_file_bytes).await?);
    }
    Ok(results)
}

/// Translates a `*`/`?` glob into an anchored, strictly escaped regex.
///
/// Chunks of literal characters are escaped in one call to `regex::escape`,
/// which keeps the common case cheap and handles UTF-8 names correctly. The
/// `(?s)` flag lets `?` match a newline in a filename and `\z` rejects a
/// trailing newline that `$` would otherwise accept.
fn glob_regex(pattern: &str) -> Result<Regex, VfsError> {
    let mut source = String::with_capacity(pattern.len() + 8);
    source.push_str("(?s)^");

    let mut literal_start = 0usize;
    for (index, character) in pattern.char_indices() {
        if character != '*' && character != '?' {
            continue;
        }
        if literal_start < index {
            source.push_str(&regex::escape(&pattern[literal_start..index]));
        }
        if character == '*' {
            source.push_str(".*");
        } else {
            source.push('.');
        }
        literal_start = index + character.len_utf8();
    }
    if literal_start < pattern.len() {
        source.push_str(&regex::escape(&pattern[literal_start..]));
    }
    source.push_str("\\z");

    Regex::new(&source).map_err(|error| {
        VfsError::InvalidPath(format!("invalid glob pattern '{pattern}': {error}"))
    })
}

/// Walks the tree once, returning `(depth, path, entry)` for each visited
/// child. Shared by name and content search so both obey identical depth and
/// `.git` pruning rules.
async fn walk_entries(
    backend: &dyn VfsBackend,
    root: &VfsPath,
    max_depth: usize,
) -> Result<Vec<(usize, VfsPath, Entry)>, VfsError> {
    let mut visited = Vec::new();
    let mut stack = vec![(root.clone(), 0usize)];

    while let Some((directory, depth)) = stack.pop() {
        let mut entries = backend.read_dir(&directory).await?;
        entries.sort_by(|left, right| left.name.cmp(&right.name));

        let mut descendants = Vec::new();
        for entry in entries {
            if entry.kind == EntryKind::Dir && entry.name == ".git" {
                continue;
            }
            let child = VfsPath::local(Path::new(directory.as_str()).join(&entry.name));
            if entry.kind == EntryKind::Dir && depth < max_depth {
                descendants.push(child.clone());
            }
            visited.push((depth, child, entry));
        }
        // Push in reverse so the LIFO stack pops directories in name order.
        for child in descendants.into_iter().rev() {
            stack.push((child, depth + 1));
        }
    }
    Ok(visited)
}

/// Reads one file through the async backend and finds all regex matches.
async fn grep_file(
    backend: &dyn VfsBackend,
    path: &VfsPath,
    regex: &Regex,
    max_file_bytes: u64,
) -> Result<Vec<ContentMatch>, VfsError> {
    let reader = backend.open_read(path).await?;
    let reader = BufReader::new(reader);

    // Reading at most max+1 bytes both detects an understated size and caps
    // memory even when a single line is enormous.
    let mut bytes = Vec::new();
    reader
        .take(max_file_bytes.saturating_add(1))
        .read_to_end(&mut bytes)
        .await
        .map_err(|error| VfsError::Io(format!("{path}: {error}")))?;
    if bytes.len() as u64 > max_file_bytes {
        return Ok(Vec::new());
    }
    if bytes.is_empty() {
        return Ok(Vec::new());
    }

    let probe_end = bytes.len().min(BINARY_PROBE_BYTES);
    if bytes[..probe_end].contains(&0) {
        return Ok(Vec::new());
    }

    let mut lines: Vec<&[u8]> = bytes.split(|byte| *byte == b'\n').collect();
    if bytes.last() == Some(&b'\n') {
        lines.pop();
    }

    let mut results = Vec::new();
    for (index, raw_line) in lines.into_iter().enumerate() {
        let decoded = String::from_utf8_lossy(raw_line);
        let text = decoded.trim_end_matches('\r');
        for found in regex.find_iter(text) {
            let column = text[..found.start()].chars().count() + 1;
            results.push(ContentMatch {
                path: path.clone(),
                line: index + 1,
                column,
                text: text.to_owned(),
            });
        }
    }
    Ok(results)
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

#[cfg(test)]
mod search_tests {
    use std::time::Instant;

    use sovera_vfs::{LocalBackend, VfsPath};

    use super::{ContentMatch, find_names, fuzzy_filter, grep_content};

    #[test]
    fn fuzzy_filter_sorts_by_score_then_index() {
        let names = vec![
            "axbxcx".to_owned(), // score 3: scattered
            "abc".to_owned(),    // score 23: contiguous
            "zabcz".to_owned(),  // score 23: contiguous, ties by index
            "zzz".to_owned(),    // not a subsequence
        ];

        let expected = vec![(1, 23), (2, 23), (0, 3)];
        assert_eq!(fuzzy_filter(&names, "abc"), expected);
        assert_eq!(fuzzy_filter(&names, "abc"), expected, "stable across runs");
    }

    #[test]
    fn fuzzy_filter_handles_one_hundred_thousand_names_quickly() {
        let names: Vec<String> = (0..100_000)
            .map(|index| format!("file-{index:06}.txt"))
            .collect();

        let started = Instant::now();
        let matches = fuzzy_filter(&names, "file");
        let elapsed = started.elapsed();

        assert_eq!(matches.len(), 100_000);
        // The bound is deliberately generous: shared CI runners vary and
        // debug builds are far slower than release builds. This is a guard
        // against an accidental O(n^2) scan of the whole slice per candidate,
        // not a microbenchmark of the scorer.
        assert!(
            elapsed.as_millis() < 500,
            "100k names took {elapsed:?}; expected well under 500 ms"
        );
    }

    #[tokio::test]
    async fn find_names_glob_walks_tree_and_prunes_git() {
        let directory = tempfile::tempdir().expect("temp directory");
        std::fs::write(directory.path().join("alpha.txt"), b"x").expect("write alpha");
        std::fs::write(directory.path().join("beta.rs"), b"x").expect("write beta");
        std::fs::create_dir(directory.path().join("nested")).expect("create nested");
        std::fs::write(directory.path().join("nested").join("gamma.rs"), b"x")
            .expect("write gamma");
        std::fs::create_dir(directory.path().join(".git")).expect("create .git");
        std::fs::write(directory.path().join(".git").join("config.rs"), b"x")
            .expect("write config");

        let backend = LocalBackend::new();
        let root = VfsPath::local(directory.path());
        let matches = find_names(&backend, &root, "*.rs", true, 3)
            .await
            .expect("glob search");

        let names: Vec<&str> = matches.iter().map(|m| m.name.as_str()).collect();
        assert_eq!(names, vec!["beta.rs", "gamma.rs"]);
        assert!(matches.iter().all(|m| m.score == 0));
        assert!(matches.iter().all(|m| !m.path.as_str().contains(".git")));
    }

    #[tokio::test]
    async fn find_names_glob_anchors_and_escapes_metacharacters() {
        let directory = tempfile::tempdir().expect("temp directory");
        std::fs::write(directory.path().join("a1c.txt"), b"x").expect("write match");
        std::fs::write(directory.path().join("aXcXtxt"), b"x").expect("write non-match");
        std::fs::write(directory.path().join("xa1c.txt"), b"x").expect("write prefixed");

        let backend = LocalBackend::new();
        let root = VfsPath::local(directory.path());
        let matches = find_names(&backend, &root, "a?c.txt", true, 0)
            .await
            .expect("glob search");

        let names: Vec<&str> = matches.iter().map(|m| m.name.as_str()).collect();
        assert_eq!(names, vec!["a1c.txt"]);
    }

    #[tokio::test]
    async fn find_names_fuzzy_scores_matching_entries() {
        let directory = tempfile::tempdir().expect("temp directory");
        std::fs::write(directory.path().join("alpha.txt"), b"x").expect("write alpha");
        std::fs::create_dir(directory.path().join("nested")).expect("create nested");
        std::fs::write(directory.path().join("nested").join("gamma.rs"), b"x")
            .expect("write gamma");

        let backend = LocalBackend::new();
        let root = VfsPath::local(directory.path());
        let matches = find_names(&backend, &root, "gmma", false, 3)
            .await
            .expect("fuzzy search");

        assert_eq!(matches.len(), 1);
        assert_eq!(matches[0].name, "gamma.rs");
        assert!(matches[0].score > 0);
        assert_eq!(
            matches[0].path,
            VfsPath::local(directory.path().join("nested").join("gamma.rs"))
        );
    }

    #[tokio::test]
    async fn grep_content_reports_line_and_column_and_skips_bad_files() {
        let directory = tempfile::tempdir().expect("temp directory");
        let text = "hello world\nsecond target line\ntarget at start\ntarget target\n";
        std::fs::write(directory.path().join("plain.txt"), text).expect("write plain");
        std::fs::write(directory.path().join("binary.bin"), b"target\0target\n")
            .expect("write binary");
        std::fs::write(directory.path().join("huge.txt"), b"target\n".repeat(50))
            .expect("write oversized");

        let backend = LocalBackend::new();
        let root = VfsPath::local(directory.path());
        let matches = grep_content(&backend, &root, "target", 2, 64)
            .await
            .expect("content search");

        let positions: Vec<(usize, usize)> = matches.iter().map(|m| (m.line, m.column)).collect();
        assert_eq!(positions, vec![(2, 8), (3, 1), (4, 1), (4, 8)]);
        assert!(matches.iter().all(|m| m.text.contains("target")));
        assert!(
            matches
                .iter()
                .all(|m| m.path.as_str().ends_with("plain.txt"))
        );
    }

    #[tokio::test]
    async fn deep_tree_respects_max_depth() {
        let directory = tempfile::tempdir().expect("temp directory");
        let leaf_directory = directory.path().join("a").join("b").join("c");
        std::fs::create_dir_all(&leaf_directory).expect("create deep tree");
        std::fs::write(leaf_directory.join("leaf.txt"), b"needle\n").expect("write leaf");

        let backend = LocalBackend::new();
        let root = VfsPath::local(directory.path());

        let shallow = find_names(&backend, &root, "*", true, 2)
            .await
            .expect("shallow name search");
        let shallow_names: Vec<&str> = shallow.iter().map(|m| m.name.as_str()).collect();
        assert_eq!(shallow_names, vec!["a", "b", "c"]);

        let deep = find_names(&backend, &root, "*", true, 3)
            .await
            .expect("deep name search");
        assert!(deep.iter().any(|m| m.name == "leaf.txt"));

        let shallow_grep = grep_content(&backend, &root, "needle", 2, 1024)
            .await
            .expect("shallow grep");
        assert!(shallow_grep.is_empty());

        let deep_grep = grep_content(&backend, &root, "needle", 3, 1024)
            .await
            .expect("deep grep");
        assert_eq!(deep_grep.len(), 1);
        assert_eq!(
            deep_grep[0],
            ContentMatch {
                path: VfsPath::local(leaf_directory.join("leaf.txt")),
                line: 1,
                column: 1,
                text: "needle".to_owned(),
            }
        );
    }
}
