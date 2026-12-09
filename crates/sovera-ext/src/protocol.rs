// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

//! Wire protocol between the host and the `sovera-extwasm` companion
//! (ADR-0017 D1/D2): one JSON [`Request`] in, one JSON [`Response`] out,
//! per frame. This module is the shared definition — the companion
//! workstream builds against these exact types and helpers.
//!
//! Framing: a `u32` little-endian length prefix followed by that many
//! bytes of UTF-8 JSON. Frames are capped at [`MAX_FRAME_BYTES`]
//! (16 MiB); a larger or truncated frame is a protocol error, never a
//! partial read. Blocking `std::io` helpers serve the companion;
//! Tokio-async helpers serve [`crate::WasmClient`].
//!
//! # Protocol v2: resumable guest → host callbacks (ADR-0018 D2)
//!
//! A wasmtime invocation cannot be paused mid-flight and WASI stdout is
//! the result channel, so guest→host calls are two-phase and resumable:
//!
//! 1. The guest either exits `0` with its final result JSON on stdout
//!    (the v1 path, unchanged), **or** writes exactly one stdout line
//!    `{"sovera_host_call":{seq,method,params[,resume_state]}}` and exits
//!    with status `99`.
//! 2. The companion turns that into a [`HostCallFrame`] to the host
//!    (same framing, correlation `id` of the invoke request).
//! 3. [`crate::WasmClient`] validates the frame (strictly increasing
//!    `seq` ≤ [`MAX_HOST_CALLS`], `resume_state` ≤
//!    [`MAX_RESUME_STATE_BYTES`] serialised), dispatches it through the
//!    configured [`crate::wasm_client::HostCallHandler`] (the capability
//!    gateway in production) and replies with a [`HostCallResultFrame`].
//! 4. The companion re-invokes the guest fresh with the merged payload
//!    `{"sovera":{"stage":"resume","callback_result":…},
//!    "resume_state":…, "original":…}` and the loop repeats, at most
//!    [`MAX_HOST_CALLS`] host calls per invoke, inside one overall 5 s
//!    budget spanning all rounds.
//!
//! Guest authoring rules: guests must be stateless/resumable — all
//! continuation state travels in `resume_state`, echoed back next round.
//! A malformed round (exit `99` without the single host-call line,
//! exit `0` carrying a `sovera_host_call` payload, more than one stdout
//! line) fails the invoke with a `protocol:` error. Denied or unknown
//! methods come back inside the resume payload as
//! `{"error": …}` under `callback_result`, not as invoke failures.
//!
//! Frames on the companion→host stream are discriminated by shape:
//! [`HostCallFrame`] carries `ext_id`/`seq`/`method`, [`Response`]
//! carries `ok` — see [`decode_companion_frame`].

use std::io::{Read, Write};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

use crate::manager::ExtError;

/// Maximum frame payload, in bytes (16 MiB).
pub const MAX_FRAME_BYTES: usize = 16 * 1024 * 1024;

/// Maximum guest→host calls per invoke (protocol v2, ADR-0018 D2).
pub const MAX_HOST_CALLS: u64 = 8;

/// Maximum serialised `resume_state` payload per host call, in bytes
/// (256 KiB, protocol v2).
pub const MAX_RESUME_STATE_BYTES: usize = 256 * 1024;

/// One host → companion request.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Request {
    /// Correlation id, echoed back in the matching [`Response`].
    pub id: u64,
    /// Method name, for example `invoke`.
    pub method: String,
    /// Method parameters as JSON.
    pub params: Value,
}

impl Request {
    /// Builds a request.
    pub fn new(id: u64, method: impl Into<String>, params: Value) -> Self {
        Self {
            id,
            method: method.into(),
            params,
        }
    }
}

/// One companion → host response.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Response {
    /// Correlation id of the matching [`Request`].
    pub id: u64,
    /// Whether the call succeeded.
    pub ok: bool,
    /// Result payload when `ok` (absent otherwise).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    /// Error message when not `ok` (absent otherwise).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl Response {
    /// Builds a successful response carrying `result`.
    pub fn success(id: u64, result: Value) -> Self {
        Self {
            id,
            ok: true,
            result: Some(result),
            error: None,
        }
    }

    /// Builds a failed response carrying `error`.
    pub fn failure(id: u64, error: impl Into<String>) -> Self {
        Self {
            id,
            ok: false,
            result: None,
            error: Some(error.into()),
        }
    }
}

