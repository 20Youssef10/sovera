// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

//! Lightweight preview descriptors for the SOVERA GUI inspector.
//!
//! This crate produces [`Preview`] values — small, renderer-agnostic payloads
//! a UI can turn into a pane. There is no webview and no retained decoder,
//! image buffer or file handle.
//!
//! # Contracts
//!
//! * `preview_for` and `preview_for_bytes` **never panic**; failures degrade to
//!   [`PreviewKind::Hex`] or [`PreviewKind::Unknown`].
//! * Text-like previews are bounded to 1 MiB of input and 1000 lines. Hex
//!   fallbacks show at most 4 KiB. Archives read up to 64 MiB from the start;
//!   larger ones degrade to an empty entry list rather than loading the file.
//! * Syntax highlighting emits semantic style names (`"keyword"`, `"string"`,
//!   `"comment"`) from syntect's default syntax set. Colours belong to the GUI,
//!   so descriptors work with any theme.
//! * PDF is a descriptor only: `pages` is always `0`. The `pdf` feature merely
//!   declares the optional `pdfium-render` dependency; no version of this
//!   crate links libpdfium, so a bogus page count is never invented.
//! * ZIP entries are listed only with the `archives` feature. Without it an
//!   [`PreviewKind::Archive`] still reports the kind with an empty entry list.
//! * An unknown extension falls back to hex, except when the head is valid
//!   UTF-8 with no control bytes, in which case it is shown as plain text.
//!
//! Both optional features are off by default so headless CI stays light.

#![forbid(unsafe_code)]

mod detect;
mod model;
mod render;

pub use detect::extension_of;
pub use model::{ColoredLine, Preview, PreviewError, PreviewKind};

use detect::{
    file_name_of, is_archive_ext, is_code_ext, is_image_ext, is_markdown_ext, is_pdf_ext,
    is_text_ext, looks_like_text, mime_for, sniff_mime,
};
use render::{
    MAX_ARCHIVE_BYTES, MAX_TEXT_BYTES, archive_entries, code_lines, folder_preview, hex_preview,
    image_from_bytes, markdown_lines, read_head, text_lines,
};

/// Builds a preview from a filesystem path.
///
/// Directories become [`PreviewKind::Folder`]. A missing or unreadable path
/// becomes [`PreviewKind::Unknown`] rather than an error. For regular files
/// only the head is read (see the module docs for the limits).
pub fn preview_for(path: &str) -> Preview {
    let label = file_name_of(path);
    let extension = extension_of(path);

    if std::fs::metadata(path)
        .map(|metadata| metadata.is_dir())
        .unwrap_or(false)
    {
        return folder_preview(path, label);
    }

    let limit = if is_archive_ext(&extension) {
        MAX_ARCHIVE_BYTES
    } else {
        MAX_TEXT_BYTES
    };
    let bytes = match read_head(path, limit) {
        Ok(bytes) => bytes,
        Err(_) => {
            return Preview {
                kind: PreviewKind::Unknown,
                label,
                mime: "application/octet-stream".to_string(),
            };
        }
    };
    build(&label, &extension, &bytes)
}

/// Builds a preview from a name and bytes in memory.
///
/// Intended for tests, virtual filesystems and callers that already hold the
/// data. `name` supplies both the displayed label and the extension hint;
/// content sniffing still takes precedence for signatures we recognise.
pub fn preview_for_bytes(name: &str, bytes: &[u8]) -> Preview {
    let label = file_name_of(name);
    let extension = extension_of(name);
    build(&label, &extension, bytes)
}

