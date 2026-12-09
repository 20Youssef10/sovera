// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

//! Example Rust WASM guest (tier `wasm`, `wasm32-wasip1`, std-only).
//!
//! Documented degradation (ADR-0017 D6): instead of pulling the `image`
//! crate into the guest (its `wasm32-wasip1` support is unverified and the
//! M5 invoke ABI has no guest-to-host filesystem callbacks), this guest
//! accepts a JSON payload `{from, to, data_base64}`, decodes the base64
//! with std-only code and sniffs the PNG/JPEG magic bytes. A production
//! converter would decode/re-encode here once host `fs.read`/`fs.write`
//! callbacks and a verified `image` build exist; until then `detected`
//! reports what the payload actually contains and `ok` stays false for
//! anything unrecognised.

use std::io::{Read, Write};

/// Transforms one JSON payload into a conversion-result JSON document.
pub fn transform(input: &str) -> String {
    let from = extract_string(input, "from").unwrap_or_default();
    let to = extract_string(input, "to").unwrap_or_default();
    let detected = extract_string(input, "data_base64")
        .and_then(|encoded| decode_base64(&encoded))
        .map(|bytes| sniff_format(&bytes))
        .unwrap_or("unknown");
    format!(
        "{{\"command\":\"image-converter\",\"from\":{},\"to\":{},\"detected\":\"{}\",\"ok\":{}}}",
        json_string(&from),
        json_string(&to),
        detected,
        detected != "unknown"
    )
}

/// Sniffs PNG/JPEG magic bytes; anything else is `unknown`.
pub fn sniff_format(bytes: &[u8]) -> &'static str {
    if bytes.starts_with(&[0x89, b'P', b'N', b'G']) {
        "png"
    } else if bytes.starts_with(&[0xff, 0xd8, 0xff]) {
        "jpeg"
    } else {
        "unknown"
    }
}

/// Extracts a string field from a flat JSON object without a JSON crate.
fn extract_string(input: &str, key: &str) -> Option<String> {
    let needle = format!("\"{key}\"");
    let after_key = &input[input.find(&needle)? + needle.len()..];
    let after_colon = &after_key[after_key.find(':')? + 1..];
    let rest = after_colon.trim_start();
    let body = rest.strip_prefix('"')?;
    let mut out = String::new();
    let mut chars = body.chars();
    while let Some(ch) = chars.next() {
        match ch {
            '"' => return Some(out),
            '\\' => match chars.next()? {
                '"' => out.push('"'),
                '\\' => out.push('\\'),
                '/' => out.push('/'),
                'n' => out.push('\n'),
                'r' => out.push('\r'),
                't' => out.push('\t'),
                other => out.push(other),
            },
            _ => out.push(ch),
        }
    }
    None
}

fn base64_value(ch: char) -> Option<u32> {
    match ch {
        'A'..='Z' => Some(ch as u32 - 'A' as u32),
        'a'..='z' => Some(ch as u32 - 'a' as u32 + 26),
        '0'..='9' => Some(ch as u32 - '0' as u32 + 52),
        '+' => Some(62),
        '/' => Some(63),
        _ => None,
    }
}

/// Minimal std-only base64 decoder (padding and whitespace tolerated).
pub fn decode_base64(encoded: &str) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let mut accumulator: u32 = 0;
    let mut bits: u32 = 0;
    for ch in encoded.chars() {
        if ch.is_whitespace() || ch == '=' {
            continue;
        }
        accumulator = (accumulator << 6) | base64_value(ch)?;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(((accumulator >> bits) & 0xff) as u8);
        }
    }
    Some(out)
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
    use super::{decode_base64, sniff_format, transform};

    #[test]
    fn sniffs_png_and_jpeg_magic() {
        assert_eq!(sniff_format(&[0x89, b'P', b'N', b'G', 0x0d]), "png");
        assert_eq!(sniff_format(&[0xff, 0xd8, 0xff, 0xe0]), "jpeg");
        assert_eq!(sniff_format(b"GIF89a"), "unknown");
        assert_eq!(sniff_format(&[]), "unknown");
    }

    #[test]
    fn decodes_base64_with_padding() {
        assert_eq!(
            decode_base64("iVBORw0KGgo=").expect("valid base64"),
            vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a]
        );
        assert_eq!(
            decode_base64("/9j/").expect("valid base64"),
            vec![0xff, 0xd8, 0xff]
        );
        assert_eq!(decode_base64("not*base64"), None);
    }

    #[test]
    fn transform_reports_detected_format() {
        let out = transform(
            "{\"from\":\"photo.png\",\"to\":\"photo.jpg\",\"data_base64\":\"iVBORw0KGgo=\"}",
        );
        assert!(out.contains("\"detected\":\"png\""), "{out}");
        assert!(out.contains("\"ok\":true"), "{out}");
        let bare = transform("{}");
        assert!(bare.contains("\"detected\":\"unknown\""), "{bare}");
        assert!(bare.contains("\"ok\":false"), "{bare}");
    }
}
