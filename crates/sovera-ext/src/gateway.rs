// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

//! The capability gateway: the only authority path for host calls
//! (ADR-0017 D2/D4).
//!
//! Both tiers (Lua in-process, WASM via the companion) act on the system
//! exclusively through [`CapabilityGateway::check`]. A call is allowed
//! only when **all** of these hold, deny by default at every step:
//!
//! 1. the extension is enabled (the enabled set is checked first, so
//!    disabling is an instant revoke);
//! 2. the extension's manifest declares the capability with a scope that
//!    [`scope_matches`] the requested scope;
//! 3. the user [`GrantStore`] holds a matching grant *for this extension*
//!    (subject = extension id, then the `'*'` wildcard subject), mapping
//!    ext `FsRead`/`FsWrite`/`NetFetch` onto core `fs.read`/`fs.write`/
//!    `net.fetch`. `UiPalette` has no core counterpart and needs only
//!    steps 1–2.
//!
//! Every decision is appended to the audit chain (`ext.invoke` on allow,
//! `ext.deny` on refusal) with detail `"<id> <cap> <scope> <outcome>"`.
//!
//! Grants are per-extension subjects since M6 (ADR-0018 D1B/D3): a row held
//! by another subject — including the core subject — never satisfies step
//! 3; pre-M6 rows migrated to the wildcard subject still do, until a face
//! copies them onto the extension via
//! `ExtensionManager::migrate_wildcard_grants`.
//!
//! The gateway is also the [`HostCallHandler`] for WASM guest→host
//! callbacks and the dispatch behind the JS tier: [`CapabilityGateway::
//! host_call`] implements the same method whitelist and checks as the Lua
//! host (`fs.list/read/write/mkdir`, `net.fetch`, `ui.palette.*`, `log`),
//! resolving paths through a caller-supplied [`MountTable`] (or the one
//! stored via [`CapabilityGateway::set_mounts`] when called through the
//! handler trait, which carries no mounts).

use std::collections::{BTreeMap, BTreeSet};
use std::io::{Read, Write};
use std::net::TcpStream;
use std::sync::{Arc, RwLock, RwLockReadGuard, RwLockWriteGuard};
use std::time::Duration;

use serde_json::Value;
use sovera_core::{Capability as CoreCapability, GrantStore, MountTable, Store, scope_matches};
use sovera_vfs::VfsPath;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::manager::{ExtError, io_error};
use crate::wasm_client::HostCallHandler;
use crate::{Capability, ExtensionManifest};

/// Maps an ext manifest capability onto its core grant capability.
/// `UiPalette` has no core counterpart.
pub(crate) fn core_capability(capability: &Capability) -> Option<CoreCapability> {
    match capability {
        Capability::FsRead(_) => Some(CoreCapability::FsRead),
        Capability::FsWrite(_) => Some(CoreCapability::FsWrite),
        Capability::NetFetch(_) => Some(CoreCapability::NetFetch),
        Capability::UiPalette => None,
    }
}

/// The scope a manifest capability carries (empty-ish placeholder for the
/// scopeless `UiPalette`, whose scope is the literal `palette`).
pub(crate) fn capability_scope(capability: &Capability) -> &str {
    match capability {
        Capability::FsRead(scope) | Capability::FsWrite(scope) | Capability::NetFetch(scope) => {
            scope
        }
        Capability::UiPalette => "palette",
    }
}

/// Stable dotted name of an ext capability, used in audit details.
fn capability_name(capability: &Capability) -> &'static str {
    match capability {
        Capability::FsRead(_) => "fs.read",
        Capability::FsWrite(_) => "fs.write",
        Capability::UiPalette => "ui.palette",
        Capability::NetFetch(_) => "net.fetch",
    }
}

/// Per-read / per-write / per-response byte cap for host calls (16 MiB).
///
/// Shared by the Lua host (`lua::MAX_FS_BYTES` is this same value) and the
/// JSON host-call dispatch below, so every tier enforces one cap.
pub(crate) const HOST_CALL_MAX_BYTES: u64 = 16 * 1024 * 1024;

/// Socket timeout for the minimal built-in HTTP client (see
/// [`host_net_fetch`]).
const NET_TIMEOUT: Duration = Duration::from_secs(5);

/// Runs a backend future to completion on a throwaway current-thread
/// runtime. Host functions execute on blocking threads (the Lua/JS
/// `spawn_blocking` thread, or the WASM client's dispatch thread), which
/// have no reactor of their own; a fresh runtime per call keeps this simple
/// and correct for local and in-memory backends alike.
pub(crate) fn block_on<F, T>(future: F) -> Result<T, ExtError>
where
    F: std::future::Future<Output = Result<T, ExtError>> + Send + 'static,
    T: Send + 'static,
{
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|error| ExtError::Io(format!("tokio runtime: {error}")))?;
    runtime.block_on(future)
}

