// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

//! P-S1 published budget + correctness gate: content search over a
//! temporary corpus.
//!
//! Ceiling philosophy (ADR-0018 D4): timings are *published*
//! (`BUDGET name=P-S1 ...` lines) and never gated against the spec target
//! (>= 80% of `rg` throughput on the 10 GB reference corpus). Result-set
//! equality **is** gated: the `sovera-search` matches must equal an
//! independent naive scan implemented in this test and, when `rg` is
//! installed on PATH, the (file, line) set reported by `rg`. When `rg` is
//! absent the `rg` comparison is skipped with a note; the naive-scan gate
//! always runs.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use sovera_search::grep_content;
use sovera_vfs::{LocalBackend, VfsPath};

const NEEDLE: &str = "sovera-budget-needle";
const FILE_COUNT: usize = 120;
const LINES_PER_FILE: usize = 60;

type Triple = (String, usize, usize);

fn normalise(path: &str) -> String {
    path.replace('\\', "/")
}

fn rel_of(path: &str, root: &str) -> String {
    let path = normalise(path);
    let root = normalise(root);
    path.strip_prefix(&root)
        .unwrap_or(&path)
        .trim_start_matches('/')
        .to_owned()
}

/// Independent naive scan: every match of `NEEDLE` as `(rel, line, column)`.
/// Mirrors `grep_content` semantics for this corpus (text files only, all
/// below the size cap, no binary files).
fn naive_scan(root: &Path) -> BTreeSet<Triple> {
    let mut out = BTreeSet::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let mut entries: Vec<PathBuf> = std::fs::read_dir(&dir)
            .expect("read corpus dir")
            .map(|entry| entry.expect("corpus entry").path())
            .collect();
        entries.sort();
        for path in entries {
            if path.is_dir() {
                stack.push(path);
                continue;
            }
            let bytes = std::fs::read(&path).expect("read corpus file");
            if bytes[..bytes.len().min(512)].contains(&0) {
                continue;
            }
            let text = String::from_utf8_lossy(&bytes);
            let rel = normalise(
                &path
                    .strip_prefix(root)
                    .expect("corpus rel")
                    .to_string_lossy(),
            );
            for (index, line) in text.lines().enumerate() {
                for (byte_idx, _) in line.match_indices(NEEDLE) {
                    let column = line[..byte_idx].chars().count() + 1;
                    out.insert((rel.clone(), index + 1, column));
                }
            }
        }
    }
    out
}

/// Parses one `rg --line-number --column` line into `(rel, line)`.
fn parse_rg_line(line: &str, root: &str) -> Option<(String, usize)> {
    let bytes = line.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b':' {
            // Try ":<digits>:<digits>:" starting here.
            let rest = &line[i + 1..];
            let mut fields = rest.splitn(4, ':');
            let (line_no, col, tail) = (fields.next(), fields.next(), fields.next());
            if let (Some(line_no), Some(col), Some(_)) = (line_no, col, tail) {
                if let (Ok(line_no), Ok(_col)) = (line_no.parse::<usize>(), col.parse::<usize>()) {
                    let path = &line[..i];
                    return Some((rel_of(path, root), line_no));
                }
            }
        }
        i += 1;
    }
    None
}

#[tokio::test]
async fn p_s1_content_search_matches_naive_scan_and_rg() {
    let dir = tempfile::tempdir().expect("temp corpus dir");
    let nested = dir.path().join("nested");
    std::fs::create_dir(&nested).expect("create nested corpus dir");

    let mut expected = 0usize;
    for file in 0..FILE_COUNT {
        let mut content = String::new();
        for line in 0..LINES_PER_FILE {
            if line % 13 == 3 {
                content.push_str(&format!("prefix {NEEDLE} suffix {line}\n"));
                expected += 1;
            } else {
                content.push_str(&format!("filler line {line} without the mark\n"));
            }
        }
        let parent = if file % 3 == 0 { &nested } else { dir.path() };
        std::fs::write(parent.join(format!("file-{file:03}.txt")), content)
            .expect("write corpus file");
    }

    let root_str = dir.path().to_string_lossy().into_owned();
    let backend = LocalBackend::new();
    let root = VfsPath::local(dir.path());

    let started = Instant::now();
    let matches = grep_content(&backend, &root, NEEDLE, 2, 1 << 20)
        .await
        .expect("content search");
    let sovera_elapsed = started.elapsed();
    eprintln!(
        "BUDGET name=P-S1 value={} unit=ms",
        sovera_elapsed.as_millis()
    );

    let sovera_set: BTreeSet<Triple> = matches
        .iter()
        .map(|m| (rel_of(m.path.as_str(), &root_str), m.line, m.column))
        .collect();
    assert_eq!(
        matches.len(),
        expected,
        "search must find every seeded match exactly once"
    );

    // Correctness gate 1 (always): equality with the naive scan.
    let started = Instant::now();
    let naive_set = naive_scan(dir.path());
    eprintln!(
        "BUDGET name=P-S1-naive value={} unit=ms",
        started.elapsed().as_millis()
    );
    assert_eq!(
        sovera_set, naive_set,
        "sovera-search result set must equal the naive scan"
    );

    // Correctness gate 2 (when available): equality with `rg` by (file, line),
    // timed in the same pass so the published ratio uses one measurement.
    let rg_started = Instant::now();
    match Command::new("rg")
        .args([
            "--line-number",
            "--column",
            "--no-heading",
            "--with-filename",
            "--fixed-strings",
            "-e",
            NEEDLE,
            "--",
            &root_str,
        ])
        .output()
    {
        Err(error) => {
            eprintln!("budget_search: rg not available ({error}); skipping rg comparison");
        }
        Ok(output) => {
            let rg_elapsed = rg_started.elapsed();
            let rg_ms = rg_elapsed.as_millis();
            eprintln!("BUDGET name=P-S1-rg value={rg_ms} unit=ms");
            if rg_ms > 0 {
                eprintln!(
                    "BUDGET name=P-S1 value={:.3} unit=ratio_vs_rg",
                    sovera_elapsed.as_millis() as f64 / rg_ms as f64
                );
            }
            let code = output.status.code();
            if code == Some(0) || code == Some(1) {
                let rg_set: BTreeSet<(String, usize)> = String::from_utf8_lossy(&output.stdout)
                    .lines()
                    .filter_map(|line| parse_rg_line(line, &root_str))
                    .collect();
                let sovera_lines: BTreeSet<(String, usize)> = sovera_set
                    .iter()
                    .map(|(rel, line, _)| (rel.clone(), *line))
                    .collect();
                assert!(!rg_set.is_empty(), "rg reported no matches on the corpus");
                assert_eq!(
                    sovera_lines, rg_set,
                    "sovera-search (file, line) set must equal rg's"
                );
            } else {
                eprintln!(
                    "budget_search: rg exited with {code:?}; skipping rg comparison \
                     (stderr: {})",
                    String::from_utf8_lossy(&output.stderr).trim()
                );
            }
        }
    }

    assert!(
        sovera_elapsed < Duration::from_secs(5),
        "corpus search took {sovera_elapsed:?}; 5 s sanity ceiling exceeded \
         (published measurement only; spec target is on the 10 GB reference corpus)"
    );
}
