// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

//! In-process JavaScript tier (ADR-0018 D1B/D2), feature `js`.
//!
//! [`JsHost`] runs extension scripts on a blocking thread in a fresh
//! `rquickjs` runtime per invocation: 64 MiB memory limit, a 5 s
//! wall-clock budget enforced by an interrupt handler (which also polls
//! the shared cancellation flag), and no host surface besides the
//! `sovera` global below. Scripts are capped at 4 MiB.
//!
//! A script augments the pre-registered `sovera` object and defines
//! `sovera.invoke(payload)`; the host calls it with the JSON payload and
//! stringifies its return value (via a JS-side `JSON.parse` /
//! `JSON.stringify` shim — rquickjs 0.15 has no `serde` feature, so all
//! JSON conversion round-trips through strings) back into a
//! `serde_json::Value`. `undefined` results become `null`.
//!
//! | JS (`sovera.*`) | Authority |
//! |---|---|
//! | `fs.list(path)` → names | FsRead scope + grant (via `host_call`) |
//! | `fs.read(path)` → string | FsRead scope + grant |
//! | `fs.write(path, string)` → `true` | FsWrite scope + grant |
//! | `fs.mkdir(path)` → `true` | FsWrite scope + grant |
//! | `ui.palette.register(name)` / `ui.palette.list()` | UiPalette declared |
//! | `net.fetch(url)` → body string | NetFetch scope + grant; deny by default |
//! | `log(msg)`, `console.log(...)` | Always; audited `ext.log` |
//!
//! Every host function funnels into
//! [`CapabilityGateway::host_call`](crate::gateway::CapabilityGateway::host_call)
//! — the same dispatch the Lua host's helpers and the WASM callback path
//! use — so enabled → manifest → per-extension-grant enforcement is
//! identical across tiers. A denied call throws in JS; the stored
//! [`ExtError`] (e.g. `NotGranted`) is what `run_script` returns when the
//! script does not catch it. Disabling an extension flips the gateway's
//! enabled set (instant revoke) and [`JsHost::cancel`] trips the flag
//! the interrupt handler polls.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value as JsonValue, json};
use sovera_core::MountTable;

use crate::gateway::CapabilityGateway;
use crate::manager::ExtError;

/// Maximum accepted script source size (4 MiB).
pub const MAX_JS_SOURCE_BYTES: usize = 4 * 1024 * 1024;
/// QuickJS heap limit per script run (64 MiB).
const JS_MEMORY_LIMIT: usize = 64 * 1024 * 1024;
/// Wall-clock budget per script run.
const JS_BUDGET: Duration = Duration::from_secs(5);

/// Runs in-process JS extension scripts against a gateway + mount table.
///
/// Share behind an `Arc` for faces. Each [`JsHost::run_script`] gets a
/// fresh runtime and context; palette registrations live on the gateway
/// (shared with the WASM callback path).
pub struct JsHost {
    gateway: Arc<CapabilityGateway>,
    mounts: MountTable,
    cancelled: Arc<AtomicBool>,
}

impl JsHost {
    /// Creates a host enforcing through `gateway` and resolving paths
    /// through `mounts`.
    pub fn new(gateway: Arc<CapabilityGateway>, mounts: MountTable) -> Self {
        Self {
            gateway,
            mounts,
            cancelled: Arc::new(AtomicBool::new(false)),
        }
    }

