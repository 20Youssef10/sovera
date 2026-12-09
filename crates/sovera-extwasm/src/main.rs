// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

//! Companion host for the W-tier (WebAssembly) extension runtime (M5,
//! ADR-0017 D1/D2). The host process (`sovera-ext`) owns this binary:
//! frames (`u32` LE length + JSON, `sovera_ext::protocol`) arrive on
//! stdin, responses leave on stdout, and nothing else may be written to
//! stdout. All diagnostics go to stderr.
//!
//! Exit codes: `0` on `--help` or clean EOF on stdin (host closed the
//! protocol channel); `7` on fatal start-up errors, unknown arguments
//! and unrecoverable frame errors (the stable extension-error contract).
//! SIGTERM uses the default disposition: the host kills this process.

mod guest;

use guest::{GuestRuntime, InvokeParams};
use sovera_ext::ExtError;
use sovera_ext::protocol::{Request, Response, read_request_std, write_frame_std};
use std::io::{self, Read as _};

/// Exit code for extension errors, including an unavailable companion
/// (docs/07-terminal-spec.md, section 1).
const EXIT_EXTENSION_ERROR: i32 = 7;

const USAGE: &str = "\
Usage: sovera-extwasm [--help]

WASM extension companion for SOVERA (ADR-0017).

Reads length-prefixed JSON frames from stdin and writes responses to
stdout. The only defined method is \"invoke\" with params
{ ext_id, wasm_path, payload }; the guest receives the payload as JSON
on stdin and its stdout is returned as the result. Exits 0 at EOF.

Options:
  -h, --help  Print this help and exit 0";

fn main() {
    std::process::exit(entry());
}

fn entry() -> i32 {
    let mut help = false;
    for arg in std::env::args().skip(1) {
        match arg.as_str() {
            "--help" | "-h" => help = true,
            other => {
                eprintln!("sovera-extwasm: unknown argument {other:?}\n{USAGE}");
                return EXIT_EXTENSION_ERROR;
            }
        }
    }
    if help {
        println!("{USAGE}");
        return 0;
    }

    let mut runtime = match GuestRuntime::new() {
        Ok(runtime) => runtime,
        Err(error) => {
            eprintln!("sovera-extwasm: {error}");
            return EXIT_EXTENSION_ERROR;
        }
    };

    let stdin = io::stdin();
    let mut reader = stdin.lock();
    let stdout = io::stdout();
    let mut writer = stdout.lock();
    loop {
        let request = match read_next_request(&mut reader) {
            Ok(Some(request)) => request,
            Ok(None) => return 0,
            Err(error) => {
                eprintln!("sovera-extwasm: cannot read frame: {error}");
                return EXIT_EXTENSION_ERROR;
            }
        };
        let response = handle(&mut runtime, &request);
        if let Err(error) = write_frame_std(&mut writer, &response) {
            eprintln!("sovera-extwasm: cannot write frame: {error}");
            return EXIT_EXTENSION_ERROR;
        }
    }
}

/// Read the next request, distinguishing clean EOF from a frame.
///
/// `read_request_std` has no EOF signal: a clean close surfaces there as
/// a header-read protocol error. Peek one byte first — EOF before any
/// byte of a frame is the host's clean close (`Ok(None)`, exit 0);
/// otherwise chain the peeked byte back in front of the stream and let
/// the shared helper parse the whole frame. A partial frame still
/// errors inside the helper (exit 7), preserving the old semantics.
fn read_next_request<R: io::Read>(reader: &mut R) -> Result<Option<Request>, ExtError> {
    let mut first = [0u8; 1];
    loop {
        match reader.read(&mut first) {
            Ok(0) => return Ok(None),
            Ok(_) => break,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => {
                return Err(ExtError::Protocol(format!(
                    "frame header read failed: {error}"
                )));
            }
        }
    }
    let mut chained = io::Cursor::new(vec![first[0]]).chain(reader);
    read_request_std(&mut chained).map(Some)
}

/// Dispatch one request. Unknown methods and malformed invoke params are
/// per-request errors; the loop keeps serving afterwards.
fn handle(runtime: &mut GuestRuntime, request: &Request) -> Response {
    if request.method != "invoke" {
        return Response::failure(request.id, "unknown method");
    }
    let params: InvokeParams = match serde_json::from_value(request.params.clone()) {
        Ok(params) => params,
        Err(error) => {
            return Response::failure(request.id, format!("invalid invoke params: {error}"));
        }
    };
    // Log routing metadata only: never the payload.
    eprintln!(
        "sovera-extwasm: invoke id={} ext={}",
        request.id, params.ext_id
    );
    match runtime.invoke(&params) {
        Ok(result) => Response::success(request.id, result),
        Err(error) => Response::failure(request.id, error.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::read_next_request;
    use serde_json::json;
    use sovera_ext::protocol::{Request, Response, read_response_std, write_frame_std};

    #[test]
    fn shared_std_helpers_round_trip_frames() {
        let mut buffer = Vec::new();
        write_frame_std(
            &mut buffer,
            &Response::success(7, json!({ "echo": "sovera" })),
        )
        .expect("write response frame");
        let decoded = read_response_std(&mut &buffer[..]).expect("read response frame");
        assert_eq!(decoded, Response::success(7, json!({ "echo": "sovera" })));

        // EOF-peek wrapper: empty stream is a clean close, a framed
        // request parses through the shared helper.
        let mut empty: &[u8] = &[];
        assert!(read_next_request(&mut empty).expect("clean EOF").is_none());
        let mut buffer = Vec::new();
        write_frame_std(
            &mut buffer,
            &Request::new(3, "invoke", json!({ "ext_id": "dev.example.x" })),
        )
        .expect("write request frame");
        let mut cursor: &[u8] = &buffer;
        let request = read_next_request(&mut cursor)
            .expect("read request frame")
            .expect("one request frame");
        assert_eq!(request.id, 3);
        assert_eq!(request.method, "invoke");
    }
}
