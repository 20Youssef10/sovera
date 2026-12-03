// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

#![forbid(unsafe_code)]
//! Command-line surface for the `sovera` multi-call binary.
//!
//! Every command lives here rather than in `main.rs` so the same entry points
//! can be exercised from tests and, later, from the TUI command bar. The
//! binary only parses arguments, prints the returned string and maps
//! [`CliError`] onto the stable exit-code table from the terminal
//! specification.

use sovera_core::{CoreError, Session};
use sovera_vfs::{Entry, EntryKind, VfsError, VfsPath};

/// Version stamped into every JSON document emitted by this crate.
///
/// Bump it only together with a documented schema change.
pub const SCHEMA_VERSION: u32 = 1;

/// Errors surfaced by CLI commands.
///
/// Each variant maps to one row of the stable exit-code contract, so faces and
/// scripts can branch on the process status without parsing messages.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CliError {
    /// Bad flags, malformed paths or other caller mistakes.
    #[error("usage error: {0}")]
    Usage(String),
    /// A filesystem operation failed.
    #[error("I/O error: {0}")]
    Io(String),
    /// The requested path does not exist.
    #[error("not found: {0}")]
    NotFound(String),
    /// The operating system or a capability grant refused access.
    #[error("permission denied: {0}")]
    PermissionDenied(String),
    /// The backend is unavailable or does not support the operation.
    #[error("backend error: {0}")]
    Backend(String),
}

impl CliError {
    /// Process exit code for this error.
    ///
    /// The mapping is part of the public contract (terminal specification
    /// section 1): usage 2, I/O 3, permission denied 4, backend 5, not found 6.
    pub fn exit_code(&self) -> i32 {
        match self {
            Self::Usage(_) => 2,
            Self::Io(_) => 3,
            Self::PermissionDenied(_) => 4,
            Self::Backend(_) => 5,
            Self::NotFound(_) => 6,
        }
    }
}

impl From<VfsError> for CliError {
    fn from(error: VfsError) -> Self {
        match error {
            VfsError::NotFound(message) => Self::NotFound(message),
            VfsError::PermissionDenied(message) => Self::PermissionDenied(message),
            VfsError::Io(message) => Self::Io(message),
            VfsError::Unsupported(message) => Self::Backend(message),
            VfsError::InvalidPath(message) => Self::Usage(message),
        }
    }
}

impl From<CoreError> for CliError {
    fn from(error: CoreError) -> Self {
        match error {
            CoreError::Vfs(vfs_error) => Self::from(vfs_error),
        }
    }
}

/// Lists `path`, returning either human-readable lines or a versioned JSON
/// document.
///
/// `all` includes hidden entries; otherwise names starting with a dot are
/// filtered out. Entries are sorted by name, case-insensitively first and then
/// byte-exactly as a tie-breaker, so output is stable across platforms.
///
/// The JSON document has the shape:
///
/// ```json
/// {"schema_version":1,"root":"/tmp","entries":[{"name":"a.txt","kind":"file","size":3,"modified":null,"hidden":false,"read_only":false,"extension":"txt"}]}
/// ```
///
/// # Errors
///
/// Returns [`CliError::Usage`] for unparsable paths, [`CliError::NotFound`]
/// when the path is missing, [`CliError::PermissionDenied`] when access is
/// refused, and [`CliError::Backend`] or [`CliError::Io`] for backend and
/// serialisation failures.
pub async fn run_ls(path: &str, all: bool, json: bool) -> Result<String, CliError> {
    let root = VfsPath::parse(path)?;
    let session = Session::open(root.clone());
    let mut entries = session.list().await?;

    if !all {
        entries.retain(|entry| !entry.hidden);
    }

    entries.sort_by(|left, right| {
        left.name
            .to_lowercase()
            .cmp(&right.name.to_lowercase())
            .then_with(|| left.name.cmp(&right.name))
    });

    if json {
        render_json(root.as_str(), &entries)
    } else {
        Ok(render_human(&entries))
    }
}

/// The versioned JSON document emitted by `sovera ls --json`.
#[derive(serde::Serialize)]
struct LsOutput<'a> {
    schema_version: u32,
    root: &'a str,
    entries: Vec<JsonEntry<'a>>,
}

/// One entry inside [`LsOutput`].
#[derive(serde::Serialize)]
struct JsonEntry<'a> {
    name: &'a str,
    kind: &'static str,
    size: u64,
    modified: Option<i64>,
    hidden: bool,
    read_only: bool,
    extension: Option<&'a str>,
}

impl<'a> From<&'a Entry> for JsonEntry<'a> {
    fn from(entry: &'a Entry) -> Self {
        Self {
            name: &entry.name,
            kind: entry.kind.as_str(),
            size: entry.size,
            modified: entry.modified,
            hidden: entry.hidden,
            read_only: entry.read_only,
            extension: entry.extension.as_deref(),
        }
    }
}

/// Serialises the listing as compact JSON.
fn render_json(root: &str, entries: &[Entry]) -> Result<String, CliError> {
    let document = LsOutput {
        schema_version: SCHEMA_VERSION,
        root,
        entries: entries.iter().map(JsonEntry::from).collect(),
    };
    serde_json::to_string(&document).map_err(|error| CliError::Io(error.to_string()))
}

