// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

//! Client for the out-of-process `sovera-extwasm` companion (ADR-0017
//! D1/D2): the host speaks the length-framed JSON [`crate::protocol`] over
//! the companion's stdin/stdout, one request at a time.
//!
//! Lifecycle rules (all fail-closed, all observable):
//!
//! - the companion is spawned lazily on first use. Its path is
//!   `$SOVERA_EXTWASM` when set, else the `sovera-extwasm` sibling of the
//!   current executable. A missing/unstartable binary is
//!   [`ExtError::CompanionUnavailable`] (the companion's exit-7
//!   contract is preserved by the companion binary itself; faces map
//!   `CompanionUnavailable` to their exit-5 handling);
//! - every call has a 5 s hard timeout: on expiry the child is killed
//!   and the call returns [`ExtError::Timeout`];
//! - an idle companion is killed after 60 s (checked on the next call);
//! - a call that finds the companion exited respawns it and retries
//!   exactly once; a second exit surfaces [`ExtError::CompanionExited`].
//!
//! Calls are serialised through one mutex: the pipe protocol is
//! strictly request/response.
//!
//! Protocol v2 (ADR-0018 D2): while awaiting an invoke response the
//! client also reads [`HostCallFrame`](crate::protocol::HostCallFrame)s
//! from the companion. Each is validated (strictly increasing `seq` ≤ 8,
//! `resume_state` ≤ 256 KiB, `ext_id` matching the invoke), dispatched
//! through the [`HostCallHandler`] given to
//! [`WasmClient::with_handler`] — the capability gateway in production —
//! and answered with a
//! [`HostCallResultFrame`](crate::protocol::HostCallResultFrame) before
//! the loop resumes waiting for the final [`Response`](crate::protocol::Response).
//! Clients built with [`WasmClient::new`] have no handler and deny every
//! host call (`"no host call handler"`). One overall
//! [`CALL_TIMEOUT`] spans all rounds; expiry kills the child as before.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant};

use serde_json::Value;
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::Mutex;

use crate::manager::ExtError;
use crate::protocol::{
    CompanionFrame, HostCallResultFrame, MAX_HOST_CALLS, MAX_RESUME_STATE_BYTES, Request,
    decode_companion_frame,
};

/// Hard deadline for one companion call.
pub const CALL_TIMEOUT: Duration = Duration::from_secs(5);

/// Idle lifetime after which a companion is killed on the next call.
pub const IDLE_KILL: Duration = Duration::from_secs(60);

/// A live companion process plus its framed stdio halves.
struct CompanionSession {
    child: Child,
    stdin: ChildStdin,
    stdout: ChildStdout,
}

/// Outcome of one framed exchange, before session bookkeeping.
enum ExchangeOutcome {
    Ok(Value),
    Failed(ExtError),
    TimedOut,
}

/// Authority for guest→host callbacks (protocol v2, ADR-0018 D2).
///
/// Implementations receive a validated host call from a guest running in
/// the companion and answer with a JSON result or an [`ExtError`] (which
/// the client returns to the guest inside its resume payload, never as an
/// invoke failure). The production implementation is
/// [`CapabilityGateway`](crate::gateway::CapabilityGateway); it enforces
/// enabled → manifest scope → per-extension grant before touching any
/// backend.
pub trait HostCallHandler: Send + Sync {
    /// Handles one host call (`fs.list`, `net.fetch`, …) on behalf of
    /// extension `ext_id`.
    ///
    /// # Errors
    ///
    /// Returns [`ExtError::HostCallDenied`] for methods outside the
    /// whitelist and [`ExtError::NotGranted`] when authority is missing;
    /// other errors surface to the guest as its callback error.
    fn dispatch(
        &self,
        ext_id: &str,
        method: &str,
        params: &serde_json::Value,
    ) -> Result<serde_json::Value, ExtError>;
}

/// Lazy, single-instance client for the `sovera-extwasm` companion.
///
/// Share behind an `Arc` and call concurrently; calls serialise
/// internally on the companion pipe.
pub struct WasmClient {
    companion_path: PathBuf,
    handler: Option<Arc<dyn HostCallHandler>>,
    session: Mutex<Option<CompanionSession>>,
    next_id: AtomicU64,
    last_used: StdMutex<Instant>,
}