/// One companion → host guest-requested host call (protocol v2).
///
/// Emitted by the companion when a guest writes its single
/// `{"sovera_host_call":{…}}` stdout line and exits `99`; `id` correlates
/// with the outstanding invoke [`Request`], `ext_id` is taken from that
/// request's params (never from guest output), and `seq` increases
/// strictly from 1 per invoke.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HostCallFrame {
    /// Correlation id of the invoke request this call belongs to.
    pub id: u64,
    /// Extension on whose behalf the call is made.
    pub ext_id: String,
    /// Per-invoke sequence number: strictly increasing, ≤ [`MAX_HOST_CALLS`].
    pub seq: u64,
    /// Whitelisted host method, for example `fs.read`.
    pub method: String,
    /// Method parameters as JSON.
    pub params: Value,
    /// Guest continuation state, echoed back in the resume payload
    /// (absent when the guest supplied none). Serialised size is capped at
    /// [`MAX_RESUME_STATE_BYTES`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resume_state: Option<Value>,
}

impl HostCallFrame {
    /// Builds a host-call frame.
    pub fn new(
        id: u64,
        ext_id: impl Into<String>,
        seq: u64,
        method: impl Into<String>,
        params: Value,
        resume_state: Option<Value>,
    ) -> Self {
        Self {
            id,
            ext_id: ext_id.into(),
            seq,
            method: method.into(),
            params,
            resume_state,
        }
    }
}

/// One host → companion answer to a [`HostCallFrame`] (protocol v2).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HostCallResultFrame {
    /// Correlation id of the matching [`HostCallFrame`].
    pub id: u64,
    /// Whether the host call succeeded.
    pub ok: bool,
    /// Result payload when `ok` (absent otherwise).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    /// Error message when not `ok` (absent otherwise).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl HostCallResultFrame {
    /// Builds a successful result carrying `result`.
    pub fn success(id: u64, result: Value) -> Self {
        Self {
            id,
            ok: true,
            result: Some(result),
            error: None,
        }
    }

    /// Builds a failed result carrying `error`.
    pub fn failure(id: u64, error: impl Into<String>) -> Self {
        Self {
            id,
            ok: false,
            result: None,
            error: Some(error.into()),
        }
    }
}

/// One companion → host frame, discriminated by shape: a payload carrying
/// `seq` + `method` is a [`HostCallFrame`], anything else is tried as a
/// [`Response`].
#[derive(Debug, Clone, PartialEq)]
pub enum CompanionFrame {
    /// Final invoke response.
    Response(Response),
    /// Guest-requested host call (protocol v2).
    HostCall(HostCallFrame),
}

/// Decodes one companion→host frame payload into a [`CompanionFrame`].
///
/// # Errors
///
/// Returns [`ExtError::Protocol`] when the payload is neither a valid
/// [`HostCallFrame`] nor a valid [`Response`].
pub fn decode_companion_frame(payload: &[u8]) -> Result<CompanionFrame, ExtError> {
    let value: Value = serde_json::from_slice(payload).map_err(|error| {
        ExtError::Protocol(format!("companion frame is not valid JSON: {error}"))
    })?;
    let is_host_call = value
        .as_object()
        .is_some_and(|object| object.contains_key("seq") && object.contains_key("method"));
    if is_host_call {
        let frame: HostCallFrame = serde_json::from_value(value).map_err(|error| {
            ExtError::Protocol(format!("host call frame decode failed: {error}"))
        })?;
        Ok(CompanionFrame::HostCall(frame))
    } else {
        let response: Response = serde_json::from_value(value)
            .map_err(|error| ExtError::Protocol(format!("response decode failed: {error}")))?;
        Ok(CompanionFrame::Response(response))
    }
}

/// Serialises `value` and prefixes it with its `u32`-LE length.
pub fn encode_frame<T: Serialize>(value: &T) -> Result<Vec<u8>, ExtError> {
    let payload = serde_json::to_vec(value)
        .map_err(|error| ExtError::Protocol(format!("frame serialisation failed: {error}")))?;
    if payload.len() > MAX_FRAME_BYTES {
        return Err(ExtError::Protocol(format!(
            "frame payload of {} bytes exceeds the {MAX_FRAME_BYTES} byte limit",
            payload.len()
        )));
    }
    let mut out = Vec::with_capacity(4 + payload.len());
    out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    out.extend_from_slice(&payload);
    Ok(out)
}

