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

use std::path::{Component, Path};
use std::sync::Arc;

use sovera_core::{CoreError, MountTable, Op, OpJournal, OperationPlan, OpsEngine, Session};
use sovera_hash::{
    Algorithm, Hash, HashError, hash_reader, parse_checksum_file, render_checksum_line, verify_all,
};
use sovera_search::{find_names_report, grep_content_report};
use sovera_vfs::{ConflictPolicy, Entry, EntryKind, RemoveMode, VfsBackend, VfsError, VfsPath};

mod archive;
mod ext;

pub use archive::{run_archive_extract, run_archive_list};
pub use ext::{
    DoctorReport, doctor_report, open_default_manager, open_manager_at, run_doctor,
    run_ext_disable, run_ext_enable, run_ext_info, run_ext_install, run_ext_install_registry,
    run_ext_invoke, run_ext_list, run_ext_registry_install, run_ext_registry_verify,
    run_ext_registry_verify_with_pubkey, run_ext_remove, run_ext_update, tui_snapshot,
};
pub use sovera_ext::{ExtStatus, ExtensionHooks, ExtensionManager};

/// Version stamped into every JSON document emitted by this crate.
///
/// Bump it only together with a documented schema change.
pub const SCHEMA_VERSION: u32 = 1;

/// Upper bound on file size considered by [`run_grep`]; larger files are
/// skipped so a single huge binary cannot dominate a search.
const GREP_MAX_FILE_BYTES: u64 = 1024 * 1024;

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
    /// A cancellable operation was stopped before it completed.
    #[error("cancelled: {0}")]
    Cancelled(String),
    /// The command produced its normal output (including any in-band
    /// failure detail) but also recorded failures: the output is still
    /// printed, and the process exit code is the inner error's.
    ///
    /// This is the exit-code honesty contract (audit H-15): commands
    /// such as the mutations report per-action failures in their
    /// result document, `hash --verify`/`verify` report mismatches
    /// per entry, and `doctor` reports an absent companion — none of
    /// those may exit 0 just because the output itself was produced.
    /// Faces must check the status (via [`CliError::exit_code`])
    /// instead of treating a returned `Err` here as "no output".
    #[error("{error}")]
    Partial {
        /// The complete output the command would have returned on
        /// success (human lines or a valid JSON document/lines).
        output: String,
        /// The failure that makes the exit code non-zero.
        error: Box<CliError>,
    },
}

impl CliError {
    /// Wraps `error` with the `output` the command still produced, so
    /// the face prints the output and exits with `error`'s code.
    pub fn with_output(output: String, error: CliError) -> Self {
        Self::Partial {
            output,
            error: Box::new(error),
        }
    }

    /// Process exit code for this error.
    ///
    /// The mapping is part of the public contract (terminal specification
    /// section 1): usage 2, I/O 3, permission denied 4, backend 5, not found 6,
    /// cancellation 1. A [`CliError::Partial`] delegates to its inner error.
    pub fn exit_code(&self) -> i32 {
        match self {
            Self::Usage(_) => 2,
            Self::Io(_) => 3,
            Self::PermissionDenied(_) => 4,
            Self::Backend(_) => 5,
            Self::NotFound(_) => 6,
            Self::Cancelled(_) => 1,
            Self::Partial { error, .. } => error.exit_code(),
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
            CoreError::Operation(message) => Self::Io(message),
            CoreError::Cancelled => Self::Cancelled("operation was cancelled".to_owned()),
        }
    }
}

impl From<HashError> for CliError {
    fn from(error: HashError) -> Self {
        match error {
            HashError::Io(message) => Self::Io(message),
            HashError::InvalidChecksum(message) => Self::Usage(message),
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
/// The JSON document uses the common command envelope
/// (`{schema_version, command, dry_run, result}`), with a `result`
/// of `{root, entries}`:
///
/// ```json
/// {"schema_version":1,"command":"ls","dry_run":false,"result":{"root":"/tmp","entries":[{"name":"a.txt","kind":"file","size":3,"modified":null,"hidden":false,"read_only":false,"extension":"txt"}]}}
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
        render_command_json(
            "ls",
            false,
            &LsResult {
                root: root.as_str(),
                entries: entries.iter().map(JsonEntry::from).collect(),
            },
        )
    } else {
        Ok(render_human(&entries))
    }
}

/// The `result` document inside the envelope emitted by `sovera ls --json`.
#[derive(serde::Serialize)]
struct LsResult<'a> {
    root: &'a str,
    entries: Vec<JsonEntry<'a>>,
}

/// One entry inside [`LsResult`].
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

// ---------------------------------------------------------------------------
// Shared JSON envelope and small helpers
// ---------------------------------------------------------------------------

/// Common envelope around every new non-streaming command.
///
/// Serialised as `{"schema_version":1,"command":...,"dry_run":...,"result":...}`.
#[derive(serde::Serialize)]
struct CommandOutput<'a, T: serde::Serialize> {
    schema_version: u32,
    command: &'a str,
    dry_run: bool,
    result: &'a T,
}

/// Serialises one command result inside the common envelope.
pub(crate) fn render_command_json<T: serde::Serialize>(
    command: &str,
    dry_run: bool,
    result: &T,
) -> Result<String, CliError> {
    let document = CommandOutput {
        schema_version: SCHEMA_VERSION,
        command,
        dry_run,
        result,
    };
    serde_json::to_string(&document).map_err(|error| CliError::Io(error.to_string()))
}

/// Serialises a single JSON Lines record, including its trailing newline.
fn json_line<T: serde::Serialize>(value: &T) -> Result<String, CliError> {
    let mut line = serde_json::to_string(value).map_err(|error| CliError::Io(error.to_string()))?;
    line.push('\n');
    Ok(line)
}

/// Parses the stable conflict-policy names used on the command line.
fn parse_policy(name: &str) -> Result<ConflictPolicy, CliError> {
    match name {
        "skip" => Ok(ConflictPolicy::Skip),
        "overwrite" => Ok(ConflictPolicy::Overwrite),
        "rename" => Ok(ConflictPolicy::Rename),
        "compare" => Ok(ConflictPolicy::Compare),
        other => Err(CliError::Usage(format!(
            "invalid conflict policy '{other}': expected skip|overwrite|rename|compare"
        ))),
    }
}

/// Stable label for a conflict policy in machine-readable output.
fn policy_label(policy: ConflictPolicy) -> &'static str {
    match policy {
        ConflictPolicy::Skip => "skip",
        ConflictPolicy::Overwrite => "overwrite",
        ConflictPolicy::Rename => "rename",
        ConflictPolicy::Compare => "compare",
    }
}

/// Stable label for a removal mode.
fn remove_mode_label(mode: RemoveMode) -> &'static str {
    match mode {
        RemoveMode::Trash => "trash",
        RemoveMode::Permanent => "permanent",
    }
}

/// Parses a slice of user-supplied paths into VFS paths.
fn parse_paths(paths: &[String]) -> Result<Vec<VfsPath>, CliError> {
    paths
        .iter()
        .map(|value| VfsPath::parse(value))
        .collect::<Result<Vec<_>, _>>()
        .map_err(CliError::from)
}

/// Sorts entries by name, case-insensitively first and byte-exactly second.
fn sort_entries(entries: &mut [Entry]) {
    entries.sort_by(|left, right| {
        left.name
            .to_lowercase()
            .cmp(&right.name.to_lowercase())
            .then_with(|| left.name.cmp(&right.name))
    });
}

/// Builds the child path for an entry listed in `directory`.
///
/// Uses the scheme-aware `VfsPath::join` (so archive/SAF children keep
/// their URI form instead of being flattened to OS paths — audit H1),
/// falling back to the historical local join for names `join` rejects.
fn child_path(directory: &VfsPath, name: &str) -> VfsPath {
    directory
        .join(name)
        .unwrap_or_else(|_| VfsPath::local(Path::new(directory.as_str()).join(name)))
}

/// Resolves the backend for `path` through the core mount table.
///
/// This face never constructs a concrete backend: the local scheme is
/// registered by core (`MountTable::with_local_backend`), and paths
/// the table cannot resolve (for example an unmounted archive) fail
/// closed with a typed error instead of being misread as OS paths.
fn resolve_backend(path: &VfsPath) -> Result<Arc<dyn VfsBackend>, CliError> {
    MountTable::with_local_backend()
        .backend_for(path)
        .map_err(CliError::from)
}