/// Reads `path` for `ext_id` after the gateway check (FsRead). Shared by
/// the Lua host and the JSON host-call dispatch (extracted from lua.rs in
/// M6 so both tiers run identical authority + backend code).
pub(crate) fn host_fs_read_bytes(
    gateway: &CapabilityGateway,
    mounts: &MountTable,
    ext_id: &str,
    path: &str,
) -> Result<Vec<u8>, ExtError> {
    let path = path.to_owned();
    gateway.check(ext_id, &Capability::FsRead(path.clone()), &path)?;
    let vpath = VfsPath::parse(&path).map_err(io_error)?;
    let backend = mounts.backend_for(&vpath).map_err(io_error)?;
    block_on(async move {
        let reader = backend.open_read(&vpath).await.map_err(io_error)?;
        let mut buf = Vec::new();
        reader
            .take(HOST_CALL_MAX_BYTES + 1)
            .read_to_end(&mut buf)
            .await
            .map_err(io_error)?;
        if buf.len() as u64 > HOST_CALL_MAX_BYTES {
            return Err(ExtError::Io(format!(
                "{path}: read exceeds the {HOST_CALL_MAX_BYTES} byte cap"
            )));
        }
        Ok(buf)
    })
}

/// Lists `path` for `ext_id` after the gateway check (FsRead).
pub(crate) fn host_fs_list_names(
    gateway: &CapabilityGateway,
    mounts: &MountTable,
    ext_id: &str,
    path: &str,
) -> Result<Vec<String>, ExtError> {
    let path = path.to_owned();
    gateway.check(ext_id, &Capability::FsRead(path.clone()), &path)?;
    let vpath = VfsPath::parse(&path).map_err(io_error)?;
    let backend = mounts.backend_for(&vpath).map_err(io_error)?;
    block_on(async move {
        let entries = backend.read_dir(&vpath).await.map_err(io_error)?;
        Ok(entries.into_iter().map(|entry| entry.name).collect())
    })
}

/// Writes `content` to `path` for `ext_id` after the gateway check
/// (FsWrite), enforcing the shared byte cap.
pub(crate) fn host_fs_write_bytes(
    gateway: &CapabilityGateway,
    mounts: &MountTable,
    ext_id: &str,
    path: &str,
    content: Vec<u8>,
) -> Result<(), ExtError> {
    if content.len() as u64 > HOST_CALL_MAX_BYTES {
        return Err(ExtError::Io(format!(
            "{path}: write exceeds the {HOST_CALL_MAX_BYTES} byte cap"
        )));
    }
    let path = path.to_owned();
    gateway.check(ext_id, &Capability::FsWrite(path.clone()), &path)?;
    let vpath = VfsPath::parse(&path).map_err(io_error)?;
    let backend = mounts.backend_for(&vpath).map_err(io_error)?;
    block_on(async move {
        let mut writer = backend.open_write(&vpath).await.map_err(io_error)?;
        writer.write_all(&content).await.map_err(io_error)?;
        writer.flush().await.map_err(io_error)?;
        writer.shutdown().await.map_err(io_error)?;
        Ok(())
    })
}

/// Creates `path` (recursively) for `ext_id` after the gateway check
/// (FsWrite).
pub(crate) fn host_fs_mkdir(
    gateway: &CapabilityGateway,
    mounts: &MountTable,
    ext_id: &str,
    path: &str,
) -> Result<(), ExtError> {
    let path = path.to_owned();
    gateway.check(ext_id, &Capability::FsWrite(path.clone()), &path)?;
    let vpath = VfsPath::parse(&path).map_err(io_error)?;
    let backend = mounts.backend_for(&vpath).map_err(io_error)?;
    block_on(async move {
        backend.create_dir(&vpath, true).await.map_err(io_error)?;
        Ok(())
    })
}