impl WasmClient {
    /// Creates a client using [`default_companion_path`], with no host-call
    /// handler: every protocol-v2 guest→host call is denied
    /// (`"no host call handler"`), exactly like a v1-only host.
    pub fn new() -> Self {
        Self::with_companion_path(default_companion_path())
    }

    /// Creates a client talking to the companion binary at `path`, with no
    /// host-call handler (deny-all, see [`WasmClient::new`]).
    pub fn with_companion_path(companion_path: PathBuf) -> Self {
        Self {
            companion_path,
            handler: None,
            session: Mutex::new(None),
            next_id: AtomicU64::new(1),
            last_used: StdMutex::new(Instant::now()),
        }
    }

    /// Creates a client talking to the companion binary at `path` whose
    /// guest→host callbacks are dispatched through `handler` (protocol
    /// v2). Production faces pass their
    /// [`CapabilityGateway`](crate::gateway::CapabilityGateway) here (after
    /// `set_mounts`); tests may pass a fake.
    pub fn with_handler(companion_path: PathBuf, handler: Arc<dyn HostCallHandler>) -> Self {
        Self {
            handler: Some(handler),
            ..Self::with_companion_path(companion_path)
        }
    }

    /// Returns the companion binary path this client will spawn.
    pub fn companion_path(&self) -> &Path {
        &self.companion_path
    }

    /// Invokes the companion's `invoke` method with `payload` as params
    /// (the ADR-0017 flow: `{ext_id, wasm_path, payload}` from the
    /// caller's side, wrapped into the framed request here).
    ///
    /// # Errors
    ///
    /// Returns [`ExtError::CompanionUnavailable`] when the binary is
    /// missing or cannot start, [`ExtError::Timeout`] after
    /// [`CALL_TIMEOUT`], [`ExtError::CompanionExited`] when the companion
    /// died (after one respawn+retry), and [`ExtError::Protocol`] for
    /// framing/response mismatches.
    pub async fn call(&self, payload: Value) -> Result<Value, ExtError> {
        self.call_method("invoke", payload).await
    }

    /// Invokes `method` with `params`; see [`WasmClient::call`] for the
    /// error contract.
    pub async fn call_method(&self, method: &str, params: Value) -> Result<Value, ExtError> {
        self.reap_idle().await;
        let mut respawned = false;
        loop {
            let id = self.next_id.fetch_add(1, Ordering::SeqCst);
            match self.call_once(id, method, params.clone()).await {
                Ok(value) => {
                    self.touch();
                    return Ok(value);
                }
                Err(ExtError::CompanionExited) if !respawned => {
                    respawned = true;
                    continue;
                }
                Err(error) => {
                    self.touch();
                    return Err(error);
                }
            }
        }
    }

