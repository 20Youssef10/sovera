// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

//! P-P1 published budget: `preview_for_bytes` over text/code/markdown
//! fixtures.
//!
//! Ceiling philosophy (ADR-0018 D4): elapsed times are *published*
//! (`BUDGET name=P-P1 ...` lines), not gated against the spec target
//! (< 150 ms first paint on reference hardware including GUI rendering —
//! this measures descriptor construction only). The sole ceiling is a
//! generous 5 s sanity bound per fixture.

use std::time::{Duration, Instant};

use sovera_preview::{PreviewKind, preview_for_bytes};

fn fixture_lines(kind: &str, lines: usize) -> Vec<u8> {
    let mut text = String::new();
    for index in 0..lines {
        match kind {
            "code" => text.push_str(&format!("let value_{index} = {index}; // note {index}\n")),
            "markdown" => text.push_str(&format!("# Heading {index}\n\n- item {index}\n")),
            _ => text.push_str(&format!("plain text line {index} with some words\n")),
        }
    }
    text.into_bytes()
}

#[test]
fn p_p1_preview_for_bytes_text_code_markdown_publish_timings() {
    let cases: [(&str, &str); 3] = [
        ("notes.txt", "text"),
        ("snippet.rs", "code"),
        ("readme.md", "markdown"),
    ];

    let mut total = Duration::ZERO;
    for (name, kind) in cases {
        let bytes = fixture_lines(kind, 2_000);
        let started = Instant::now();
        let preview = preview_for_bytes(name, &bytes);
        let elapsed = started.elapsed();
        total += elapsed;

        eprintln!("budget_preview: {kind} fixture is {} bytes", bytes.len());
        eprintln!(
            "BUDGET name=P-P1-{kind} value={} unit=ms",
            elapsed.as_millis()
        );

        let kind_matches = match kind {
            "code" => matches!(preview.kind, PreviewKind::Code { .. }),
            "markdown" => matches!(preview.kind, PreviewKind::Markdown { .. }),
            _ => matches!(preview.kind, PreviewKind::Text { .. }),
        };
        assert!(
            kind_matches,
            "{name} should preview as {kind}, got {:?}",
            preview.kind
        );
        assert!(
            elapsed < Duration::from_secs(5),
            "{kind} preview took {elapsed:?}; 5 s sanity ceiling exceeded \
             (published measurement only, spec target includes GUI first paint \
             on reference hardware)"
        );
    }

    eprintln!("BUDGET name=P-P1 value={} unit=ms", total.as_millis());
    assert!(
        total < Duration::from_secs(5),
        "all fixtures took {total:?} in total; 5 s sanity ceiling exceeded"
    );
}
