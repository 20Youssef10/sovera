// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

//! Errors surfaced by the terminal interface.

use sovera_core::CoreError;
use sovera_vfs::VfsError;
use thiserror::Error;

/// Every failure the TUI can report to a face or a test.
///
/// The variants deliberately mirror the layers below the TUI so callers can
/// decide whether to show a status message or abort an event loop.
#[derive(Debug, Error)]
pub enum TuiError {
    /// Terminal or operating-system I/O failed.
    #[error("TUI I/O error: {0}")]
    Io(String),
    /// A path or backend operation failed in the VFS layer.
    #[error(transparent)]
    Vfs(#[from] VfsError),
    /// The operations engine or transfer manager refused an action.
    #[error(transparent)]
    Core(#[from] CoreError),
    /// A keymap file was present but could not be used.
    #[error("keymap error: {0}")]
    Keymap(String),
}

impl From<std::io::Error> for TuiError {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error.to_string())
    }
}
