// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

//! WASI-preview1 guest execution (ADR-0017, D2/D4).
//!
//! Guest ABI: stdin is the invoke payload as JSON bytes, stdout must be the
//! result as JSON bytes, `_start` is the entry point. Guest stderr is
//! captured, forwarded to the companion's stderr after the call, and its
//! tail is included in failure messages.
//!
//! Protocol v2 callbacks (ADR-0018 D2): instead of a final result, a guest
//! may write exactly one stdout line
//! `{"sovera_host_call":{seq,method,params[,resume_state]}}` and exit with
//! status `99`. [`GuestRuntime::invoke_with_deadline`] then returns
//! [`InvokeOutcome::HostCall`] and `main.rs` drives the resume loop:
//! re-invoking the guest fresh with
//! `{"sovera":{"stage":"resume","callback_result":…},"resume_state":…,
//! "original":…}` on stdin. Guests must therefore be stateless/resumable —
//! continuation state travels only in `resume_state`. Malformed rounds
//! (exit `99` without the line, exit `0` carrying a `sovera_host_call`
//! payload, more than one stdout line) are `protocol:` failures.
//!
//! Module caching: compiled modules are cached in-process in a
//! `HashMap` keyed by the SHA-256 of the wasm bytes (so a replaced guest
//! file is never served stale under the same path), and the wasmtime
//! [`Cache`] configured at startup persists compiled artifacts across
//! companion processes. There is deliberately no hand-rolled `.cwasm`
//! disk cache: `Module::deserialize`/`deserialize_file` are `unsafe` in
//! wasmtime 51 and would trust bytes sitting in a cache/temp directory,
//! whereas wasmtime's own cache performs the same persistence safely.
//!
//! Time limits: an epoch ticker thread increments the engine epoch every
//! 100 ms and each invocation sets a 50-tick deadline (~5 s), mapped to
//! the exact error `"timeout"`. Epochs do not interrupt a guest blocked
//! in a host call (e.g. overflowing the capture pipes below); the host's
//! own timeout + kill remains the hard backstop (ADR-0017, D2).

use serde::Deserialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::io::{self, Write as _};
use std::path::PathBuf;
use std::time::Duration;
use wasmtime::{Cache, CacheConfig, Config, Engine, Linker, Module, Store};
use wasmtime_wasi::WasiCtxBuilder;
use wasmtime_wasi::p1::{self, WasiP1Ctx};
use wasmtime_wasi::p2::pipe::{MemoryInputPipe, MemoryOutputPipe};

/// Epoch ticker cadence; 50 ticks therefore span ~5 seconds.
const EPOCH_TICK: Duration = Duration::from_millis(100);
/// Per-invoke epoch deadline in ticks (`Store::set_epoch_deadline`).
const EPOCH_DEADLINE_TICKS: u64 = 50;
/// Capture capacity for guest stdout (the result JSON), matching the
/// 16 MiB read cap used for extension payloads elsewhere in M5.
const STDOUT_CAPACITY: usize = 16 * 1024 * 1024;
/// Capture capacity for guest stderr.
const STDERR_CAPACITY: usize = 1024 * 1024;
/// How much of the guest's stderr tail is embedded in error messages.
const STDERR_TAIL_BYTES: usize = 1024;

/// Parameters of one `"invoke"` request (see frozen wire contract).
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct InvokeParams {
    /// Extension identifier, used for companion log lines only.
    pub ext_id: String,
    /// Path of the guest `.wasm` file to load and run.
    pub wasm_path: String,
    /// Payload handed to the guest on stdin as JSON bytes.
    #[serde(default)]
    pub payload: Value,
}

/// Outcome of one guest invocation round (protocol v2).
#[derive(Debug, Clone, PartialEq)]
pub enum InvokeOutcome {
    /// Guest exited `0` with its final result JSON.
    Result(Value),
    /// Guest wrote one `sovera_host_call` line and exited `99`, asking the
    /// host to dispatch a call and resume it with the answer.
    HostCall {
        /// Per-invoke sequence number as written by the guest.
        seq: u64,
        /// Whitelisted host method name, for example `fs.read`.
        method: String,
        /// Method parameters as JSON.
        params: Value,
        /// Guest continuation state to echo into the resume payload.
        resume_state: Option<Value>,
    },
}

