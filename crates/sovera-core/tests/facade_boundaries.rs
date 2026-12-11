// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

//! Facade-boundary guard (audit H1): faces must reach storage through
//! `sovera-core` entry points (`Session`, mount tables, engines), never
//! by constructing a concrete backend or listing OS directories
//! directly.
//!
//! This is a source-scanning integration test: it reads the face
//! sources relative to this crate's manifest dir and asserts the
//! production code (everything before the first `#[cfg(test)]` module)
//! contains none of the banned spellings. It is deliberately textual
//! rather than a `cargo tree` assertion: the invariant is about what
//! face *code* calls, and the exact bypass sites are known (see the
//! per-test notes). Test-fixture code legitimately uses `std::fs`
//! (tempdirs, chmod probes) and is excluded by the production-prefix
//! cut. Face-local file IO that is not storage listing (reading a
//! config or manifest file the face itself owns) is likewise not
//! banned — only backend construction and directory listing are.

use std::fs;
use std::path::PathBuf;

/// Workspace root: two levels above `crates/sovera-core`.
fn workspace_root() -> PathBuf {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    manifest_dir
        .parent()
        .and_then(|crates| crates.parent())
        .expect("sovera-core manifest dir has a workspace parent")
        .to_path_buf()
}

/// Production text of a workspace-relative source file: everything
/// before its first `#[cfg(test)]` module.
fn production_text(relative: &str) -> String {
    let path = workspace_root().join(relative);
    let text = fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("facade guard: cannot read {}: {error}", path.display()));
    match text.find("#[cfg(test)]") {
        Some(index) => text[..index].to_string(),
        None => text,
    }
}

/// 1-based line numbers of every occurrence of `needle` in `text`.
fn occurrence_lines(text: &str, needle: &str) -> Vec<usize> {
    text.lines()
        .enumerate()
        .filter(|(_, line)| line.contains(needle))
        .map(|(index, _)| index + 1)
        .collect()
}

/// Asserts `relative`'s production code never mentions `needle`.
fn assert_absent(relative: &str, needle: &str) {
    let hits = occurrence_lines(&production_text(relative), needle);
    assert!(
        hits.is_empty(),
        "facade guard: {relative} must not contain `{needle}` \
         (found at lines {hits:?}); route through sovera-core \
         (Session / MountTable / engines) instead of naming a \
         concrete backend or listing OS directories directly"
    );
}

#[test]
fn term_face_never_constructs_concrete_backends_or_lists_os_directories() {
    // Former bypass sites (audit H1): seven `LocalBackend::new()`
    // constructions across tree/stat/du/find/grep/hash/verify, all now
    // resolved through `MountTable::with_local_backend()`.
    for relative in [
        "crates/sovera-term/src/lib.rs",
        "crates/sovera-term/src/main.rs",
        "crates/sovera-term/src/ext.rs",
    ] {
        assert_absent(relative, "LocalBackend");
        assert_absent(relative, "std::fs::read_dir");
    }
    // Archive listing/extraction resolves its mounted backend through
    // the core `MountTable` too; mounting an archive file itself still
    // goes through `ArchiveRegistry` (core deliberately does not
    // depend on the archive crate), which this guard permits.
    assert_absent("crates/sovera-term/src/archive.rs", "LocalBackend");
    assert_absent("crates/sovera-term/src/archive.rs", "ArchiveBackend");
    assert_absent("crates/sovera-term/src/archive.rs", "std::fs::read_dir");
}

#[test]
fn tui_engine_never_lists_via_std_fs() {
    // Former bypass site (audit H1): raw OS directory listing in the
    // engine, now routed through `Session::list`.
    assert_absent("crates/sovera-tui/src/engine.rs", "LocalBackend");
    assert_absent("crates/sovera-tui/src/engine.rs", "std::fs::read_dir");
}

#[test]
fn gui_face_never_constructs_concrete_backends_or_lists_os_directories() {
    assert_absent("gui/app/src/lib.rs", "LocalBackend");
    assert_absent("gui/app/src/lib.rs", "std::fs::read_dir");
    assert_absent("gui/app/src/preview.rs", "LocalBackend");
    assert_absent("gui/app/src/preview.rs", "std::fs::read_dir");
}

#[test]
fn gui_preview_bypass_is_ratcheted_to_the_one_known_site() {
    // KNOWN REMAINING BYPASS (audit H1), owned by the GUI preview
    // slice, not yet routed through the facade:
    // `preview_for_row` in gui/app/src/preview.rs joins an OS path and
    // calls `sovera_preview::preview_for`, bypassing `Session`/mounts
    // and degrading for SAF/archive roots. The VFS-friendly
    // `preview_for_bytes` exists in sovera-preview.
    //
    // Ratchet: allow at most that one call site. When the preview is
    // routed through a backend read + `preview_for_bytes`, this count
    // drops to zero and the allowance below should be deleted (the
    // assertion still passes, forcing a conscious tightening).
    let hits = occurrence_lines(&production_text("gui/app/src/preview.rs"), "preview_for(");
    assert!(
        hits.len() <= 1,
        "facade guard: gui/app/src/preview.rs gained preview_for( call \
         sites at lines {hits:?}; new previews must go through \
         sovera_core sessions + sovera_preview::preview_for_bytes, \
         not direct OS-path preview_for"
    );
}
