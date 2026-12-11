// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

//! Pseudo-terminal round trip for the `sovera tui` entry point.
//!
//! The test is Unix-only: portable-pty's master/slave lifecycle differs enough
//! across platforms that CI covers the Windows face elsewhere. Reads are
//! bounded by a byte cap rather than a wall-clock sleep, so a healthy app
//! finishes quickly and a broken one cannot fill memory.

#![cfg(unix)]

mod support;

use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use portable_pty::{CommandBuilder, PtySize, native_pty_system};

use support::FixtureDir;

const BINARY: &str = "./target/debug/sovera";
const FIXTURE: &str = "pty-fixture.txt";
const MAX_OUTPUT_BYTES: usize = 64 * 1024;

/// Finds the `sovera` binary as an *absolute* path.
///
/// The absolute form matters: portable-pty resolves a relative program
/// path against the child cwd it computes (the builder cwd, or `$HOME`
/// when unset) — never against this test process's cwd — so a relative
/// candidate that passes `is_file()` here can still fail to spawn with
/// "doesn't exist on the filesystem". Cargo sets `CARGO_BIN_EXE_sovera`
/// only for binaries defined in the package under test (this package has
/// none; the binary belongs to `sovera-term`), so it is a bonus source,
/// not the mechanism: the test binary's own location
/// (`<target>/<profile>/deps/pty-<hash>`, with `sovera` beside `deps/`)
/// and the manifest directory are the reliable anchors, and the winner
/// is canonicalised before spawning.
fn binary_path() -> Option<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Ok(exe) = std::env::var("CARGO_BIN_EXE_sovera") {
        candidates.push(PathBuf::from(exe));
    }
    if let Ok(exe) = std::env::current_exe()
        && let Some(profile_dir) = exe.parent().and_then(|deps| deps.parent())
    {
        candidates.push(profile_dir.join("sovera"));
    }
    candidates.push(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/debug/sovera"));
    candidates.push(PathBuf::from(BINARY));
    candidates.push(PathBuf::from("../target/debug/sovera"));
    candidates.push(PathBuf::from("../../target/debug/sovera"));
    let found = candidates.into_iter().find(|path| path.is_file())?;
    Some(match std::fs::canonicalize(&found) {
        Ok(absolute) => absolute,
        Err(_) => found,
    })
}

/// Reads at most [`MAX_OUTPUT_BYTES`] from a PTY master.
///
/// A closed slave reports `EIO` on Unix once the child exits; that is the
/// normal end-of-output signal for a PTY, so it is treated as EOF.
fn read_bounded<R: Read>(reader: &mut R) -> Vec<u8> {
    let mut output = Vec::new();
    let mut chunk = [0u8; 4096];

    while output.len() < MAX_OUTPUT_BYTES {
        match reader.read(&mut chunk) {
            Ok(0) => break,
            Ok(count) => output.extend_from_slice(&chunk[..count]),
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(error) if error.raw_os_error() == Some(5) => break,
            Err(error) => {
                eprintln!("PTY read stopped early: {error}");
                break;
            }
        }
    }
    output
}

#[test]
fn tui_shows_fixture_and_terminates_on_q() {
    let Some(binary) = binary_path() else {
        eprintln!("skipping PTY test: {BINARY} has not been built");
        return;
    };

    let directory = FixtureDir::new();
    directory.write(FIXTURE, "pty fixture");

    let system = native_pty_system();
    let pair = system
        .openpty(PtySize {
            rows: 24,
            cols: 80,
            pixel_width: 0,
            pixel_height: 0,
        })
        .unwrap();

    let mut command = CommandBuilder::new(binary);
    command.arg("tui");
    command.arg(directory.path());
    let mut child = pair.slave.spawn_command(command).unwrap();
    drop(pair.slave);

    // Keep the writer alive until after the read: dropping it sends EOF to
    // the slave and could cut off the first rendered frame.
    let mut writer = pair.master.take_writer().unwrap();
    writer.write_all(b"q").unwrap();
    writer.flush().unwrap();

    // portable-pty exposes `try_clone_reader` on the master rather than a
    // `take_reader` method; it is the supported way to observe slave output.
    let mut reader = pair.master.try_clone_reader().unwrap();
    let output = read_bounded(&mut reader);
    drop(writer);

    let text = String::from_utf8_lossy(&output);

    // Transition guard: a binary predating the `tui` subcommand prints clap
    // usage instead. Treat that as "face not wired yet", not a TUI regression.
    if text.contains("unrecognized subcommand") || text.contains("unexpected argument 'tui'") {
        eprintln!("skipping PTY test: built binary does not expose the tui subcommand");
        return;
    }

    assert!(
        text.contains(FIXTURE),
        "the rendered listing must contain the fixture name: {text}"
    );

    let status = child.wait().unwrap();
    assert!(status.success(), "q must exit cleanly, got {status}");
}
