// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

//! Sandboxed Lua host (ADR-0017 D2/D4).
//!
//! Scripts run on a blocking thread in a fresh `mlua` state per
//! invocation: safe stdlib only (no IO/OS/PACKAGE/DEBUG, those globals
//! additionally stripped), a 64 MiB memory limit, a 10M-instruction and
//! 5 s wall-clock budget enforced by a count hook, and a cancellation
//! flag checked by the hook and by every host function.
//!
//! Lua never touches the disk or the network directly. Every host call
//! goes through the [`CapabilityGateway`] first (enabled → manifest
//! scope → user grant), and only then to a backend resolved through the
//! [`MountTable`] or to the minimal built-in HTTP client:
//!
//! | Lua (`sovera.*`, also as globals) | Authority |
//! |---|---|
//! | `fs.list(path)` → names | FsRead scope + grant |
//! | `fs.read(path)` → bytes (≤16 MiB) as string | FsRead scope + grant |
//! | `fs.write(path, string)` | FsWrite scope + grant |
//! | `fs.mkdir(path)` (recursive) | FsWrite scope + grant |
//! | `ui.palette.register(name)` / `ui.palette.list()` | UiPalette declared |
//! | `net.fetch(url)` → body (≤16 MiB) | NetFetch scope + grant; deny by default |
//! | `log(msg)` | Always; audited `ext.log` |
//!
//! `net.fetch` is a deliberately tiny HTTP/1.0 GET over `std::net`
//! (no external HTTP crate): plain `http://` only, `https://` is
//! unsupported in this build, status must be 2xx, body capped at
//! 16 MiB. Redirects, chunked framing and IPv6 literals are out of
//! scope for v0.

use std::io::{Read, Write};
use std::net::TcpStream;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use mlua::{Error as LuaError, HookTriggers, Lua, LuaOptions, StdLib, Value, VmState};
use sovera_core::MountTable;
use sovera_vfs::VfsPath;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::Capability;
use crate::gateway::CapabilityGateway;
use crate::manager::{ExtError, io_error};

/// Per-read / per-write / per-response byte cap (16 MiB).
pub const MAX_FS_BYTES: u64 = 16 * 1024 * 1024;

/// Lua heap limit per script run (64 MiB).
const LUA_MEMORY_LIMIT: usize = 64 * 1024 * 1024;
/// Instruction budget per script run.
const INSTRUCTION_BUDGET: i64 = 10_000_000;
/// Hook fires every this many VM instructions.
const HOOK_EVERY: u32 = 1000;
/// Wall-clock budget per script run (backstop under the instruction cap).
const WALL_BUDGET: Duration = Duration::from_secs(5);
/// `net.fetch` socket timeout.
const NET_TIMEOUT: Duration = Duration::from_secs(5);

/// Runs sandboxed Lua scripts against a gateway + mount table.
///
/// Palette registrations persist on the host across runs (they are host
/// state, not script state); each run gets a fresh Lua VM. Share behind
/// an `Arc` for faces.
pub struct LuaHost {
    gateway: Arc<CapabilityGateway>,
    mounts: MountTable,
    palette: Arc<RwLock<Vec<String>>>,
    cancelled: Arc<AtomicBool>,
}

impl LuaHost {
    /// Creates a host enforcing through `gateway` and resolving paths
    /// through `mounts`.
    pub fn new(gateway: Arc<CapabilityGateway>, mounts: MountTable) -> Self {
        Self {
            gateway,
            mounts,
            palette: Arc::new(RwLock::new(Vec::new())),
            cancelled: Arc::new(AtomicBool::new(false)),
        }
    }