// ---------------------------------------------------------------------------
// Browsing: tree, stat, du
// ---------------------------------------------------------------------------

/// One printed node of a directory tree.
#[derive(serde::Serialize)]
struct TreeNode {
    /// Depth below the root; `0` is a direct child.
    depth: usize,
    /// Final path component.
    name: String,
    /// Full normalised VFS path.
    path: String,
    /// Entry kind label.
    kind: &'static str,
    /// Whether this node is the last sibling, for human connectors.
    #[serde(skip)]
    last: bool,
}

/// One unreadable subtree skipped by a walk, reported instead of
/// aborting the whole listing (audit M-14).
#[derive(serde::Serialize)]
struct WalkDiagnostic {
    /// Directory that could not be read.
    path: String,
    /// What went wrong, in human-readable form.
    error: String,
}

/// Collected walk failures: (diagnostic, error) pairs in walk order.
/// The CLI error is kept alongside the serialisable diagnostic so the
/// command can exit with the first failure's code via
/// [`CliError::Partial`] while still printing the partial listing.
type WalkErrors = Vec<(WalkDiagnostic, CliError)>;

/// Result document for [`run_tree`].
#[derive(serde::Serialize)]
struct TreeResult {
    /// Root that was walked.
    root: String,
    /// Nodes in pre-order.
    nodes: Vec<TreeNode>,
    /// Number of nodes.
    total: usize,
    /// Subtrees that could not be read and were skipped.
    errors: Vec<WalkDiagnostic>,
}

/// Recursively collects tree nodes in deterministic, pre-order sequence.
///
/// A failure to read the root itself propagates; a failure below it is
/// recorded in `errors` and that subtree is skipped, so one unreadable
/// directory no longer discards the whole listing (audit M-14).
fn collect_tree<'a>(
    backend: &'a dyn VfsBackend,
    path: &'a VfsPath,
    depth: usize,
    max_depth: usize,
    nodes: &'a mut Vec<TreeNode>,
    errors: &'a mut WalkErrors,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), CliError>> + 'a>> {
    Box::pin(async move {
        if depth > max_depth {
            return Ok(());
        }
        let mut entries = match backend.read_dir(path).await {
            Ok(entries) => entries,
            Err(error) if depth == 0 => return Err(CliError::from(error)),
            Err(error) => {
                errors.push((
                    WalkDiagnostic {
                        path: path.as_str().to_owned(),
                        error: error.to_string(),
                    },
                    CliError::from(error),
                ));
                return Ok(());
            }
        };
        sort_entries(&mut entries);
        let count = entries.len();
        for (index, entry) in entries.into_iter().enumerate() {
            let child = child_path(path, &entry.name);
            let kind = entry.kind.as_str();
            let is_dir = entry.kind == EntryKind::Dir;
            nodes.push(TreeNode {
                depth,
                name: entry.name,
                path: child.as_str().to_owned(),
                kind,
                last: index + 1 == count,
            });
            if is_dir && depth < max_depth {
                collect_tree(backend, &child, depth + 1, max_depth, nodes, errors).await?;
            }
        }
        Ok(())
    })
}

/// Renders tree nodes with box-drawing connectors, followed by one
/// `error:` line per skipped subtree.
fn render_tree_human(root: &str, nodes: &[TreeNode], errors: &[WalkDiagnostic]) -> String {
    let mut output = format!("{root}\n");
    let mut ancestors: Vec<bool> = Vec::new();
    for node in nodes {
        for last in &ancestors {
            output.push_str(if *last { "    " } else { "│   " });
        }
        output.push_str(if node.last {
            "└── "
        } else {
            "├── "
        });
        output.push_str(&node.name);
        output.push('\n');
        ancestors.truncate(node.depth);
        ancestors.push(node.last);
    }
    for diagnostic in errors {
        output.push_str(&format!(
            "error: {}: {}\n",
            diagnostic.path, diagnostic.error
        ));
    }
    output
}

/// Renders a directory tree under `path`.
///
/// `depth` counts generations of descendants: `0` lists only direct children,
/// `1` also lists grandchildren, and so on. Symlinks are not followed. The JSON
/// form uses the common envelope with a `result` of `{root, nodes, total,
/// errors}`.
///
/// Unreadable subtrees no longer abort the walk (audit M-14): they are
/// recorded in `errors` (and as `error:` lines in human output), the
/// partial listing is still emitted, and the command returns
/// [`CliError::Partial`] carrying the first subtree error so the exit
/// code is non-zero. A root that itself cannot be read is a plain
/// error with no listing.
///
/// # Errors
///
/// Returns [`CliError::Usage`] for an unparsable path, [`CliError::NotFound`]
/// for a missing directory and [`CliError::PermissionDenied`] when the
/// root cannot be read; subtree failures arrive as
/// [`CliError::Partial`].
pub async fn run_tree(path: &str, depth: usize, json: bool) -> Result<String, CliError> {
    let root = VfsPath::parse(path)?;
    let backend = resolve_backend(&root)?;
    let mut nodes = Vec::new();
    let mut errors: WalkErrors = Vec::new();
    collect_tree(&*backend, &root, 0, depth, &mut nodes, &mut errors).await?;

    let diagnostics: Vec<WalkDiagnostic> = errors
        .iter()
        .map(|(diagnostic, _)| WalkDiagnostic {
            path: diagnostic.path.clone(),
            error: diagnostic.error.clone(),
        })
        .collect();
    let output = if json {
        render_command_json(
            "tree",
            false,
            &TreeResult {
                root: root.as_str().to_owned(),
                total: nodes.len(),
                nodes,
                errors: diagnostics,
            },
        )?
    } else {
        render_tree_human(root.as_str(), &nodes, &diagnostics)
    };
    match errors.into_iter().next() {
        Some((_, first)) => Err(CliError::with_output(output, first)),
        None => Ok(output),
    }
}

/// Result document for [`run_stat`].
#[derive(serde::Serialize)]
struct StatResult {
    /// Normalised path that was inspected.
    path: String,
    /// Entry kind label.
    kind: &'static str,
    /// Logical size in bytes.
    size: u64,
    /// Modification time in Unix seconds, when known.
    modified: Option<i64>,
    /// Whether the name starts with a dot.
    hidden: bool,
    /// Whether the entry is read-only.
    read_only: bool,
    /// Extension without the leading dot, when present.
    extension: Option<String>,
}

/// Reports metadata for a single path.
///
/// The JSON form uses the common envelope with a `result` carrying `path`,
/// `kind`, `size`, `modified`, `hidden`, `read_only` and `extension`.
///
/// # Errors
///
/// Returns [`CliError::NotFound`] when `path` does not exist and
/// [`CliError::Usage`] when it cannot be parsed.
pub async fn run_stat(path: &str, json: bool) -> Result<String, CliError> {
    let root = VfsPath::parse(path)?;
    let backend = resolve_backend(&root)?;
    let entry = backend.metadata(&root).await?;
    let result = StatResult {
        path: root.as_str().to_owned(),
        kind: entry.kind.as_str(),
        size: entry.size,
        modified: entry.modified,
        hidden: entry.hidden,
        read_only: entry.read_only,
        extension: entry.extension,
    };

    if json {
        render_command_json("stat", false, &result)
    } else {
        Ok(format!(
            "{} {:>10} {}\n",
            result.kind, result.size, result.path
        ))
    }
}

/// One directory's accumulated size in [`run_du`] output.
#[derive(serde::Serialize)]
struct DuRow {
    /// Normalised directory path.
    path: String,
    /// Total bytes below this directory, within the depth limit.
    size: u64,
}

/// Result document for [`run_du`].
#[derive(serde::Serialize)]
struct DuResult {
    /// Root that was measured.
    root: String,
    /// Bytes counted under the root (a lower bound when `errors` is
    /// non-empty: unreadable subtrees contribute nothing).
    total: u64,
    /// Directories ordered by descending size, then by path.
    entries: Vec<DuRow>,
    /// Subtrees that could not be read and were skipped.
    errors: Vec<WalkDiagnostic>,
}