/// Shape of the guest's `sovera_host_call` stdout payload (exit-99 rounds).
#[derive(Debug, serde::Deserialize)]
struct HostCallPayload {
    seq: u64,
    method: String,
    #[serde(default)]
    params: Value,
    #[serde(default)]
    resume_state: Option<Value>,
}

/// Failure of a single invocation (or of companion start-up). The host
/// only receives `Display` text; [`GuestError::Timeout`] renders as
/// exactly `"timeout"` per the frozen contract.
#[derive(Debug, thiserror::Error)]
pub enum GuestError {
    /// The guest file could not be read.
    #[error("cannot read wasm module {path}: {source}")]
    ReadModule {
        /// Path exactly as supplied by the host.
        path: String,
        /// Underlying I/O error.
        #[source]
        source: io::Error,
    },
    /// The guest file could not be compiled.
    #[error("cannot compile wasm module {path}: {detail}")]
    CompileModule {
        /// Path exactly as supplied by the host.
        path: String,
        /// wasmtime error rendered at the boundary.
        detail: String,
    },
    /// The guest exceeded its epoch deadline.
    #[error("timeout")]
    Timeout,
    /// Any other failure (trap, bad exit, bad guest output, start-up).
    #[error("{0}")]
    Failed(String),
}

/// Owns the wasmtime engine, the WASI linker and the module cache.
pub struct GuestRuntime {
    engine: Engine,
    linker: Linker<WasiP1Ctx>,
    /// Compiled modules by SHA-256 hex digest of their source bytes.
    modules: HashMap<String, Module>,
}

impl GuestRuntime {
    /// Create the engine (epoch interruption on, fuel off, wasmtime
    /// on-disk cache in [`cache_directory`]), register the synchronous
    /// WASI preview1 imports, and start the epoch ticker thread.
    ///
    /// Cache problems degrade to running without a persisted cache; only
    /// engine/linker failures are fatal (the caller exits 7).
    pub fn new() -> Result<Self, GuestError> {
        // Best effort: the wasmtime cache also creates the directory,
        // and a failure here only loses cross-process caching.
        let _ = std::fs::create_dir_all(cache_directory());

        let mut config = Config::new();
        config.epoch_interruption(true);
        config.consume_fuel(false);
        let mut cache_config = CacheConfig::new();
        cache_config.with_directory(cache_directory());
        match Cache::new(cache_config) {
            Ok(cache) => {
                config.cache(Some(cache));
            }
            Err(error) => {
                let _ = writeln!(
                    io::stderr().lock(),
                    "sovera-extwasm: module cache unavailable ({error}); continuing without it"
                );
            }
        }
        let engine = Engine::new(&config).map_err(|error| {
            GuestError::Failed(format!("cannot initialise wasmtime engine: {error}"))
        })?;

        let ticker_engine = engine.clone();
        let ticker = std::thread::Builder::new()
            .name("sovera-extwasm-epoch".to_string())
            .spawn(move || {
                loop {
                    std::thread::sleep(EPOCH_TICK);
                    ticker_engine.increment_epoch();
                }
            });
        if let Err(error) = ticker {
            let _ = writeln!(
                io::stderr().lock(),
                "sovera-extwasm: cannot start epoch ticker ({error}); \
                 epoch deadlines rely on the host kill backstop"
            );
        }

        let mut linker: Linker<WasiP1Ctx> = Linker::new(&engine);
        p1::add_to_linker_sync(&mut linker, |ctx: &mut WasiP1Ctx| ctx).map_err(|error| {
            GuestError::Failed(format!("cannot register WASI preview1 imports: {error}"))
        })?;

        Ok(Self {
            engine,
            linker,
            modules: HashMap::new(),
        })
    }

    /// Run one invocation with the default per-round epoch deadline
    /// ([`EPOCH_DEADLINE_TICKS`]): payload JSON in on stdin, result JSON or
    /// a protocol-v2 host call from stdout, `_start` as the entry point.
    pub fn invoke(&mut self, params: &InvokeParams) -> Result<InvokeOutcome, GuestError> {
        self.invoke_with_deadline(params, EPOCH_DEADLINE_TICKS)
    }