    /// Requests cancellation of the script currently running, if any:
    /// the count hook aborts it and every host function refuses. The
    /// flag is cleared at the start of the next [`LuaHost::run_script`].
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
    }

    /// Returns the palette commands registered so far, in order.
    pub fn palette_commands(&self) -> Vec<String> {
        self.palette
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    /// Runs `source` as extension `ext_id` on a blocking thread and
    /// returns its scalar result (`""` for a nil return).
    ///
    /// # Errors
    ///
    /// Returns [`ExtError::NotGranted`] immediately for a disabled
    /// extension, [`ExtError::Timeout`] when the instruction/wall-clock
    /// budget is exhausted, and [`ExtError::Script`] for Lua runtime
    /// errors (including gateway denials raised inside host calls).
    pub async fn run_script(&self, ext_id: &str, source: &str) -> Result<String, ExtError> {
        if !self.gateway.is_enabled(ext_id) {
            self.gateway.audit(
                "ext.deny",
                &format!("{ext_id} lua script deny: extension is not enabled"),
            );
            return Err(ExtError::NotGranted(format!(
                "{ext_id} lua: extension is not enabled"
            )));
        }
        self.cancelled.store(false, Ordering::SeqCst);

        let gateway = Arc::clone(&self.gateway);
        let mounts = self.mounts.clone();
        let palette = Arc::clone(&self.palette);
        let cancelled = Arc::clone(&self.cancelled);
        let ext_id = ext_id.to_owned();
        let source = source.to_owned();
        match tokio::task::spawn_blocking(move || {
            run_lua(gateway, mounts, palette, cancelled, ext_id, source)
        })
        .await
        {
            Ok(result) => result,
            Err(error) => Err(ExtError::Script(format!("lua host task failed: {error}"))),
        }
    }
}

/// Maps an [`ExtError`] onto a Lua runtime error carrying the same text.
fn lua_err(error: ExtError) -> LuaError {
    LuaError::runtime(error.to_string())
}

fn script_error(error: LuaError) -> ExtError {
    ExtError::Script(error.to_string())
}

/// Runs a backend future to completion on a throwaway current-thread
/// runtime. Host functions execute on the Lua blocking thread, which has
/// no reactor of its own; a fresh runtime per call keeps this simple and
/// correct for local and in-memory backends alike.
fn block_on<F, T>(future: F) -> Result<T, ExtError>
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

fn check_cancelled(cancelled: &AtomicBool) -> Result<(), LuaError> {
    if cancelled.load(Ordering::SeqCst) {
        Err(LuaError::runtime("cancelled by host"))
    } else {
        Ok(())
    }
}

fn fs_read_bytes(
    gateway: &CapabilityGateway,
    mounts: &MountTable,
    cancelled: &AtomicBool,
    ext_id: &str,
    path: &str,
) -> Result<Vec<u8>, ExtError> {
    if cancelled.load(Ordering::SeqCst) {
        return Err(ExtError::Script("cancelled by host".to_owned()));
    }
    // Owned so the 'static block_on future does not borrow caller data.
    let path = path.to_owned();
    gateway.check(ext_id, &Capability::FsRead(path.clone()), &path)?;
    let vpath = VfsPath::parse(&path).map_err(io_error)?;
    let backend = mounts.backend_for(&vpath).map_err(io_error)?;
    block_on(async move {
        let reader = backend.open_read(&vpath).await.map_err(io_error)?;
        let mut buf = Vec::new();
        reader
            .take(MAX_FS_BYTES + 1)
            .read_to_end(&mut buf)
            .await
            .map_err(io_error)?;
        if buf.len() as u64 > MAX_FS_BYTES {
            return Err(ExtError::Io(format!(
                "{path}: read exceeds the {MAX_FS_BYTES} byte cap"
            )));
        }
        Ok(buf)
    })
}

fn fs_list_names(
    gateway: &CapabilityGateway,
    mounts: &MountTable,
    cancelled: &AtomicBool,
    ext_id: &str,
    path: &str,
) -> Result<Vec<String>, ExtError> {
    if cancelled.load(Ordering::SeqCst) {
        return Err(ExtError::Script("cancelled by host".to_owned()));
    }
    let path = path.to_owned();
    gateway.check(ext_id, &Capability::FsRead(path.clone()), &path)?;
    let vpath = VfsPath::parse(&path).map_err(io_error)?;
    let backend = mounts.backend_for(&vpath).map_err(io_error)?;
    block_on(async move {
        let entries = backend.read_dir(&vpath).await.map_err(io_error)?;
        Ok(entries.into_iter().map(|entry| entry.name).collect())
    })
}