/// Minimal HTTP/1.0 GET (the v0 limits from the Lua host apply unchanged):
/// plain `http://` only, `https://` unsupported, status must be 2xx, body
/// capped at [`HOST_CALL_MAX_BYTES`]. Callers must run the gateway
/// NetFetch check first.
pub(crate) fn host_net_fetch(url: &str) -> Result<String, ExtError> {
    if url.starts_with("https://") {
        return Err(io_error(
            "https net.fetch is not supported by the host http client",
        ));
    }
    let rest = url
        .strip_prefix("http://")
        .ok_or_else(|| io_error(format!("only http:// URLs are supported: {url}")))?;
    if url.chars().any(|c| c.is_control() || c == ' ') {
        return Err(io_error(format!("malformed URL: {url}")));
    }
    let (authority, path) = match rest.split_once('/') {
        Some((authority, tail)) => (authority, format!("/{tail}")),
        None => (rest, "/".to_owned()),
    };
    let authority = authority.rsplit('@').next().unwrap_or(authority);
    if authority.contains('[') {
        return Err(io_error("IPv6 literal URLs are not supported"));
    }
    let (host, port) = match authority.rsplit_once(':') {
        Some((host, port)) => {
            let port: u16 = port
                .parse()
                .map_err(|_| io_error(format!("invalid port in URL: {url}")))?;
            (host.to_owned(), port)
        }
        None => (authority.to_owned(), 80),
    };
    if host.is_empty() {
        return Err(io_error(format!("missing host in URL: {url}")));
    }

    let mut stream = TcpStream::connect((host.as_str(), port)).map_err(io_error)?;
    stream
        .set_read_timeout(Some(NET_TIMEOUT))
        .map_err(io_error)?;
    stream
        .set_write_timeout(Some(NET_TIMEOUT))
        .map_err(io_error)?;
    let request = format!(
        "GET {path} HTTP/1.0\r\nHost: {authority}\r\nUser-Agent: sovera-ext (host call)\r\nAccept: */*\r\nConnection: close\r\n\r\n"
    );
    stream.write_all(request.as_bytes()).map_err(io_error)?;

    let mut raw = Vec::new();
    stream
        .take(HOST_CALL_MAX_BYTES + 1)
        .read_to_end(&mut raw)
        .map_err(io_error)?;
    if raw.len() as u64 > HOST_CALL_MAX_BYTES {
        return Err(io_error(format!(
            "response exceeds the {HOST_CALL_MAX_BYTES} byte cap"
        )));
    }
    let header_end = raw
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .ok_or_else(|| ExtError::Protocol("malformed http response".to_owned()))?;
    let head = String::from_utf8_lossy(&raw[..header_end]);
    let status_line = head.lines().next().unwrap_or("");
    let status: u32 = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|token| token.parse().ok())
        .ok_or_else(|| ExtError::Protocol("malformed http status line".to_owned()))?;
    if !(200..300).contains(&status) {
        return Err(io_error(format!("http status {status}")));
    }
    Ok(String::from_utf8_lossy(&raw[header_end + 4..]).into_owned())
}

/// Extracts a string parameter for a JSON host call: `params[key]` when
/// `params` is an object, or `params` itself (single-string shorthand)
/// when it is a JSON string.
fn host_call_string_param(params: &Value, key: &str, method: &str) -> Result<String, ExtError> {
    if let Some(text) = params.as_str() {
        return Ok(text.to_owned());
    }
    params
        .get(key)
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| {
            ExtError::Protocol(format!("host call {method}: missing string param '{key}'"))
        })
}

/// Extracts a required object field for a JSON host call.
fn host_call_field<'a>(params: &'a Value, key: &str, method: &str) -> Result<&'a Value, ExtError> {
    params
        .get(key)
        .ok_or_else(|| ExtError::Protocol(format!("host call {method}: missing param '{key}'")))
}

/// The sole enforcement point between extensions and host authority.
///
/// Interior-locked (`&self` methods throughout) so hosts and the manager
/// can share one gateway behind an `Arc` from several threads. The
/// backing stores are `Sync` in their own right (`Store` serialises its
/// connection internally), so the gateway is `Send + Sync` and can be
/// captured by the Lua host's `spawn_blocking` thread.
pub struct CapabilityGateway {
    grants: Arc<GrantStore>,
    store: Arc<Store>,
    enabled: RwLock<BTreeSet<String>>,
    manifests: RwLock<BTreeMap<String, ExtensionManifest>>,
    /// Palette commands registered via JSON host calls (WASM/JS tiers).
    /// The Lua host keeps its own palette on `LuaHost`; both enforce the
    /// same manifest `UiPalette` check before registering.
    palette: RwLock<Vec<String>>,
    /// Mount table used when host calls arrive through the
    /// [`HostCallHandler`] trait, whose dispatch signature carries no
    /// mounts. Faces that wire WASM callbacks call
    /// [`CapabilityGateway::set_mounts`] once at setup.
    mounts: RwLock<Option<MountTable>>,
}

