// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

//! Entry point for the `sovera` multi-call binary.
//!
//! Argument parsing, help rendering and exit-code mapping live here; the
//! actual commands are implemented in the library so they stay testable.
//!
//! # argv dispatch: TTY versus pipe
//!
//! When a subcommand is present, dispatch is explicit by name: the thirteen
//! scriptable commands, the `ext`/`doctor`/`archive` commands and the two
//! terminal commands ([`Command::Tui`] and [`Command::Pick`]) are dispatched
//! without inspecting stdin, so no existing subcommand ever opens a TUI.
//! When no subcommand is present, both ends decide: only when stdin
//! *and* stdout are interactive terminals does the full-screen TUI
//! launch at the current directory; a pipe or redirect on either end
//! keeps the historical scriptable behaviour — help on stderr and
//! exit status 2, which the non-TTY CI smoke test relies on (audit
//! M-13: escape codes must never be written into a redirected
//! stdout). The explicit `tui` subcommand applies the same guard.

use std::error::Error;
use std::io::IsTerminal;
use std::process::ExitCode;

use clap::{CommandFactory, Parser, Subcommand};
use sovera_core::MountTable;
use sovera_term::{
    CliError, run_archive_extract, run_archive_list, run_cp, run_doctor, run_du, run_ext_disable,
    run_ext_enable, run_ext_info, run_ext_install, run_ext_install_registry, run_ext_invoke,
    run_ext_list, run_ext_registry_install, run_ext_registry_verify, run_ext_remove,
    run_ext_update, run_find, run_grep, run_hash, run_ls, run_mkdir, run_mv, run_rename, run_rm,
    run_stat, run_tree, run_verify,
};
use sovera_tui::{TuiError, TuiOutcome};
use sovera_vfs::VfsPath;