    /// Run one invocation round with an explicit epoch deadline in ticks.
    /// `main.rs` passes the ticks remaining in the overall invoke budget
    /// (one 5 s budget spans all protocol-v2 rounds), so a guest cannot
    /// reset its clock by making host calls.
    pub fn invoke_with_deadline(
        &mut self,
        params: &InvokeParams,
        epoch_ticks: u64,
    ) -> Result<InvokeOutcome, GuestError> {
        let module = self.load_module(&params.wasm_path)?;
        let payload = serde_json::to_vec(&params.payload).map_err(|error| {
            GuestError::Failed(format!("invoke payload is not JSON-serialisable: {error}"))
        })?;

        let stdout = MemoryOutputPipe::new(STDOUT_CAPACITY);
        let stderr = MemoryOutputPipe::new(STDERR_CAPACITY);
        let wasi = WasiCtxBuilder::new()
            .stdin(MemoryInputPipe::new(payload))
            .stdout(stdout.clone())
            .stderr(stderr.clone())
            .build_p1();
        let mut store = Store::new(&self.engine, wasi);
        store.set_epoch_deadline(epoch_ticks.max(1));

        let outcome = self.run_guest(&module, &mut store, &stdout, &stderr);

        // Guest stderr is diagnostic only; forward it after the call so
        // completion order stays deterministic. Stdout is the protocol
        // channel and is never touched here.
        let captured = stderr.contents();
        if !captured.is_empty() {
            let mut sink = io::stderr().lock();
            let _ = sink.write_all(&captured);
            let _ = sink.flush();
        }
        outcome
    }

    /// Instantiate and call `_start`, classifying every failure mode.
    /// Exit `0` (or a plain return) is the final-result path; exit `99`
    /// with the single host-call line is a protocol-v2 round; anything
    /// else is a trap/timeout as before.
    fn run_guest(
        &self,
        module: &Module,
        store: &mut Store<WasiP1Ctx>,
        stdout: &MemoryOutputPipe,
        stderr: &MemoryOutputPipe,
    ) -> Result<InvokeOutcome, GuestError> {
        let instance = self
            .linker
            .instantiate(&mut *store, module)
            .map_err(|error| classify_error(&error, &stderr_tail(stderr)))?;
        let start = instance
            .get_typed_func::<(), ()>(&mut *store, "_start")
            .map_err(|error| {
                GuestError::Failed(with_tail(
                    format!("guest module does not export _start: {error}"),
                    &stderr_tail(stderr),
                ))
            })?;
        match start.call(&mut *store, ()) {
            Ok(()) => parse_final_stdout(stdout, stderr).map(InvokeOutcome::Result),
            Err(error) => {
                // wasi libc surfaces a normal guest exit as proc_exit(0),
                // which wasmtime-wasi reports as a typed I32Exit(0) in
                // the error chain — classified by type, never by
                // matching the formatted error text (audit M-17).
                match i32_exit_status(&error) {
                    Some(0) => parse_final_stdout(stdout, stderr).map(InvokeOutcome::Result),
                    Some(99) => parse_host_call_stdout(stdout, stderr),
                    _ => Err(classify_error(&error, &stderr_tail(stderr))),
                }
            }
        }
    }

    /// Read, hash and (on first sight) compile the guest module.
    ///
    /// The file is re-read on every invocation so that a replaced guest
    /// is picked up; the content hash selects the cached compilation.
    fn load_module(&mut self, wasm_path: &str) -> Result<Module, GuestError> {
        let bytes = std::fs::read(wasm_path).map_err(|source| GuestError::ReadModule {
            path: wasm_path.to_string(),
            source,
        })?;
        let mut hasher = Sha256::new();
        hasher.update(&bytes);
        let key: String = hasher
            .finalize()
            .iter()
            .map(|&byte| format!("{byte:02x}"))
            .collect();
        if let Some(module) = self.modules.get(&key) {
            return Ok(module.clone());
        }
        let module =
            Module::new(&self.engine, &bytes).map_err(|error| GuestError::CompileModule {
                path: wasm_path.to_string(),
                detail: error.to_string(),
            })?;
        self.modules.insert(key, module.clone());
        Ok(module)
    }
}