    /// Requests cancellation of the script currently running, if any: the
    /// interrupt handler aborts it and pending host calls refuse. The flag
    /// is cleared at the start of the next [`JsHost::run_script`].
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
    }

    /// Palette commands registered via host calls so far, in order.
    pub fn palette_commands(&self) -> Vec<String> {
        self.gateway.palette_commands()
    }

    /// Runs `source` as extension `ext_id` on a blocking thread, calling
    /// its `sovera.invoke(payload)` and returning the JSON result.
    ///
    /// # Errors
    ///
    /// Returns [`ExtError::NotGranted`] immediately for a disabled
    /// extension, [`ExtError::Timeout`] when the 5 s budget expires,
    /// [`ExtError::Script`] for syntax/runtime failures (including the
    /// stored gateway denial when a host call throws uncaught), and
    /// [`ExtError::Script`] when the source exceeds
    /// [`MAX_JS_SOURCE_BYTES`].
    pub async fn run_script(
        &self,
        ext_id: &str,
        source: &str,
        payload: &JsonValue,
    ) -> Result<JsonValue, ExtError> {
        if source.len() > MAX_JS_SOURCE_BYTES {
            return Err(ExtError::Script(format!(
                "script exceeds the {MAX_JS_SOURCE_BYTES} byte limit"
            )));
        }
        if !self.gateway.is_enabled(ext_id) {
            self.gateway.audit(
                "ext.deny",
                &format!("{ext_id} js script deny: extension is not enabled"),
            );
            return Err(ExtError::NotGranted(format!(
                "{ext_id} js: extension is not enabled"
            )));
        }
        self.cancelled.store(false, Ordering::SeqCst);

        let gateway = Arc::clone(&self.gateway);
        let mounts = self.mounts.clone();
        let cancelled = Arc::clone(&self.cancelled);
        let ext_id = ext_id.to_owned();
        let source = source.to_owned();
        let payload = payload.clone();
        match tokio::task::spawn_blocking(move || {
            run_js(gateway, mounts, cancelled, ext_id, source, payload)
        })
        .await
        {
            Ok(result) => result,
            Err(error) => Err(ExtError::Script(format!("js host task failed: {error}"))),
        }
    }
}

fn script_error(error: rquickjs::Error) -> ExtError {
    ExtError::Script(error.to_string())
}

/// Stores a host-call failure for re-reporting and throws in JS. The
/// thrown rquickjs error is deliberately opaque (`Error::Unknown`); the
/// authoritative [`ExtError`] travels through `last_error` and is what
/// `run_js` returns when the script does not catch the throw.
fn js_throw<T>(last_error: &Arc<Mutex<Option<ExtError>>>, error: ExtError) -> rquickjs::Result<T> {
    *last_error
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(error);
    Err(rquickjs::Error::Unknown)
}

/// Routes one host call through the gateway dispatch, mapping failures
/// into JS throws (see [`js_throw`]).
#[allow(clippy::too_many_arguments)]
fn call_host(
    gateway: &CapabilityGateway,
    mounts: &MountTable,
    cancelled: &AtomicBool,
    last_error: &Arc<Mutex<Option<ExtError>>>,
    ext_id: &str,
    method: &str,
    params: JsonValue,
) -> Result<JsonValue, rquickjs::Error> {
    if cancelled.load(Ordering::SeqCst) {
        return js_throw(last_error, ExtError::Script("cancelled by host".to_owned()));
    }
    match gateway.host_call(mounts, ext_id, method, &params) {
        Ok(value) => Ok(value),
        Err(error) => js_throw(last_error, error),
    }
}

fn json_string_array(value: &JsonValue) -> Vec<String> {
    value
        .as_array()
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

/// Maps an rquickjs failure onto the host error contract: a stored
/// host-call error wins, then timeout/cancellation, then a script error.
fn map_js_error(
    error: rquickjs::Error,
    last_error: &Arc<Mutex<Option<ExtError>>>,
    timed_out: &AtomicBool,
    cancelled: &AtomicBool,
) -> ExtError {
    let stored = last_error
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .take();
    if let Some(stored) = stored {
        return stored;
    }
    if timed_out.load(Ordering::SeqCst) {
        return ExtError::Timeout;
    }
    if cancelled.load(Ordering::SeqCst) {
        return ExtError::Script("cancelled by host".to_owned());
    }
    script_error(error)
}

/// Captures shared by every JS leaf function. Each leaf closure owns one
/// branch and re-branches per call, so the closures stay `FnMut` (they
/// only ever clone the `Arc`s inside).
struct HostShared {
    gateway: Arc<CapabilityGateway>,
    mounts: MountTable,
    cancelled: Arc<AtomicBool>,
    last_error: Arc<Mutex<Option<ExtError>>>,
    ext_id: String,
}

impl HostShared {
    fn branch(&self) -> Self {
        Self {
            gateway: Arc::clone(&self.gateway),
            mounts: self.mounts.clone(),
            cancelled: Arc::clone(&self.cancelled),
            last_error: Arc::clone(&self.last_error),
            ext_id: self.ext_id.clone(),
        }
    }

    fn call(&self, method: &str, params: JsonValue) -> Result<JsonValue, rquickjs::Error> {
        call_host(
            &self.gateway,
            &self.mounts,
            &self.cancelled,
            &self.last_error,
            &self.ext_id,
            method,
            params,
        )
    }
}

/// Stages one leaf function under a `__sovera_*` global for the shim eval.
fn stage<'js>(
    ctx: &rquickjs::Ctx<'js>,
    name: &str,
    function: rquickjs::Function<'js>,
) -> Result<(), ExtError> {
    ctx.globals().set(name, function).map_err(script_error)
}

