// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

//! Pure-ish descriptor builders.
//!
//! Every builder takes bytes (or a path for directory metadata) and returns a
//! [`PreviewKind`] payload. They never keep decoders, pixel buffers or widgets
//! alive, and all slicing is checked.

use crate::{ColoredLine, Preview, PreviewError, PreviewKind};

/// Maximum bytes read for text, code, markdown, images and hex fallbacks.
pub(crate) const MAX_TEXT_BYTES: usize = 1024 * 1024;
/// Maximum bytes read for an archive; larger files yield no entry names.
pub(crate) const MAX_ARCHIVE_BYTES: usize = 64 * 1024 * 1024;
const MAX_LINES: usize = 1000;
const HEX_BYTES: usize = 4 * 1024;

/// Maximum ZIP member names collected for an archive preview (SG-L3).
///
/// Mirrors `sovera_archive::guard::Limits::default().max_entries`
/// (200_000, `crates/sovera-archive/src/guard.rs`) — the mount-time
/// entry-count cap — so millions of tiny names in a crafted ≤64 MiB head
/// cannot amplify into unbounded allocation on mere preview selection.
/// The value is duplicated rather than imported: this crate deliberately
/// does not depend on sovera-archive internals.
#[cfg(feature = "archives")]
const MAX_ARCHIVE_ENTRIES: usize = 200_000;

/// Reads at most `limit` bytes from the head of `path`.
pub(crate) fn read_head(path: &str, limit: usize) -> Result<Vec<u8>, PreviewError> {
    use std::io::Read;

    let file = std::fs::File::open(path).map_err(|error| PreviewError::Io(error.to_string()))?;
    let mut buffer = Vec::new();
    file.take(limit as u64)
        .read_to_end(&mut buffer)
        .map_err(|error| PreviewError::Io(error.to_string()))?;
    Ok(buffer)
}

/// Lossy UTF-8 lines, capped at [`MAX_LINES`].
pub(crate) fn text_lines(bytes: &[u8]) -> Vec<String> {
    String::from_utf8_lossy(bytes)
        .lines()
        .take(MAX_LINES)
        .map(|line| line.to_string())
        .collect()
}

/// Highlights with syntect's default syntax set, emitting semantic style names.
///
/// The default theme is intentionally *not* baked into the descriptor: a GUI
/// maps `"keyword"` / `"string"` / `"comment"` onto its own palette, so the
/// same descriptor works in light and dark themes.
pub(crate) fn code_lines(bytes: &[u8], extension: &str) -> Vec<ColoredLine> {
    use syntect::parsing::{ParseState, ScopeStack, SyntaxSet};

    fn syntax_set() -> &'static SyntaxSet {
        static SET: std::sync::OnceLock<SyntaxSet> = std::sync::OnceLock::new();
        SET.get_or_init(SyntaxSet::load_defaults_nonewlines)
    }

    fn style_for(stack: &ScopeStack) -> Option<String> {
        let scope = stack.to_string();
        let name = if scope.contains("comment") {
            "comment"
        } else if scope.contains("string") {
            "string"
        } else if scope.contains("keyword") || scope.contains("storage") {
            "keyword"
        } else {
            return None;
        };
        Some(name.to_string())
    }

    fn push_span(spans: &mut Vec<(String, Option<String>)>, text: &str, style: Option<String>) {
        if let Some(last) = spans.last_mut()
            && last.1.as_ref() == style.as_ref()
        {
            last.0.push_str(text);
            return;
        }
        spans.push((text.to_string(), style));
    }

    let set = syntax_set();
    let syntax = set
        .find_syntax_by_extension(extension)
        .or_else(|| set.find_syntax_by_token(extension))
        .unwrap_or_else(|| set.find_syntax_plain_text());
    let mut state = ParseState::new(syntax);
    let text = String::from_utf8_lossy(bytes);
    let mut result = Vec::new();

    for line in text.lines().take(MAX_LINES) {
        let operations = state.parse_line(line, set).unwrap_or_default();
        let mut stack = ScopeStack::new();
        let mut spans: Vec<(String, Option<String>)> = Vec::new();
        let mut cursor = 0usize;

        for (position, operation) in operations {
            if position > cursor {
                if let Some(segment) = line.get(cursor..position)
                    && !segment.is_empty()
                {
                    push_span(&mut spans, segment, style_for(&stack));
                }
                cursor = position;
            }
            let _ = stack.apply(&operation);
        }
        if let Some(segment) = line.get(cursor..)
            && !segment.is_empty()
        {
            push_span(&mut spans, segment, style_for(&stack));
        }
        result.push(ColoredLine { spans });
    }
    result
}