/// SOVERA file manager: scriptable terminal interface.
#[derive(Debug, Parser)]
#[command(
    name = "sovera",
    version,
    about = "SOVERA file manager: scriptable terminal interface"
)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// List the contents of a directory.
    Ls {
        /// Path to list, as an OS path or a sovera://local/... URI.
        path: String,

        /// Emit the versioned JSON document instead of human-readable lines.
        #[arg(long)]
        json: bool,

        /// Include hidden entries (names starting with a dot).
        #[arg(short = 'a', long)]
        all: bool,
    },

    /// Render a directory tree.
    Tree {
        /// Root directory to walk.
        path: String,

        /// Number of descendant generations to include (0 = direct children).
        #[arg(long, default_value_t = 3)]
        depth: usize,

        /// Emit the versioned JSON document instead of human-readable lines.
        #[arg(long)]
        json: bool,
    },

    /// Report metadata for one path.
    Stat {
        /// Path to inspect.
        path: String,

        /// Emit the versioned JSON document instead of human-readable lines.
        #[arg(long)]
        json: bool,
    },

    /// Report disk usage, largest directory first.
    Du {
        /// Root directory to measure.
        path: String,

        /// Number of descendant generations to include (0 = direct children).
        #[arg(long, default_value_t = 3)]
        depth: usize,

        /// Maximum number of rows; 0 means no limit.
        #[arg(long, default_value_t = 20)]
        top: usize,

        /// Emit the versioned JSON document instead of human-readable lines.
        #[arg(long)]
        json: bool,
    },

    /// Find entries by name, fuzzy or glob.
    Find {
        /// Pattern to match; a glob when --glob is set, otherwise fuzzy.
        pattern: String,

        /// Root directory to search; repeat for multiple roots.
        #[arg(long = "root", value_name = "ROOT", required = true)]
        roots: Vec<String>,

        /// Treat the pattern as a shell-style name glob.
        #[arg(long)]
        glob: bool,

        /// Number of descendant generations to search (0 = direct children).
        #[arg(long, default_value_t = 3)]
        max_depth: usize,

        /// Emit one JSON object per match instead of human-readable lines.
        #[arg(long)]
        jsonl: bool,
    },

    /// Search file contents with a regular expression.
    Grep {
        /// Regular expression to match.
        pattern: String,

        /// Root directory to search.
        root: String,

        /// Number of descendant generations to search (0 = direct children).
        #[arg(long, default_value_t = 3)]
        max_depth: usize,

        /// Emit one JSON object per match instead of human-readable lines.
        #[arg(long)]
        jsonl: bool,
    },

    /// Copy one or more sources into a destination.
    Cp {
        /// Destination file or directory.
        dst: String,

        /// Source file to copy; repeat for multiple sources.
        #[arg(long = "source", value_name = "SOURCE", required = true)]
        sources: Vec<String>,

        /// Conflict policy: skip, overwrite, rename or compare.
        #[arg(long, default_value = "overwrite")]
        policy: String,

        /// Print the planned actions without writing anything.
        #[arg(long)]
        dry_run: bool,

        /// Emit the versioned JSON document instead of human-readable lines.
        #[arg(long)]
        json: bool,
    },

    /// Move one or more sources into a destination.
    Mv {
        /// Destination file or directory.
        dst: String,

        /// Source entry to move; repeat for multiple sources.
        #[arg(long = "source", value_name = "SOURCE", required = true)]
        sources: Vec<String>,

        /// Conflict policy: skip, overwrite, rename or compare.
        #[arg(long, default_value = "overwrite")]
        policy: String,

        /// Print the planned actions without writing anything.
        #[arg(long)]
        dry_run: bool,

        /// Emit the versioned JSON document instead of human-readable lines.
        #[arg(long)]
        json: bool,
    },

    /// Remove one or more paths, to the trash or permanently.
    Rm {
        /// Paths to remove.
        #[arg(value_name = "PATH", required = true)]
        paths: Vec<String>,

        /// Delete immediately instead of moving to the recycle bin.
        #[arg(long)]
        permanent: bool,

        /// Print the planned actions without writing anything.
        #[arg(long)]
        dry_run: bool,

        /// Emit the versioned JSON document instead of human-readable lines.
        #[arg(long)]
        json: bool,
    },

    /// Create one or more directories.
    Mkdir {
        /// Directories to create.
        #[arg(value_name = "PATH", required = true)]
        paths: Vec<String>,

        /// Create missing parents and accept existing directories.
        #[arg(long)]
        parents: bool,

        /// Print the planned actions without writing anything.
        #[arg(long)]
        dry_run: bool,

        /// Emit the versioned JSON document instead of human-readable lines.
        #[arg(long)]
        json: bool,
    },

    /// Rename one entry in place.
    Rename {
        /// Current path.
        from: String,

        /// New path.
        to: String,

        /// Print the planned action without writing anything.
        #[arg(long)]
        dry_run: bool,

        /// Emit the versioned JSON document instead of human-readable lines.
        #[arg(long)]
        json: bool,
    },

    /// Hash files, optionally comparing against a checksum file.
    Hash {
        /// Algorithm: xxh3, sha256, sha1, md5 or blake3.
        #[arg(long, default_value = "xxh3")]
        algorithm: String,

        /// Checksum file whose digests are compared with each path.
        #[arg(long = "verify", value_name = "FILE")]
        verify_file: Option<String>,

        /// Emit one JSON object per file instead of checksum lines.
        #[arg(long)]
        jsonl: bool,

        /// Files to hash.
        #[arg(value_name = "PATH", required = true)]
        paths: Vec<String>,
    },

    /// Verify every entry of a checksum file against files under a directory.
    Verify {
        /// Base directory used to resolve checksum file names.
        path: String,

        /// Checksum file to verify.
        hashfile: String,

        /// Emit one JSON object per entry instead of human-readable lines.
        #[arg(long)]
        jsonl: bool,
    },

    /// Manage installed extensions (list, install, update, enable, remove).
    Ext {
        #[command(subcommand)]
        action: ExtAction,
    },

    /// Report whether the sovera-extwasm companion is available.
    Doctor {
        /// Emit the versioned JSON report instead of human-readable lines.
        #[arg(long)]
        json: bool,
    },

    /// List or extract a local archive file.
    Archive {
        #[command(subcommand)]
        action: ArchiveAction,
    },

    /// Launch the full-screen terminal interface at PATH (default ".").
    Tui {
        /// Directory to open; defaults to the current directory.
        #[arg(default_value = ".")]
        path: String,
    },

    /// Interactive path picker that prints chosen paths to stdout.
    Pick {
        /// Allow more than one selection; otherwise only the first is used.
        #[arg(long)]
        multi: bool,

        /// Restrict the picker to directories.
        #[arg(long)]
        dir: bool,
    },
}

