// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

//! Entry point for the `sovera` multi-call binary.
//!
//! Argument parsing, help rendering and exit-code mapping live here; the
//! actual commands are implemented in the library so they stay testable.

use std::process::ExitCode;

use clap::{CommandFactory, Parser, Subcommand};
use sovera_term::run_ls;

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
        Command::Ls { path, json, all } => match run_ls(&path, all, json).await {
            Ok(output) => {
                print!("{output}");
                ExitCode::SUCCESS
            }
            Err(error) => {
                eprintln!("{error}");
                exit_code(error.exit_code())
            }
        },
    }
}

/// Converts a stable CLI exit code into a process status.
fn exit_code(code: i32) -> ExitCode {
    match u8::try_from(code) {
        Ok(code) => ExitCode::from(code),
        Err(_) => ExitCode::from(8),
    }
}