/// Registers the `sovera` global (and `console.log` shim) on `ctx`.
///
/// Leaf Rust functions are staged under `__sovera_*` globals, a JS shim
/// assembles the public object graph, and the staging globals are
/// deleted — scripts only ever see `sovera.*` / `console.log`.
#[allow(clippy::too_many_arguments)]
fn register_sovera(
    ctx: &rquickjs::Ctx<'_>,
    gateway: &Arc<CapabilityGateway>,
    mounts: &MountTable,
    cancelled: &Arc<AtomicBool>,
    ext_id: &str,
    last_error: &Arc<Mutex<Option<ExtError>>>,
) -> Result<(), ExtError> {
    let shared = HostShared {
        gateway: Arc::clone(gateway),
        mounts: mounts.clone(),
        cancelled: Arc::clone(cancelled),
        last_error: Arc::clone(last_error),
        ext_id: ext_id.to_owned(),
    };

    {
        let branch = shared.branch();
        let f = rquickjs::Function::new(ctx.clone(), move |path: String| {
            let value = branch.branch().call("fs.list", json!({ "path": path }))?;
            Ok::<Vec<String>, rquickjs::Error>(json_string_array(&value))
        })
        .map_err(script_error)?;
        stage(ctx, "__sovera_fs_list", f)?;
    }
    {
        let branch = shared.branch();
        let f = rquickjs::Function::new(ctx.clone(), move |path: String| {
            let value = branch.branch().call("fs.read", json!({ "path": path }))?;
            Ok::<String, rquickjs::Error>(value.as_str().unwrap_or_default().to_owned())
        })
        .map_err(script_error)?;
        stage(ctx, "__sovera_fs_read", f)?;
    }
    {
        let branch = shared.branch();
        let f = rquickjs::Function::new(ctx.clone(), move |path: String, content: String| {
            let value = branch
                .branch()
                .call("fs.write", json!({ "path": path, "content": content }))?;
            Ok::<bool, rquickjs::Error>(value.as_bool().unwrap_or(true))
        })
        .map_err(script_error)?;
        stage(ctx, "__sovera_fs_write", f)?;
    }
    {
        let branch = shared.branch();
        let f = rquickjs::Function::new(ctx.clone(), move |path: String| {
            let value = branch.branch().call("fs.mkdir", json!({ "path": path }))?;
            Ok::<bool, rquickjs::Error>(value.as_bool().unwrap_or(true))
        })
        .map_err(script_error)?;
        stage(ctx, "__sovera_fs_mkdir", f)?;
    }
    {
        let branch = shared.branch();
        let f = rquickjs::Function::new(ctx.clone(), move |url: String| {
            let value = branch.branch().call("net.fetch", json!({ "url": url }))?;
            Ok::<String, rquickjs::Error>(value.as_str().unwrap_or_default().to_owned())
        })
        .map_err(script_error)?;
        stage(ctx, "__sovera_net_fetch", f)?;
    }
    {
        let branch = shared.branch();
        let f = rquickjs::Function::new(ctx.clone(), move |name: String| {
            let value = branch
                .branch()
                .call("ui.palette.register", json!({ "name": name.clone() }))?;
            Ok::<String, rquickjs::Error>(value.as_str().map(str::to_owned).unwrap_or(name))
        })
        .map_err(script_error)?;
        stage(ctx, "__sovera_palette_register", f)?;
    }
    {
        let branch = shared.branch();
        let f = rquickjs::Function::new(ctx.clone(), move || {
            let value = branch.branch().call("ui.palette.list", json!({}))?;
            Ok::<Vec<String>, rquickjs::Error>(json_string_array(&value))
        })
        .map_err(script_error)?;
        stage(ctx, "__sovera_palette_list", f)?;
    }
    {
        let branch = shared.branch();
        let f = rquickjs::Function::new(ctx.clone(), move |message: String| {
            branch.branch().call("log", json!({ "message": message }))?;
            Ok::<(), rquickjs::Error>(())
        })
        .map_err(script_error)?;
        stage(ctx, "__sovera_log", f)?;
    }

    // Assemble the public object graph and drop the staging globals.
    ctx.eval::<(), _>(
        r#"
        globalThis.sovera = {
            fs: {
                list: globalThis.__sovera_fs_list,
                read: globalThis.__sovera_fs_read,
                write: globalThis.__sovera_fs_write,
                mkdir: globalThis.__sovera_fs_mkdir,
            },
            net: { fetch: globalThis.__sovera_net_fetch },
            ui: {
                palette: {
                    register: globalThis.__sovera_palette_register,
                    list: globalThis.__sovera_palette_list,
                },
            },
            log: globalThis.__sovera_log,
        };
        globalThis.console = globalThis.console || {};
        console.log = function () {
            sovera.log(
                Array.prototype.map.call(arguments, function (v) { return String(v); }).join(' ')
            );
        };
        delete globalThis.__sovera_fs_list;
        delete globalThis.__sovera_fs_read;
        delete globalThis.__sovera_fs_write;
        delete globalThis.__sovera_fs_mkdir;
        delete globalThis.__sovera_net_fetch;
        delete globalThis.__sovera_palette_register;
        delete globalThis.__sovera_palette_list;
        delete globalThis.__sovera_log;
        "#
        .as_bytes()
        .to_vec(),
    )
    .map_err(script_error)?;
    Ok(())
}

