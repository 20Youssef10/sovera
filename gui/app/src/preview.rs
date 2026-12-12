// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

//! Data adapters between the core VFS facade and the Slint models.
//!
//! All work here runs on a background worker thread (see the directory
//! loader in `crate::lib`), never on the UI thread or in a render callback:
//! `rows_for` performs a full listing and `preview_for_row` reads a bounded
//! file head. Listing failures are returned as errors so the caller can
//! surface them in the status line instead of masquerading as an empty
//! folder.

use std::collections::BTreeSet;
use std::sync::atomic::AtomicBool;
use std::sync::OnceLock;

use sovera_core::{
    DesktopLibraryProvider, Entry, EntryKind, LibraryCollection, LibraryPage, LibraryProvider,
    MountTable, Session, VfsPath, DEFAULT_LIBRARY_PAGE_LIMIT,
};
use sovera_preview::{Preview, PreviewKind, extension_of, preview_for_bytes};
use sovera_theme::ThemeTokens;
use sovera_vfs::{TrashCaps, TrashId};
use tokio::io::AsyncReadExt as _;

use crate::FileRow;
use crate::state::{TrashCommand, TrashEntryView};

/// Upper bound on rows materialised from one listing. The desktop `ListView`
/// virtualises delegates, but an unbounded five-figure listing still costs
/// memory and serialisation time per refresh; truncation is logged, never
/// silent, and paginating properly needs a core listing API.
const MAX_ROWS: usize = 10_000;

/// The process-wide runtime listings run on (worker threads only).
///
/// One multi-thread runtime is built lazily and shared, instead of building
/// a fresh current-thread runtime (and blocking on it) for every refresh.
fn listing_runtime() -> Option<&'static tokio::runtime::Runtime> {
    static RUNTIME: OnceLock<Option<tokio::runtime::Runtime>> = OnceLock::new();
    RUNTIME
        .get_or_init(|| {
            tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
                .ok()
        })
        .as_ref()
}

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

/// Bounded head read for text-like previews (mirrors the preview crate's
/// own 1 MiB text bound, so descriptors come out identical).
const PREVIEW_TEXT_LIMIT: usize = 1024 * 1024;

/// Bounded head read for archive previews (mirrors the preview crate's
/// 64 MiB archive bound; larger archives degrade to an empty entry list
/// inside the preview crate rather than loading whole files here).
const PREVIEW_ARCHIVE_LIMIT: usize = 64 * 1024 * 1024;

/// Archive extensions, mirroring `sovera-preview`'s detection set, used
/// only to pick the head-read bound above.
fn is_archive_name(name: &str) -> bool {
    matches!(
        extension_of(name).as_str(),
        "zip" | "tar" | "gz" | "tgz" | "bz2" | "xz" | "zst" | "7z" | "rar"
    )
}

/// The `(kind label, summary)` pair for an unpreviewable selection —
/// exactly what the preview crate reports for `PreviewKind::Unknown`.
fn unknown_preview() -> (String, String) {
    (
        String::from("Unknown"),
        String::from("No preview available"),
    )
}

/// Builds the inspector payload for the selected row via the preview engine.
///
/// The bytes come from a backend read (`open_read` on the backend the
/// mount table resolves the path to), never from a direct OS read on this
/// face: the only filesystem entry point the GUI uses is the VFS backend,
/// so previews behave identically for local and (future) mounted roots.
/// Runs on the listing worker thread — never synchronously on the UI
/// thread — because it blocks on the shared runtime.
pub fn preview_for_row(root: &str, name: &str) -> (String, String) {
    let Some(target) = VfsPath::parse(root)
        .ok()
        .and_then(|root| root.join(name).ok())
    else {
        return unknown_preview();
    };
    let Some(runtime) = listing_runtime() else {
        return unknown_preview();
    };
    runtime
        .block_on(preview_with_backend(&target, name))
        .unwrap_or_else(unknown_preview)
}