/// Shared dispatch used by both public entry points.
fn build(label: &str, extension: &str, bytes: &[u8]) -> Preview {
    let mime = mime_for(extension, bytes);
    let sniffed = sniff_mime(bytes);
    let view = if is_archive_ext(extension) {
        bytes
    } else {
        &bytes[..bytes.len().min(MAX_TEXT_BYTES)]
    };

    let kind = if is_pdf_ext(extension) || sniffed == Some("application/pdf") {
        PreviewKind::Pdf { pages: 0 }
    } else if is_image_ext(extension) || sniffed.is_some_and(|value| value.starts_with("image/")) {
        match image_from_bytes(view) {
            Some((width, height)) => PreviewKind::Image { width, height },
            None => PreviewKind::Hex(hex_preview(view)),
        }
    } else if is_archive_ext(extension) || sniffed == Some("application/zip") {
        PreviewKind::Archive {
            entries: archive_entries(bytes),
        }
    } else if is_markdown_ext(extension) {
        PreviewKind::Markdown {
            lines: markdown_lines(view),
        }
    } else if is_code_ext(extension) {
        PreviewKind::Code {
            lines: code_lines(view, extension),
        }
    } else if is_text_ext(extension) || looks_like_text(view) {
        PreviewKind::Text {
            lines: text_lines(view),
        }
    } else {
        PreviewKind::Hex(hex_preview(view))
    };

    Preview {
        kind,
        label: label.to_string(),
        mime,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // 1x1 RGBA PNG: signature + IHDR(1, 1, 8, 6) + IDAT + IEND.
    const TINY_PNG: &[u8] = &[
        0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44,
        0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1f,
        0x15, 0xc4, 0x89, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x44, 0x41, 0x54, 0x78, 0xda, 0x63, 0xfc,
        0xcf, 0xc0, 0xf0, 0x1f, 0x00, 0x05, 0x00, 0x01, 0xff, 0xab, 0xce, 0x36, 0x89, 0x00, 0x00,
        0x00, 0x00, 0x49, 0x45, 0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
    ];

    #[test]
    fn plain_text_lines() {
        let preview = preview_for_bytes("notes.txt", b"alpha\nbeta\n");
        let summary = preview.summary();
        assert_eq!(preview.label, "notes.txt");
        assert_eq!(preview.mime, "text/plain");
        match preview.kind {
            PreviewKind::Text { lines } => assert_eq!(lines, ["alpha", "beta"]),
            other => panic!("expected Text, got {other:?}"),
        }
        assert!(summary.contains("2 lines"));
    }

    #[test]
    fn code_spans() {
        let preview = preview_for_bytes(
            "snippet.rs",
            b"fn main() {}\n// note\nlet text = \"hello\";\n",
        );
        match preview.kind {
            PreviewKind::Code { lines } => {
                assert_eq!(lines.len(), 3);
                assert!(lines[0].spans.iter().any(|(_, style)| style.is_some()));
                assert!(lines.iter().any(|line| {
                    line.spans
                        .iter()
                        .any(|(_, style)| style.as_deref() == Some("comment"))
                }));
                assert!(lines.iter().any(|line| {
                    line.spans
                        .iter()
                        .any(|(_, style)| style.as_deref() == Some("string"))
                }));
                let rebuilt: Vec<String> = lines
                    .iter()
                    .map(|line| {
                        line.spans
                            .iter()
                            .map(|(text, _)| text.as_str())
                            .collect::<String>()
                    })
                    .collect();
                assert_eq!(
                    rebuilt,
                    ["fn main() {}", "// note", "let text = \"hello\";"]
                );
            }
            other => panic!("expected Code, got {other:?}"),
        }
    }

    #[test]
    fn markdown_prefixes() {
        let source = "# Title\n\n- one\n- two\n\n> quote\n";
        let preview = preview_for_bytes("readme.md", source.as_bytes());
        assert_eq!(preview.mime, "text/markdown");
        match preview.kind {
            PreviewKind::Markdown { lines } => {
                assert!(lines.iter().any(|line| line == "# Title"));
                assert!(lines.iter().any(|line| line == "- one"));
                assert!(lines.iter().any(|line| line == "- two"));
                assert!(lines.iter().any(|line| line == "> quote"));
            }
            other => panic!("expected Markdown, got {other:?}"),
        }
    }

    #[test]
    fn png_image_dimensions() {
        let preview = preview_for_bytes("pixel.png", TINY_PNG);
        let summary = preview.summary();
        assert_eq!(preview.mime, "image/png");
        match preview.kind {
            PreviewKind::Image { width, height } => assert_eq!((width, height), (1, 1)),
            other => panic!("expected Image, got {other:?}"),
        }
        assert!(summary.contains("1 × 1"));
    }

    #[test]
    fn hex_fallback_for_binary_bytes() {
        let bytes = [0x00, 0x01, 0xff, 0x89, 0x50, 0x4e, 0x47];
        let preview = preview_for_bytes("blob.bin", &bytes);
        let summary = preview.summary();
        match preview.kind {
            PreviewKind::Hex(text) => assert!(text.starts_with("00 01 ff 89 50 4e 47")),
            other => panic!("expected Hex, got {other:?}"),
        }
        assert!(summary.contains("7 bytes shown"));
    }

    #[test]
    fn missing_path_is_unknown() {
        let preview = preview_for("/sovera-preview/no-such-file-4b9f.bin");
        assert_eq!(preview.kind, PreviewKind::Unknown);
        assert_eq!(preview.summary(), "No preview available");
    }

    #[test]
    fn folder_descriptor() {
        let preview = preview_for(".");
        match preview.kind {
            PreviewKind::Folder { count, .. } => assert!(count > 0),
            other => panic!("expected Folder, got {other:?}"),
        }
        assert_eq!(preview.mime, "inode/directory");
    }

    #[test]
    fn archive_without_entries_is_still_an_archive() {
        let preview = preview_for_bytes("pack.zip", b"PK\x03\x04not really a zip");
        assert_eq!(preview.mime, "application/zip");
        match preview.kind {
            PreviewKind::Archive { entries } => assert!(entries.is_empty()),
            other => panic!("expected Archive, got {other:?}"),
        }
    }

    #[test]
    fn extension_detection() {
        assert_eq!(extension_of("/tmp/Photo.PNG"), "png");
        assert_eq!(extension_of("bundle.tar.gz"), "gz");
        assert_eq!(extension_of("src/main.rs"), "rs");
        assert_eq!(extension_of("LICENSE"), "");
    }
}
