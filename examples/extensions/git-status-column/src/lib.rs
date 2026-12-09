// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

//! Example Rust WASM guest (tier `wasm`, `wasm32-wasip1`, std-only).
//!
//! The companion feeds one JSON payload on stdin and reads one JSON result
//! from stdout (ADR-0017 D2 guest ABI). This guest echoes the payload back
//! as the result of a `git-status` palette command; a real column would map
//! `path`/`entries` fields onto status glyphs here. No host callbacks are
//! assumed: M5 invocation is one-shot, payload in, result out.

use std::io::{Read, Write};

/// Transforms one JSON payload into the palette-command result JSON.
pub fn transform(input: &str) -> String {
    let trimmed = input.trim();
    if trimmed.starts_with('{') && trimmed.ends_with('}') {
        format!("{{\"command\":\"git-status\",\"echo\":{trimmed}}}")
    } else if trimmed.is_empty() {
        "{\"command\":\"git-status\",\"echo\":{}}".to_owned()
    } else {
        format!(
            "{{\"command\":\"git-status\",\"echo\":{}}}",
            json_string(trimmed)
        )
    }
}

fn json_string(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for ch in value.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            _ => out.push(ch),
        }
    }
    out.push('"');
    out
}

/// Guest entry point invoked by the companion's WASI runtime.
#[no_mangle]
pub extern "C" fn run() {
    let mut input = String::new();
    let _ = std::io::stdin().read_to_string(&mut input);
    let output = transform(&input);
    let mut stdout = std::io::stdout().lock();
    let _ = stdout.write_all(output.as_bytes());
    let _ = stdout.flush();
}

#[cfg(test)]
mod tests {
    use super::transform;

    #[test]
    fn echoes_object_payloads() {
        assert_eq!(
            transform("{\"path\":\"/repo\"}"),
            "{\"command\":\"git-status\",\"echo\":{\"path\":\"/repo\"}}"
        );
    }

    #[test]
    fn empty_payload_echoes_empty_object() {
        assert_eq!(
            transform("  \n"),
            "{\"command\":\"git-status\",\"echo\":{}}"
        );
    }

    #[test]
    fn non_object_payload_is_quoted() {
        assert_eq!(
            transform("hello \"git\""),
            "{\"command\":\"git-status\",\"echo\":\"hello \\\"git\\\"\"}"
        );
    }
}
