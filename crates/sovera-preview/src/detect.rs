// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

//! Extension tables and magic-byte sniffing used to choose a preview kind.
//!
//! Extensions decide first (they are cheap and unambiguous for the common
//! case); magic bytes are the fallback for files with no or a misleading
//! extension.

/// Lowercase extension without the leading dot; empty when absent.
pub fn extension_of(path: &str) -> String {
    std::path::Path::new(path)
        .extension()
        .and_then(|extension| extension.to_str())
        .unwrap_or("")
        .to_ascii_lowercase()
}

/// Last path component, or the whole string when it has none.
pub(crate) fn file_name_of(path: &str) -> String {
    std::path::Path::new(path)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(path)
        .to_string()
}

pub(crate) fn is_image_ext(extension: &str) -> bool {
    matches!(
        extension,
        "png"
            | "jpg"
            | "jpeg"
            | "gif"
            | "bmp"
            | "webp"
            | "tif"
            | "tiff"
            | "ico"
            | "avif"
            | "qoi"
            | "pnm"
            | "ppm"
            | "pgm"
            | "pbm"
    )
}

pub(crate) fn is_pdf_ext(extension: &str) -> bool {
    extension == "pdf"
}

pub(crate) fn is_markdown_ext(extension: &str) -> bool {
    matches!(extension, "md" | "markdown" | "mdown" | "mkd" | "mdx")
}

pub(crate) fn is_archive_ext(extension: &str) -> bool {
    matches!(
        extension,
        "zip" | "tar" | "gz" | "tgz" | "bz2" | "xz" | "zst" | "7z" | "rar"
    )
}

pub(crate) fn is_code_ext(extension: &str) -> bool {
    matches!(
        extension,
        "rs" | "py"
            | "pyw"
            | "js"
            | "mjs"
            | "cjs"
            | "ts"
            | "tsx"
            | "jsx"
            | "c"
            | "h"
            | "cpp"
            | "hpp"
            | "cc"
            | "cxx"
            | "go"
            | "java"
            | "kt"
            | "kts"
            | "rb"
            | "php"
            | "sh"
            | "bash"
            | "zsh"
            | "fish"
            | "ps1"
            | "toml"
            | "yaml"
            | "yml"
            | "json"
            | "xml"
            | "html"
            | "htm"
            | "css"
            | "scss"
            | "sql"
            | "swift"
            | "scala"
            | "cs"
            | "lua"
            | "pl"
            | "r"
            | "dart"
            | "ex"
            | "exs"
            | "hs"
            | "ml"
            | "vim"
            | "dockerfile"
    )
}

pub(crate) fn is_text_ext(extension: &str) -> bool {
    matches!(
        extension,
        "txt"
            | "text"
            | "log"
            | "csv"
            | "tsv"
            | "rst"
            | "ini"
            | "conf"
            | "cfg"
            | "env"
            | "lock"
            | "nfo"
    )
}

/// MIME type: extension table first, then content sniffing.
pub(crate) fn mime_for(extension: &str, bytes: &[u8]) -> String {
    mime_by_extension(extension)
        .or_else(|| sniff_mime(bytes))
        .unwrap_or("application/octet-stream")
        .to_string()
}

fn mime_by_extension(extension: &str) -> Option<&'static str> {
    if is_image_ext(extension) {
        return Some(match extension {
            "jpg" | "jpeg" => "image/jpeg",
            "gif" => "image/gif",
            "bmp" => "image/bmp",
            "webp" => "image/webp",
            "tif" | "tiff" => "image/tiff",
            "ico" => "image/x-icon",
            "avif" => "image/avif",
            _ => "image/png",
        });
    }
    if is_pdf_ext(extension) {
        return Some("application/pdf");
    }
    if is_markdown_ext(extension) {
        return Some("text/markdown");
    }
    if is_archive_ext(extension) {
        return Some(match extension {
            "zip" => "application/zip",
            "gz" | "tgz" => "application/gzip",
            "bz2" => "application/x-bzip2",
            "xz" => "application/x-xz",
            "7z" => "application/x-7z-compressed",
            "rar" => "application/vnd.rar",
            _ => "application/octet-stream",
        });
    }
    if is_code_ext(extension) || is_text_ext(extension) {
        return Some("text/plain");
    }
    None
}

/// Recognises the handful of signatures the inspector treats specially.
pub(crate) fn sniff_mime(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("image/png")
    } else if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some("image/jpeg")
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        Some("image/gif")
    } else if bytes.starts_with(b"BM") {
        Some("image/bmp")
    } else if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(&b"WEBP"[..]) {
        Some("image/webp")
    } else if bytes.starts_with(b"%PDF-") {
        Some("application/pdf")
    } else if bytes.starts_with(b"PK\x03\x04") || bytes.starts_with(b"PK\x05\x06") {
        Some("application/zip")
    } else {
        None
    }
}

/// Conservative textual-content heuristic for files with an unknown extension.
///
/// Control bytes other than tab, LF and CR mean "binary". Invalid UTF-8 is
/// also binary for this purpose (lossy conversion would hide real corruption).
pub(crate) fn looks_like_text(bytes: &[u8]) -> bool {
    if std::str::from_utf8(bytes).is_err() {
        return false;
    }
    !bytes
        .iter()
        .any(|byte| matches!(*byte, 0 | 1..=8 | 11 | 12 | 14..=31))
}