impl CapabilityGateway {
    /// Creates a gateway over `grants` with `store` as its audit sink.
    ///
    /// In production both point at the same database (one arc from
    /// `GrantStore::store()` is not shareable, so faces open the grant
    /// store and the audit store on the same path); tests may use two
    /// in-memory stores and verify the audit one.
    pub fn new(grants: Arc<GrantStore>, store: Arc<Store>) -> Self {
        Self {
            grants,
            store,
            enabled: RwLock::new(BTreeSet::new()),
            manifests: RwLock::new(BTreeMap::new()),
            palette: RwLock::new(Vec::new()),
            mounts: RwLock::new(None),
        }
    }

    /// Returns the backing grant store (faces grant/revoke through it).
    pub fn grants(&self) -> &Arc<GrantStore> {
        &self.grants
    }

    /// Returns the audit store.
    pub fn store(&self) -> &Arc<Store> {
        &self.store
    }

    /// Registers (or replaces) the manifest for its `id`.
    pub fn register_manifest(&self, manifest: ExtensionManifest) {
        self.write_manifests().insert(manifest.id.clone(), manifest);
    }

    /// Removes the manifest and enabled flag for `id`, if present.
    pub fn unregister_manifest(&self, id: &str) {
        self.write_manifests().remove(id);
        self.write_enabled().remove(id);
    }

    /// Returns the registered manifest for `id`, if any.
    pub fn manifest(&self, id: &str) -> Option<ExtensionManifest> {
        self.read_manifests().get(id).cloned()
    }

    /// Returns every registered manifest, sorted by id.
    pub fn manifests(&self) -> Vec<ExtensionManifest> {
        self.read_manifests().values().cloned().collect()
    }

    /// Returns whether `id` is currently enabled.
    pub fn is_enabled(&self, id: &str) -> bool {
        self.read_enabled().contains(id)
    }

    /// Restores a persisted enabled flag without auditing: used when a
    /// manager is constructed over an existing store, where re-auditing
    /// every restored extension on each startup would flood the chain.
    /// Live flips go through [`Self::set_enabled`] (audited).
    pub(crate) fn restore_enabled(&self, id: &str, enabled: bool) {
        let mut set = self.write_enabled();
        if enabled {
            set.insert(id.to_owned());
        } else {
            set.remove(id);
        }
    }

    /// Enables or disables `id`, auditing `ext.enable` / `ext.disable`.
    /// Disabling takes effect on the very next [`Self::check`].
    pub fn set_enabled(&self, id: &str, enabled: bool) {
        {
            let mut set = self.write_enabled();
            if enabled {
                set.insert(id.to_owned());
            } else {
                set.remove(id);
            }
        }
        if enabled {
            self.audit("ext.enable", &format!("{id} enable allow"));
        } else {
            self.audit("ext.disable", &format!("{id} disable allow"));
        }
    }

    /// Appends one audit row. Best-effort by design: an audit failure
    /// must not turn an allowed host call into a different failure, and
    /// the chain still verifies over whatever rows landed.
    pub fn audit(&self, action: &str, detail: &str) {
        let _ = self.store.append_audit(action, detail);
    }

    /// Checks whether extension `ext_id` may exercise `capability` on
    /// `scope` (a path, a URL, or a literal such as `palette`).
    ///
    /// The capability value's own scope string is advisory; `scope` is
    /// the concrete requested scope that must match both the manifest
    /// declaration and a user grant.
    ///
    /// # Errors
    ///
    /// Returns [`ExtError::NotGranted`] (after auditing `ext.deny`) when
    /// the extension is disabled or unregistered, the manifest does not
    /// declare the capability for this scope, or no user grant covers it.
    pub fn check(
        &self,
        ext_id: &str,
        capability: &Capability,
        scope: &str,
    ) -> Result<(), ExtError> {
        let cap_name = capability_name(capability);
        let deny = |reason: String| {
            let detail = format!("{ext_id} {cap_name} {scope} deny: {reason}");
            self.audit("ext.deny", &detail);
            ExtError::NotGranted(format!("{ext_id} {cap_name} {scope}: {reason}"))
        };

        if !self.is_enabled(ext_id) {
            return Err(deny("extension is not enabled".to_owned()));
        }
        let manifest = match self.manifest(ext_id) {
            Some(manifest) => manifest,
            None => return Err(deny("extension is not registered".to_owned())),
        };
        let declared = manifest
            .capabilities
            .iter()
            .any(|declared| match (declared, capability) {
                (Capability::FsRead(declared_scope), Capability::FsRead(_))
                | (Capability::FsWrite(declared_scope), Capability::FsWrite(_))
                | (Capability::NetFetch(declared_scope), Capability::NetFetch(_)) => {
                    scope_matches(declared_scope, scope)
                }
                (Capability::UiPalette, Capability::UiPalette) => true,
                _ => false,
            });
        if !declared {
            return Err(deny(
                "capability/scope is not declared in the manifest".to_owned(),
            ));
        }
        if let Some(core) = core_capability(capability) {
            match self.grants.check_subject(ext_id, core, scope) {
                Ok(true) => {}
                Ok(false) => {
                    return Err(deny("no user grant for this capability/scope".to_owned()));
                }
                Err(error) => return Err(deny(format!("grant store error: {error}"))),
            }
        }
        self.audit("ext.invoke", &format!("{ext_id} {cap_name} {scope} allow"));
        Ok(())
    }