fn fs_write_bytes(
    gateway: &CapabilityGateway,
    mounts: &MountTable,
    cancelled: &AtomicBool,
    ext_id: &str,
    path: &str,
    content: Vec<u8>,
) -> Result<(), ExtError> {
    if cancelled.load(Ordering::SeqCst) {
        return Err(ExtError::Script("cancelled by host".to_owned()));
    }
    if content.len() as u64 > MAX_FS_BYTES {
        return Err(ExtError::Io(format!(
            "{path}: write exceeds the {MAX_FS_BYTES} byte cap"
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

fn fs_mkdir(
    gateway: &CapabilityGateway,
    mounts: &MountTable,
    cancelled: &AtomicBool,
    ext_id: &str,
    path: &str,
) -> Result<(), ExtError> {
    if cancelled.load(Ordering::SeqCst) {
        return Err(ExtError::Script("cancelled by host".to_owned()));
    }
    let path = path.to_owned();
    gateway.check(ext_id, &Capability::FsWrite(path.clone()), &path)?;
    let vpath = VfsPath::parse(&path).map_err(io_error)?;
    let backend = mounts.backend_for(&vpath).map_err(io_error)?;
    block_on(async move {
        backend.create_dir(&vpath, true).await.map_err(io_error)?;
        Ok(())
    })
}

/// Minimal HTTP/1.0 GET (see the module docs for the v0 limits).
fn net_fetch(url: &str) -> Result<String, ExtError> {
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
        "GET {path} HTTP/1.0\r\nHost: {authority}\r\nUser-Agent: sovera-ext (lua host)\r\nAccept: */*\r\nConnection: close\r\n\r\n"
    );
    stream.write_all(request.as_bytes()).map_err(io_error)?;

    let mut raw = Vec::new();
    stream
        .take(MAX_FS_BYTES + 1)
        .read_to_end(&mut raw)
        .map_err(io_error)?;
    if raw.len() as u64 > MAX_FS_BYTES {
        return Err(io_error(format!(
            "response exceeds the {MAX_FS_BYTES} byte cap"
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

fn register_host_functions(
    lua: &Lua,
    gateway: &Arc<CapabilityGateway>,
    mounts: &MountTable,
    palette: &Arc<RwLock<Vec<String>>>,
    cancelled: &Arc<AtomicBool>,
    ext_id: &str,
) -> Result<(), ExtError> {
    let gateway = Arc::clone(gateway);
    let mounts = mounts.clone();
    let cancelled = Arc::clone(cancelled);
    let ext_id = ext_id.to_owned();

    // fs.read
    let read_gateway = Arc::clone(&gateway);
    let read_mounts = mounts.clone();
    let read_cancelled = Arc::clone(&cancelled);
    let read_ext = ext_id.clone();
    let read_fn = lua
        .create_function(
            move |lua, path: String| -> Result<mlua::LuaString, LuaError> {
                check_cancelled(&read_cancelled)?;
                let bytes = fs_read_bytes(
                    &read_gateway,
                    &read_mounts,
                    &read_cancelled,
                    &read_ext,
                    &path,
                )
                .map_err(lua_err)?;
                lua.create_string(&bytes)
            },
        )
        .map_err(script_error)?;

    // fs.list
    let list_gateway = Arc::clone(&gateway);
    let list_mounts = mounts.clone();
    let list_cancelled = Arc::clone(&cancelled);
    let list_ext = ext_id.clone();
    let list_fn = lua
        .create_function(move |lua, path: String| -> Result<Value, LuaError> {
            check_cancelled(&list_cancelled)?;
            let names = fs_list_names(
                &list_gateway,
                &list_mounts,
                &list_cancelled,
                &list_ext,
                &path,
            )
            .map_err(lua_err)?;
            let table = lua.create_table()?;
            for name in names {
                table.push(name)?;
            }
            Ok(Value::Table(table))
        })
        .map_err(script_error)?;

    // fs.write
    let write_gateway = Arc::clone(&gateway);
    let write_mounts = mounts.clone();
    let write_cancelled = Arc::clone(&cancelled);
    let write_ext = ext_id.clone();
    let write_fn = lua
        .create_function(
            move |_lua, (path, content): (String, String)| -> Result<(), LuaError> {
                check_cancelled(&write_cancelled)?;
                fs_write_bytes(
                    &write_gateway,
                    &write_mounts,
                    &write_cancelled,
                    &write_ext,
                    &path,
                    content.into_bytes(),
                )
                .map_err(lua_err)
            },
        )
        .map_err(script_error)?;

    // fs.mkdir
    let mkdir_gateway = Arc::clone(&gateway);
    let mkdir_mounts = mounts.clone();
    let mkdir_cancelled = Arc::clone(&cancelled);
    let mkdir_ext = ext_id.clone();
    let mkdir_fn = lua
        .create_function(move |_lua, path: String| -> Result<(), LuaError> {
            check_cancelled(&mkdir_cancelled)?;
            fs_mkdir(
                &mkdir_gateway,
                &mkdir_mounts,
                &mkdir_cancelled,
                &mkdir_ext,
                &path,
            )
            .map_err(lua_err)
        })
        .map_err(script_error)?;

    let fs_table = lua.create_table().map_err(script_error)?;
    fs_table.set("read", read_fn).map_err(script_error)?;
    fs_table.set("list", list_fn).map_err(script_error)?;
    fs_table.set("write", write_fn).map_err(script_error)?;
    fs_table.set("mkdir", mkdir_fn).map_err(script_error)?;

    // ui.palette.register / ui.palette.list
    let register_gateway = Arc::clone(&gateway);
    let register_cancelled = Arc::clone(&cancelled);
    let register_ext = ext_id.clone();
    let register_palette = Arc::clone(palette);
    let register_fn = lua
        .create_function(move |_lua, name: String| -> Result<String, LuaError> {
            check_cancelled(&register_cancelled)?;
            register_gateway
                .check(&register_ext, &Capability::UiPalette, "palette")
                .map_err(lua_err)?;
            {
                let mut commands = register_palette
                    .write()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                if !commands.contains(&name) {
                    commands.push(name.clone());
                }
            }
            Ok(name)
        })
        .map_err(script_error)?;

    let list_palette_gateway = Arc::clone(&gateway);
    let list_palette_cancelled = Arc::clone(&cancelled);
    let list_palette_ext = ext_id.clone();
    let list_palette = Arc::clone(palette);
    let palette_list_fn = lua
        .create_function(move |lua, _args: ()| -> Result<Value, LuaError> {
            check_cancelled(&list_palette_cancelled)?;
            list_palette_gateway
                .check(&list_palette_ext, &Capability::UiPalette, "palette")
                .map_err(lua_err)?;
            let commands = list_palette
                .read()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .clone();
            let table = lua.create_table()?;
            for command in commands {
                table.push(command)?;
            }
            Ok(Value::Table(table))
        })
        .map_err(script_error)?;

    let palette_table = lua.create_table().map_err(script_error)?;
    palette_table
        .set("register", register_fn)
        .map_err(script_error)?;
    palette_table
        .set("list", palette_list_fn)
        .map_err(script_error)?;
    let ui_table = lua.create_table().map_err(script_error)?;
    ui_table
        .set("palette", palette_table)
        .map_err(script_error)?;

    // net.fetch
    let fetch_gateway = Arc::clone(&gateway);
    let fetch_cancelled = Arc::clone(&cancelled);
    let fetch_ext = ext_id.clone();
    let fetch_fn = lua
        .create_function(move |_lua, url: String| -> Result<String, LuaError> {
            check_cancelled(&fetch_cancelled)?;
            fetch_gateway
                .check(&fetch_ext, &Capability::NetFetch(url.clone()), &url)
                .map_err(lua_err)?;
            net_fetch(&url).map_err(lua_err)
        })
        .map_err(script_error)?;
    let net_table = lua.create_table().map_err(script_error)?;
    net_table.set("fetch", fetch_fn).map_err(script_error)?;

    // log
    let log_gateway = Arc::clone(&gateway);
    let log_cancelled = Arc::clone(&cancelled);
    let log_ext = ext_id.clone();
    let log_fn = lua
        .create_function(move |_lua, message: String| -> Result<(), LuaError> {
            check_cancelled(&log_cancelled)?;
            let truncated: String = message.chars().take(256).collect();
            log_gateway.audit("ext.log", &format!("{log_ext} log {truncated}"));
            Ok(())
        })
        .map_err(script_error)?;

    let sovera_table = lua.create_table().map_err(script_error)?;
    sovera_table
        .set("fs", fs_table.clone())
        .map_err(script_error)?;
    sovera_table
        .set("ui", ui_table.clone())
        .map_err(script_error)?;
    sovera_table
        .set("net", net_table.clone())
        .map_err(script_error)?;
    sovera_table
        .set("log", log_fn.clone())
        .map_err(script_error)?;

    let globals = lua.globals();
    globals.set("sovera", sovera_table).map_err(script_error)?;
    globals.set("fs", fs_table).map_err(script_error)?;
    globals.set("ui", ui_table).map_err(script_error)?;
    globals.set("net", net_table).map_err(script_error)?;
    globals.set("log", log_fn).map_err(script_error)?;
    Ok(())
}

fn value_to_string(value: Value) -> Result<String, ExtError> {
    match value {
        Value::Nil => Ok(String::new()),
        Value::Boolean(flag) => Ok(flag.to_string()),
        Value::Integer(number) => Ok(number.to_string()),
        Value::Number(number) => Ok(number.to_string()),
        // mlua 0.12: LuaString::to_string_lossy() already returns String.
        Value::String(text) => Ok(text.to_string_lossy()),
        _ => Err(ExtError::Script(
            "script returned a non-scalar value".to_owned(),
        )),
    }
}

/// The blocking-thread body of one script run.
fn run_lua(
    gateway: Arc<CapabilityGateway>,
    mounts: MountTable,
    palette: Arc<RwLock<Vec<String>>>,
    cancelled: Arc<AtomicBool>,
    ext_id: String,
    source: String,
) -> Result<String, ExtError> {
    let libs = StdLib::ALL_SAFE & !StdLib::IO & !StdLib::OS & !StdLib::PACKAGE & !StdLib::DEBUG;
    let lua = Lua::new_with(libs, LuaOptions::default()).map_err(script_error)?;
    lua.set_memory_limit(LUA_MEMORY_LIMIT)
        .map_err(script_error)?;
    for name in [
        "require", "os", "io", "package", "debug", "loadfile", "dofile",
    ] {
        lua.globals().set(name, Value::Nil).map_err(script_error)?;
    }

    let remaining = Arc::new(AtomicI64::new(INSTRUCTION_BUDGET));
    let budget_hit = Arc::new(AtomicBool::new(false));
    let cancel_hit = Arc::new(AtomicBool::new(false));
    let deadline = Instant::now() + WALL_BUDGET;
    {
        let cancelled = Arc::clone(&cancelled);
        let remaining = Arc::clone(&remaining);
        let budget_hit = Arc::clone(&budget_hit);
        let cancel_hit = Arc::clone(&cancel_hit);
        lua.set_hook(
            HookTriggers::new().every_nth_instruction(HOOK_EVERY),
            move |_lua, _debug| {
                if cancelled.load(Ordering::SeqCst) {
                    cancel_hit.store(true, Ordering::SeqCst);
                    return Err(LuaError::runtime("cancelled by host"));
                }
                if Instant::now() >= deadline {
                    budget_hit.store(true, Ordering::SeqCst);
                    return Err(LuaError::runtime("lua execution budget exceeded"));
                }
                if remaining.fetch_sub(i64::from(HOOK_EVERY), Ordering::SeqCst)
                    <= i64::from(HOOK_EVERY)
                {
                    budget_hit.store(true, Ordering::SeqCst);
                    return Err(LuaError::runtime("lua instruction budget exceeded"));
                }
                Ok(VmState::Continue)
            },
        )
        .map_err(script_error)?;
    }

    register_host_functions(&lua, &gateway, &mounts, &palette, &cancelled, &ext_id)?;

    match lua.load(source.as_str()).call::<Value>(()) {
        Ok(value) => value_to_string(value),
        Err(error) => {
            if cancel_hit.load(Ordering::SeqCst) {
                Err(ExtError::Script("cancelled by host".to_owned()))
            } else if budget_hit.load(Ordering::SeqCst) {
                Err(ExtError::Timeout)
            } else {
                Err(ExtError::Script(error.to_string()))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use sovera_core::{Capability as CoreCapability, GrantStore, MountTable, Store};
    use sovera_testkit::MemoryVfs;
    use sovera_vfs::VfsBackend;

    use super::LuaHost;
    use crate::gateway::CapabilityGateway;
    use crate::manager::ExtError;
    use crate::{Capability, ExtensionManifest, ExtensionTier};

    const EXT: &str = "dev.example.lua-test";

    fn manifest(capabilities: Vec<Capability>) -> ExtensionManifest {
        ExtensionManifest {
            id: EXT.to_owned(),
            name: "Lua Test".to_owned(),
            version: "0.1.0".to_owned(),
            api: "0".to_owned(),
            tier: ExtensionTier::Script,
            entry: "main.lua".to_owned(),
            capabilities,
        }
    }

    fn setup(
        capabilities: Vec<Capability>,
        grants: &[(CoreCapability, &str)],
    ) -> (LuaHost, Arc<Store>, Arc<MemoryVfs>) {
        let grant_store = Arc::new(GrantStore::open_in_memory().expect("grants"));
        for (capability, scope) in grants {
            grant_store.grant(*capability, scope).expect("grant");
        }
        let store = Arc::new(Store::open_in_memory().expect("store"));
        let gateway = Arc::new(CapabilityGateway::new(grant_store, Arc::clone(&store)));
        gateway.register_manifest(manifest(capabilities));
        gateway.set_enabled(EXT, true);

        let mut vfs = MemoryVfs::new();
        vfs.insert_dir("/data");
        vfs.insert_file("/data/alpha.txt", b"hello");
        let backend = Arc::new(vfs);
        let mounts = MountTable::with_default_backend(backend.clone() as Arc<dyn VfsBackend>);

        (LuaHost::new(gateway, mounts), store, backend)
    }

    #[tokio::test]
    async fn granted_fs_read_and_list_succeed() {
        let (host, _store, _backend) = setup(
            vec![Capability::FsRead("/data/**".to_owned())],
            &[(CoreCapability::FsRead, "/data/**")],
        );

        let content = host
            .run_script(EXT, "return sovera.fs.read('/data/alpha.txt')")
            .await
            .expect("granted read");
        assert_eq!(content, "hello");

        let names = host
            .run_script(EXT, "return table.concat(sovera.fs.list('/data'), ',')")
            .await
            .expect("granted list");
        assert_eq!(names, "alpha.txt");
    }

    #[tokio::test]
    async fn ungranted_read_is_denied_and_audited() {
        let (host, store, _backend) = setup(vec![Capability::FsRead("/data/**".to_owned())], &[]);

        let result = host
            .run_script(EXT, "return sovera.fs.read('/data/alpha.txt')")
            .await;
        match result {
            Err(ExtError::Script(message)) => {
                assert!(message.contains("not granted"), "unexpected: {message}");
            }
            other => panic!("expected a denial Script error, got {other:?}"),
        }
        assert!(store.verify_audit_chain(), "deny must be audited in-chain");
    }

    #[tokio::test]
    async fn infinite_loop_is_killed_by_the_budget() {
        let (host, _store, _backend) = setup(vec![], &[]);
        let result = host.run_script(EXT, "while true do end").await;
        assert!(matches!(result, Err(ExtError::Timeout)), "got {result:?}");
    }

    #[tokio::test]
    async fn os_and_io_are_absent_from_the_sandbox() {
        let (host, _store, _backend) = setup(vec![], &[]);
        for script in [
            "return os.execute('echo hi')",
            "return io.open('/etc/passwd')",
        ] {
            let result = host.run_script(EXT, script).await;
            assert!(
                matches!(result, Err(ExtError::Script(_))),
                "{script} unexpectedly succeeded: {result:?}"
            );
        }
    }

    #[tokio::test]
    async fn net_fetch_is_denied_by_default() {
        let (host, _store, _backend) = setup(
            vec![Capability::NetFetch("http://127.0.0.1/**".to_owned())],
            &[],
        );
        let result = host
            .run_script(EXT, "return sovera.net.fetch('http://127.0.0.1:9/x')")
            .await;
        match result {
            Err(ExtError::Script(message)) => {
                assert!(message.contains("not granted"), "unexpected: {message}");
            }
            other => panic!("expected a denial Script error, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn granted_write_then_read_and_palette() {
        let (host, store, _backend) = setup(
            vec![
                Capability::FsRead("/data/**".to_owned()),
                Capability::FsWrite("/data/**".to_owned()),
                Capability::UiPalette,
            ],
            &[
                (CoreCapability::FsRead, "/data/**"),
                (CoreCapability::FsWrite, "/data/**"),
            ],
        );

        let written = host
            .run_script(
                EXT,
                "sovera.fs.write('/data/new.txt', 'written') return 'done'",
            )
            .await
            .expect("granted write");
        assert_eq!(written, "done");

        let read_back = host
            .run_script(EXT, "return sovera.fs.read('/data/new.txt')")
            .await
            .expect("read back");
        assert_eq!(read_back, "written");

        let palette = host
            .run_script(
                EXT,
                "sovera.ui.palette.register('My Cmd') return table.concat(sovera.ui.palette.list(), ',')",
            )
            .await
            .expect("palette");
        assert_eq!(palette, "My Cmd");
        assert_eq!(host.palette_commands(), vec!["My Cmd".to_owned()]);

        let logged = host
            .run_script(EXT, "sovera.log('hello') return 'logged'")
            .await
            .expect("log");
        assert_eq!(logged, "logged");
        assert!(store.verify_audit_chain());
    }

    // --- Shipped example scripts (examples/extensions/*/main.lua) ---

    fn example_dir(name: &str) -> std::path::PathBuf {
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../examples/extensions")
            .join(name)
    }

    fn example_script(name: &str) -> String {
        std::fs::read_to_string(example_dir(name).join("main.lua")).expect("read example script")
    }

    /// Builds a host over the example's own manifest (parsed from its
    /// `sovera.toml`), granting exactly the manifest's declared scopes.
    fn example_host(example: &str, mounts: MountTable) -> (LuaHost, String, Arc<Store>) {
        let manifest_text = std::fs::read_to_string(example_dir(example).join("sovera.toml"))
            .expect("read example manifest");
        let manifest = crate::parse_manifest(&manifest_text).expect("parse example manifest");
        let grant_store = Arc::new(GrantStore::open_in_memory().expect("grants"));
        for capability in &manifest.capabilities {
            match capability {
                Capability::FsRead(scope) => grant_store
                    .grant(CoreCapability::FsRead, scope)
                    .expect("grant read"),
                Capability::FsWrite(scope) => grant_store
                    .grant(CoreCapability::FsWrite, scope)
                    .expect("grant write"),
                Capability::NetFetch(scope) => grant_store
                    .grant(CoreCapability::NetFetch, scope)
                    .expect("grant net"),
                Capability::UiPalette => {}
            }
        }
        let store = Arc::new(Store::open_in_memory().expect("store"));
        let gateway = Arc::new(CapabilityGateway::new(grant_store, Arc::clone(&store)));
        let id = manifest.id.clone();
        gateway.register_manifest(manifest);
        gateway.set_enabled(&id, true);
        (LuaHost::new(gateway, mounts), id, store)
    }

    async fn memory_read(backend: &Arc<MemoryVfs>, path: &str) -> Option<String> {
        use tokio::io::AsyncReadExt;

        let vpath = sovera_vfs::VfsPath::parse(path).expect("path");
        let mut reader = backend.open_read(&vpath).await.ok()?;
        let mut buf = Vec::new();
        reader.read_to_end(&mut buf).await.ok()?;
        Some(String::from_utf8_lossy(&buf).into_owned())
    }

    #[tokio::test]
    async fn example_bulk_tagger_writes_sidecars() {
        let mut vfs = MemoryVfs::new();
        vfs.insert_file("/alpha.txt", b"alpha");
        vfs.insert_file("/beta.rs", b"code");
        let backend = Arc::new(vfs);
        let mounts = MountTable::with_default_backend(backend.clone() as Arc<dyn VfsBackend>);
        let (host, id, store) = example_host("lua-bulk-tagger", mounts);

        let result = host
            .run_script(&id, &example_script("lua-bulk-tagger"))
            .await
            .expect("bulk tagger runs");
        assert_eq!(result, "", "script logs its count and returns nothing");

        assert_eq!(
            memory_read(&backend, "/alpha.txt.tag").await.as_deref(),
            Some("tagged\n"),
            "sidecar written next to the .txt file"
        );
        assert_eq!(
            memory_read(&backend, "/beta.rs.tag").await,
            None,
            "non-.txt files get no sidecar"
        );
        assert!(store.verify_audit_chain());
    }

    #[tokio::test]
    async fn example_rename_planner_is_read_only() {
        let mut vfs = MemoryVfs::new();
        vfs.insert_file("/notes (2).txt", b"notes");
        vfs.insert_file("/plain.txt", b"plain");
        let backend = Arc::new(vfs);
        let mounts = MountTable::with_default_backend(backend.clone() as Arc<dyn VfsBackend>);
        let (host, id, store) = example_host("lua-rename-planner", mounts);

        host.run_script(&id, &example_script("lua-rename-planner"))
            .await
            .expect("rename planner runs (dry run)");

        // Dry run: originals untouched, nothing created.
        assert_eq!(
            memory_read(&backend, "/notes (2).txt").await.as_deref(),
            Some("notes")
        );
        assert_eq!(memory_read(&backend, "/notes.txt").await, None);
        assert!(store.verify_audit_chain(), "plan was audited via ext.log");

        // And a write attempt is denied outright: the example manifest
        // declares no fs.write capability.
        let write = host
            .run_script(&id, "sovera.fs.write('sovera://local/notes.txt', 'x')")
            .await;
        match write {
            Err(ExtError::Script(message)) => {
                assert!(message.contains("not granted"), "unexpected: {message}");
            }
            other => panic!("expected a denial Script error, got {other:?}"),
        }
        assert_eq!(memory_read(&backend, "/notes.txt").await, None);
    }

    #[tokio::test]
    async fn example_archive_lister_lists_mounted_zip() {
        use std::io::Write as _;

        let dir = tempfile::tempdir().expect("temp dir");
        let zip_path = dir.path().join("pack.zip");
        {
            let file = std::fs::File::create(&zip_path).expect("create zip");
            let mut writer = zip::ZipWriter::new(file);
            let options = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Stored);
            writer
                .start_file("alpha.txt", options)
                .expect("alpha entry");
            writer.write_all(b"alpha").expect("write alpha");
            writer.start_file("beta.txt", options).expect("beta entry");
            writer.write_all(b"beta").expect("write beta");
            writer.finish().expect("finish zip");
        }

        let registry = sovera_archive::ArchiveRegistry::new();
        let mount = registry
            .mount(&zip_path.to_string_lossy())
            .await
            .expect("mount zip");
        let oid = mount.oid().to_owned();
        let mut mounts = MountTable::new();
        mounts.mount_archive(oid.clone(), mount.backend() as Arc<dyn VfsBackend>);

        let (host, id, store) = example_host("lua-archive-lister", mounts);
        // The shipped script carries a <oid> placeholder (archive paths
        // are per-mount); substitute the mounted id as a face would.
        let source = example_script("lua-archive-lister").replace("<oid>", &oid);
        let listed = host
            .run_script(&id, &source)
            .await
            .expect("archive lister runs");
        assert!(
            listed.contains("alpha.txt"),
            "missing alpha.txt in {listed:?}"
        );
        assert!(
            listed.contains("beta.txt"),
            "missing beta.txt in {listed:?}"
        );
        assert!(store.verify_audit_chain());
    }
}
