// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

//! End-to-end tests for the `sovera-extwasm` companion binary.
//!
//! Each test spawns the built companion and speaks the frozen wire
//! contract through the shared `sovera_ext::protocol` helpers — the same
//! code the host uses. Guest modules are tiny WAT texts written to
//! `.wasm` files; the companion's wasmtime `wat` feature parses WAT
//! content regardless of extension.

use serde_json::json;
use sovera_ext::protocol::{Request, Response, read_response_std, write_frame_std};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

/// Handle to a spawned companion plus a background reader thread that
/// forwards decoded response frames over a channel, so tests can apply
/// receive timeouts instead of blocking forever on a wedged companion.
struct Companion {
    child: Child,
    stdin: ChildStdin,
    responses: mpsc::Receiver<Response>,
}

impl Companion {
    fn spawn() -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_sovera-extwasm"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn sovera-extwasm companion");
        let stdin = child.stdin.take().expect("companion stdin is piped");
        let stdout = child.stdout.take().expect("companion stdout is piped");
        let (sender, responses) = mpsc::channel();
        std::thread::spawn(move || {
            let mut reader = std::io::BufReader::new(stdout);
            while let Ok(response) = read_response_std(&mut reader) {
                if sender.send(response).is_err() {
                    break;
                }
            }
        });
        Self {
            child,
            stdin,
            responses,
        }
    }

    /// Send one request frame and wait for its response (20 s budget).
    fn request(&mut self, request: &Request) -> Response {
        self.request_within(request, Duration::from_secs(20))
    }

    /// Send one request frame and wait for its response within `timeout`.
    fn request_within(&mut self, request: &Request, timeout: Duration) -> Response {
        write_frame_std(&mut self.stdin, request).expect("write request frame");
        self.responses
            .recv_timeout(timeout)
            .expect("companion response within timeout")
    }
}

impl Drop for Companion {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
fn missing_wasm_reports_error() {
    let dir = tempfile::tempdir().expect("create tempdir");
    let missing = dir.path().join("missing.wasm");
    let mut companion = Companion::spawn();

    let response = companion.request(&Request::new(
        1,
        "invoke",
        json!({
            "ext_id": "dev.example.missing",
            "wasm_path": missing.to_string_lossy().into_owned(),
            "payload": { "hello": "sovera" }
        }),
    ));

    assert_eq!(response.id, 1);
    assert!(!response.ok);
    assert_eq!(response.result, None);
    let error = response.error.as_deref().expect("error message present");
    assert!(
        error.contains("cannot read wasm module"),
        "unexpected error: {error}"
    );
}

#[test]
fn unknown_method_is_rejected() {
    let mut companion = Companion::spawn();

    let response = companion.request(&Request::new(9, "nope", json!({})));

    assert_eq!(response.id, 9);
    assert!(!response.ok);
    assert_eq!(response.result, None);
    assert_eq!(response.error.as_deref(), Some("unknown method"));
}

/// Guest that never returns: branches to its own loop header forever.
const LOOP_WAT: &str =
    r#"(module (func (export "_start") (loop $loop (br_if $loop (i32.const 1)))))"#;

#[test]
fn infinite_loop_times_out_and_companion_stays_responsive() {
    let dir = tempfile::tempdir().expect("create tempdir");
    let wasm_path = dir.path().join("loop.wasm");
    std::fs::write(&wasm_path, LOOP_WAT).expect("write loop guest");
    let missing = dir.path().join("missing.wasm");
    let mut companion = Companion::spawn();

    // Epoch deadline is 50 ticks x 100 ms = ~5 s: the response must land
    // after roughly that long, must be an exact "timeout" error, and must
    // not hang the companion (the generous bounds absorb loaded CI
    // runners while still proving the epoch trap fired).
    let started = Instant::now();
    let response = companion.request_within(
        &Request::new(
            1,
            "invoke",
            json!({
                "ext_id": "dev.example.loop",
                "wasm_path": wasm_path.to_string_lossy().into_owned(),
                "payload": {}
            }),
        ),
        Duration::from_secs(20),
    );
    let elapsed = started.elapsed();
    assert_eq!(response.id, 1);
    assert!(!response.ok);
    assert_eq!(response.error.as_deref(), Some("timeout"));
    assert!(
        elapsed >= Duration::from_secs(4),
        "epoch timeout fired too early: {elapsed:?}"
    );
    assert!(
        elapsed < Duration::from_secs(10),
        "epoch timeout took too long: {elapsed:?}"
    );

    // The companion survived the trapped guest and still answers.
    let after = companion.request_within(
        &Request::new(
            2,
            "invoke",
            json!({
                "ext_id": "dev.example.missing",
                "wasm_path": missing.to_string_lossy().into_owned(),
                "payload": {}
            }),
        ),
        Duration::from_secs(5),
    );
    assert_eq!(after.id, 2);
    assert!(!after.ok);
}

/// Raw WASI guest: `fd_read` stdin into memory at offset 100 through the
/// iovec at offset 0 (nread reported at offset 8), then `fd_write` those
/// bytes to stdout through the iovec at offset 16.
const ECHO_WAT: &str = r#"
(module
  (import "wasi_snapshot_preview1" "fd_read"
    (func $fd_read (param i32 i32 i32 i32) (result i32)))
  (import "wasi_snapshot_preview1" "fd_write"
    (func $fd_write (param i32 i32 i32 i32) (result i32)))
  (memory (export "memory") 1)
  (func (export "_start")
    ;; iovec at 0: buffer 100, length 1000.
    (i32.store (i32.const 0) (i32.const 100))
    (i32.store (i32.const 4) (i32.const 1000))
    (drop (call $fd_read
      (i32.const 0) (i32.const 0) (i32.const 1) (i32.const 8)))
    ;; iovec at 16: buffer 100, length = nread loaded from offset 8.
    (i32.store (i32.const 16) (i32.const 100))
    (i32.store (i32.const 20) (i32.load (i32.const 8)))
    (drop (call $fd_write
      (i32.const 1) (i32.const 16) (i32.const 1) (i32.const 24)))
  )
)
"#;

#[test]
fn echo_guest_round_trips_payload() {
    let dir = tempfile::tempdir().expect("create tempdir");
    let wasm_path = dir.path().join("echo.wasm");
    std::fs::write(&wasm_path, ECHO_WAT).expect("write echo guest");
    let payload = json!({ "echo": "sovera", "n": 3 });
    let mut companion = Companion::spawn();

    let response = companion.request(&Request::new(
        5,
        "invoke",
        json!({
            "ext_id": "dev.example.echo",
            "wasm_path": wasm_path.to_string_lossy().into_owned(),
            "payload": payload
        }),
    ));

    assert_eq!(response.id, 5);
    assert!(response.ok);
    assert_eq!(response.error, None);
    assert_eq!(response.result, Some(payload));
}
