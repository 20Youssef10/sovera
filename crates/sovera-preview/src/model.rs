// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

//! Renderer-agnostic descriptor types returned by this crate.
//!
//! Nothing here holds a widget, a pixel buffer or a webview handle. The GUI
//! inspector maps these values onto its own widgets, and the status bar uses
//! [`Preview::summary`].

use crate::detect::extension_of;

/// One file's worth of preview data, ready to be handed to a UI layer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Preview {
    /// Semantic payload; see [`PreviewKind`].
    pub kind: PreviewKind,
    /// File name displayed in the tab header.
    pub label: String,
    /// Detected (magic bytes) or extension-derived MIME type.
    pub mime: String,
}

/// The supported preview payloads.
///
/// Text-bearing variants are deliberately bounded: at most 1000 lines and
/// 1 MiB of input bytes are inspected, so an inspector pane never blocks on a
/// huge file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PreviewKind {
    /// Image dimensions only — no pixel buffer is retained.
    Image {
        /// Intrinsic width in pixels.
        width: u32,
        /// Intrinsic height in pixels.
        height: u32,
    },
    /// Plain UTF-8 (lossy) text lines.
    Text {
        /// Capped line list.
        lines: Vec<String>,
    },
    /// Syntax-highlighted lines with semantic style names.
    Code {
        /// Capped line list.
        lines: Vec<ColoredLine>,
    },
    /// Markdown reduced to plain text with light structural prefixes.
    Markdown {
        /// Capped line list.
        lines: Vec<String>,
    },
    /// PDF descriptor. See the crate docs for why `pages` is always 0 today.
    Pdf {
        /// Page count; 0 means "not counted" rather than "empty document".
        pages: u32,
    },
    /// Archive member listing.
    Archive {
        /// Entry names; empty when the `archives` feature is off.
        entries: Vec<String>,
    },
    /// Directory summary computed with `std::fs`.
    Folder {
        /// Number of direct children that could be read.
        count: usize,
        /// Sum of direct children's metadata lengths, in bytes.
        size: u64,
    },
    /// First 4 KiB as spaced lowercase hex bytes.
    Hex(String),
    /// Nothing could be previewed (missing file, unreadable path, …).
    Unknown,
}

/// A highlighted line: `(text, optional semantic style name)`.
///
/// The style name is one of `"keyword"`, `"string"` or `"comment"` when
/// syntect can assign one; `None` means unstyled text. The GUI owns the actual
/// colours, so descriptors stay theme-agnostic.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ColoredLine {
    /// Contiguous text runs and their optional style names.
    pub spans: Vec<(String, Option<String>)>,
}

/// Reasons a low-level reader can fail.
///
/// The public entry points convert failures into a fallback [`Preview`]
/// instead of returning a `Result`, but keeping this type public preserves
/// the diagnostic reason for internal helpers and future fallible APIs.
#[derive(Debug, thiserror::Error)]
pub enum PreviewError {
    /// A filesystem operation failed.
    #[error("I/O error: {0}")]
    Io(String),
    /// A decoder rejected the input.
    #[error("decode error: {0}")]
    Decode(String),
}

impl Preview {
    /// A single-line, human-readable summary for the status bar.
    pub fn summary(&self) -> String {
        match &self.kind {
            PreviewKind::Image { width, height } => {
                format!("Image {width} × {height} · {}", self.mime)
            }
            PreviewKind::Text { lines } => format!("Text · {} lines", lines.len()),
            PreviewKind::Code { lines } => {
                let extension = extension_of(&self.label);
                if extension.is_empty() {
                    format!("Code · {} lines", lines.len())
                } else {
                    format!("Code ({extension}) · {} lines", lines.len())
                }
            }
            PreviewKind::Markdown { lines } => format!("Markdown · {} lines", lines.len()),
            PreviewKind::Pdf { pages } => {
                if *pages == 0 {
                    "PDF · page count unavailable".to_string()
                } else {
                    format!("PDF · {pages} pages")
                }
            }
            PreviewKind::Archive { entries } => {
                if entries.is_empty() {
                    "Archive · no entries listed".to_string()
                } else {
                    format!("Archive · {} entries", entries.len())
                }
            }
            PreviewKind::Folder { count, size } => {
                format!("Folder · {count} items · {}", human_size(*size))
            }
            PreviewKind::Hex(text) => {
                let nibbles = text.chars().filter(char::is_ascii_hexdigit).count();
                format!("Binary · {} bytes shown", nibbles / 2)
            }
            PreviewKind::Unknown => "No preview available".to_string(),
        }
    }
}

/// Compact binary-prefix sizes for the status bar.
fn human_size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut value = bytes as f64;
    let mut unit = 0usize;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}