/// Extension-manager subcommands (`sovera ext ...`).
#[derive(Debug, Subcommand)]
enum ExtAction {
    /// List installed extensions.
    List {
        /// Emit the versioned JSON document instead of human-readable lines.
        #[arg(long)]
        json: bool,
    },

    /// Show details for one installed extension.
    Info {
        /// Extension id, for example `dev.example.tagger`.
        id: String,

        /// Emit the versioned JSON document instead of human-readable lines.
        #[arg(long)]
        json: bool,
    },

    /// Install an extension from a directory (or its sovera.toml).
    ///
    /// Without `--yes-grant-all` it only prints the manifest
    /// capabilities and installs nothing (the same print-and-stop
    /// preview as the registry install paths); with it, the extension
    /// is installed, every scoped manifest capability is granted and
    /// it is enabled. `--dry-run` never installs or grants.
    Install {
        /// Source directory, or path to its sovera.toml.
        path: String,

        /// Print the planned install without copying or granting anything.
        #[arg(long)]
        dry_run: bool,

        /// Grant the manifest capabilities and enable the extension.
        #[arg(long)]
        yes_grant_all: bool,

        /// Emit the versioned JSON document instead of human-readable lines.
        #[arg(long)]
        json: bool,
    },

    /// Disable one installed extension.
    Disable {
        /// Extension id.
        id: String,

        /// Emit the versioned JSON document instead of human-readable lines.
        #[arg(long)]
        json: bool,
    },

    /// Enable one installed extension.
    Enable {
        /// Extension id.
        id: String,

        /// Emit the versioned JSON document instead of human-readable lines.
        #[arg(long)]
        json: bool,
    },

    /// Remove one installed extension.
    Remove {
        /// Extension id.
        id: String,

        /// Emit the versioned JSON document instead of human-readable lines.
        #[arg(long)]
        json: bool,
    },

    /// Update an installed extension from a source directory.
    ///
    /// The new code is installed either way. With `--yes-grant-all`,
    /// newly requested scopes are granted and the previous enabled
    /// state is restored; without it, no new scopes are granted
    /// (reported as needing a regrant) and the updated extension is
    /// left disabled until you grant and enable it again.
    Update {
        /// Source directory, or path to its sovera.toml.
        path: String,

        /// Print the planned update without replacing anything.
        #[arg(long)]
        dry_run: bool,

        /// Grant newly requested capability scopes and restore the
        /// previous enabled state.
        #[arg(long)]
        yes_grant_all: bool,

        /// Emit the versioned JSON document instead of human-readable lines.
        #[arg(long)]
        json: bool,
    },

    /// Run an installed extension through the gateway.
    ///
    /// The extension must be enabled and granted for every host call
    /// it makes (deny by default, audited); `--payload` is JSON text
    /// for the JS/WASM tiers (Lua scripts take no payload).
    Invoke {
        /// Extension id, for example `dev.example.tagger`.
        id: String,

        /// Invoke payload as JSON text.
        #[arg(long, default_value = "null", value_name = "JSON")]
        payload: String,

        /// Emit the versioned JSON document instead of human-readable lines.
        #[arg(long)]
        json: bool,
    },

    /// Verify a signed registry index and list its entries.
    Registry {
        #[command(subcommand)]
        action: RegistryAction,
    },

    /// Install an extension from a signed registry index.
    ///
    /// Verifies the index signature against the pinned pubkey, then
    /// installs the entry's package (a local path or `file://` URL;
    /// http(s) URLs are not fetched in this build). Without
    /// `--yes-grant-all` it only prints the entry's capabilities and
    /// installs nothing; with it, the manifest capabilities are granted
    /// and the extension is enabled, mirroring `ext install`.
    InstallRegistry {
        /// Signed index file (64-byte signature followed by index JSON).
        index: String,

        /// Registry entry id to install.
        id: String,

        /// Grant the manifest capabilities and enable the extension.
        #[arg(long)]
        yes_grant_all: bool,

        /// Emit the versioned JSON document instead of human-readable lines.
        #[arg(long)]
        json: bool,
    },
}

