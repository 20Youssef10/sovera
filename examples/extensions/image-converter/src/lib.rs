// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

//! Example Rust WASM guest (tier `wasm`, `wasm32-wasip1`).
//!
//! Real png<->jpeg conversion with the `image` crate (png/jpeg features
//! only). Payload JSON: `{format_in?, format_out, data_base64}` — the input
//! format is guessed from magic bytes by `ImageReader`, `format_out` picks
//! the encoder (`png`, `jpeg`/`jpg`). Result JSON on success:
//! `{format_out, data_base64}`; on failure `{format_out, ok:false, error}`.
//! Base64 is hand-rolled std-only (no extra dependency); the pure transform
//! helpers are unit-tested on the host.
//!
//! Fallback trigger (ADR-0017 D6): if the `image` crate fails to build for
//! `wasm32-wasip1` in CI, revert to the previous magic-sniff-only guest —
//! `git-status-column` still covers Rust-WASM in the companion job meanwhile.

use std::io::{Cursor, Read, Write};

use image::{DynamicImage, ImageFormat, ImageReader};

/// Transforms one JSON payload into a conversion-result JSON document.
pub fn transform(input: &str) -> String {
    let format_out_name = extract_string(input, "format_out").unwrap_or_else(|| "png".to_owned());
    let Some(format_out) = parse_format(&format_out_name) else {
        return error_json(
            &format_out_name,
            "unsupported format_out (expected png or jpeg)",
        );
    };
    let label = format_label(format_out);
    let Some(encoded) = extract_string(input, "data_base64") else {
        return error_json(label, "payload is missing data_base64");
    };
    let Some(bytes) = decode_base64(&encoded) else {
        return error_json(label, "data_base64 is not valid base64");
    };
    let decoded = match decode_image(&bytes) {
        Ok(image) => image,
        Err(error) => return error_json(label, &error),
    };
    match encode_image(&decoded, format_out) {
        Ok(out_bytes) => format!(
            "{{\"format_out\":{},\"data_base64\":{}}}",
            json_string(label),
            json_string(&encode_base64(&out_bytes))
        ),
        Err(error) => error_json(label, &error),
    }
}

fn error_json(format_out: &str, message: &str) -> String {
    format!(
        "{{\"format_out\":{},\"ok\":false,\"error\":{}}}",
        json_string(format_out),
        json_string(message)
    )
}

/// Parses a `png`/`jpeg`/`jpg` format name (case-insensitive).
pub fn parse_format(name: &str) -> Option<ImageFormat> {
    match name.trim().to_ascii_lowercase().as_str() {
        "png" => Some(ImageFormat::Png),
        "jpeg" | "jpg" => Some(ImageFormat::Jpeg),
        _ => None,
    }
}

/// Canonical output label for a supported format.
pub fn format_label(format: ImageFormat) -> &'static str {
    match format {
        ImageFormat::Png => "png",
        ImageFormat::Jpeg => "jpeg",
        _ => "unknown",
    }
}

/// Decodes image bytes, guessing the format from magic bytes.
pub fn decode_image(bytes: &[u8]) -> Result<DynamicImage, String> {
    let mut reader = ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|error| format!("cannot guess image format: {error}"))?;
    reader
        .decode()
        .map_err(|error| format!("cannot decode image: {error}"))
}

/// Encodes an image as `format`, returning the encoded bytes.
pub fn encode_image(image: &DynamicImage, format: ImageFormat) -> Result<Vec<u8>, String> {
    let mut cursor = Cursor::new(Vec::new());
    image
        .write_to(&mut cursor, format)
        .map_err(|error| format!("cannot encode image: {error}"))?;
    Ok(cursor.into_inner())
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

const BASE64_ALPHABET: &[u8; 64] =
    b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// Minimal std-only base64 encoder (with padding).
pub fn encode_base64(data: &[u8]) -> String {
    let mut out = String::with_capacity(data.len() / 3 * 4 + 4);
    for chunk in data.chunks(3) {
        let first = u32::from(chunk[0]);
        let second = u32::from(*chunk.get(1).unwrap_or(&0));
        let third = u32::from(*chunk.get(2).unwrap_or(&0));
        let triple = (first << 16) | (second << 8) | third;
        out.push(BASE64_ALPHABET[(triple >> 18) as usize & 63] as char);
        out.push(BASE64_ALPHABET[(triple >> 12) as usize & 63] as char);
        if chunk.len() > 1 {
            out.push(BASE64_ALPHABET[(triple >> 6) as usize & 63] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(BASE64_ALPHABET[triple as usize & 63] as char);
        } else {
            out.push('=');
        }
    }
    out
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
    use std::io::Cursor;

    use image::{DynamicImage, ImageBuffer, ImageFormat, Rgb};

    use super::{decode_base64, encode_base64, sniff_format, transform};

    fn sample_png() -> Vec<u8> {
        let image = DynamicImage::ImageRgb8(ImageBuffer::from_pixel(2, 2, Rgb([200, 30, 60])));
        let mut bytes = Cursor::new(Vec::new());
        image
            .write_to(&mut bytes, ImageFormat::Png)
            .expect("encode sample png");
        bytes.into_inner()
    }

    #[test]
    fn base64_round_trips() {
        for data in [&b""[..], b"f", b"fo", b"foo", b"foob", b"fooba", b"foobar"] {
            assert_eq!(
                decode_base64(&encode_base64(data)).expect("decode own encoding"),
                data
            );
        }
        assert_eq!(
            decode_base64("iVBORw0KGgo=").expect("valid base64"),
            vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a]
        );
        assert_eq!(decode_base64("not*base64"), None);
    }

    #[test]
    fn converts_png_to_jpeg_and_back() {
        let png = sample_png();
        let payload = format!(
            "{{\"format_in\":\"png\",\"format_out\":\"jpeg\",\"data_base64\":\"{}\"}}",
            encode_base64(&png)
        );
        let out = transform(&payload);
        assert!(out.contains("\"format_out\":\"jpeg\""), "{out}");
        let jpeg =
            decode_base64(&super::extract_string(&out, "data_base64").expect("jpeg data_base64"))
                .expect("decode jpeg result");
        assert_eq!(sniff_format(&jpeg), "jpeg");

        let back = format!(
            "{{\"format_in\":\"jpeg\",\"format_out\":\"png\",\"data_base64\":\"{}\"}}",
            encode_base64(&jpeg)
        );
        let out = transform(&back);
        assert!(out.contains("\"format_out\":\"png\""), "{out}");
        let png_again =
            decode_base64(&super::extract_string(&out, "data_base64").expect("png data_base64"))
                .expect("decode png result");
        assert_eq!(sniff_format(&png_again), "png");
    }

    #[test]
    fn rejects_unknown_format_and_garbage_payloads() {
        let bad_format = transform("{\"format_out\":\"gif\",\"data_base64\":\"iVBORw0KGgo=\"}");
        assert!(bad_format.contains("\"ok\":false"), "{bad_format}");
        let garbage = transform("{\"format_out\":\"png\",\"data_base64\":\"AAAA\"}");
        assert!(garbage.contains("\"ok\":false"), "{garbage}");
        let missing = transform("{}");
        assert!(missing.contains("\"ok\":false"), "{missing}");
    }
}