    /// Stores the mount table used for filesystem host calls that arrive
    /// through the [`HostCallHandler`] trait (WASM callbacks). Direct
    /// [`CapabilityGateway::host_call`] callers (the JS tier) pass their
    /// mounts explicitly and do not need this.
    pub fn set_mounts(&self, mounts: MountTable) {
        *self
            .mounts
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(mounts);
    }

    /// Returns the mount table stored via [`CapabilityGateway::set_mounts`],
    /// if any.
    pub fn mount_table(&self) -> Option<MountTable> {
        self.mounts
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    /// Palette commands registered through JSON host calls (WASM/JS
    /// tiers), in registration order.
    pub fn palette_commands(&self) -> Vec<String> {
        self.palette
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    fn register_palette_command(&self, name: &str) {
        let mut commands = self
            .palette
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if !commands.iter().any(|existing| existing == name) {
            commands.push(name.to_owned());
        }
    }

    /// Dispatches one JSON host call for `ext_id` against `mounts`
    /// (ADR-0018 D2): the same whitelist, gateway checks and backend
    /// resolution as the Lua host, shared by the WASM callback path (via
    /// the [`HostCallHandler`] impl) and the in-process JS tier.
    ///
    /// | method | params | result |
    /// |---|---|---|
    /// | `fs.list` | `{path}` or string | array of names |
    /// | `fs.read` | `{path}` or string | file content (lossy UTF-8, ≤16 MiB) |
    /// | `fs.write` | `{path, content}` (`data` also accepted) | `true` |
    /// | `fs.mkdir` | `{path}` or string | `true` |
    /// | `net.fetch` | `{url}` or string | response body (≤16 MiB) |
    /// | `ui.palette.register` | `{name}` or string | the registered name |
    /// | `ui.palette.list` | any | array of registered names |
    /// | `log` | `{message}`, string, or any JSON | `null` (audited) |
    ///
    /// # Errors
    ///
    /// Returns [`ExtError::HostCallDenied`] for methods outside the
    /// whitelist, [`ExtError::NotGranted`] from the gateway check,
    /// [`ExtError::Protocol`] for malformed params, and [`ExtError::Io`]
    /// for backend failures.
    pub fn host_call(
        &self,
        mounts: &MountTable,
        ext_id: &str,
        method: &str,
        params: &Value,
    ) -> Result<Value, ExtError> {
        self.dispatch_host_call(Some(mounts), ext_id, method, params)
    }

    fn dispatch_host_call(
        &self,
        mounts: Option<&MountTable>,
        ext_id: &str,
        method: &str,
        params: &Value,
    ) -> Result<Value, ExtError> {
        fn require_mounts<'m>(
            mounts: Option<&'m MountTable>,
            method: &str,
        ) -> Result<&'m MountTable, ExtError> {
            mounts.ok_or_else(|| {
                ExtError::Io(format!("host call {method}: no mount table configured"))
            })
        }

        match method {
            "fs.list" => {
                let path = host_call_string_param(params, "path", method)?;
                let names =
                    host_fs_list_names(self, require_mounts(mounts, method)?, ext_id, &path)?;
                Ok(Value::Array(names.into_iter().map(Value::String).collect()))
            }
            "fs.read" => {
                let path = host_call_string_param(params, "path", method)?;
                let bytes =
                    host_fs_read_bytes(self, require_mounts(mounts, method)?, ext_id, &path)?;
                Ok(Value::String(String::from_utf8_lossy(&bytes).into_owned()))
            }
            "fs.write" => {
                let path = host_call_field(params, "path", method)?
                    .as_str()
                    .ok_or_else(|| {
                        ExtError::Protocol(format!(
                            "host call {method}: param 'path' must be a string"
                        ))
                    })?
                    .to_owned();
                let content = params
                    .get("content")
                    .or_else(|| params.get("data"))
                    .and_then(Value::as_str)
                    .ok_or_else(|| {
                        ExtError::Protocol(format!(
                            "host call {method}: missing string param 'content'"
                        ))
                    })?
                    .to_owned();
                host_fs_write_bytes(
                    self,
                    require_mounts(mounts, method)?,
                    ext_id,
                    &path,
                    content.into_bytes(),
                )?;
                Ok(Value::Bool(true))
            }
            "fs.mkdir" => {
                let path = host_call_string_param(params, "path", method)?;
                host_fs_mkdir(self, require_mounts(mounts, method)?, ext_id, &path)?;
                Ok(Value::Bool(true))
            }
            "net.fetch" => {
                let url = host_call_string_param(params, "url", method)?;
                self.check(ext_id, &Capability::NetFetch(url.clone()), &url)?;
                Ok(Value::String(host_net_fetch(&url)?))
            }
            "ui.palette.register" => {
                let name = host_call_string_param(params, "name", method)?;
                self.check(ext_id, &Capability::UiPalette, "palette")?;
                self.register_palette_command(&name);
                Ok(Value::String(name))
            }
            "ui.palette.list" => {
                self.check(ext_id, &Capability::UiPalette, "palette")?;
                Ok(Value::Array(
                    self.palette_commands()
                        .into_iter()
                        .map(Value::String)
                        .collect(),
                ))
            }
            "log" => {
                let message = if let Some(text) = params.as_str() {
                    text.to_owned()
                } else if let Some(text) = params.get("message").and_then(Value::as_str) {
                    text.to_owned()
                } else {
                    params.to_string()
                };
                let truncated: String = message.chars().take(256).collect();
                self.audit("ext.log", &format!("{ext_id} log {truncated}"));
                Ok(Value::Null)
            }
            other => Err(ExtError::HostCallDenied(format!(
                "unknown host call method '{other}'"
            ))),
        }
    }