/// Recursively sums file sizes and records one row per visited directory.
///
/// As in [`collect_tree`], only a failure to read the root itself
/// propagates; unreadable subtrees are recorded and skipped so their
/// siblings still count (audit M-14).
fn du_walk<'a>(
    backend: &'a dyn VfsBackend,
    path: &'a VfsPath,
    depth: usize,
    max_depth: usize,
    rows: &'a mut Vec<DuRow>,
    errors: &'a mut WalkErrors,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<u64, CliError>> + 'a>> {
    Box::pin(async move {
        if depth > max_depth {
            return Ok(0);
        }
        let mut entries = match backend.read_dir(path).await {
            Ok(entries) => entries,
            Err(error) if depth == 0 => return Err(CliError::from(error)),
            Err(error) => {
                errors.push((
                    WalkDiagnostic {
                        path: path.as_str().to_owned(),
                        error: error.to_string(),
                    },
                    CliError::from(error),
                ));
                return Ok(0);
            }
        };
        sort_entries(&mut entries);
        let mut total = 0u64;
        for entry in entries {
            match entry.kind {
                EntryKind::File => total = total.saturating_add(entry.size),
                EntryKind::Dir if depth < max_depth => {
                    let child = child_path(path, &entry.name);
                    let subtotal =
                        du_walk(backend, &child, depth + 1, max_depth, rows, errors).await?;
                    total = total.saturating_add(subtotal);
                    rows.push(DuRow {
                        path: child.as_str().to_owned(),
                        size: subtotal,
                    });
                }
                // Symlinks and special files are not followed or double-counted.
                _ => {}
            }
        }
        Ok(total)
    })
}

/// Reports disk usage under `path`, largest directory first.
///
/// `depth` has the same meaning as in [`run_tree`]. `top` limits the number of
/// rows; `0` means no limit. The JSON form uses the common envelope with a
/// `result` of `{root, total, entries, errors}`.
///
/// Unreadable subtrees are skipped and reported in `errors` (and as
/// `error:` lines in human output) instead of aborting the measurement
/// (audit M-14); the partial result is still emitted and the command
/// returns [`CliError::Partial`] with the first subtree error, so the
/// walker exit code is non-zero and `total` is then a lower bound.
///
/// # Errors
///
/// Returns [`CliError::Usage`] for an unparsable path, [`CliError::NotFound`]
/// for a missing directory and [`CliError::PermissionDenied`] when the
/// root cannot be read; subtree failures arrive as
/// [`CliError::Partial`].
pub async fn run_du(path: &str, depth: usize, top: usize, json: bool) -> Result<String, CliError> {
    let root = VfsPath::parse(path)?;
    let backend = resolve_backend(&root)?;
    let mut rows = Vec::new();
    let mut errors: WalkErrors = Vec::new();
    let total = du_walk(&*backend, &root, 0, depth, &mut rows, &mut errors).await?;
    rows.push(DuRow {
        path: root.as_str().to_owned(),
        size: total,
    });
    rows.sort_by(|left, right| {
        right
            .size
            .cmp(&left.size)
            .then_with(|| left.path.cmp(&right.path))
    });
    if top > 0 {
        rows.truncate(top);
    }

    let diagnostics: Vec<WalkDiagnostic> = errors
        .iter()
        .map(|(diagnostic, _)| WalkDiagnostic {
            path: diagnostic.path.clone(),
            error: diagnostic.error.clone(),
        })
        .collect();
    let output = if json {
        render_command_json(
            "du",
            false,
            &DuResult {
                root: root.as_str().to_owned(),
                total,
                entries: rows,
                errors: diagnostics,
            },
        )?
    } else {
        let mut output = String::new();
        for row in &rows {
            output.push_str(&format!("{:>12} {}\n", row.size, row.path));
        }
        for diagnostic in &diagnostics {
            output.push_str(&format!(
                "error: {}: {}\n",
                diagnostic.path, diagnostic.error
            ));
        }
        output
    };
    match errors.into_iter().next() {
        Some((_, first)) => Err(CliError::with_output(output, first)),
        None => Ok(output),
    }
}

// ---------------------------------------------------------------------------
// Search: find, grep
// ---------------------------------------------------------------------------

/// One JSON Lines record emitted by [`run_find`].
#[derive(serde::Serialize)]
struct FindLine<'a> {
    schema_version: u32,
    #[serde(rename = "type")]
    record_type: &'static str,
    path: &'a str,
    name: &'a str,
    score: u32,
}

/// Searches entry names under each root with
/// `sovera_search::find_names_report`.
///
/// When `glob` is true the pattern is a shell-style name glob; otherwise it is
/// scored as a fuzzy subsequence. `max_depth` counts generations of children.
/// With `jsonl`, each match is one JSON object carrying `path`, `name` and
/// `score`; otherwise one `path<TAB>name<TAB>score` line is printed per match.
///
/// Roots are searched independently, and failures *inside* a root
/// are diagnostics, not aborts (audit M-14/M-19): a root that cannot
/// be read at all, or a subtree the walk could not read, no longer
/// discards matches already found — they are still emitted (valid
/// JSON Lines in `jsonl` mode; diagnostics surface via the error
/// message on stderr, keeping the stream pure) and the command
/// returns [`CliError::Partial`] with the first failure's error, so
/// the exit code is non-zero.
///
/// # Errors
///
/// Returns [`CliError::Usage`] for an invalid pattern or path,
/// [`CliError::NotFound`] for a missing root and [`CliError::PermissionDenied`]
/// when a subtree cannot be read.
pub async fn run_find(
    pattern: &str,
    roots: &[String],
    glob: bool,
    max_depth: usize,
    jsonl: bool,
) -> Result<String, CliError> {
    if roots.is_empty() {
        return Err(CliError::Usage(
            "find requires at least one root".to_owned(),
        ));
    }
    let mut output = String::new();
    let mut first_error: Option<CliError> = None;
    for root in roots {
        let found = match VfsPath::parse(root).map_err(CliError::from) {
            Ok(path) => match resolve_backend(&path) {
                Ok(backend) => {
                    match find_names_report(&*backend, &path, pattern, glob, max_depth).await {
                        Ok(report) => {
                            if first_error.is_none()
                                && let Some(diagnostic) = report.diagnostics.first()
                            {
                                first_error = Some(CliError::from(diagnostic.error.clone()));
                            }
                            report.matches
                        }
                        Err(error) => {
                            if first_error.is_none() {
                                first_error = Some(CliError::from(error));
                            }
                            continue;
                        }
                    }
                }
                Err(error) => {
                    if first_error.is_none() {
                        first_error = Some(error);
                    }
                    continue;
                }
            },
            Err(error) => {
                if first_error.is_none() {
                    first_error = Some(error);
                }
                continue;
            }
        };
        for found in found {
            if jsonl {
                output.push_str(&json_line(&FindLine {
                    schema_version: SCHEMA_VERSION,
                    record_type: "match",
                    path: found.path.as_str(),
                    name: &found.name,
                    score: found.score,
                })?);
            } else {
                output.push_str(&format!(
                    "{}\t{}\t{}\n",
                    found.path.as_str(),
                    found.name,
                    found.score
                ));
            }
        }
    }
    match first_error {
        Some(error) => Err(CliError::with_output(output, error)),
        None => Ok(output),
    }
}

/// One JSON Lines record emitted by [`run_grep`].
#[derive(serde::Serialize)]
struct GrepLine<'a> {
    schema_version: u32,
    #[serde(rename = "type")]
    record_type: &'static str,
    path: &'a str,
    line: usize,
    column: usize,
    text: &'a str,
}

