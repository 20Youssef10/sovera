// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

//! Companion host for the W-tier (WebAssembly) extension runtime (M5,
//! ADR-0017 D1/D2). The host process (`sovera-ext`) owns this binary:
//! frames (`u32` LE length + JSON, `sovera_ext::protocol`) arrive on
//! stdin, responses leave on stdout, and nothing else may be written to
//! stdout. All diagnostics go to stderr.
//!
//! Protocol v2 (ADR-0018 D2): a guest may exit `99` with one
//! `sovera_host_call` stdout line instead of a result. The companion
//! forwards it as a `HostCallFrame`, blocks reading the
//! `HostCallResultFrame` reply (the host's 5 s timeout + kill is the
//! backstop; there is no per-round timer here beyond the epoch deadline
//! computed from the remaining overall budget), then re-invokes the
//! guest with the resume payload. At most 8 host calls per invoke.
//!
//! Exit codes: `0` on `--help` or clean EOF on stdin (host closed the
//! protocol channel); `7` on fatal start-up errors, unknown arguments
//! and unrecoverable frame errors (the stable extension-error contract).
//! SIGTERM uses the default disposition: the host kills this process.

mod guest;

use guest::{GuestRuntime, InvokeOutcome, InvokeParams};
use serde_json::{json, Value};
use sovera_ext::protocol::{
    read_host_call_result_frame_std, read_request_std, write_frame_std, HostCallFrame, Request,
    Response, MAX_HOST_CALLS, MAX_RESUME_STATE_BYTES,
};
use sovera_ext::ExtError;
use std::io::{self, Read as _, Write as _};
use std::time::{Duration, Instant};

/// Exit code for extension errors, including an unavailable companion
/// (docs/07-terminal-spec.md, section 1).
const EXIT_EXTENSION_ERROR: i32 = 7;

/// Overall per-invoke budget spanning all protocol-v2 rounds (ADR-0018
/// D2). Each round's guest epoch deadline is the remaining slice.
const INVOKE_BUDGET: Duration = Duration::from_secs(5);

const USAGE: &str = "\
Usage: sovera-extwasm [--help]

WASM extension companion for SOVERA (ADR-0017).