/// Directory for wasmtime's persisted compilation cache:
/// `$XDG_CACHE_HOME/sovera-extwasm` when set (and absolute, as wasmtime
/// requires), otherwise `std::env::temp_dir()/sovera-extwasm-cache`.
fn cache_directory() -> PathBuf {
    if let Some(xdg) = std::env::var_os("XDG_CACHE_HOME") {
        let path = PathBuf::from(&xdg);
        if !xdg.is_empty() && path.is_absolute() {
            return path.join("sovera-extwasm");
        }
    }
    std::env::temp_dir().join("sovera-extwasm-cache")
}

/// Parse the captured guest stdout as the final result JSON value
/// (exit-`0` path). A result object carrying the reserved
/// `sovera_host_call` key is a protocol violation, not a result.
fn parse_final_stdout(
    stdout: &MemoryOutputPipe,
    stderr: &MemoryOutputPipe,
) -> Result<Value, GuestError> {
    let bytes = stdout.contents();
    let value: Value = serde_json::from_slice(&bytes).map_err(|error| {
        GuestError::Failed(with_tail(
            format!("guest stdout is not valid JSON: {error}"),
            &stderr_tail(stderr),
        ))
    })?;
    if value
        .as_object()
        .is_some_and(|object| object.contains_key("sovera_host_call"))
    {
        return Err(GuestError::Failed(with_tail(
            "protocol: guest exited 0 with a sovera_host_call payload".to_owned(),
            &stderr_tail(stderr),
        )));
    }
    Ok(value)
}

/// Parse an exit-`99` round's stdout: exactly one non-empty line holding
/// `{"sovera_host_call":{seq,method,params[,resume_state]}}`.
fn parse_host_call_stdout(
    stdout: &MemoryOutputPipe,
    stderr: &MemoryOutputPipe,
) -> Result<InvokeOutcome, GuestError> {
    let protocol = |message: String| GuestError::Failed(with_tail(message, &stderr_tail(stderr)));
    let bytes = stdout.contents();
    let text = String::from_utf8_lossy(&bytes);
    let lines: Vec<&str> = text
        .lines()
        .filter(|line| !line.trim().is_empty())
        .collect();
    if lines.len() != 1 {
        return Err(protocol(format!(
            "protocol: guest exited 99 with {} stdout lines, expected exactly one sovera_host_call line",
            lines.len()
        )));
    }
    let value: Value = serde_json::from_str(lines[0]).map_err(|error| {
        protocol(format!(
            "protocol: guest exited 99 with invalid JSON: {error}"
        ))
    })?;
    let Some(call) = value.get("sovera_host_call") else {
        return Err(protocol(
            "protocol: guest exited 99 without a sovera_host_call line".to_owned(),
        ));
    };
    let payload: HostCallPayload = serde_json::from_value(call.clone()).map_err(|error| {
        protocol(format!(
            "protocol: malformed sovera_host_call payload: {error}"
        ))
    })?;
    if payload.method.is_empty() {
        return Err(protocol(
            "protocol: sovera_host_call method is empty".to_owned(),
        ));
    }
    Ok(InvokeOutcome::HostCall {
        seq: payload.seq,
        method: payload.method,
        params: payload.params,
        resume_state: payload.resume_state,
    })
}

/// Map a wasmtime failure to the wire error: a typed
/// `proc_exit(status)` becomes an exit-status message with the stderr
/// tail, a typed epoch-deadline `Trap::Interrupt` becomes exactly
/// `"timeout"`, anything else is a trap with the tail. Classification
/// is by error *type* (`downcast_ref` searches the chain), never by
/// searching formatted error text, so a wasmtime rewording cannot
/// silently break the protocol-v2 wire contract (audit M-17).
fn classify_error(error: &wasmtime::Error, stderr_tail: &str) -> GuestError {
    if let Some(status) = i32_exit_status(error) {
        return GuestError::Failed(with_tail(
            format!("guest exited with status {status}"),
            stderr_tail,
        ));
    }
    if is_epoch_interrupt(error) {
        return GuestError::Timeout;
    }
    GuestError::Failed(with_tail(format!("guest trap: {error:#}"), stderr_tail))
}