/// Searches file contents under `root` with
/// `sovera_search::grep_content_report`.
///
/// `pattern` is a regular expression. Files larger than 1 MiB, binary files
/// and directories deeper than `max_depth` are skipped. With `jsonl`, each
/// match is one JSON object carrying `path`, `line`, `column` and `text`;
/// otherwise one `path:line:column:text` line is printed per match.
///
/// Unreadable files/subtrees inside the root are diagnostics, not
/// aborts (audit M-14/M-19): every other match is still emitted
/// (valid JSON Lines in `jsonl` mode) and the command returns
/// [`CliError::Partial`] with the first diagnostic's error, so the
/// exit code is non-zero while the output stream stays pure.
///
/// # Errors
///
/// Returns [`CliError::Usage`] for an invalid regex or path,
/// [`CliError::NotFound`] for a missing root and [`CliError::PermissionDenied`]
/// when a subtree cannot be read.
pub async fn run_grep(
    pattern: &str,
    root: &str,
    max_depth: usize,
    jsonl: bool,
) -> Result<String, CliError> {
    let path = VfsPath::parse(root)?;
    let backend = resolve_backend(&path)?;
    let report =
        grep_content_report(&*backend, &path, pattern, max_depth, GREP_MAX_FILE_BYTES).await?;

    let mut output = String::new();
    for found in report.matches {
        if jsonl {
            output.push_str(&json_line(&GrepLine {
                schema_version: SCHEMA_VERSION,
                record_type: "match",
                path: found.path.as_str(),
                line: found.line,
                column: found.column,
                text: &found.text,
            })?);
        } else {
            output.push_str(&format!(
                "{}:{}:{}:{}\n",
                found.path.as_str(),
                found.line,
                found.column,
                found.text
            ));
        }
    }
    match report.diagnostics.first() {
        Some(diagnostic) => Err(CliError::with_output(
            output,
            CliError::from(diagnostic.error.clone()),
        )),
        None => Ok(output),
    }
}

// ---------------------------------------------------------------------------
// Mutation: cp, mv, rm, mkdir, rename
// ---------------------------------------------------------------------------

/// One recorded failure inside a mutation result.
#[derive(serde::Serialize)]
struct FailureSummary {
    /// Description of the action that failed.
    action: String,
    /// Human-readable reason for the failure.
    error: String,
}

/// Shared result document for every mutation command.
#[derive(serde::Serialize)]
struct MutationResult {
    /// Number of actions in the plan.
    planned: usize,
    /// Number of actions that completed successfully.
    completed: usize,
    /// Per-action failures, in execution order.
    failed: Vec<FailureSummary>,
    /// Journal identifier; zero for dry runs, which execute nothing.
    journal_id: u64,
    /// Description of each planned or completed action.
    actions: Vec<String>,
}

/// Stable, human-readable description of an operation.
fn describe_op(op: &Op) -> String {
    match op {
        Op::CreateDir { path, recursive } => {
            format!("mkdir {} (parents={recursive})", path.as_str())
        }
        Op::Copy { src, dst, policy } => format!(
            "copy {} -> {} [{}]",
            src.as_str(),
            dst.as_str(),
            policy_label(*policy)
        ),
        Op::Move { src, dst, policy } => format!(
            "move {} -> {} [{}]",
            src.as_str(),
            dst.as_str(),
            policy_label(*policy)
        ),
        Op::Rename { from, to } => {
            format!("rename {} -> {}", from.as_str(), to.as_str())
        }
        Op::Remove { path, mode } => {
            format!("remove {} [{}]", path.as_str(), remove_mode_label(*mode))
        }
        Op::RestoreTrash { path } => {
            format!("restore {} [trash]", path.as_str())
        }
    }
}

/// Summarises a plan, with or without the journal from executing it.
fn summarise_plan(plan: &OperationPlan, journal: Option<&OpJournal>) -> MutationResult {
    let actions = plan.actions.iter().map(describe_op).collect::<Vec<_>>();
    let planned = plan.actions.len();
    match journal {
        None => MutationResult {
            planned,
            completed: 0,
            failed: Vec::new(),
            journal_id: 0,
            actions,
        },
        Some(journal) => MutationResult {
            planned,
            completed: journal.completed.len(),
            failed: journal
                .failed
                .iter()
                .map(|(op, error)| FailureSummary {
                    action: describe_op(op),
                    error: error.clone(),
                })
                .collect(),
            journal_id: journal.id,
            actions,
        },
    }
}

/// Renders a mutation result as concise human lines.
fn render_mutation_human(dry_run: bool, result: &MutationResult) -> String {
    let mut output = String::new();
    for action in &result.actions {
        output.push_str(if dry_run { "DRY-RUN " } else { "OK " });
        output.push_str(action);
        output.push('\n');
    }
    for failure in &result.failed {
        output.push_str("FAIL ");
        output.push_str(&failure.action);
        output.push_str(": ");
        output.push_str(&failure.error);
        output.push('\n');
    }
    output.push_str(&format!(
        "planned {}; completed {}; failed {}\n",
        result.planned,
        result.completed,
        result.failed.len()
    ));
    output
}

/// Executes (or previews) a plan built from `plan`, mapping errors to CLI errors.
///
/// Per-action failures recorded in the journal do not abort the plan
/// (later actions still run), but they must not exit 0 either (audit
/// H-15): the full human/JSON result is still rendered, then returned
/// as [`CliError::Partial`] with an [`CliError::Io`] summary so scripts
/// see a non-zero status (exit 3) alongside the per-action detail.
async fn perform_plan(
    plan: OperationPlan,
    dry_run: bool,
    command: &str,
    json: bool,
) -> Result<String, CliError> {
    let journal = if dry_run {
        None
    } else {
        let mut engine = OpsEngine::new();
        // Wire the extension hooks (ADR-0017 D4) with a manager opened the
        // same way as the `ext` commands. A manager that cannot be opened
        // (e.g. an unwritable config/state location) degrades to hookless
        // execution with a stderr warning, never to a failed operation.
        // The pass-through hook is behaviour-neutral today either way.
        match open_default_manager() {
            Ok(manager) => {
                let manager = Arc::new(manager);
                engine.set_hooks(vec![Arc::new(ExtensionHooks::new(Arc::clone(&manager)))]);
            }
            Err(error) => {
                // Best-effort diagnostic only: a broken stderr must
                // never panic the command (audit M-12).
                use std::io::Write as _;
                let _ = writeln!(
                    std::io::stderr().lock(),
                    "warning: extension hooks unavailable ({error}); proceeding without them"
                );
            }
        }
        Some(engine.execute(plan.clone()).await?)
    };
    let result = summarise_plan(&plan, journal.as_ref());
    let output = if json {
        render_command_json(command, dry_run, &result)?
    } else {
        render_mutation_human(dry_run, &result)
    };
    if result.failed.is_empty() {
        Ok(output)
    } else {
        Err(CliError::with_output(
            output,
            CliError::Io(format!(
                "{command}: {} of {} operation(s) failed",
                result.failed.len(),
                result.planned
            )),
        ))
    }
}

/// Copies `sources` into `dst` using the named conflict policy.
///
/// `policy_name` is one of `skip`, `overwrite`, `rename` or `compare`. With
/// `dry_run`, no writes occur: every planned action is prefixed `DRY-RUN` in
/// human output and the JSON envelope carries `dry_run: true`.
///
/// # Errors
///
/// Returns [`CliError::Usage`] for an invalid policy or path,
/// [`CliError::NotFound`] for a missing source and [`CliError::Io`] when an
/// operation cannot be applied.
pub async fn run_cp(
    sources: &[String],
    dst: &str,
    policy_name: &str,
    dry_run: bool,
    json: bool,
) -> Result<String, CliError> {
    let policy = parse_policy(policy_name)?;
    let source_paths = parse_paths(sources)?;
    let destination = VfsPath::parse(dst)?;
    let plan = OpsEngine::plan_copy(&source_paths, &destination, policy);
    perform_plan(plan, dry_run, "cp", json).await
}

/// Moves `sources` into `dst` using the named conflict policy.
///
/// Dry-run and error behaviour match [`run_cp`].
pub async fn run_mv(
    sources: &[String],
    dst: &str,
    policy_name: &str,
    dry_run: bool,
    json: bool,
) -> Result<String, CliError> {
    let policy = parse_policy(policy_name)?;
    let source_paths = parse_paths(sources)?;
    let destination = VfsPath::parse(dst)?;
    let plan = OpsEngine::plan_move(&source_paths, &destination, policy);
    perform_plan(plan, dry_run, "mv", json).await
}

/// Removes `paths`, either permanently or to the platform recycle bin.
///
/// With `dry_run`, nothing is removed. Backends without a recycle bin may
/// degrade `Trash` to a permanent removal; that choice belongs to the backend.
///
/// # Errors
///
/// Returns [`CliError::Usage`] for an unparsable path and [`CliError::Io`] when
/// a removal fails.
pub async fn run_rm(
    paths: &[String],
    permanent: bool,
    dry_run: bool,
    json: bool,
) -> Result<String, CliError> {
    let mode = if permanent {
        RemoveMode::Permanent
    } else {
        RemoveMode::Trash
    };
    let plan = OpsEngine::plan_remove(&parse_paths(paths)?, mode);
    perform_plan(plan, dry_run, "rm", json).await
}