Reads length-prefixed JSON frames from stdin and writes responses to
stdout. The only defined method is \"invoke\" with params
{ ext_id, wasm_path, payload }; the guest receives the payload as JSON
on stdin and its stdout is returned as the result. A guest may instead
write one {\"sovera_host_call\":{...}} line and exit 99 to request a host
call (protocol v2); the companion forwards it and resumes the guest
with the reply. Exits 0 at EOF.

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
                let _ = writeln!(
                    io::stderr().lock(),
                    "sovera-extwasm: unknown argument {other:?}\n{USAGE}"
                );
                return EXIT_EXTENSION_ERROR;
            }
        }
    }
    if help {
        let _ = writeln!(io::stdout().lock(), "{USAGE}");
        return 0;
    }

    let mut runtime = match GuestRuntime::new() {
        Ok(runtime) => runtime,
        Err(error) => {
            let _ = writeln!(io::stderr().lock(), "sovera-extwasm: {error}");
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
                let _ = writeln!(
                    io::stderr().lock(),
                    "sovera-extwasm: cannot read frame: {error}"
                );
                return EXIT_EXTENSION_ERROR;
            }
        };
        let response = handle(&mut runtime, &mut reader, &mut writer, &request);
        if let Err(error) = write_frame_std(&mut writer, &response) {
            let _ = writeln!(
                io::stderr().lock(),
                "sovera-extwasm: cannot write frame: {error}"
            );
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

/// Dispatch one request, driving protocol-v2 resume rounds inline.
/// Unknown methods and malformed invoke params are per-request errors;
/// the loop keeps serving afterwards.
///
/// Round loop (ADR-0018 D2): run the guest; on a host-call outcome,
/// forward a [`HostCallFrame`], block for its `HostCallResultFrame`
/// reply, then re-invoke with the merged resume payload — at most
/// [`MAX_HOST_CALLS`] host calls, all inside one [`INVOKE_BUDGET`]
/// window whose remaining ticks become each round's epoch deadline.
/// The companion enforces the call count, the `seq` range and the
/// `resume_state` size; strict `seq` monotonicity is the host client's
/// check (it owns the timeout/kill).
fn handle<R: io::Read, W: io::Write>(
    runtime: &mut GuestRuntime,
    reader: &mut R,
    writer: &mut W,
    request: &Request,
) -> Response {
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
    let _ = writeln!(
        io::stderr().lock(),
        "sovera-extwasm: invoke id={} ext={}",
        request.id,
        params.ext_id
    );

    let original = params.payload.clone();
    let mut payload = original.clone();
    let started = Instant::now();
    let mut host_calls: u64 = 0;
    loop {
        let elapsed = started.elapsed();
        if elapsed >= INVOKE_BUDGET {
            return Response::failure(request.id, "timeout");
        }
        let remaining = INVOKE_BUDGET - elapsed;
        // Epoch ticker cadence is 100 ms (guest.rs): ceil to ticks so a
        // sub-tick remainder still grants the guest one tick.
        let ticks = ((remaining.as_millis() + 99) / 100).max(1) as u64;

        let mut round = params.clone();
        round.payload = payload.clone();
        match runtime.invoke_with_deadline(&round, ticks) {
            Ok(InvokeOutcome::Result(result)) => {
                return Response::success(request.id, result);
            }
            Ok(InvokeOutcome::HostCall {
                seq,
                method,
                params: call_params,
                resume_state,
            }) => {
                if seq == 0 || seq > MAX_HOST_CALLS || host_calls >= MAX_HOST_CALLS {
                    return Response::failure(
                        request.id,
                        format!(
                            "protocol: invalid host call seq {seq} (call {} of max {MAX_HOST_CALLS})",
                            host_calls + 1
                        ),
                    );
                }
                if let Some(state) = &resume_state {
                    let len = serde_json::to_vec(state)
                        .map(|bytes| bytes.len())
                        .unwrap_or(usize::MAX);
                    if len > MAX_RESUME_STATE_BYTES {
                        return Response::failure(
                            request.id,
                            format!(
                                "protocol: resume_state of {len} bytes exceeds the {MAX_RESUME_STATE_BYTES} byte limit"
                            ),
                        );
                    }
                }
                host_calls += 1;

                let frame = HostCallFrame::new(
                    request.id,
                    params.ext_id.clone(),
                    seq,
                    method,
                    call_params,
                    resume_state.clone(),
                );
                if write_frame_std(&mut *writer, &frame).is_err() {
                    return Response::failure(request.id, "protocol: cannot write host call frame");
                }
                let reply = match read_host_call_result_frame_std(&mut *reader) {
                    Ok(reply) => reply,
                    Err(error) => {
                        return Response::failure(
                            request.id,
                            format!("protocol: cannot read host call result: {error}"),
                        );
                    }
                };
                if reply.id != request.id {
                    return Response::failure(
                        request.id,
                        format!(
                            "protocol: host call result id {} != request id {}",
                            reply.id, request.id
                        ),
                    );
                }
                let callback_result = if reply.ok {
                    reply.result.unwrap_or(Value::Null)
                } else {
                    json!({
                        "error": reply
                            .error
                            .unwrap_or_else(|| "host call denied".to_owned())
                    })
                };
                payload = json!({
                    "sovera": {
                        "stage": "resume",
                        "callback_result": callback_result,
                    },
                    "resume_state": resume_state.unwrap_or(Value::Null),
                    "original": original,
                });
            }
            Err(error) => return Response::failure(request.id, error.to_string()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::read_next_request;
    use serde_json::json;
    use sovera_ext::protocol::{read_response_std, write_frame_std, Request, Response};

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