/// Registry subcommands (`sovera ext registry ...`).
#[derive(Debug, Subcommand)]
enum RegistryAction {
    /// Verify a signed index against the pinned pubkey and list its entries.
    ///
    /// Signature failure exits 4; an unconfigured pinned key exits 5.
    Verify {
        /// Signed index file (64-byte signature followed by index JSON).
        file: String,

        /// Emit the versioned JSON document instead of human-readable lines.
        #[arg(long)]
        json: bool,
    },

    /// Fetch a signed index and install one entry from it.
    ///
    /// The index is fetched over https (cleartext http is refused),
    /// verified against the pinned pubkey and cached. Without
    /// `--yes-grant-all` it only prints the entry's capabilities and
    /// installs nothing; with it, the package is installed, its scoped
    /// capabilities are granted, and it is enabled — mirroring
    /// `ext install`. For a local signed-index file, use
    /// `ext install-registry` instead.
    Install {
        /// Registry index URL (https://…).
        index_url: String,

        /// Registry entry id to install.
        id: String,

        /// Grant the manifest capabilities and enable the extension.
        #[arg(long)]
        yes_grant_all: bool,

        /// Emit the versioned JSON document instead of human-readable lines.
        #[arg(long)]
        json: bool,
    },
}

/// Archive subcommands (`sovera archive ...`).
#[derive(Debug, Subcommand)]
enum ArchiveAction {
    /// List the entries of a local archive file.
    List {
        /// Local archive file to list.
        file: String,

        /// Emit the versioned JSON document instead of human-readable lines.
        #[arg(long)]
        json: bool,
    },

    /// Extract a local archive file into a destination directory.
    Extract {
        /// Local archive file to extract.
        file: String,

        /// Destination directory (created when missing).
        dest: String,

        /// Replace existing files in the destination. Without this flag
        /// extraction refuses to overwrite anything (audit M-16).
        #[arg(long)]
        overwrite: bool,

        /// Emit the versioned JSON document instead of human-readable lines.
        #[arg(long)]
        json: bool,
    },
}

#[tokio::main]
async fn main() -> ExitCode {
    let cli = Cli::parse();

    let Some(command) = cli.command else {
        // No subcommand: only a terminal on *both* stdin and stdout
        // opens the TUI at the current directory (audit M-13); any
        // pipe/redirect keeps the scriptable behaviour (help on stderr,
        // usage status 2) so CI's non-TTY smoke test is unaffected and
        // no escape codes land in a redirected stream.
        if std::io::stdin().is_terminal() && std::io::stdout().is_terminal() {
            return launch_tui(".");
        }
        let mut help = Cli::command().render_help().to_string();
        if !help.ends_with('\n') {
            help.push('\n');
        }
        print_stderr_text(&help);
        return ExitCode::from(2);
    };

    match command {
        Command::Ls { path, json, all } => emit(run_ls(&path, all, json).await),
        Command::Tree { path, depth, json } => emit(run_tree(&path, depth, json).await),
        Command::Stat { path, json } => emit(run_stat(&path, json).await),
        Command::Du {
            path,
            depth,
            top,
            json,
        } => emit(run_du(&path, depth, top, json).await),
        Command::Find {
            pattern,
            roots,
            glob,
            max_depth,
            jsonl,
        } => emit(run_find(&pattern, &roots, glob, max_depth, jsonl).await),
        Command::Grep {
            pattern,
            root,
            max_depth,
            jsonl,
        } => emit(run_grep(&pattern, &root, max_depth, jsonl).await),
        Command::Cp {
            dst,
            sources,
            policy,
            dry_run,
            json,
        } => emit(run_cp(&sources, &dst, &policy, dry_run, json).await),
        Command::Mv {
            dst,
            sources,
            policy,
            dry_run,
            json,
        } => emit(run_mv(&sources, &dst, &policy, dry_run, json).await),
        Command::Rm {
            paths,
            permanent,
            dry_run,
            json,
        } => emit(run_rm(&paths, permanent, dry_run, json).await),
        Command::Mkdir {
            paths,
            parents,
            dry_run,
            json,
        } => emit(run_mkdir(&paths, parents, dry_run, json).await),
        Command::Rename {
            from,
            to,
            dry_run,
            json,
        } => emit(run_rename(&from, &to, dry_run, json).await),
        Command::Hash {
            algorithm,
            verify_file,
            jsonl,
            paths,
        } => emit(run_hash(&paths, &algorithm, verify_file.as_deref(), jsonl).await),
        Command::Verify {
            path,
            hashfile,
            jsonl,
        } => emit(run_verify(&path, &hashfile, jsonl).await),
        Command::Ext { action } => match action {
            ExtAction::List { json } => emit(run_ext_list(json)),
            ExtAction::Info { id, json } => emit(run_ext_info(&id, json)),
            ExtAction::Install {
                path,
                dry_run,
                yes_grant_all,
                json,
            } => emit(run_ext_install(&path, dry_run, yes_grant_all, json)),
            ExtAction::Disable { id, json } => emit(run_ext_disable(&id, json)),
            ExtAction::Enable { id, json } => emit(run_ext_enable(&id, json)),
            ExtAction::Remove { id, json } => emit(run_ext_remove(&id, json)),
            ExtAction::Update {
                path,
                dry_run,
                yes_grant_all,
                json,
            } => emit(run_ext_update(&path, dry_run, yes_grant_all, json)),
            ExtAction::Invoke { id, payload, json } => {
                emit(run_ext_invoke(&id, &payload, json).await)
            }
            ExtAction::Registry { action } => match action {
                RegistryAction::Verify { file, json } => emit(run_ext_registry_verify(&file, json)),
                RegistryAction::Install {
                    index_url,
                    id,
                    yes_grant_all,
                    json,
                } => emit(run_ext_registry_install(
                    &index_url,
                    &id,
                    yes_grant_all,
                    json,
                )),
            },
            ExtAction::InstallRegistry {
                index,
                id,
                yes_grant_all,
                json,
            } => emit(run_ext_install_registry(&index, &id, yes_grant_all, json)),
        },
        Command::Doctor { json } => emit(run_doctor(json)),
        Command::Archive { action } => match action {
            ArchiveAction::List { file, json } => emit(run_archive_list(&file, json).await),
            ArchiveAction::Extract {
                file,
                dest,
                overwrite,
                json,
            } => emit(run_archive_extract(&file, &dest, overwrite, json).await),
        },
        Command::Tui { path } => launch_tui(&path),
        Command::Pick { multi, dir } => run_pick(multi, dir),
    }
}