/// The blocking-thread body of one script run.
fn run_js(
    gateway: Arc<CapabilityGateway>,
    mounts: MountTable,
    cancelled: Arc<AtomicBool>,
    ext_id: String,
    source: String,
    payload: JsonValue,
) -> Result<JsonValue, ExtError> {
    let runtime = rquickjs::Runtime::new().map_err(script_error)?;
    runtime.set_memory_limit(JS_MEMORY_LIMIT);

    let timed_out = Arc::new(AtomicBool::new(false));
    {
        let cancelled = Arc::clone(&cancelled);
        let timed_out = Arc::clone(&timed_out);
        let deadline = Instant::now() + JS_BUDGET;
        runtime.set_interrupt_handler(Some(Box::new(move || {
            if cancelled.load(Ordering::SeqCst) {
                return true;
            }
            if Instant::now() >= deadline {
                timed_out.store(true, Ordering::SeqCst);
                return true;
            }
            false
        })));
    }

    let context = rquickjs::Context::full(&runtime).map_err(script_error)?;
    let last_error: Arc<Mutex<Option<ExtError>>> = Arc::new(Mutex::new(None));

    context.with(|ctx| {
        register_sovera(&ctx, &gateway, &mounts, &cancelled, &ext_id, &last_error)?;

        let map = |error: rquickjs::Error| map_js_error(error, &last_error, &timed_out, &cancelled);
        ctx.eval::<(), _>(source.as_bytes().to_vec()).map_err(map)?;

        let payload_text = serde_json::to_string(&payload).map_err(|error| {
            ExtError::Script(format!("payload is not JSON-serialisable: {error}"))
        })?;
        let payload_literal = serde_json::to_string(&payload_text).map_err(|error| {
            ExtError::Script(format!("payload is not JSON-serialisable: {error}"))
        })?;
        let expr = format!(
            "(function () {{ \
                if (typeof sovera.invoke !== 'function') {{ \
                    throw new Error('sovera.invoke is not a function'); \
                }} \
                var __result = sovera.invoke(JSON.parse({payload_literal})); \
                var __text = JSON.stringify(__result === undefined ? null : __result); \
                return __text === undefined ? 'null' : __text; \
             }})()"
        );
        let text: String = ctx.eval::<String, _>(expr.into_bytes()).map_err(map)?;
        serde_json::from_str(&text)
            .map_err(|error| ExtError::Script(format!("script result is not JSON: {error}")))
    })
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use serde_json::json;
    use sovera_core::{Capability as CoreCapability, GrantStore, MountTable, Store};
    use sovera_testkit::MemoryVfs;
    use sovera_vfs::VfsBackend;

    use super::{JsHost, MAX_JS_SOURCE_BYTES};
    use crate::gateway::CapabilityGateway;
    use crate::manager::ExtError;
    use crate::{Capability, ExtensionManifest, ExtensionTier};

    const EXT: &str = "dev.example.js-test";

    fn setup(granted: bool) -> (JsHost, Arc<Store>) {
        let grant_store = Arc::new(GrantStore::open_in_memory().expect("grants"));
        if granted {
            grant_store
                .grant_subject(EXT, CoreCapability::FsRead, "/data/**")
                .expect("grant");
        }
        let store = Arc::new(Store::open_in_memory().expect("store"));
        let gateway = Arc::new(CapabilityGateway::new(grant_store, Arc::clone(&store)));
        gateway.register_manifest(ExtensionManifest {
            id: EXT.to_owned(),
            name: "JS Test".to_owned(),
            version: "0.1.0".to_owned(),
            api: "0".to_owned(),
            tier: ExtensionTier::Js,
            entry: "main.js".to_owned(),
            capabilities: vec![Capability::FsRead("/data/**".to_owned())],
        });
        gateway.set_enabled(EXT, true);

        let mut vfs = MemoryVfs::new();
        vfs.insert_dir("/data");
        vfs.insert_file("/data/alpha.txt", b"hello");
        let mounts = MountTable::with_default_backend(Arc::new(vfs) as Arc<dyn VfsBackend>);
        (JsHost::new(gateway, mounts), store)
    }

    #[tokio::test]
    async fn granted_fs_read_via_invoke() {
        let (host, _store) = setup(true);
        let result = host
            .run_script(
                EXT,
                "sovera.invoke = function (payload) { return sovera.fs.read(payload.path); };",
                &json!({"path": "/data/alpha.txt"}),
            )
            .await
            .expect("granted read");
        assert_eq!(result, json!("hello"));
    }

    #[tokio::test]
    async fn payload_round_trips_through_invoke() {
        let (host, _store) = setup(false);
        let result = host
            .run_script(
                EXT,
                "sovera.invoke = function (payload) { return { echo: payload, doubled: payload.n * 2 }; };",
                &json!({"n": 21, "label": "x"}),
            )
            .await
            .expect("payload round trip");
        assert_eq!(
            result,
            json!({"echo": {"n": 21, "label": "x"}, "doubled": 42})
        );
    }

    #[tokio::test]
    async fn denied_without_grant_returns_not_granted() {
        let (host, _store) = setup(false);
        let result = host
            .run_script(
                EXT,
                "sovera.invoke = function () { return sovera.fs.read('/data/alpha.txt'); };",
                &json!(null),
            )
            .await;
        assert!(
            matches!(result, Err(ExtError::NotGranted(_))),
            "expected NotGranted, got {result:?}"
        );
    }

    #[tokio::test]
    async fn syntax_error_is_a_script_error() {
        let (host, _store) = setup(false);
        let result = host
            .run_script(EXT, "sovera.invoke = function( {", &json!(null))
            .await;
        assert!(
            matches!(result, Err(ExtError::Script(_))),
            "expected Script, got {result:?}"
        );
    }

    #[tokio::test]
    async fn oversize_source_is_refused_before_running() {
        let (host, _store) = setup(false);
        let source = "x".repeat(MAX_JS_SOURCE_BYTES + 1);
        let result = host.run_script(EXT, &source, &json!(null)).await;
        assert!(
            matches!(result, Err(ExtError::Script(_))),
            "expected Script, got {result:?}"
        );
    }

    #[tokio::test]
    async fn infinite_loop_is_interrupted_by_the_deadline() {
        let (host, _store) = setup(false);
        let result = host
            .run_script(
                EXT,
                "sovera.invoke = function () { while (true) {} };",
                &json!(null),
            )
            .await;
        assert!(
            matches!(result, Err(ExtError::Timeout)),
            "expected Timeout, got {result:?}"
        );
    }
}
