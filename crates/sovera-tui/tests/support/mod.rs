// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

//! Shared helpers for the TUI integration tests.
//!
//! Everything here uses the standard library only: the `sovera-tui` crate
//! declares `insta` and `portable-pty` as dev-dependencies but not `tempfile`,
//! and the test files are not allowed to change `Cargo.toml`.

#![allow(dead_code)]

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyEventState, KeyModifiers};
use ratatui::backend::TestBackend;
use sovera_vfs::VfsPath;

static NEXT_FIXTURE: AtomicU64 = AtomicU64::new(0);

/// Presses a plain key with no modifiers, kind `Press` and empty state.
pub fn press(code: KeyCode) -> KeyEvent {
    KeyEvent {
        code,
        modifiers: KeyModifiers::NONE,
        kind: KeyEventKind::Press,
        state: KeyEventState::NONE,
    }
}

/// Flattens a [`TestBackend`] buffer into one trimmed line per rendered row.
pub fn flatten(backend: &TestBackend) -> String {
    let area = *backend.buffer().area();
    let content = backend.buffer().content();
    let stride = area.width as usize;
    let mut text = String::with_capacity(stride * area.height as usize);

    for row in 0..area.height as usize {
        let mut line = String::with_capacity(stride);
        for column in 0..stride {
            let index = row * stride + column;
            line.push_str(content.get(index).map_or(" ", |cell| cell.symbol()));
        }
        text.push_str(line.trim_end());
        text.push('\n');
    }
    text
}

/// A uniquely named temporary directory, removed on drop.
pub struct FixtureDir {
    path: PathBuf,
}

impl FixtureDir {
    /// Creates a fresh directory under the system temporary directory.
    pub fn new() -> Self {
        let serial = NEXT_FIXTURE.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("sovera-tui-{}-{serial}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        Self { path }
    }

    /// Filesystem path of the fixture.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// VFS root pointing at the fixture.
    pub fn vfs_root(&self) -> VfsPath {
        VfsPath::local(&self.path)
    }

    /// Writes a named fixture file.
    pub fn write(&self, name: &str, content: &str) {
        fs::write(self.path.join(name), content).unwrap();
    }
}

impl Drop for FixtureDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}
