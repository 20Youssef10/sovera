// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

/// Errors produced while resolving paths or talking to a VFS backend.
///
/// The variants are intentionally small: faces map them onto stable CLI exit
/// codes and GUI error states, so new variants must be added together with
/// those mappings.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum VfsError {
    /// The path or one of its parents does not exist.
    #[error("not found: {0}")]
    NotFound(String),
    /// The operating system or the backend refused access.
    #[error("permission denied: {0}")]
    PermissionDenied(String),
    /// Any other I/O failure, with a human-readable description.
    #[error("I/O error: {0}")]
    Io(String),
    /// The path names a scheme or operation this build cannot handle.
    #[error("unsupported: {0}")]
    Unsupported(String),
    /// The path could not be parsed as a VFS path.
    #[error("invalid path: {0}")]
    InvalidPath(String),
}