/// Creates one or more directories.
///
/// With `parents`, missing ancestors are created and existing directories are
/// accepted. With `dry_run`, nothing is created.
///
/// # Errors
///
/// Returns [`CliError::Usage`] for an unparsable path and [`CliError::Io`] when
/// a directory cannot be created.
pub async fn run_mkdir(
    paths: &[String],
    parents: bool,
    dry_run: bool,
    json: bool,
) -> Result<String, CliError> {
    let mut actions = Vec::with_capacity(paths.len());
    for path in paths {
        actions.push(Op::CreateDir {
            path: VfsPath::parse(path)?,
            recursive: parents,
        });
    }
    perform_plan(OperationPlan { actions }, dry_run, "mkdir", json).await
}

/// Renames `from` to `to` within the same backend.
///
/// An existing destination is replaced. With `dry_run`, nothing is renamed.
///
/// # Errors
///
/// Returns [`CliError::Usage`] for an unparsable path and [`CliError::Io`] when
/// the rename fails.
pub async fn run_rename(
    from: &str,
    to: &str,
    dry_run: bool,
    json: bool,
) -> Result<String, CliError> {
    let plan = OperationPlan {
        actions: vec![Op::Rename {
            from: VfsPath::parse(from)?,
            to: VfsPath::parse(to)?,
        }],
    };
    perform_plan(plan, dry_run, "rename", json).await
}

// ---------------------------------------------------------------------------
// Tools: hash, verify
// ---------------------------------------------------------------------------

/// One JSON Lines record emitted by [`run_hash`].
#[derive(serde::Serialize)]
struct HashLine<'a> {
    schema_version: u32,
    #[serde(rename = "type")]
    record_type: &'static str,
    path: &'a str,
    algorithm: &'static str,
    hex: &'a str,
    name: Option<&'a str>,
    /// Present only when a checksum file was supplied to compare against.
    #[serde(skip_serializing_if = "Option::is_none")]
    status: Option<&'static str>,
}

/// Loads and structurally validates a checksum file.
async fn load_checksums(path: &str) -> Result<Vec<Hash>, CliError> {
    let text = tokio::fs::read_to_string(path)
        .await
        .map_err(|error| CliError::Io(format!("{path}: {error}")))?;
    let hashes = parse_checksum_file(&text)?;
    if !verify_all(&hashes) {
        return Err(CliError::Usage(format!(
            "{path}: malformed checksum digests"
        )));
    }
    Ok(hashes)
}

/// Hashes each path with `algorithm`, optionally comparing against a checksum
/// file.
///
/// When `verify_file` is supplied, each computed digest is compared with the
/// checksum entry whose file name matches; the resulting `status` is `ok` or
/// `mismatch`. With `jsonl`, each record carries `path`, `algorithm`, `hex`,
/// `name` and (when relevant) `status`; otherwise standard `<hex>  <name>`
/// checksum lines are emitted via `render_checksum_line`.
///
/// Verification honesty (audit H-15): when `verify_file` is supplied,
/// a `mismatch` — or a file with no checksum entry of the right
/// algorithm at all — still emits every record, but the command then
/// returns [`CliError::Partial`] (exit 3) instead of success, so a
/// failed verification can never read as a clean run in scripts.
///
/// # Errors
///
/// Returns [`CliError::Usage`] for an unknown algorithm or malformed checksum
/// file, [`CliError::NotFound`] for a missing path and [`CliError::Io`] when a
/// file cannot be read.
pub async fn run_hash(
    paths: &[String],
    algorithm: &str,
    verify_file: Option<&str>,
    jsonl: bool,
) -> Result<String, CliError> {
    let algorithm = Algorithm::parse(algorithm)
        .ok_or_else(|| CliError::Usage(format!("unknown algorithm '{algorithm}'")))?;
    let expected = match verify_file {
        Some(file) => Some(load_checksums(file).await?),
        None => None,
    };

    let mut output = String::new();
    let mut failures = 0usize;
    for path in paths {
        let vpath = VfsPath::parse(path)?;
        let backend = resolve_backend(&vpath)?;
        let reader = backend.open_read(&vpath).await?;
        let hash = hash_reader(reader, algorithm).await?;
        let name = Path::new(path)
            .file_name()
            .and_then(|value| value.to_str())
            .map(str::to_owned);
        let status = expected.as_ref().and_then(|checksums| {
            checksums
                .iter()
                .find(|entry| {
                    entry.algorithm == algorithm && entry.name.as_deref() == name.as_deref()
                })
                .map(|entry| {
                    if entry.hex == hash.hex {
                        "ok"
                    } else {
                        "mismatch"
                    }
                })
        });
        // In verify mode anything but an explicit `ok` is a failure:
        // a mismatch, or no checksum entry to compare against at all.
        if expected.is_some() && status != Some("ok") {
            failures += 1;
        }

        if jsonl {
            output.push_str(&json_line(&HashLine {
                schema_version: SCHEMA_VERSION,
                record_type: "hash",
                path: vpath.as_str(),
                algorithm: algorithm.as_str(),
                hex: &hash.hex,
                name: name.as_deref(),
                status,
            })?);
        } else {
            let mut rendered = hash.clone();
            rendered.name = name;
            output.push_str(&render_checksum_line(&rendered));
            if let Some(status) = status {
                output.push_str(&format!("  [{status}]"));
            }
            output.push('\n');
        }
    }
    if failures > 0 {
        Err(CliError::with_output(
            output,
            CliError::Io(format!(
                "hash verification failed for {failures} of {} file(s)",
                paths.len()
            )),
        ))
    } else {
        Ok(output)
    }
}

/// One JSON Lines record emitted by [`run_verify`].
#[derive(serde::Serialize)]
struct VerifyLine<'a> {
    schema_version: u32,
    #[serde(rename = "type")]
    record_type: &'static str,
    path: &'a str,
    algorithm: &'static str,
    expected: &'a str,
    actual: &'a str,
    ok: bool,
    status: &'static str,
}