/// Markdown as plain text with `#`, `-` and `>` prefixes; HTML is discarded.
pub(crate) fn markdown_lines(bytes: &[u8]) -> Vec<String> {
    use pulldown_cmark::{Event, HeadingLevel, Parser, Tag, TagEnd};

    fn level_number(level: HeadingLevel) -> usize {
        match level {
            HeadingLevel::H1 => 1,
            HeadingLevel::H2 => 2,
            HeadingLevel::H3 => 3,
            HeadingLevel::H4 => 4,
            HeadingLevel::H5 => 5,
            HeadingLevel::H6 => 6,
        }
    }

    fn prefix(heading: Option<usize>, quotes: usize, lists: usize) -> String {
        let mut result = "> ".repeat(quotes);
        if let Some(level) = heading {
            result.push_str(&"#".repeat(level));
            result.push(' ');
        } else if lists > 0 {
            result.push_str(&"  ".repeat(lists - 1));
            result.push_str("- ");
        }
        result
    }

    fn begin(current: &mut String, heading: Option<usize>, quotes: usize, lists: usize) {
        current.clear();
        current.push_str(&prefix(heading, quotes, lists));
    }

    fn flush(lines: &mut Vec<String>, current: &mut String) {
        let trimmed = current.trim_end();
        if !trimmed.is_empty() && lines.len() < MAX_LINES {
            lines.push(trimmed.to_string());
        }
        current.clear();
    }

    let owned = String::from_utf8_lossy(bytes);
    let parser = Parser::new(owned.as_ref());
    let mut lines = Vec::new();
    let mut current = String::new();
    let mut heading: Option<usize> = None;
    let mut quotes = 0usize;
    let mut lists = 0usize;

    for event in parser {
        match event {
            Event::Start(Tag::Heading { level, .. }) => {
                heading = Some(level_number(level));
                begin(&mut current, heading, quotes, lists);
            }
            Event::End(TagEnd::Heading(_)) => {
                flush(&mut lines, &mut current);
                heading = None;
            }
            Event::Start(Tag::BlockQuote(_)) => {
                quotes += 1;
                if current.is_empty() {
                    begin(&mut current, heading, quotes, lists);
                }
            }
            Event::End(TagEnd::BlockQuote(_)) => {
                flush(&mut lines, &mut current);
                quotes = quotes.saturating_sub(1);
            }
            Event::Start(Tag::List(_)) => {
                lists += 1;
            }
            Event::End(TagEnd::List(_)) => {
                flush(&mut lines, &mut current);
                lists = lists.saturating_sub(1);
            }
            Event::Start(Tag::Item) => begin(&mut current, heading, quotes, lists),
            Event::End(TagEnd::Item) => flush(&mut lines, &mut current),
            Event::Start(Tag::Paragraph) => {
                if current.is_empty() {
                    begin(&mut current, heading, quotes, lists);
                }
            }
            Event::End(TagEnd::Paragraph) => flush(&mut lines, &mut current),
            Event::Text(text) | Event::Code(text) => {
                if current.is_empty() {
                    begin(&mut current, heading, quotes, lists);
                }
                current.push_str(&text);
            }
            Event::SoftBreak | Event::HardBreak => {
                flush(&mut lines, &mut current);
                if quotes > 0 || lists > 0 {
                    begin(&mut current, heading, quotes, lists);
                }
            }
            Event::Rule => {
                flush(&mut lines, &mut current);
                if lines.len() < MAX_LINES {
                    lines.push("---".to_string());
                }
            }
            _ => {}
        }
    }
    flush(&mut lines, &mut current);
    lines
}