/// Renders one line per entry: kind marker, right-aligned size, then name.
fn render_human(entries: &[Entry]) -> String {
    let mut output = String::new();
    for entry in entries {
        let marker = match &entry.kind {
            EntryKind::Dir => 'd',
            EntryKind::Symlink { .. } => 'l',
            EntryKind::File => '-',
            EntryKind::Other => '?',
        };
        output.push(marker);
        output.push_str(&format!("{:>10}", entry.size));
        output.push(' ');
        output.push_str(&entry.name);
        output.push('\n');
    }
    output
}

#[cfg(test)]
mod tests {
    use super::{CliError, SCHEMA_VERSION, run_ls};
    use sovera_vfs::VfsPath;

    fn fixture() -> tempfile::TempDir {
        let directory = tempfile::tempdir().expect("temp directory");
        std::fs::write(directory.path().join("alpha.txt"), b"abc").expect("write file");
        std::fs::create_dir(directory.path().join("sub")).expect("create directory");
        std::fs::write(directory.path().join(".hidden"), b"secret").expect("write hidden file");
        directory
    }

    fn path_string(directory: &tempfile::TempDir) -> String {
        directory
            .path()
            .to_str()
            .expect("temporary path is UTF-8")
            .to_owned()
    }

    #[test]
    fn exit_codes_match_the_contract() {
        assert_eq!(CliError::Usage(String::new()).exit_code(), 2);
        assert_eq!(CliError::Io(String::new()).exit_code(), 3);
        assert_eq!(CliError::PermissionDenied(String::new()).exit_code(), 4);
        assert_eq!(CliError::Backend(String::new()).exit_code(), 5);
        assert_eq!(CliError::NotFound(String::new()).exit_code(), 6);
    }

    #[tokio::test]
    async fn json_output_has_the_documented_shape() {
        let directory = fixture();
        let root = path_string(&directory);

        let output = run_ls(&root, false, true).await.expect("list succeeds");
        let document: serde_json::Value =
            serde_json::from_str(&output).expect("output is valid JSON");

        assert_eq!(
            document["schema_version"].as_u64(),
            Some(u64::from(SCHEMA_VERSION))
        );
        assert_eq!(
            document["root"],
            VfsPath::parse(&root).expect("valid root").as_str()
        );

        let entries = document["entries"].as_array().expect("entries array");
        assert_eq!(entries.len(), 2, "hidden entry is filtered out");

        assert_eq!(entries[0]["name"], "alpha.txt");
        assert_eq!(entries[0]["kind"], "file");
        assert_eq!(entries[0]["size"], 3);
        assert_eq!(entries[0]["extension"], "txt");
        assert_eq!(entries[0]["hidden"].as_bool(), Some(false));
        assert!(entries[0]["modified"].is_number() || entries[0]["modified"].is_null());
        assert!(entries[0]["read_only"].is_boolean());

        assert_eq!(entries[1]["name"], "sub");
        assert_eq!(entries[1]["kind"], "dir");
        assert_eq!(entries[1]["extension"], serde_json::Value::Null);
    }

    #[tokio::test]
    async fn hidden_entries_are_included_only_with_all() {
        let directory = fixture();
        let root = path_string(&directory);

        let visible = run_ls(&root, false, true).await.expect("list succeeds");
        let visible: serde_json::Value = serde_json::from_str(&visible).expect("valid JSON");
        let names: Vec<&str> = visible["entries"]
            .as_array()
            .expect("entries")
            .iter()
            .map(|entry| entry["name"].as_str().expect("name"))
            .collect();
        assert_eq!(names, ["alpha.txt", "sub"]);

        let all = run_ls(&root, true, true).await.expect("list succeeds");
        let all: serde_json::Value = serde_json::from_str(&all).expect("valid JSON");
        let names: Vec<&str> = all["entries"]
            .as_array()
            .expect("entries")
            .iter()
            .map(|entry| entry["name"].as_str().expect("name"))
            .collect();
        assert_eq!(names, [".hidden", "alpha.txt", "sub"]);
    }

    #[tokio::test]
    async fn missing_path_maps_to_exit_code_six() {
        let directory = fixture();
        let missing = directory.path().join("does-not-exist");
        let missing = missing.to_str().expect("temporary path is UTF-8");

        let error = run_ls(missing, false, true)
            .await
            .expect_err("missing path must fail");
        assert!(matches!(&error, CliError::NotFound(_)));
        assert_eq!(error.exit_code(), 6);
    }

    #[tokio::test]
    async fn human_output_has_markers_and_sizes() {
        let directory = fixture();
        let root = path_string(&directory);

        let output = run_ls(&root, false, false).await.expect("list succeeds");
        let lines: Vec<&str> = output.lines().collect();
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0], format!("-{:>10} alpha.txt", 3));
        assert!(lines[1].starts_with('d'));
        assert!(lines[1].ends_with(" sub"));
    }
}
