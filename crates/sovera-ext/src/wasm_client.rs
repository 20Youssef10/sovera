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
//!   [`ExtError::CompanionUnavailable`] (the companion scaffold's exit-7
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

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Mutex as StdMutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use serde_json::Value;
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::Mutex;

use crate::manager::ExtError;
use crate::protocol::{Request, Response};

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

/// Lazy, single-instance client for the `sovera-extwasm` companion.
///
/// Share behind an `Arc` and call concurrently; calls serialise
/// internally on the companion pipe.
pub struct WasmClient {
    companion_path: PathBuf,
    session: Mutex<Option<CompanionSession>>,
    next_id: AtomicU64,
    last_used: StdMutex<Instant>,
}

impl WasmClient {
    /// Creates a client using [`default_companion_path`].
    pub fn new() -> Self {
        Self::with_companion_path(default_companion_path())
    }

    /// Creates a client talking to the companion binary at `path`.
    pub fn with_companion_path(companion_path: PathBuf) -> Self {
        Self {
            companion_path,
            session: Mutex::new(None),
            next_id: AtomicU64::new(1),
            last_used: StdMutex::new(Instant::now()),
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

        let request = Request::new(id, method.to_owned(), params);
        let outcome = {
            let session = slot.as_mut().expect("session just ensured");
            let exchange = async {
                crate::protocol::write_frame(&mut session.stdin, &request).await?;
                let response: Response =
                    crate::protocol::read_response(&mut session.stdout).await?;
                if response.id != id {
                    return Err(ExtError::Protocol(format!(
                        "companion response id {} != request id {id}",
                        response.id
                    )));
                }
                if response.ok {
                    Ok(response.result.unwrap_or(Value::Null))
                } else {
                    Err(ExtError::Protocol(format!(
                        "companion error: {}",
                        response.error.unwrap_or_else(|| "unknown error".to_owned())
                    )))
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
    if let Ok(path) = std::env::var("SOVERA_EXTWASM") {
        if !path.trim().is_empty() {
            return PathBuf::from(path);
        }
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

    #[test]
    fn explicit_path_is_kept() {
        let client = WasmClient::with_companion_path(PathBuf::from("/opt/sovera/extwasm"));
        assert_eq!(
            client.companion_path(),
            std::path::Path::new("/opt/sovera/extwasm")
        );
    }
}
