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

use std::io::{Read, Write};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

use crate::manager::ExtError;

/// Maximum frame payload, in bytes (16 MiB).
pub const MAX_FRAME_BYTES: usize = 16 * 1024 * 1024;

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
}