    async fn call_once(&self, id: u64, method: &str, params: Value) -> Result<Value, ExtError> {
        let mut slot = self.session.lock().await;

        let already_exited = match slot.as_mut() {
            Some(session) => matches!(session.child.try_wait(), Ok(Some(_)) | Err(_)),
            None => false,
        };
        if already_exited {
            *slot = None;
            return Err(ExtError::CompanionExited);
        }
        if slot.is_none() {
            *slot = Some(self.spawn_session()?);
        }

        let expected_ext = params
            .get("ext_id")
            .and_then(Value::as_str)
            .map(str::to_owned);
        let request = Request::new(id, method.to_owned(), params);
        let outcome = {
            let session = slot.as_mut().expect("session just ensured");
            let exchange = async {
                crate::protocol::write_frame(&mut session.stdin, &request).await?;
                // Protocol v2 loop: read frames until the final Response,
                // answering HostCallFrames in between. One overall
                // CALL_TIMEOUT (applied by the caller) spans all rounds.
                let mut last_seq: u64 = 0;
                loop {
                    let payload = crate::protocol::read_frame(&mut session.stdout).await?;
                    match decode_companion_frame(&payload)? {
                        CompanionFrame::Response(response) => {
                            if response.id != id {
                                return Err(ExtError::Protocol(format!(
                                    "companion response id {} != request id {id}",
                                    response.id
                                )));
                            }
                            if response.ok {
                                return Ok(response.result.unwrap_or(Value::Null));
                            }
                            return Err(ExtError::Protocol(format!(
                                "companion error: {}",
                                response.error.unwrap_or_else(|| "unknown error".to_owned())
                            )));
                        }
                        CompanionFrame::HostCall(call) => {
                            if call.id != id {
                                return Err(ExtError::Protocol(format!(
                                    "companion host call id {} != request id {id}",
                                    call.id
                                )));
                            }
                            if let Some(expected) = &expected_ext
                                && call.ext_id != *expected
                            {
                                return Err(ExtError::Protocol(format!(
                                    "protocol: host call ext_id '{}' != invoke ext_id '{expected}'",
                                    call.ext_id
                                )));
                            }
                            if call.seq == 0 || call.seq > MAX_HOST_CALLS || call.seq <= last_seq {
                                return Err(ExtError::Protocol(format!(
                                    "protocol: invalid host call seq {} (previous {last_seq}, max {MAX_HOST_CALLS})",
                                    call.seq
                                )));
                            }
                            last_seq = call.seq;
                            if let Some(state) = &call.resume_state {
                                let len = serde_json::to_vec(state)
                                    .map(|bytes| bytes.len())
                                    .unwrap_or(usize::MAX);
                                if len > MAX_RESUME_STATE_BYTES {
                                    return Err(ExtError::Protocol(format!(
                                        "protocol: resume_state of {len} bytes exceeds the {MAX_RESUME_STATE_BYTES} byte limit"
                                    )));
                                }
                            }
                            // Dispatch on a blocking thread: handlers do
                            // filesystem/network work and must not stall
                            // the reactor (and their internal block_on
                            // must not run inside a runtime context).
                            let reply = match &self.handler {
                                None => {
                                    HostCallResultFrame::failure(call.id, "no host call handler")
                                }
                                Some(handler) => {
                                    let handler = Arc::clone(handler);
                                    let ext_id = call.ext_id.clone();
                                    let method = call.method.clone();
                                    let params = call.params.clone();
                                    let dispatched = tokio::task::spawn_blocking(move || {
                                        handler.dispatch(&ext_id, &method, &params)
                                    })
                                    .await;
                                    match dispatched {
                                        Ok(Ok(value)) => {
                                            HostCallResultFrame::success(call.id, value)
                                        }
                                        Ok(Err(error)) => {
                                            HostCallResultFrame::failure(call.id, error.to_string())
                                        }
                                        Err(join) => HostCallResultFrame::failure(
                                            call.id,
                                            format!("host call handler failed: {join}"),
                                        ),
                                    }
                                }
                            };
                            crate::protocol::write_frame(&mut session.stdin, &reply).await?;
                        }
                    }
                }
            };
            match tokio::time::timeout(CALL_TIMEOUT, exchange).await {
                Ok(Ok(value)) => ExchangeOutcome::Ok(value),
                Ok(Err(error)) => ExchangeOutcome::Failed(error),
                Err(_) => ExchangeOutcome::TimedOut,
            }
        };

        match outcome {
            ExchangeOutcome::Ok(value) => Ok(value),
            ExchangeOutcome::TimedOut => {
                if let Some(session) = slot.as_mut() {
                    let _ = session.child.kill().await;
                }
                *slot = None;
                Err(ExtError::Timeout)
            }
            ExchangeOutcome::Failed(error) => {
                let exited = match slot.as_mut() {
                    Some(session) => matches!(session.child.try_wait(), Ok(Some(_)) | Err(_)),
                    None => false,
                };
                if exited {
                    *slot = None;
                    Err(ExtError::CompanionExited)
                } else if matches!(error, ExtError::Protocol(_)) {
                    // A desynchronised pipe poisons the session: drop it so
                    // the next call respawns a clean companion.
                    *slot = None;
                    Err(error)
                } else {
                    Err(error)
                }
            }
        }
    }

