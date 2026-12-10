// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

//! Data adapters between the core VFS facade and the Slint models.
//!
//! All work here is triggered by a user action (open, back, selection), never
//! by a render callback. Listing failures degrade to an empty model so a
//! missing mount cannot block the event loop.

use std::path::Path;

use sovera_core::{Entry, EntryKind, Session, VfsPath};
use sovera_preview::{PreviewKind, preview_for};
use sovera_theme::ThemeTokens;

use crate::FileRow;

/// Canonical M3 tokens, carried in `sovera-theme`'s schema.
///
/// Canonical M3 tokens, carried in `sovera-theme`'s schema.
///
/// `sovera_theme::bundled()` now returns these same M3 values (ADR-0015,
/// `docs/design.md`); the GUI still supplies them here for its own wiring.
pub fn theme_tokens(id: &str) -> Option<ThemeTokens> {
    let tokens = match id {
        "sovera.light" => ThemeTokens {
            bg_primary: String::from("#f8f9ff"),
            fg_primary: String::from("#0b1c30"),
            accent_primary: String::from("#2563eb"),
        },
        "sovera.dark" => ThemeTokens {
            bg_primary: String::from("#0b1326"),
            fg_primary: String::from("#dae2fd"),
            accent_primary: String::from("#06b6d4"),
        },
        "sovera.high-contrast" => ThemeTokens {
            bg_primary: String::from("#ffffff"),
            fg_primary: String::from("#000000"),
            accent_primary: String::from("#003d99"),
        },
        _ => return None,
    };
    Some(tokens)
}

/// Builds the inspector payload for the selected row via the preview engine.
///
/// The descriptor is renderer-agnostic and bounded by `sovera-preview`, so
/// this stays cheap for a user action and never runs during a render pass.
pub fn preview_for_row(root: &str, name: &str) -> (String, String) {
    let path = Path::new(root).join(name).to_string_lossy().into_owned();
    let preview = preview_for(&path);
    (
        preview_kind_label(&preview.kind).to_string(),
        preview.summary(),
    )
}

fn preview_kind_label(kind: &PreviewKind) -> &'static str {
    match kind {
        PreviewKind::Image { .. } => "Image",
        PreviewKind::Text { .. } => "Text",
        PreviewKind::Code { .. } => "Code",
        PreviewKind::Markdown { .. } => "Markdown",
        PreviewKind::Pdf { .. } => "PDF",
        PreviewKind::Archive { .. } => "Archive",
        PreviewKind::Folder { .. } => "Folder",
        PreviewKind::Hex(_) => "Binary",
        PreviewKind::Unknown => "Unknown",
    }
}

/// Lists `root` through `sovera_core::Session`, folders first, then yields
/// stable rows for the virtualised `ListView`.
pub fn rows_for(root: &str) -> Vec<FileRow> {
    let path = match VfsPath::parse(root) {
        Ok(path) => path,
        Err(_) => return Vec::new(),
    };
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(_) => return Vec::new(),
    };
    let session = Session::open(path);
    let mut entries = match runtime.block_on(session.list()) {
        Ok(entries) => entries,
        Err(_) => return Vec::new(),
    };
    entries.sort_by_key(|entry| (!is_dir(&entry.kind), entry.name.to_lowercase()));
    entries.iter().map(row_from).collect()
}

fn row_from(entry: &Entry) -> FileRow {
    FileRow {
        name: slint::SharedString::from(entry.name.as_str()),
        modified: slint::SharedString::from(format_modified(entry.modified).as_str()),
        size: slint::SharedString::from(format_size(entry.size).as_str()),
        kind: slint::SharedString::from(kind_label(entry)),
        marked: false,
    }
}

fn is_dir(kind: &EntryKind) -> bool {
    matches!(kind, EntryKind::Dir)
}

fn kind_label(entry: &Entry) -> &'static str {
    match &entry.kind {
        EntryKind::Dir => "Folder",
        EntryKind::Symlink { .. } => "Link",
        EntryKind::Other => "Other",
        EntryKind::File => match entry
            .extension
            .as_deref()
            .unwrap_or("")
            .to_ascii_lowercase()
            .as_str()
        {
            "rs" | "toml" | "py" | "js" | "ts" | "c" | "h" | "cpp" => "Source",
            "md" | "txt" | "log" => "Text",
            "png" | "jpg" | "jpeg" | "gif" | "webp" | "svg" => "Image",
            "pdf" => "PDF",
            "zip" | "tar" | "gz" | "xz" => "Archive",
            _ => "File",
        },
    }
}

fn format_size(size: u64) -> String {
    const UNITS: [&str; 4] = ["B", "KB", "MB", "GB"];
    let (mut value, mut unit) = (size as f64, 0);
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{size} B")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

/// Formats Unix seconds as UTC `YYYY-MM-DD HH:MM` without a date crate.
fn format_modified(modified: Option<i64>) -> String {
    let Some(seconds) = modified else {
        return String::from("—");
    };
    let days = seconds.div_euclid(86_400);
    let within_day = seconds.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    format!(
        "{year:04}-{month:02}-{day:02} {:02}:{:02}",
        within_day / 3_600,
        (within_day % 3_600) / 60
    )
}

/// Howard Hinnant's civil-from-days algorithm; `days` is relative to 1970-01-01.
fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let day_of_era = z - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let mut year = year_of_era + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_prime = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_prime + 2) / 5 + 1;
    let month = month_prime + if month_prime < 10 { 3 } else { -9 };
    if month <= 2 {
        year += 1;
    }
    (year, month, day)
}