/// Parses `path` and launches the full-screen TUI, mapping failures onto the
/// stable exit-code table.
///
/// Every successful outcome (`Quit`, `Cancelled`, `Continue` or `Selected`)
/// ends the invocation cleanly with status 0.
fn launch_tui(path: &str) -> ExitCode {
    // The full-screen UI needs a real terminal on both ends: with
    // stdout redirected it would write escape codes into the target
    // file/pipe instead of a display (audit M-13). Applies to the
    // explicit `tui` subcommand and the bare-`sovera` launch alike.
    if !(std::io::stdin().is_terminal() && std::io::stdout().is_terminal()) {
        return emit_err(CliError::Usage(
            "the TUI requires a terminal on stdin and stdout".to_owned(),
        ));
    }
    let root = match VfsPath::parse(path) {
        Ok(root) => root,
        Err(error) => return emit_err(CliError::from(error)),
    };
    emit_tui_outcome(sovera_tui::run_with_mounts(root, launch_mounts()))
}

/// Mount table for interactive launches (TUI and picker).
///
/// Built the same way the `archive` commands build theirs
/// (`MountTable::with_local_backend()` as the base — see
/// `mount_backend` in the archive module, which then registers one
/// mounted archive): interactive launches carry no mount-spec
/// argument, so there is no archive file to register and only the
/// local scheme resolves here. Archive/SAF roots therefore fail
/// closed with a typed backend error in the TUI rather than being
/// misread as OS paths, until a mount-spec launch argument exists.
fn launch_mounts() -> MountTable {
    MountTable::with_local_backend()
}