fn check_length(len: u32) -> Result<usize, ExtError> {
    if len as usize > MAX_FRAME_BYTES {
        return Err(ExtError::Protocol(format!(
            "frame length {len} exceeds the {MAX_FRAME_BYTES} byte limit"
        )));
    }
    Ok(len as usize)
}

/// Writes one length-framed JSON value to a blocking writer and flushes.
pub fn write_frame_std<W: Write, T: Serialize>(writer: &mut W, value: &T) -> Result<(), ExtError> {
    let frame = encode_frame(value)?;
    writer
        .write_all(&frame)
        .map_err(|error| ExtError::Protocol(format!("frame write failed: {error}")))?;
    writer
        .flush()
        .map_err(|error| ExtError::Protocol(format!("frame flush failed: {error}")))
}

/// Reads one length-framed payload from a blocking reader.
pub fn read_frame_std<R: Read>(reader: &mut R) -> Result<Vec<u8>, ExtError> {
    let mut header = [0u8; 4];
    reader
        .read_exact(&mut header)
        .map_err(|error| ExtError::Protocol(format!("frame header read failed: {error}")))?;
    let len = check_length(u32::from_le_bytes(header))?;
    let mut payload = vec![0u8; len];
    reader
        .read_exact(&mut payload)
        .map_err(|error| ExtError::Protocol(format!("frame payload read failed: {error}")))?;
    Ok(payload)
}

/// Reads one length-framed [`Request`] from a blocking reader.
pub fn read_request_std<R: Read>(reader: &mut R) -> Result<Request, ExtError> {
    let payload = read_frame_std(reader)?;
    serde_json::from_slice(&payload)
        .map_err(|error| ExtError::Protocol(format!("request decode failed: {error}")))
}

/// Reads one length-framed [`Response`] from a blocking reader.
pub fn read_response_std<R: Read>(reader: &mut R) -> Result<Response, ExtError> {
    let payload = read_frame_std(reader)?;
    serde_json::from_slice(&payload)
        .map_err(|error| ExtError::Protocol(format!("response decode failed: {error}")))
}

/// Reads one length-framed [`HostCallResultFrame`] from a blocking reader
/// (the companion side of protocol v2).
pub fn read_host_call_result_frame_std<R: Read>(
    reader: &mut R,
) -> Result<HostCallResultFrame, ExtError> {
    let payload = read_frame_std(reader)?;
    serde_json::from_slice(&payload)
        .map_err(|error| ExtError::Protocol(format!("host call result decode failed: {error}")))
}

/// Writes one length-framed JSON value to an async writer and flushes.
pub async fn write_frame<W: AsyncWrite + Unpin, T: Serialize>(
    writer: &mut W,
    value: &T,
) -> Result<(), ExtError> {
    let frame = encode_frame(value)?;
    writer
        .write_all(&frame)
        .await
        .map_err(|error| ExtError::Protocol(format!("frame write failed: {error}")))?;
    writer
        .flush()
        .await
        .map_err(|error| ExtError::Protocol(format!("frame flush failed: {error}")))
}

/// Reads one length-framed payload from an async reader.
pub async fn read_frame<R: AsyncRead + Unpin>(reader: &mut R) -> Result<Vec<u8>, ExtError> {
    let mut header = [0u8; 4];
    reader
        .read_exact(&mut header)
        .await
        .map_err(|error| ExtError::Protocol(format!("frame header read failed: {error}")))?;
    let len = check_length(u32::from_le_bytes(header))?;
    let mut payload = vec![0u8; len];
    reader
        .read_exact(&mut payload)
        .await
        .map_err(|error| ExtError::Protocol(format!("frame payload read failed: {error}")))?;
    Ok(payload)
}

/// Reads one length-framed [`Request`] from an async reader.
pub async fn read_request<R: AsyncRead + Unpin>(reader: &mut R) -> Result<Request, ExtError> {
    let payload = read_frame(reader).await?;
    serde_json::from_slice(&payload)
        .map_err(|error| ExtError::Protocol(format!("request decode failed: {error}")))
}

