// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

/// The kind of a directory entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EntryKind {
    /// A regular file.
    File,
    /// A directory.
    Dir,
    /// A symbolic link, optionally carrying its target when the backend can
    /// resolve it cheaply.
    Symlink {
        /// Link target as reported by the backend, if available.
        target: Option<String>,
    },
    /// Sockets, FIFOs, block/character devices and anything else.
    Other,
}

impl EntryKind {
    /// Stable lowercase label used by machine-readable output.
    ///
    /// These strings are part of the CLI JSON contract (`schema_version: 1`)
    /// and must not change without a schema bump.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::File => "file",
            Self::Dir => "dir",
            Self::Symlink { .. } => "symlink",
            Self::Other => "other",
        }
    }
}

/// A single directory entry as reported by a backend.
///
/// Entries are plain owned values so faces can hold, sort and serialise them
/// without borrowing backend state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    /// Final path component, including any extension.
    pub name: String,
    /// Entry kind, with symlink targets where known.
    pub kind: EntryKind,
    /// Logical size in bytes. Zero for entries whose size is meaningless.
    pub size: u64,
    /// Last modification time as Unix seconds, when the backend reports one.
    pub modified: Option<i64>,
    /// Whether the entry cannot be written by the current user.
    pub read_only: bool,
    /// Whether the entry name starts with a dot (POSIX convention).
    pub hidden: bool,
    /// Extension without the leading dot, preserving the original case, when
    /// the name has one.
    pub extension: Option<String>,
}

/// How a backend can observe changes to a directory tree.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WatchLevel {
    /// Changes cannot be observed; faces revalidate manually.
    None,
    /// Changes are detected by periodic re-scanning.
    Poll,
    /// Changes are pushed by the operating system or protocol.
    Native,
}

/// Operations a backend supports.
///
/// Callers degrade gracefully instead of assuming POSIX semantics: for
/// example, a move across backends becomes copy-plus-delete when either side
/// lacks `atomic_rename`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BackendCaps {
    /// How changes can be observed.
    pub watch: WatchLevel,
    /// Whether arbitrary offsets can be written in place.
    pub random_write: bool,
    /// Whether renames within the backend are atomic.
    pub atomic_rename: bool,
    /// Whether symbolic links can be created.
    pub symlink: bool,
    /// Whether hard links can be created.
    pub hardlink: bool,
}