/// Verifies every entry of a checksum file against files under `path`.
///
/// `path` is the base directory: each checksum entry's `name` is resolved
/// relative to it. Absolute and parent-traversing names are rejected. With
/// `jsonl`, each record carries `path`, `algorithm`, `expected`, `actual`,
/// `ok` and `status`; otherwise `OK`/`FAIL`/`MISSING` lines are printed.
///
/// Honesty contract (audit H-15): every entry is still reported, but
/// if any entry is not `ok` the command returns
/// [`CliError::Partial`] (exit 3) carrying the full output — a failed
/// verification never exits 0.
///
/// # Errors
///
/// Returns [`CliError::Usage`] for an unsafe name or malformed checksum file,
/// [`CliError::NotFound`] for a missing base directory and [`CliError::Io`]
/// when a file cannot be read.
pub async fn run_verify(path: &str, hashfile: &str, jsonl: bool) -> Result<String, CliError> {
    let base = VfsPath::parse(path)?;
    let checksums = load_checksums(hashfile).await?;
    let backend = resolve_backend(&base)?;
    let mut output = String::new();
    let mut failures = 0usize;

    for expected in &checksums {
        let name = expected.name.as_deref().ok_or_else(|| {
            CliError::Usage(format!("{hashfile}: checksum entry without a file name"))
        })?;
        let relative = Path::new(name);
        if relative.is_absolute()
            || relative
                .components()
                .any(|part| matches!(part, Component::ParentDir))
        {
            return Err(CliError::Usage(format!(
                "{hashfile}: unsafe checksum name '{name}'"
            )));
        }
        let target = child_path(&base, name);

        let (actual_hex, status) = match backend.open_read(&target).await {
            Ok(reader) => {
                let hash = hash_reader(reader, expected.algorithm).await?;
                let status = if hash.hex == expected.hex {
                    "ok"
                } else {
                    "mismatch"
                };
                (hash.hex, status)
            }
            Err(VfsError::NotFound(_)) => (String::new(), "missing"),
            Err(error) => return Err(CliError::from(error)),
        };
        let ok = status == "ok";
        if !ok {
            failures += 1;
        }

        if jsonl {
            output.push_str(&json_line(&VerifyLine {
                schema_version: SCHEMA_VERSION,
                record_type: "verify",
                path: target.as_str(),
                algorithm: expected.algorithm.as_str(),
                expected: &expected.hex,
                actual: &actual_hex,
                ok,
                status,
            })?);
        } else {
            let label = match status {
                "ok" => "OK",
                "missing" => "MISSING",
                _ => "FAIL",
            };
            output.push_str(&format!("{label} {}\n", target.as_str()));
        }
    }
    if failures > 0 {
        Err(CliError::with_output(
            output,
            CliError::Io(format!(
                "verification failed for {failures} of {} entr(ies)",
                checksums.len()
            )),
        ))
    } else {
        Ok(output)
    }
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
        assert_eq!(document["command"], "ls");
        assert_eq!(document["dry_run"], false);
        assert_eq!(
            document["result"]["root"],
            VfsPath::parse(&root).expect("valid root").as_str()
        );

        let entries = document["result"]["entries"]
            .as_array()
            .expect("entries array");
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
        let names: Vec<&str> = visible["result"]["entries"]
            .as_array()
            .expect("entries")
            .iter()
            .map(|entry| entry["name"].as_str().expect("name"))
            .collect();
        assert_eq!(names, ["alpha.txt", "sub"]);

        let all = run_ls(&root, true, true).await.expect("list succeeds");
        let all: serde_json::Value = serde_json::from_str(&all).expect("valid JSON");
        let names: Vec<&str> = all["result"]["entries"]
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

#[cfg(test)]
mod command_tests {
    use sovera_core::CoreError;
    use sovera_hash::{Algorithm, hash_bytes, render_checksum_line};

    use super::{
        CliError, SCHEMA_VERSION, run_cp, run_du, run_find, run_grep, run_hash, run_mkdir, run_mv,
        run_rename, run_rm, run_stat, run_tree, run_verify,
    };

    fn temp_dir() -> tempfile::TempDir {
        tempfile::tempdir().expect("temporary directory")
    }

    fn as_string(directory: &tempfile::TempDir) -> String {
        directory
            .path()
            .to_str()
            .expect("UTF-8 temp path")
            .to_owned()
    }

    fn child(directory: &tempfile::TempDir, name: &str) -> String {
        directory
            .path()
            .join(name)
            .to_str()
            .expect("UTF-8 child path")
            .to_owned()
    }

    #[tokio::test]
    async fn tree_json_shape() {
        let directory = temp_dir();
        std::fs::create_dir(directory.path().join("sub")).expect("create sub");
        std::fs::write(directory.path().join("sub/nested.txt"), b"nested").expect("write nested");
        let root = as_string(&directory);

        let output = run_tree(&root, 2, true).await.expect("tree succeeds");
        let document: serde_json::Value = serde_json::from_str(&output).expect("valid JSON");
        assert_eq!(document["schema_version"], SCHEMA_VERSION);
        assert_eq!(document["command"], "tree");
        assert_eq!(document["dry_run"], false);
        // Product JSON carries the canonical `VfsPath` inner form
        // (`/`-joined on every platform), not the raw OS display path.
        assert_eq!(
            document["result"]["root"],
            sovera_vfs::VfsPath::local(directory.path()).as_str()
        );
        let nodes = document["result"]["nodes"].as_array().expect("nodes array");
        assert_eq!(nodes.len(), 2);
        assert_eq!(nodes[0]["name"], "sub");
        assert_eq!(nodes[0]["kind"], "dir");
        assert_eq!(nodes[0]["depth"], 0);
        assert_eq!(nodes[1]["name"], "nested.txt");
        assert_eq!(nodes[1]["depth"], 1);
        assert_eq!(document["result"]["total"], 2);
    }

    #[tokio::test]
    async fn stat_json_shape() {
        let directory = temp_dir();
        std::fs::write(directory.path().join("alpha.txt"), b"abc").expect("write file");
        let file = child(&directory, "alpha.txt");

        let output = run_stat(&file, true).await.expect("stat succeeds");
        let document: serde_json::Value = serde_json::from_str(&output).expect("valid JSON");
        assert_eq!(document["schema_version"], SCHEMA_VERSION);
        assert_eq!(document["command"], "stat");
        assert_eq!(document["dry_run"], false);
        assert_eq!(
            document["result"]["path"],
            sovera_vfs::VfsPath::local(directory.path().join("alpha.txt")).as_str()
        );
        assert_eq!(document["result"]["kind"], "file");
        assert_eq!(document["result"]["size"], 3);
        assert_eq!(document["result"]["extension"], "txt");
    }

    #[tokio::test]
    async fn du_json_shape() {
        let directory = temp_dir();
        std::fs::create_dir(directory.path().join("sub")).expect("create sub");
        std::fs::write(directory.path().join("sub/big.txt"), b"1234567890").expect("write big");
        std::fs::write(directory.path().join("small.txt"), b"xy").expect("write small");
        let root = as_string(&directory);
        let expected_root = sovera_vfs::VfsPath::local(directory.path());

        let output = run_du(&root, 2, 1, true).await.expect("du succeeds");
        let document: serde_json::Value = serde_json::from_str(&output).expect("valid JSON");
        assert_eq!(document["schema_version"], SCHEMA_VERSION);
        assert_eq!(document["command"], "du");
        assert_eq!(document["result"]["root"], expected_root.as_str());
        assert_eq!(document["result"]["total"], 12);
        let entries = document["result"]["entries"]
            .as_array()
            .expect("entries array");
        assert_eq!(entries.len(), 1, "top limits the rows");
        assert_eq!(entries[0]["path"], expected_root.as_str());
        assert_eq!(entries[0]["size"], 12);
    }

    #[tokio::test]
    async fn find_glob_and_grep_line_match() {
        let directory = temp_dir();
        std::fs::write(directory.path().join("alpha.rs"), b"fn main() {}\n").expect("write rs");
        std::fs::create_dir(directory.path().join("nested")).expect("create nested");
        std::fs::write(directory.path().join("nested/beta.rs"), b"target here\n")
            .expect("write beta");
        let root = as_string(&directory);

        let found = run_find("*.rs", std::slice::from_ref(&root), true, 3, true)
            .await
            .expect("find succeeds");
        let records: Vec<serde_json::Value> = found
            .lines()
            .map(|line| serde_json::from_str(line).expect("valid JSONL"))
            .collect();
        assert_eq!(records.len(), 2);
        assert_eq!(records[0]["schema_version"], SCHEMA_VERSION);
        assert_eq!(records[0]["type"], "match");
        assert_eq!(records[0]["score"], 0);
        let names: Vec<&str> = records
            .iter()
            .map(|record| record["name"].as_str().expect("name"))
            .collect();
        assert_eq!(names, ["alpha.rs", "beta.rs"]);

        let grepped = run_grep("target", &root, 3, true)
            .await
            .expect("grep succeeds");
        let matches: Vec<serde_json::Value> = grepped
            .lines()
            .map(|line| serde_json::from_str(line).expect("valid JSONL"))
            .collect();
        assert_eq!(matches.len(), 1);
        assert_eq!(matches[0]["type"], "match");
        assert_eq!(matches[0]["line"], 1);
        assert_eq!(matches[0]["column"], 1);
        assert_eq!(matches[0]["text"], "target here");
    }

    #[tokio::test]
    async fn cp_mutates_and_dry_run_does_not() {
        let directory = temp_dir();
        std::fs::write(directory.path().join("source.txt"), b"payload").expect("write source");
        let source = child(&directory, "source.txt");
        let output_dir = directory.path().join("out");
        std::fs::create_dir(&output_dir).expect("create out");
        let destination = output_dir.to_str().expect("UTF-8").to_owned();
        let preview = child(&directory, "preview.txt");

        let dry = run_cp(
            std::slice::from_ref(&source),
            &preview,
            "overwrite",
            true,
            true,
        )
        .await
        .expect("dry copy succeeds");
        let dry: serde_json::Value = serde_json::from_str(&dry).expect("valid JSON");
        assert_eq!(dry["dry_run"], true);
        assert_eq!(dry["result"]["completed"], 0);
        assert!(
            !std::path::Path::new(&preview).exists(),
            "dry run must not write"
        );

        let real = run_cp(&[source], &destination, "overwrite", false, true)
            .await
            .expect("copy succeeds");
        let real: serde_json::Value = serde_json::from_str(&real).expect("valid JSON");
        assert_eq!(real["command"], "cp");
        assert_eq!(real["dry_run"], false);
        assert_eq!(real["result"]["completed"], 1);
        assert_eq!(
            std::fs::read(output_dir.join("source.txt")).expect("read copy"),
            b"payload".to_vec()
        );
    }

    #[tokio::test]
    async fn mv_mutates_and_dry_run_does_not() {
        let directory = temp_dir();
        std::fs::write(directory.path().join("movable.txt"), b"move me").expect("write source");
        let source = child(&directory, "movable.txt");
        let destination = child(&directory, "moved.txt");
        let preview = child(&directory, "preview-moved.txt");

        let dry = run_mv(
            std::slice::from_ref(&source),
            &preview,
            "overwrite",
            true,
            false,
        )
        .await
        .expect("dry move succeeds");
        assert!(dry.starts_with("DRY-RUN "));
        assert!(std::path::Path::new(&source).exists());
        assert!(!std::path::Path::new(&preview).exists());

        let real = run_mv(
            std::slice::from_ref(&source),
            &destination,
            "overwrite",
            false,
            true,
        )
        .await
        .expect("move succeeds");
        let real: serde_json::Value = serde_json::from_str(&real).expect("valid JSON");
        assert_eq!(real["result"]["completed"], 1);
        assert!(!std::path::Path::new(&source).exists());
        assert_eq!(
            std::fs::read(&destination).expect("read moved file"),
            b"move me".to_vec()
        );
    }

    #[tokio::test]
    async fn rm_mutates_and_dry_run_does_not() {
        let directory = temp_dir();
        std::fs::write(directory.path().join("doomed.txt"), b"delete me").expect("write file");
        let file = child(&directory, "doomed.txt");

        let dry = run_rm(std::slice::from_ref(&file), true, true, true)
            .await
            .expect("dry remove succeeds");
        let dry: serde_json::Value = serde_json::from_str(&dry).expect("valid JSON");
        assert_eq!(dry["command"], "rm");
        assert_eq!(dry["dry_run"], true);
        assert!(std::path::Path::new(&file).exists());

        let real = run_rm(std::slice::from_ref(&file), true, false, true)
            .await
            .expect("remove succeeds");
        let real: serde_json::Value = serde_json::from_str(&real).expect("valid JSON");
        assert_eq!(real["result"]["completed"], 1);
        assert!(!std::path::Path::new(&file).exists());
    }

    #[tokio::test]
    async fn mkdir_mutates_and_dry_run_does_not() {
        let directory = temp_dir();
        let preview = child(&directory, "preview/a/b");
        let wanted = child(&directory, "real/a/b");

        let dry = run_mkdir(std::slice::from_ref(&preview), true, true, true)
            .await
            .expect("dry mkdir succeeds");
        let dry: serde_json::Value = serde_json::from_str(&dry).expect("valid JSON");
        assert_eq!(dry["command"], "mkdir");
        assert_eq!(dry["dry_run"], true);
        assert!(!std::path::Path::new(&preview).exists());

        let real = run_mkdir(std::slice::from_ref(&wanted), true, false, true)
            .await
            .expect("mkdir succeeds");
        let real: serde_json::Value = serde_json::from_str(&real).expect("valid JSON");
        assert_eq!(real["result"]["completed"], 1);
        assert!(std::path::Path::new(&wanted).is_dir());
    }

    #[tokio::test]
    async fn rename_mutates_and_dry_run_does_not() {
        let directory = temp_dir();
        std::fs::write(directory.path().join("old.txt"), b"rename me").expect("write file");
        let from = child(&directory, "old.txt");
        let preview = child(&directory, "preview.txt");
        let to = child(&directory, "new.txt");

        let dry = run_rename(&from, &preview, true, true)
            .await
            .expect("dry rename succeeds");
        let dry: serde_json::Value = serde_json::from_str(&dry).expect("valid JSON");
        assert_eq!(dry["command"], "rename");
        assert!(std::path::Path::new(&from).exists());
        assert!(!std::path::Path::new(&preview).exists());

        let real = run_rename(&from, &to, false, true)
            .await
            .expect("rename succeeds");
        let real: serde_json::Value = serde_json::from_str(&real).expect("valid JSON");
        assert_eq!(real["result"]["completed"], 1);
        assert!(!std::path::Path::new(&from).exists());
        assert_eq!(
            std::fs::read(&to).expect("read renamed file"),
            b"rename me".to_vec()
        );
    }

    #[tokio::test]
    async fn hash_known_sha256_vector_and_jsonl() {
        let directory = temp_dir();
        std::fs::write(directory.path().join("abc.txt"), b"abc").expect("write file");
        let file = child(&directory, "abc.txt");

        let output = run_hash(std::slice::from_ref(&file), "sha256", None, true)
            .await
            .expect("hash succeeds");
        let record: serde_json::Value =
            serde_json::from_str(output.trim_end()).expect("valid JSONL");
        assert_eq!(record["schema_version"], SCHEMA_VERSION);
        assert_eq!(record["type"], "hash");
        assert_eq!(record["algorithm"], "sha256");
        assert_eq!(record["name"], "abc.txt");
        assert_eq!(
            record["hex"],
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert!(
            record["status"].is_null(),
            "no status without a checksum file"
        );

        // With a matching checksum file the status field appears.
        let mut expected = hash_bytes(b"abc", Algorithm::Sha256);
        expected.name = Some("abc.txt".to_owned());
        let checksum_file = child(&directory, "SHA256SUMS");
        std::fs::write(
            &checksum_file,
            format!("{}\n", render_checksum_line(&expected)),
        )
        .expect("write checksum file");
        let verified = run_hash(&[file], "sha256", Some(&checksum_file), true)
            .await
            .expect("verified hash succeeds");
        let record: serde_json::Value =
            serde_json::from_str(verified.trim_end()).expect("valid JSONL");
        assert_eq!(record["status"], "ok");
    }

    #[tokio::test]
    async fn verify_with_generated_checksum_file() {
        let directory = temp_dir();
        std::fs::write(directory.path().join("abc.txt"), b"abc").expect("write file");
        let root = as_string(&directory);
        let checksum_file = child(&directory, "SHA256SUMS");
        let mut expected = hash_bytes(b"abc", Algorithm::Sha256);
        expected.name = Some("abc.txt".to_owned());
        std::fs::write(
            &checksum_file,
            format!("{}\n", render_checksum_line(&expected)),
        )
        .expect("write checksum file");

        let output = run_verify(&root, &checksum_file, true)
            .await
            .expect("verify succeeds");
        let record: serde_json::Value =
            serde_json::from_str(output.trim_end()).expect("valid JSONL");
        assert_eq!(record["schema_version"], SCHEMA_VERSION);
        assert_eq!(record["type"], "verify");
        assert_eq!(record["ok"], true);
        assert_eq!(record["status"], "ok");
        assert_eq!(record["expected"], record["actual"]);

        std::fs::write(directory.path().join("abc.txt"), b"tampered").expect("tamper file");
        // Mismatch is reported in-band but must not exit 0 (audit H-15):
        // the full record is carried by CliError::Partial, exit 3.
        let error = run_verify(&root, &checksum_file, true)
            .await
            .expect_err("tampered verify must fail");
        assert_eq!(error.exit_code(), 3);
        let CliError::Partial { output, .. } = error else {
            panic!("expected partial output, got {error:?}");
        };
        let record: serde_json::Value =
            serde_json::from_str(output.trim_end()).expect("valid JSONL");
        assert_eq!(record["ok"], false);
        assert_eq!(record["status"], "mismatch");
    }

    #[tokio::test]
    async fn invalid_policy_is_usage() {
        let directory = temp_dir();
        std::fs::write(directory.path().join("a.txt"), b"a").expect("write file");
        let error = run_cp(
            &[child(&directory, "a.txt")],
            &as_string(&directory),
            "bogus",
            true,
            true,
        )
        .await
        .expect_err("invalid policy must fail");
        assert!(matches!(error, CliError::Usage(_)));
        assert_eq!(error.exit_code(), 2);
    }

    #[tokio::test]
    async fn mutation_journal_failures_exit_nonzero_with_output_preserved() {
        // Audit H-15: a failed action is reported in-band *and* the
        // status is non-zero; the human/JSON output is not discarded.
        let directory = temp_dir();
        let missing = child(&directory, "missing.txt");
        let destination = as_string(&directory);

        let error = run_cp(
            std::slice::from_ref(&missing),
            &destination,
            "overwrite",
            false,
            true,
        )
        .await
        .expect_err("copy of a missing source must fail");
        assert_eq!(error.exit_code(), 3);
        let CliError::Partial { output, .. } = error else {
            panic!("expected partial output, got {error:?}");
        };
        let document: serde_json::Value = serde_json::from_str(&output).expect("valid JSON");
        assert_eq!(document["command"], "cp");
        assert_eq!(document["result"]["planned"], 1);
        assert_eq!(document["result"]["completed"], 0);
        assert_eq!(
            document["result"]["failed"]
                .as_array()
                .expect("failed")
                .len(),
            1
        );

        let error = run_cp(
            std::slice::from_ref(&missing),
            &destination,
            "overwrite",
            false,
            false,
        )
        .await
        .expect_err("human copy of a missing source must fail");
        assert_eq!(error.exit_code(), 3);
        let CliError::Partial { output, .. } = error else {
            panic!("expected partial output, got {error:?}");
        };
        assert!(output.contains("FAIL "), "{output}");
        assert!(output.contains("failed 1"), "{output}");
    }

    #[tokio::test]
    async fn hash_verify_mismatch_and_unmatched_entries_fail() {
        let directory = temp_dir();
        std::fs::write(directory.path().join("abc.txt"), b"abc").expect("write file");
        let file = child(&directory, "abc.txt");

        // Wrong digest for abc.txt: status mismatch, exit 3, record kept.
        let mut wrong = hash_bytes(b"different", Algorithm::Sha256);
        wrong.name = Some("abc.txt".to_owned());
        let checksum_file = child(&directory, "SHA256SUMS");
        std::fs::write(
            &checksum_file,
            format!("{}\n", render_checksum_line(&wrong)),
        )
        .expect("write checksum file");
        let error = run_hash(
            std::slice::from_ref(&file),
            "sha256",
            Some(&checksum_file),
            true,
        )
        .await
        .expect_err("mismatched hash must fail");
        assert_eq!(error.exit_code(), 3);
        let CliError::Partial { output, .. } = error else {
            panic!("expected partial output, got {error:?}");
        };
        let record: serde_json::Value =
            serde_json::from_str(output.trim_end()).expect("valid JSONL");
        assert_eq!(record["status"], "mismatch");

        // No entry for the file at all: also a verification failure.
        let mut other = hash_bytes(b"abc", Algorithm::Sha256);
        other.name = Some("other.txt".to_owned());
        std::fs::write(
            &checksum_file,
            format!("{}\n", render_checksum_line(&other)),
        )
        .expect("rewrite checksum file");
        let error = run_hash(&[file], "sha256", Some(&checksum_file), true)
            .await
            .expect_err("unmatched hash must fail");
        assert_eq!(error.exit_code(), 3);
        let CliError::Partial { output, .. } = error else {
            panic!("expected partial output, got {error:?}");
        };
        let record: serde_json::Value =
            serde_json::from_str(output.trim_end()).expect("valid JSONL");
        assert!(record["status"].is_null());
    }

    #[tokio::test]
    async fn verify_missing_entry_fails_with_output_preserved() {
        let directory = temp_dir();
        let root = as_string(&directory);
        let mut expected = hash_bytes(b"abc", Algorithm::Sha256);
        expected.name = Some("ghost.txt".to_owned());
        let checksum_file = child(&directory, "SHA256SUMS");
        std::fs::write(
            &checksum_file,
            format!("{}\n", render_checksum_line(&expected)),
        )
        .expect("write checksum file");

        let error = run_verify(&root, &checksum_file, true)
            .await
            .expect_err("missing verified file must fail");
        assert_eq!(error.exit_code(), 3);
        let CliError::Partial { output, .. } = error else {
            panic!("expected partial output, got {error:?}");
        };
        let record: serde_json::Value =
            serde_json::from_str(output.trim_end()).expect("valid JSONL");
        assert_eq!(record["ok"], false);
        assert_eq!(record["status"], "missing");
    }

    #[tokio::test]
    async fn find_keeps_earlier_root_matches_when_a_later_root_fails() {
        let directory = temp_dir();
        std::fs::write(directory.path().join("alpha.rs"), b"fn main() {}\n").expect("write rs");
        let good = as_string(&directory);
        let missing = child(&directory, "does-not-exist");

        let error = run_find("*.rs", &[good, missing], true, 1, true)
            .await
            .expect_err("a missing root must fail the command");
        assert_eq!(error.exit_code(), 6);
        let CliError::Partial { output, .. } = error else {
            panic!("expected partial output, got {error:?}");
        };
        // JSONL stays valid line by line, with the good root's match.
        let names: Vec<String> = output
            .lines()
            .map(|line| {
                let record: serde_json::Value = serde_json::from_str(line).expect("valid JSONL");
                record["name"].as_str().expect("name").to_owned()
            })
            .collect();
        assert_eq!(names, ["alpha.rs"]);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn tree_and_du_skip_unreadable_subtrees() {
        use std::os::unix::fs::PermissionsExt as _;

        let directory = temp_dir();
        std::fs::write(directory.path().join("visible.txt"), b"abc").expect("write visible");
        let secret = directory.path().join("secret");
        std::fs::create_dir(&secret).expect("create secret dir");
        std::fs::write(secret.join("inner.txt"), b"hidden").expect("write inner");
        std::fs::set_permissions(&secret, std::fs::Permissions::from_mode(0o000))
            .expect("chmod secret dir");
        // A privileged test runner can still read mode-000 dirs; there
        // is then no unreadable subtree to exercise, so skip quietly.
        if std::fs::read_dir(&secret).is_ok() {
            std::fs::set_permissions(&secret, std::fs::Permissions::from_mode(0o755))
                .expect("restore secret dir");
            return;
        }

        let root = as_string(&directory);
        let tree_result = run_tree(&root, 2, true).await;
        let du_result = run_du(&root, 2, 0, true).await;
        std::fs::set_permissions(&secret, std::fs::Permissions::from_mode(0o755))
            .expect("restore secret dir");

        let tree_error = tree_result.expect_err("tree must report the unreadable subtree");
        assert_eq!(tree_error.exit_code(), 4);
        let CliError::Partial { output, .. } = tree_error else {
            panic!("expected partial tree output, got {tree_error:?}");
        };
        let document: serde_json::Value = serde_json::from_str(&output).expect("valid JSON");
        let errors = document["result"]["errors"]
            .as_array()
            .expect("errors array");
        assert_eq!(errors.len(), 1);
        assert!(
            errors[0]["path"]
                .as_str()
                .expect("path")
                .ends_with("secret")
        );
        let nodes = document["result"]["nodes"].as_array().expect("nodes array");
        assert!(
            nodes.iter().any(|node| node["name"] == "visible.txt"),
            "readable siblings must still be listed: {nodes:?}"
        );

        let du_error = du_result.expect_err("du must report the unreadable subtree");
        assert_eq!(du_error.exit_code(), 4);
        let CliError::Partial { output, .. } = du_error else {
            panic!("expected partial du output, got {du_error:?}");
        };
        let document: serde_json::Value = serde_json::from_str(&output).expect("valid JSON");
        assert_eq!(
            document["result"]["errors"]
                .as_array()
                .expect("errors")
                .len(),
            1
        );
        // The unreadable subtree contributes nothing: total is the
        // visible file only.
        assert_eq!(document["result"]["total"], 3);
    }

    #[test]
    fn cancellation_and_error_conversions() {
        let cancelled = CliError::Cancelled("stopped".to_owned());
        assert_eq!(cancelled.exit_code(), 1);
        assert_eq!(CliError::from(CoreError::Cancelled).exit_code(), 1);
        assert_eq!(
            CliError::from(CoreError::Operation("boom".to_owned())).exit_code(),
            3
        );
        assert_eq!(
            CliError::from(sovera_hash::HashError::InvalidChecksum("x".to_owned())).exit_code(),
            2
        );
        assert_eq!(
            CliError::from(sovera_hash::HashError::Io("x".to_owned())).exit_code(),
            3
        );
    }
}