/// Runs the directory picker and prints each chosen path on its own line.
///
/// An empty selection or cancellation returns status 1 (nnn-style); a
/// non-empty selection returns 0. Without `--multi` only the first selection
/// is honoured.
fn run_pick(multi: bool, dir: bool) -> ExitCode {
    let root = match VfsPath::parse(".") {
        Ok(root) => root,
        Err(error) => return emit_err(CliError::from(error)),
    };
    let outcome = if dir {
        sovera_tui::run_picker_dirs_only_with_mounts(root, launch_mounts())
    } else {
        sovera_tui::run_picker_with_mounts(root, launch_mounts())
    };
    match outcome {
        Ok(Some(paths)) if !paths.is_empty() => {
            let shown = if multi { &paths[..] } else { &paths[..1] };
            let mut text = String::new();
            for path in shown {
                text.push_str(path.as_str());
                text.push('\n');
            }
            write_stdout(&text)
        }
        Ok(_) => ExitCode::from(1),
        Err(error) => emit_tui_error(&error),
    }
}

/// Prints a successful result or maps a failure onto the stable exit-code table.
///
/// A [`CliError::Partial`] still prints its (complete) output first,
/// then the inner error, exiting with the inner code — failures that
/// are reported in-band (journal failures, verification mismatches,
/// diagnostics) keep their output but never exit 0 (audit H-15).
fn emit(result: Result<String, CliError>) -> ExitCode {
    match result {
        Ok(output) => write_stdout(&output),
        Err(CliError::Partial { output, error }) => {
            let written = write_stdout(&output);
            if written == ExitCode::SUCCESS {
                emit_err(*error)
            } else {
                written
            }
        }
        Err(error) => emit_err(error),
    }
}

/// Writes `text` to a locked stdout without ever panicking (audit
/// M-12): a consumer that closed the pipe early (`| head -1`) is a
/// quiet [`CliError::Io`] exit (3) with no panic message; any other
/// write failure is reported through the usual error path.
fn write_stdout(text: &str) -> ExitCode {
    use std::io::Write as _;
    let stdout = std::io::stdout();
    let mut locked = stdout.lock();
    match locked
        .write_all(text.as_bytes())
        .and_then(|()| locked.flush())
    {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) if error.kind() == std::io::ErrorKind::BrokenPipe => exit_code(3),
        Err(error) => emit_err(CliError::Io(format!("writing stdout: {error}"))),
    }
}

/// Writes `text` to stderr, ignoring every failure: diagnostics must
/// never panic, even when stderr itself is a closed pipe (audit M-12).
fn print_stderr_text(text: &str) {
    use std::io::Write as _;
    let stderr = std::io::stderr();
    let mut locked = stderr.lock();
    let _ = locked.write_all(text.as_bytes());
    let _ = locked.flush();
}

/// Prints a [`CliError`] and converts its stable code into a process status.
fn emit_err(error: CliError) -> ExitCode {
    print_stderr_text(&format!("{error}\n"));
    exit_code(error.exit_code())
}

/// Turns a TUI invocation result into a process status; any successful outcome
/// is a clean exit, failures go through [`emit_tui_error`].
fn emit_tui_outcome(result: Result<TuiOutcome, TuiError>) -> ExitCode {
    match result {
        Ok(_) => ExitCode::SUCCESS,
        Err(error) => emit_tui_error(&error),
    }
}

/// Prints a TUI failure and maps it onto the stable CLI exit-code table.
fn emit_tui_error(error: &TuiError) -> ExitCode {
    let cli_error = tui_to_cli_error(error);
    print_stderr_text(&format!("{cli_error}\n"));
    exit_code(cli_error.exit_code())
}

/// Converts an opaque TUI error into a [`CliError`].
///
/// `sovera-tui` owns its `TuiError` variants, so this crate deliberately does
/// not pattern-match them. Instead the standard error source chain is walked:
/// an underlying [`std::io::Error`] becomes [`CliError::Io`] (exit 3) and any
/// other terminal-backend failure becomes [`CliError::Backend`] (exit 5).
fn tui_to_cli_error(error: &TuiError) -> CliError {
    let mut current: Option<&(dyn Error + 'static)> = Some(error as &(dyn Error + 'static));
    while let Some(source) = current {
        if let Some(io_error) = source.downcast_ref::<std::io::Error>() {
            return CliError::Io(io_error.to_string());
        }
        current = source.source();
    }
    CliError::Backend(error.to_string())
}

/// Converts a stable CLI exit code into a process status.
fn exit_code(code: i32) -> ExitCode {
    match u8::try_from(code) {
        Ok(code) => ExitCode::from(code),
        Err(_) => ExitCode::from(8),
    }
}