/// Extracts a `proc_exit` status from the typed `I32Exit` error in
/// the chain (`wasmtime_wasi::I32Exit`, the error wasmtime-wasi
/// returns for the guest's `proc_exit` syscall). `downcast_ref`
/// searches the whole chain, so wrapper layers do not matter.
fn i32_exit_status(error: &wasmtime::Error) -> Option<i32> {
    error
        .downcast_ref::<wasmtime_wasi::I32Exit>()
        .map(|exit| exit.0)
}

/// Whether the failure is wasmtime's epoch-deadline interrupt trap.
/// Epoch expiry is raised internally as `Trap::Interrupt`, so this
/// stays typed if the trap's display text ever changes.
fn is_epoch_interrupt(error: &wasmtime::Error) -> bool {
    matches!(
        error.downcast_ref::<wasmtime::Trap>(),
        Some(wasmtime::Trap::Interrupt)
    )
}

/// Last [`STDERR_TAIL_BYTES`] of captured guest stderr, lossily decoded.
fn stderr_tail(stderr: &MemoryOutputPipe) -> String {
    let bytes = stderr.contents();
    let slice: &[u8] = &bytes;
    let start = slice.len().saturating_sub(STDERR_TAIL_BYTES);
    String::from_utf8_lossy(&slice[start..]).trim().to_string()
}

/// Append a non-empty stderr tail to an error message.
fn with_tail(message: String, tail: &str) -> String {
    if tail.is_empty() {
        message
    } else {
        format!("{message}: {tail}")
    }
}

#[cfg(test)]
mod tests {
    use super::{GuestError, classify_error, i32_exit_status, is_epoch_interrupt};

    /// Version-pinned regression tests for the typed classification
    /// (audit M-17): each real wasmtime error shape is constructed
    /// directly, so a wasmtime rewording of display text can never
    /// silently reclassify exits again — the types are what is tested.
    #[test]
    fn i32_exit_status_reads_typed_exit_codes() {
        let plain: wasmtime::Error = wasmtime::format_err!(wasmtime_wasi::I32Exit(99));
        assert_eq!(i32_exit_status(&plain), Some(99));

        let zero: wasmtime::Error = wasmtime::format_err!(wasmtime_wasi::I32Exit(0));
        assert_eq!(i32_exit_status(&zero), Some(0));

        let negative: wasmtime::Error = wasmtime::format_err!(wasmtime_wasi::I32Exit(-3));
        assert_eq!(i32_exit_status(&negative), Some(-3));

        // Wrapped in context (as call machinery does), the typed
        // lookup still finds the exit in the chain.
        let wrapped = wasmtime::format_err!(wasmtime_wasi::I32Exit(99)).context("guest run");
        assert_eq!(i32_exit_status(&wrapped), Some(99));
        assert!(!is_epoch_interrupt(&wrapped));
    }

    #[test]
    fn epoch_interrupt_is_typed_not_textual() {
        let error: wasmtime::Error = wasmtime::Trap::Interrupt.into();
        assert!(is_epoch_interrupt(&error));
        assert_eq!(i32_exit_status(&error), None);
        assert!(matches!(classify_error(&error, ""), GuestError::Timeout));
        assert_eq!(GuestError::Timeout.to_string(), "timeout");
    }

    #[test]
    fn other_traps_are_not_exits_or_timeouts() {
        let error: wasmtime::Error = wasmtime::format_err!("wasm trap: some other reason");
        assert_eq!(i32_exit_status(&error), None);
        assert!(!is_epoch_interrupt(&error));
        match classify_error(&error, "tail") {
            GuestError::Failed(message) => {
                assert!(message.contains("guest trap"), "{message}");
                assert!(message.ends_with(": tail"), "{message}");
            }
            other => panic!("expected a trap failure, got {other:?}"),
        }

        // A bare exit classifies as the exit-status failure, never as
        // a timeout or trap, even when wrapped.
        let exit = wasmtime::format_err!(wasmtime_wasi::I32Exit(99)).context("guest run");
        match classify_error(&exit, "") {
            GuestError::Failed(message) => {
                assert_eq!(message, "guest exited with status 99");
            }
            other => panic!("expected an exit-status failure, got {other:?}"),
        }
    }
}