    fn spawn_session(&self) -> Result<CompanionSession, ExtError> {
        let path = &self.companion_path;
        if !path.exists() {
            return Err(ExtError::CompanionUnavailable(format!(
                "companion binary not found at {}",
                path.display()
            )));
        }
        let mut child = Command::new(path)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .kill_on_drop(true)
            .spawn()
            .map_err(|error| {
                ExtError::CompanionUnavailable(format!(
                    "failed to start {}: {error}",
                    path.display()
                ))
            })?;
        let stdin = child.stdin.take().ok_or_else(|| {
            ExtError::CompanionUnavailable("companion stdin was not captured".to_owned())
        })?;
        let stdout = child.stdout.take().ok_or_else(|| {
            ExtError::CompanionUnavailable("companion stdout was not captured".to_owned())
        })?;
        Ok(CompanionSession {
            child,
            stdin,
            stdout,
        })
    }

    async fn reap_idle(&self) {
        let idle = {
            let last = self
                .last_used
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            last.elapsed() >= IDLE_KILL
        };
        if !idle {
            return;
        }
        let mut slot = self.session.lock().await;
        if let Some(mut session) = slot.take() {
            let _ = session.child.kill().await;
        }
    }

    fn touch(&self) {
        let mut last = self
            .last_used
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *last = Instant::now();
    }
}

impl Default for WasmClient {
    fn default() -> Self {
        Self::new()
    }
}

/// Resolves the companion binary path: `$SOVERA_EXTWASM` when set and
/// non-blank, else the `sovera-extwasm` sibling of the current
/// executable (`sovera-extwasm.exe` on Windows).
pub fn default_companion_path() -> PathBuf {
    if let Ok(path) = std::env::var("SOVERA_EXTWASM")
        && !path.trim().is_empty()
    {
        return PathBuf::from(path);
    }
    let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("sovera-extwasm"));
    let dir = exe.parent().map(Path::to_path_buf).unwrap_or_default();
    let name = if cfg!(windows) {
        "sovera-extwasm.exe"
    } else {
        "sovera-extwasm"
    };
    dir.join(name)
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use serde_json::json;

    use super::WasmClient;
    use crate::manager::ExtError;

    #[tokio::test]
    async fn missing_companion_binary_is_unavailable() {
        let missing = std::env::temp_dir().join("sovera-definitely-absent-extwasm-companion");
        let client = WasmClient::with_companion_path(missing.clone());
        let result = client.call(json!({"ext_id": "dev.example.x"})).await;
        match result {
            Err(ExtError::CompanionUnavailable(reason)) => {
                assert!(reason.contains("not found"), "unexpected reason: {reason}");
                assert!(reason.contains(&missing.display().to_string()));
            }
            other => panic!("expected CompanionUnavailable, got {other:?}"),
        }
    }

    /// Handler double: records calls and always denies, like a gateway
    /// with no grants would for an undeclared method.
    struct DenyAllHandler(std::sync::Mutex<Vec<String>>);

    impl crate::wasm_client::HostCallHandler for DenyAllHandler {
        fn dispatch(
            &self,
            ext_id: &str,
            method: &str,
            _params: &serde_json::Value,
        ) -> Result<serde_json::Value, ExtError> {
            self.0
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .push(format!("{ext_id} {method}"));
            Err(ExtError::HostCallDenied(format!(
                "unknown host call method '{method}'"
            )))
        }
    }

    #[tokio::test]
    async fn with_handler_keeps_path_and_missing_companion_is_unavailable() {
        let missing = std::env::temp_dir().join("sovera-definitely-absent-extwasm-handler");
        let handler = std::sync::Arc::new(DenyAllHandler(std::sync::Mutex::new(Vec::new())));
        let client = WasmClient::with_handler(missing.clone(), handler);
        assert_eq!(client.companion_path(), missing.as_path());
        let result = client.call(json!({"ext_id": "dev.example.x"})).await;
        assert!(matches!(result, Err(ExtError::CompanionUnavailable(_))));
    }

    #[test]
    fn explicit_path_is_kept() {
        let client = WasmClient::with_companion_path(PathBuf::from("/opt/sovera/extwasm"));
        assert_eq!(
            client.companion_path(),
            std::path::Path::new("/opt/sovera/extwasm")
        );
    }
}