    fn read_enabled(&self) -> RwLockReadGuard<'_, BTreeSet<String>> {
        self.enabled
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn write_enabled(&self) -> RwLockWriteGuard<'_, BTreeSet<String>> {
        self.enabled
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn read_manifests(&self) -> RwLockReadGuard<'_, BTreeMap<String, ExtensionManifest>> {
        self.manifests
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn write_manifests(&self) -> RwLockWriteGuard<'_, BTreeMap<String, ExtensionManifest>> {
        self.manifests
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

/// The gateway as the WASM callback handler: dispatch carries no mount
/// table, so filesystem methods resolve through the table stored with
/// [`CapabilityGateway::set_mounts`]. Mount-less methods (`net.fetch`,
/// `ui.palette.*`, `log`) work without one.
impl HostCallHandler for CapabilityGateway {
    fn dispatch(
        &self,
        ext_id: &str,
        method: &str,
        params: &serde_json::Value,
    ) -> Result<serde_json::Value, ExtError> {
        let mounts = self.mount_table();
        self.dispatch_host_call(mounts.as_ref(), ext_id, method, params)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use sovera_core::{Capability as CoreCapability, GrantStore, Store};

    use super::CapabilityGateway;
    use crate::manager::ExtError;
    use crate::{Capability, ExtensionManifest, ExtensionTier};

    fn gateway() -> (CapabilityGateway, Arc<GrantStore>, Arc<Store>) {
        let grants = Arc::new(GrantStore::open_in_memory().expect("grants"));
        let store = Arc::new(Store::open_in_memory().expect("store"));
        let gateway = CapabilityGateway::new(Arc::clone(&grants), Arc::clone(&store));
        (gateway, grants, store)
    }

    fn manifest(id: &str, capabilities: Vec<Capability>) -> ExtensionManifest {
        ExtensionManifest {
            id: id.to_owned(),
            name: "Test".to_owned(),
            version: "0.1.0".to_owned(),
            api: "0".to_owned(),
            tier: ExtensionTier::Script,
            entry: "main.lua".to_owned(),
            capabilities,
        }
    }

    fn setup() -> (CapabilityGateway, Arc<GrantStore>, Arc<Store>) {
        let (gateway, grants, store) = gateway();
        gateway.register_manifest(manifest(
            "dev.example.test",
            vec![
                Capability::FsRead("/data/sub/**".to_owned()),
                Capability::FsWrite("/data/**".to_owned()),
                Capability::UiPalette,
                Capability::NetFetch("https://api.example.com/**".to_owned()),
            ],
        ));
        (gateway, grants, store)
    }

    #[test]
    fn disabled_extension_is_denied_even_with_grant() {
        let (gateway, grants, _store) = setup();
        grants
            .grant_subject("dev.example.test", CoreCapability::FsRead, "/data/**")
            .expect("grant");
        let result = gateway.check(
            "dev.example.test",
            &Capability::FsRead("/data/sub/a.txt".to_owned()),
            "/data/sub/a.txt",
        );
        assert!(matches!(result, Err(ExtError::NotGranted(_))));
    }

    #[test]
    fn unregistered_extension_is_denied() {
        let (gateway, grants, _store) = setup();
        gateway.set_enabled("dev.example.ghost", true);
        grants
            .grant_subject("dev.example.ghost", CoreCapability::FsRead, "*")
            .expect("grant");
        let result = gateway.check(
            "dev.example.ghost",
            &Capability::FsRead("/data/a.txt".to_owned()),
            "/data/a.txt",
        );
        assert!(matches!(result, Err(ExtError::NotGranted(_))));
    }

    #[test]
    fn missing_grant_is_denied() {
        let (gateway, _grants, _store) = setup();
        gateway.set_enabled("dev.example.test", true);
        let result = gateway.check(
            "dev.example.test",
            &Capability::FsRead("/data/sub/a.txt".to_owned()),
            "/data/sub/a.txt",
        );
        assert!(matches!(result, Err(ExtError::NotGranted(_))));
    }

    #[test]
    fn manifest_and_grant_must_both_cover_the_scope() {
        let (gateway, grants, _store) = setup();
        gateway.set_enabled("dev.example.test", true);
        grants
            .grant_subject("dev.example.test", CoreCapability::FsRead, "/data/**")
            .expect("grant");

        // Manifest declares /data/sub/** and the grant covers /data/**.
        assert!(
            gateway
                .check(
                    "dev.example.test",
                    &Capability::FsRead("/data/sub/a.txt".to_owned()),
                    "/data/sub/a.txt",
                )
                .is_ok()
        );
        // Grant covers /data/** but the manifest only declares /data/sub/**.
        assert!(matches!(
            gateway.check(
                "dev.example.test",
                &Capability::FsRead("/data/other.txt".to_owned()),
                "/data/other.txt",
            ),
            Err(ExtError::NotGranted(_))
        ));
        // Wrong capability: a read grant does not authorise a write.
        assert!(matches!(
            gateway.check(
                "dev.example.test",
                &Capability::FsWrite("/data/sub/a.txt".to_owned()),
                "/data/sub/a.txt",
            ),
            Err(ExtError::NotGranted(_))
        ));
    }

    #[test]
    fn wider_grant_alone_does_not_widen_the_manifest() {
        let (gateway, grants, _store) = setup();
        gateway.set_enabled("dev.example.test", true);
        grants
            .grant_subject("dev.example.test", CoreCapability::FsRead, "*")
            .expect("grant");
        assert!(matches!(
            gateway.check(
                "dev.example.test",
                &Capability::FsRead("/etc/passwd".to_owned()),
                "/etc/passwd",
            ),
            Err(ExtError::NotGranted(_))
        ));
    }

    #[test]
    fn ui_palette_needs_manifest_and_enabled_only() {
        let (gateway, _grants, _store) = setup();
        gateway.set_enabled("dev.example.test", true);
        assert!(
            gateway
                .check("dev.example.test", &Capability::UiPalette, "palette")
                .is_ok(),
            "no user grant exists for ui.palette"
        );

        gateway.register_manifest(manifest("dev.example.plain", vec![]));
        gateway.set_enabled("dev.example.plain", true);
        assert!(matches!(
            gateway.check("dev.example.plain", &Capability::UiPalette, "palette"),
            Err(ExtError::NotGranted(_))
        ));
    }

    #[test]
    fn net_fetch_is_denied_by_default_and_allowed_with_grant() {
        let (gateway, grants, _store) = setup();
        gateway.set_enabled("dev.example.test", true);
        let url = "https://api.example.com/feed";
        assert!(matches!(
            gateway.check(
                "dev.example.test",
                &Capability::NetFetch(url.to_owned()),
                url,
            ),
            Err(ExtError::NotGranted(_))
        ));

        grants
            .grant_subject("dev.example.test", CoreCapability::NetFetch, "*")
            .expect("grant");
        assert!(
            gateway
                .check(
                    "dev.example.test",
                    &Capability::NetFetch(url.to_owned()),
                    url,
                )
                .is_ok()
        );
        // Outside the manifest's declared origin scope still denies.
        assert!(matches!(
            gateway.check(
                "dev.example.test",
                &Capability::NetFetch("https://evil.example.com/feed".to_owned()),
                "https://evil.example.com/feed",
            ),
            Err(ExtError::NotGranted(_))
        ));
    }

    #[test]
    fn disable_is_an_instant_revoke_and_everything_is_audited() {
        let (gateway, grants, store) = setup();
        grants
            .grant_subject("dev.example.test", CoreCapability::FsRead, "/data/**")
            .expect("grant");
        gateway.set_enabled("dev.example.test", true);
        assert!(
            gateway
                .check(
                    "dev.example.test",
                    &Capability::FsRead("/data/sub/a.txt".to_owned()),
                    "/data/sub/a.txt",
                )
                .is_ok()
        );

        gateway.set_enabled("dev.example.test", false);
        assert!(matches!(
            gateway.check(
                "dev.example.test",
                &Capability::FsRead("/data/sub/a.txt".to_owned()),
                "/data/sub/a.txt",
            ),
            Err(ExtError::NotGranted(_))
        ));

        assert!(
            store.verify_audit_chain(),
            "audit chain must verify after allow + deny + enable/disable rows"
        );
    }

    #[test]
    fn core_subject_grants_do_not_authorise_extensions_but_wildcard_does() {
        let (gateway, grants, _store) = setup();
        gateway.set_enabled("dev.example.test", true);

        // Legacy core-subject row: visible to core checks, invisible here.
        grants
            .grant(CoreCapability::FsRead, "/data/**")
            .expect("core grant");
        let result = gateway.check(
            "dev.example.test",
            &Capability::FsRead("/data/sub/a.txt".to_owned()),
            "/data/sub/a.txt",
        );
        assert!(
            matches!(result, Err(ExtError::NotGranted(_))),
            "core-subject grant must not satisfy an extension check: {result:?}"
        );

        // Wildcard-subject row satisfies any extension subject.
        grants
            .grant_subject("*", CoreCapability::FsRead, "/data/**")
            .expect("wildcard grant");
        assert!(
            gateway
                .check(
                    "dev.example.test",
                    &Capability::FsRead("/data/sub/a.txt".to_owned()),
                    "/data/sub/a.txt",
                )
                .is_ok()
        );
    }

    #[test]
    fn host_call_dispatches_whitelist_and_denies_unknown_methods() {
        use serde_json::json;
        use sovera_core::MountTable;
        use sovera_testkit::MemoryVfs;
        use sovera_vfs::VfsBackend;

        let (gateway, grants, _store) = setup();
        // Widen the shared setup manifest (FsRead /data/sub/**) to /data/**.
        gateway.register_manifest(manifest(
            "dev.example.test",
            vec![
                Capability::FsRead("/data/**".to_owned()),
                Capability::FsWrite("/data/**".to_owned()),
                Capability::UiPalette,
            ],
        ));
        gateway.set_enabled("dev.example.test", true);
        grants
            .grant_subject("dev.example.test", CoreCapability::FsRead, "/data/**")
            .expect("grant read");
        grants
            .grant_subject("dev.example.test", CoreCapability::FsWrite, "/data/**")
            .expect("grant write");

        let mut vfs = MemoryVfs::new();
        vfs.insert_dir("/data");
        vfs.insert_file("/data/alpha.txt", b"hello");
        let mounts = MountTable::with_default_backend(Arc::new(vfs) as Arc<dyn VfsBackend>);

        let listed = gateway
            .host_call(
                &mounts,
                "dev.example.test",
                "fs.list",
                &json!({"path": "/data"}),
            )
            .expect("host fs.list");
        assert_eq!(listed, json!(["alpha.txt"]));

        let read = gateway
            .host_call(
                &mounts,
                "dev.example.test",
                "fs.read",
                &json!({"path": "/data/alpha.txt"}),
            )
            .expect("host fs.read");
        assert_eq!(read, json!("hello"));

        let written = gateway
            .host_call(
                &mounts,
                "dev.example.test",
                "fs.write",
                &json!({"path": "/data/beta.txt", "content": "world"}),
            )
            .expect("host fs.write");
        assert_eq!(written, json!(true));

        let palette = gateway
            .host_call(
                &mounts,
                "dev.example.test",
                "ui.palette.register",
                &json!({"name": "My Cmd"}),
            )
            .expect("host palette register");
        assert_eq!(palette, json!("My Cmd"));
        assert_eq!(gateway.palette_commands(), vec!["My Cmd".to_owned()]);

        let unknown = gateway.host_call(
            &mounts,
            "dev.example.test",
            "fs.delete",
            &json!({"path": "/data/alpha.txt"}),
        );
        assert!(matches!(unknown, Err(ExtError::HostCallDenied(_))));

        // Without the read grant the same call is denied by the gateway.
        grants
            .revoke_subject("dev.example.test", CoreCapability::FsRead, "/data/**")
            .expect("revoke read");
        let denied = gateway.host_call(
            &mounts,
            "dev.example.test",
            "fs.read",
            &json!({"path": "/data/alpha.txt"}),
        );
        assert!(matches!(denied, Err(ExtError::NotGranted(_))));
    }
}