/// Reads `target` through its resolved backend and builds the preview
/// descriptor from the bounded head bytes. `None` on any backend failure,
/// which the caller degrades to the `Unknown` descriptor.
async fn preview_with_backend(target: &VfsPath, name: &str) -> Option<(String, String)> {
    // The single resolution seam for face-side reads: today this is the
    // local backend, and threading real mounts through later means
    // handing this table to the session/worker instead of building it here.
    let mounts = MountTable::with_local_backend();
    let backend = mounts.backend_for(target).ok()?;
    let entry = backend.metadata(target).await.ok()?;
    if matches!(entry.kind, EntryKind::Dir) {
        let children = backend.read_dir(target).await.ok()?;
        let mut size = 0u64;
        for child in &children {
            size = size.saturating_add(child.size);
        }
        let preview = Preview {
            kind: PreviewKind::Folder {
                count: children.len(),
                size,
            },
            label: name.to_owned(),
            mime: String::from("inode/directory"),
        };
        return Some((
            preview_kind_label(&preview.kind).to_string(),
            preview.summary(),
        ));
    }
    let limit = if is_archive_name(name) {
        PREVIEW_ARCHIVE_LIMIT
    } else {
        PREVIEW_TEXT_LIMIT
    };
    let mut reader = backend.open_read(target).await.ok()?;
    let mut bytes = Vec::new();
    loop {
        let mut chunk = [0u8; 8192];
        let read = reader.read(&mut chunk).await.ok()?;
        if read == 0 {
            break;
        }
        bytes.extend_from_slice(&chunk[..read]);
        if bytes.len() >= limit {
            bytes.truncate(limit);
            break;
        }
    }
    let preview = preview_for_bytes(name, &bytes);
    Some((
        preview_kind_label(&preview.kind).to_string(),
        preview.summary(),
    ))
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
///
/// Must be called from a worker thread: it blocks on the shared runtime.
/// `marks` are row indices from the state machine and are rendered
/// faithfully instead of being discarded. Errors are returned verbatim for
/// the status line; a missing mount must not look like an empty folder.
pub fn rows_for(root: &str, marks: &BTreeSet<usize>) -> Result<Vec<FileRow>, String> {
    let path = VfsPath::parse(root).map_err(|error| error.to_string())?;
    let runtime = listing_runtime().ok_or_else(|| String::from("listing runtime unavailable"))?;
    let session = Session::open(path);
    let mut entries = runtime
        .block_on(session.list())
        .map_err(|error| error.to_string())?;
    entries.sort_by_key(|entry| (!is_dir(&entry.kind), entry.name.to_lowercase()));
    if entries.len() > MAX_ROWS {
        eprintln!("sovera-gui: listing truncated to {MAX_ROWS} entries");
        entries.truncate(MAX_ROWS);
    }
    Ok(entries
        .iter()
        .enumerate()
        .map(|(index, entry)| row_from(entry, marks.contains(&index)))
        .collect())
}

fn row_from(entry: &Entry, marked: bool) -> FileRow {
    FileRow {
        name: slint::SharedString::from(entry.name.as_str()),
        modified: slint::SharedString::from(format_modified(entry.modified).as_str()),
        size: slint::SharedString::from(format_size(entry.size).as_str()),
        kind: slint::SharedString::from(kind_label(entry)),
        marked,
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
pub(crate) fn format_modified(modified: Option<i64>) -> String {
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

/// Resolves the local backend through the mount-table seam.
///
/// The bin has no path of its own, so a root probe path resolves the
/// backend the entries will be listed from; per-entry routing by
/// `backend_scheme` is a merged-listing follow-up, not this slice.
fn trash_backend() -> Result<std::sync::Arc<dyn sovera_vfs::VfsBackend>, String> {
    let mounts = MountTable::with_local_backend();
    mounts
        .backend_for(&VfsPath::local("/"))
        .map_err(|error| error.to_string())
}

/// Lists the local backend recycle bin for the trash mirror.
///
/// Must be called from a worker thread: it blocks on the shared runtime.
/// A backend without list support returns its caps with no entries, so
/// the caller can render the honest unsupported state instead of an
/// empty bin. Entries sort newest deletion first, then by name.
pub fn trash_listing() -> Result<(Vec<TrashEntryView>, TrashCaps), String> {
    let backend = trash_backend()?;
    let caps = backend.trash_caps();
    if !caps.list {
        return Ok((Vec::new(), caps));
    }
    let runtime = listing_runtime().ok_or_else(|| String::from("listing runtime unavailable"))?;
    let mut entries = runtime
        .block_on(backend.list_trash())
        .map_err(|error| error.to_string())?;
    entries.sort_by(|left, right| {
        right
            .deleted_at
            .cmp(&left.deleted_at)
            .then_with(|| left.name.cmp(&right.name))
    });
    Ok((entries.iter().map(TrashEntryView::from).collect(), caps))
}

/// Outcome of one queued trash operation plus the re-listing taken
/// after it: `(operation result, listing result)`. Named so neither
/// the worker nor its UI-thread handler annotates the nested tuple
/// inline (`clippy::type_complexity`).
pub type TrashOpOutcome = (
    Result<(), String>,
    Result<(Vec<TrashEntryView>, TrashCaps), String>,
);

/// Runs one queued trash command against the backend, then re-lists.
///
/// Must be called from a worker thread: it blocks on the shared runtime.
/// The operation result and the listing result travel together so a
/// failed operation still refreshes the mirror from backend truth.
pub fn trash_op_and_list(command: &TrashCommand) -> TrashOpOutcome {
    let result = trash_op(command);
    (result, trash_listing())
}

/// Queries one library collection through an injected provider.
///
/// The test seam beside [`library_query`]: tests hand in a
/// `DesktopLibraryProvider` over tempdir fixture roots, exactly as
/// the trash listing functions above are the worker seam for the bin
/// mirror. Runs on the caller's (worker) thread — the desktop walk
/// is synchronous `std::fs` work and must never run on the UI thread.
pub fn library_query_with_provider(
    provider: &dyn LibraryProvider,
    collection: LibraryCollection,
) -> Result<LibraryPage, String> {
    // No cancellation source is wired in this slice: the page limit
    // bounds the query, and the flag is never set.
    let cancel = AtomicBool::new(false);
    provider
        .query(collection, DEFAULT_LIBRARY_PAGE_LIMIT, &cancel)
        .map_err(|error| error.to_string())
}

/// Queries one library collection over the discovered roots.
///
/// The recent window comes from the on-disk configuration
/// (`library_recent_window_days`, loaded here on the worker thread
/// so it can never block a frame; a malformed config falls back to
/// the core default rather than failing the query).
pub fn library_query(collection: LibraryCollection) -> Result<LibraryPage, String> {
    let days = match sovera_core::config::load_or_default(&sovera_core::config::default_path()) {
        Ok(config) => config.behaviour.library_recent_window_days,
        Err(_) => sovera_core::config::DEFAULT_LIBRARY_RECENT_WINDOW_DAYS,
    };
    let provider = DesktopLibraryProvider::from_discovered_with_window(days);
    library_query_with_provider(&provider, collection)
}

/// Executes one queued trash command. Worker threads only.
fn trash_op(command: &TrashCommand) -> Result<(), String> {
    let backend = trash_backend()?;
    let runtime = listing_runtime().ok_or_else(|| String::from("listing runtime unavailable"))?;
    let owned = command.clone();
    runtime
        .block_on(async move {
            match &owned {
                TrashCommand::Restore(id) => {
                    let trash_id = TrashId::new(id.clone());
                    backend.restore_trash(&trash_id).await
                }
                TrashCommand::Discard(id) => {
                    let ids = [TrashId::new(id.clone())];
                    backend.discard_trash(&ids).await
                }
                TrashCommand::Empty => backend.empty_trash().await,
            }
        })
        .map_err(|error| error.to_string())
}