/// Reads one length-framed [`Response`] from an async reader.
pub async fn read_response<R: AsyncRead + Unpin>(reader: &mut R) -> Result<Response, ExtError> {
    let payload = read_frame(reader).await?;
    serde_json::from_slice(&payload)
        .map_err(|error| ExtError::Protocol(format!("response decode failed: {error}")))
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use serde_json::json;

    use super::{
        MAX_FRAME_BYTES, Request, Response, encode_frame, read_frame, read_frame_std,
        read_request_std, read_response_std, write_frame, write_frame_std,
    };
    use crate::manager::ExtError;

    #[test]
    fn std_roundtrip_preserves_request_and_response() {
        let request = Request::new(7, "invoke", json!({"ext_id": "dev.example.x"}));
        let mut buf: Vec<u8> = Vec::new();
        write_frame_std(&mut buf, &request).expect("write request");
        let decoded = read_request_std(&mut Cursor::new(buf)).expect("read request");
        assert_eq!(decoded, request);

        let mut buf: Vec<u8> = Vec::new();
        write_frame_std(&mut buf, &Response::success(7, json!({"n": 1}))).expect("write ack");
        let decoded = read_response_std(&mut Cursor::new(buf)).expect("read response");
        assert_eq!(decoded.id, 7);
        assert!(decoded.ok);
        assert_eq!(decoded.result, Some(json!({"n": 1})));
        assert_eq!(decoded.error, None);
    }

    #[tokio::test]
    async fn async_roundtrip_preserves_frames() {
        let (mut client, mut server) = tokio::io::duplex(64 * 1024);
        let request = Request::new(3, "invoke", json!([1, 2, 3]));
        write_frame(&mut client, &request).await.expect("write");
        drop(client);

        let payload = read_frame(&mut server).await.expect("read payload");
        let decoded: Request = serde_json::from_slice(&payload).expect("decode");
        assert_eq!(decoded, request);
    }

    #[test]
    fn oversize_length_is_rejected_before_reading_a_payload() {
        let header = ((MAX_FRAME_BYTES as u32) + 1).to_le_bytes();
        let result = read_frame_std(&mut Cursor::new(header));
        assert!(matches!(result, Err(ExtError::Protocol(_))));
    }

    #[test]
    fn truncated_payload_is_rejected() {
        let frame = encode_frame(&Request::new(1, "invoke", json!(null))).expect("encode");
        let truncated = &frame[..frame.len() - 2];
        let result = read_frame_std(&mut Cursor::new(truncated.to_vec()));
        assert!(matches!(result, Err(ExtError::Protocol(_))));
    }

    #[test]
    fn failure_response_omits_result_on_the_wire() {
        let response = Response::failure(9, "boom");
        let payload = serde_json::to_string(&response).expect("encode");
        assert!(
            !payload.contains("result"),
            "unexpected wire form: {payload}"
        );
        let decoded: Response = serde_json::from_str(&payload).expect("decode");
        assert_eq!(decoded, response);
    }

    #[test]
    fn host_call_frames_round_trip_and_decode_by_shape() {
        use super::{
            CompanionFrame, HostCallFrame, HostCallResultFrame, decode_companion_frame,
            read_host_call_result_frame_std,
        };

        let call = HostCallFrame::new(
            11,
            "dev.example.x",
            1,
            "fs.read",
            json!({"path": "/data/a.txt"}),
            Some(json!({"cursor": 3})),
        );
        let payload = serde_json::to_vec(&call).expect("encode host call");
        match decode_companion_frame(&payload).expect("decode host call") {
            CompanionFrame::HostCall(decoded) => assert_eq!(decoded, call),
            other => panic!("expected HostCall, got {other:?}"),
        }

        let response = Response::success(11, json!({"done": true}));
        let payload = serde_json::to_vec(&response).expect("encode response");
        match decode_companion_frame(&payload).expect("decode response") {
            CompanionFrame::Response(decoded) => assert_eq!(decoded, response),
            other => panic!("expected Response, got {other:?}"),
        }

        // Optional resume_state is omitted on the wire when absent.
        let bare = HostCallFrame::new(12, "dev.example.x", 2, "log", json!("hi"), None);
        let text = serde_json::to_string(&bare).expect("encode bare host call");
        assert!(!text.contains("resume_state"), "wire form: {text}");

        let mut buf: Vec<u8> = Vec::new();
        write_frame_std(
            &mut buf,
            &HostCallResultFrame::failure(11, "no host call handler"),
        )
        .expect("write result frame");
        let decoded =
            read_host_call_result_frame_std(&mut Cursor::new(buf)).expect("read result frame");
        assert_eq!(decoded.id, 11);
        assert!(!decoded.ok);
        assert_eq!(decoded.error.as_deref(), Some("no host call handler"));
    }
}
