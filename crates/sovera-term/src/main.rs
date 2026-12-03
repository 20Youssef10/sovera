// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

//! Entry point for the `sovera` multi-call binary.
//!
//! Argument parsing, help rendering and exit-code mapping live here; the
//! actual commands are implemented in the library so they stay testable.

use std::process::ExitCode;

use clap::{CommandFactory, Parser, Subcommand};
use sovera_term::{
    CliError, run_cp, run_du, run_find, run_grep, run_hash, run_ls, run_mkdir, run_mv, run_rename,
    run_rm, run_stat, run_tree, run_verify,
};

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
}

#[tokio::main]
async fn main() -> ExitCode {
    let cli = Cli::parse();

    let Some(command) = cli.command else {
        // No subcommand: show help on stderr and treat it as a usage error.
        let mut help = Cli::command().render_help().to_string();
        if !help.ends_with('\n') {
            help.push('\n');
        }
        eprint!("{help}");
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
    }
}

/// Prints a successful result or maps a failure onto the stable exit-code table.
fn emit(result: Result<String, CliError>) -> ExitCode {
    match result {
        Ok(output) => {
            print!("{output}");
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("{error}");
            exit_code(error.exit_code())
        }
    }
}

/// Converts a stable CLI exit code into a process status.
fn exit_code(code: i32) -> ExitCode {
    match u8::try_from(code) {
        Ok(code) => ExitCode::from(code),
        Err(_) => ExitCode::from(8),
    }
}