/// ZIP member names, or an empty list when the `archives` feature is off.
#[cfg(feature = "archives")]
pub(crate) fn archive_entries(bytes: &[u8]) -> Vec<String> {
    use std::io::Cursor;

    let mut archive = match zip::ZipArchive::new(Cursor::new(bytes)) {
        Ok(archive) => archive,
        Err(_) => return Vec::new(),
    };
    // zip 9.x: file_names() yields ZipResult<Cow<str>>; undecodable names
    // are skipped (the preview is best-effort by contract). Collection
    // stops at MAX_ARCHIVE_ENTRIES: `PreviewKind::Archive` has no
    // truncation flag, so a capped listing simply returns the first N
    // names and its summary reports that capped count.
    archive
        .file_names()
        .filter_map(|name| name.ok())
        .take(MAX_ARCHIVE_ENTRIES)
        .map(|name| name.into_owned())
        .collect()
}

/// Feature-off fallback: the descriptor still reports `Archive` honestly.
#[cfg(not(feature = "archives"))]
pub(crate) fn archive_entries(_bytes: &[u8]) -> Vec<String> {
    Vec::new()
}

/// Directory count and size from `std::fs`, never following into children.
pub(crate) fn folder_preview(path: &str, label: String) -> Preview {
    let (count, size) = match std::fs::read_dir(path) {
        Ok(entries) => entries.fold((0usize, 0u64), |(count, size), entry| match entry {
            Ok(entry) => match entry.metadata() {
                Ok(metadata) => (count + 1, size.saturating_add(metadata.len())),
                Err(_) => (count + 1, size),
            },
            Err(_) => (count, size),
        }),
        Err(_) => (0, 0),
    };
    Preview {
        kind: PreviewKind::Folder { count, size },
        label,
        mime: "inode/directory".to_string(),
    }
}

/// Image dimensions via `ImageReader`; the pixel buffer is never decoded.
pub(crate) fn image_from_bytes(bytes: &[u8]) -> Option<(u32, u32)> {
    use std::io::Cursor;

    let reader = image::ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .ok()?;
    reader.into_dimensions().ok()
}

/// Spaced lowercase hex bytes, capped at 4 KiB.
pub(crate) fn hex_preview(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let head = &bytes[..bytes.len().min(HEX_BYTES)];
    let mut output = String::with_capacity(head.len() * 3);
    for (index, byte) in head.iter().enumerate() {
        if index > 0 {
            if index % 16 == 0 {
                output.push('\n');
            } else {
                output.push(' ');
            }
        }
        output.push(DIGITS[(byte >> 4) as usize] as char);
        output.push(DIGITS[(byte & 0x0f) as usize] as char);
    }
    output
}

#[cfg(all(test, feature = "archives"))]
mod tests {
    use std::io::{Cursor, Write as _};

    use super::{MAX_ARCHIVE_ENTRIES, archive_entries};

    #[test]
    fn archive_entries_stop_at_the_cap() {
        // Real ZIP fixture built in memory (the style used by the
        // term/ext zip tests): cap + 5 tiny stored entries, so the
        // uncapped collector would return every name.
        let mut cursor = Cursor::new(Vec::new());
        {
            let options = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Stored);
            let mut writer = zip::ZipWriter::new(&mut cursor);
            for index in 0..(MAX_ARCHIVE_ENTRIES + 5) {
                writer
                    .start_file(format!("f{index}"), options)
                    .expect("start entry");
                writer.write_all(b"").expect("write entry");
            }
            writer.finish().expect("finish zip fixture");
        }

        let entries = archive_entries(&cursor.into_inner());

        assert_eq!(entries.len(), MAX_ARCHIVE_ENTRIES);
        assert_eq!(entries.first().map(String::as_str), Some("f0"));
        assert_eq!(
            entries.last().map(String::as_str),
            Some(format!("f{}", MAX_ARCHIVE_ENTRIES - 1).as_str())
        );
    }
}
