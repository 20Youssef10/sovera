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
//! Filesystem scopes are canonicalised before step 2/3 run, and the
//! canonical path is the one opened afterwards (checked == opened):
//! `.`/`..` segments resolve lexically, so `/docs/../../.ssh/id_rsa`
//! never matches a `/docs/**` declaration. For local-scheme paths on
//! backends that report symbolic links, symlink components are then
//! resolved through backend metadata and the *resolved* path is what
//! gets checked — a link inside a granted tree pointing outside it is
//! denied. That walk is best-effort within the VFS abstraction: it
//! cannot close the race between resolving a component and the backend
//! opening it (a native no-follow open in the local backend would be
//! needed for that), grants on symlinked prefixes must be written
//! against the resolved prefix, and SAF/archive paths keep their
//! backends' own containment instead of this walk.
//!
//! The gateway is also the [`HostCallHandler`] for WASM guest→host
//! callbacks and the dispatch behind the JS tier: [`CapabilityGateway::
//! host_call`] implements the same method whitelist and checks as the Lua
//! host (`fs.list/read/write/mkdir`, `net.fetch`, `ui.palette.*`, `log`),
//! resolving paths through a caller-supplied [`MountTable`] (or the one
//! stored via [`CapabilityGateway::set_mounts`] when called through the
//! handler trait, which carries no mounts).

use std::collections::{BTreeMap, BTreeSet};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, ToSocketAddrs};
use std::sync::{Arc, RwLock, RwLockReadGuard, RwLockWriteGuard};
#[cfg(feature = "registry-http")]
use std::time::Duration;

use serde_json::Value;
use sovera_core::{
    Capability as CoreCapability, GrantStore, MountTable, Store, canonicalise_path_lexically,
    scope_matches,
};
use sovera_vfs::{EntryKind, VfsBackend, VfsPath};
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

/// Total timeout for one `net.fetch` request (see [`host_net_fetch`]):
/// ureq's global budget covers DNS, connect, TLS and reading the body,
/// so a slow-dripping server cannot pin the host thread past it.
#[cfg(feature = "registry-http")]
const NET_TIMEOUT: Duration = Duration::from_secs(5);

/// Maximum symbolic-link resolutions per filesystem host call before
/// the path is refused (mirrors the usual kernel `MAXSYMLINKS` bound).
const MAX_SYMLINK_RESOLUTIONS: usize = 40;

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

/// Parses `path`, resolves it for the scope check and runs the gateway
/// check on the result — the single authority path shared by every
/// filesystem host helper, so no tier can check one spelling and open
/// another.
///
/// Resolution is, in order: [`VfsPath::parse`] (lexical `.`/`..`
/// resolution for local paths, dot rejection for archive paths, opaque
/// SAF payloads), then — for local-scheme paths on backends that
/// report symbolic links — component-wise symlink resolution through
/// backend metadata (see [`resolve_backend_symlinks`]). The returned
/// path is exactly the path the caller must open, and the check runs
/// on its string: a traversal spelling fails here as
/// [`ExtError::NotGranted`] before any backend open happens.
fn checked_fs_path(
    gateway: &CapabilityGateway,
    mounts: &MountTable,
    ext_id: &str,
    capability: &Capability,
    path: &str,
) -> Result<(VfsPath, Arc<dyn VfsBackend>), ExtError> {
    let vpath = VfsPath::parse(path).map_err(io_error)?;
    let backend = mounts.backend_for(&vpath).map_err(io_error)?;
    let vpath = resolve_backend_symlinks(&backend, vpath)?;
    gateway.check(ext_id, capability, vpath.as_str())?;
    Ok((vpath, backend))
}

/// Resolves symbolic-link components of a local-scheme path through
/// backend metadata, returning the path the scope check (and the
/// subsequent open) must use.
///
/// The walk is repeated from the root after every link substitution,
/// because a link target may itself contain links; substitutions are
/// capped at [`MAX_SYMLINK_RESOLUTIONS`]. A component whose metadata
/// cannot be read (typically because it does not exist yet, as for a
/// write target) ends the walk: nothing below a missing component can
/// be a link on a local backend, and the remainder stays lexical. A
/// link whose target the backend cannot report fails closed, because
/// its target cannot be checked against the grant scope.
///
/// Limits, honestly: this covers the link structures visible at check
/// time only. A component swapped for a link between this walk and the
/// backend's open (TOCTOU), a grant written against a symlinked prefix
/// (the resolved path will not match the unresolved spelling —
/// fail-closed, grants should name the resolved prefix), and non-local
/// schemes (SAF/archive containment is the backends' own job) are
/// residual risks documented here rather than silently claimed away.
fn resolve_backend_symlinks(
    backend: &Arc<dyn VfsBackend>,
    vpath: VfsPath,
) -> Result<VfsPath, ExtError> {
    if vpath.scheme() != "local" || !backend.capabilities().symlink {
        return Ok(vpath);
    }
    block_on(resolve_symlink_components(Arc::clone(backend), vpath))
}

/// Whether a symlink `target` is absolute for parent-joining
/// purposes in the walk below.
///
/// `/`-leading targets are absolute everywhere. On Windows a
/// backslash-leading (`\foo`), drive (`C:...`, rooted or
/// drive-relative) or UNC (`\\server\share`) target is likewise
/// resolved by the OS against the drive/root, never against the
/// link's parent directory — parent-joining it would canonicalise
/// to a nonsense in-scope path and checked would differ from the
/// intended target (audit SG-L1(a)). Treating those spellings as
/// absolute makes the checked string the target itself (plus any
/// remainder), which the scope check then refuses unless a grant
/// literally covers it. Unix behaviour is unchanged.
fn symlink_target_is_absolute(target: &str) -> bool {
    if target.starts_with('/') {
        return true;
    }
    #[cfg(windows)]
    return is_windows_absolute_target(target);
    #[cfg(not(windows))]
    return false;
}

/// Windows spellings `Path::is_absolute`-style joins must not
/// parent-join: root-relative (`\foo`, which also covers UNC
/// `\\server\share`) and drive-prefixed (`C:...`).
#[cfg(windows)]
fn is_windows_absolute_target(target: &str) -> bool {
    let bytes = target.as_bytes();
    target.starts_with('\\')
        || (bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':')
}

/// The async component walk behind [`resolve_backend_symlinks`].
async fn resolve_symlink_components(
    backend: Arc<dyn VfsBackend>,
    vpath: VfsPath,
) -> Result<VfsPath, ExtError> {
    let mut current = vpath.as_str().to_owned();
    'resolve: for _ in 0..MAX_SYMLINK_RESOLUTIONS {
        let absolute = current.starts_with('/');
        let components: Vec<&str> = current.split('/').filter(|part| !part.is_empty()).collect();
        let mut prefix = if absolute {
            "/".to_owned()
        } else {
            String::new()
        };
        for (index, component) in components.iter().enumerate() {
            if !prefix.is_empty() && !prefix.ends_with('/') {
                prefix.push('/');
            }
            prefix.push_str(component);
            let Ok(prefix_path) = VfsPath::parse(&prefix) else {
                break;
            };
            let Ok(entry) = backend.metadata(&prefix_path).await else {
                break;
            };
            if let EntryKind::Symlink { target } = entry.kind {
                let Some(target) = target else {
                    return Err(io_error(format!(
                        "{vpath}: symbolic link with an unreadable target \
                         cannot be verified against the grant scope"
                    )));
                };
                let parent = if absolute {
                    if index == 0 {
                        "/".to_owned()
                    } else {
                        format!("/{}", components[..index].join("/"))
                    }
                } else {
                    components[..index].join("/")
                };
                let joined = if symlink_target_is_absolute(&target) || parent.is_empty() {
                    target
                } else if parent == "/" {
                    format!("/{target}")
                } else {
                    format!("{parent}/{target}")
                };
                let remainder = components[index + 1..].join("/");
                let combined = if remainder.is_empty() {
                    joined
                } else {
                    format!("{joined}/{remainder}")
                };
                current = canonicalise_path_lexically(&combined);
                continue 'resolve;
            }
        }
        return VfsPath::parse(&current).map_err(io_error);
    }
    Err(io_error(format!(
        "{vpath}: too many symbolic-link levels while resolving the grant scope"
    )))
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
    let (vpath, backend) = checked_fs_path(
        gateway,
        mounts,
        ext_id,
        &Capability::FsRead(path.clone()),
        &path,
    )?;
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
    let (vpath, backend) = checked_fs_path(
        gateway,
        mounts,
        ext_id,
        &Capability::FsRead(path.to_owned()),
        path,
    )?;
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
    let (vpath, backend) = checked_fs_path(
        gateway,
        mounts,
        ext_id,
        &Capability::FsWrite(path.clone()),
        &path,
    )?;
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
    let (vpath, backend) = checked_fs_path(
        gateway,
        mounts,
        ext_id,
        &Capability::FsWrite(path.to_owned()),
        path,
    )?;
    block_on(async move {
        backend.create_dir(&vpath, true).await.map_err(io_error)?;
        Ok(())
    })
}

/// Fetches `url` for an extension after the gateway NetFetch check:
/// https only, global addresses only, status must be 2xx, redirects
/// are never followed, and the body is capped at
/// [`HOST_CALL_MAX_BYTES`] under one total timeout.
///
/// Egress policy (the SSRF half of the sandbox promise): plain
/// `http://` is refused outright — cleartext must not carry extension
/// traffic, and an `http` scope in a manifest therefore fails closed
/// here rather than downgrading. The host is resolved first and every
/// resulting address must be globally routable (see
/// [`is_non_global_ip`]): private, loopback, link-local (including
/// `169.254.169.254`), CGNAT, documentation, benchmarking, multicast
/// and reserved ranges are refused before any connection is attempted,
/// for IP literals and DNS results alike (the system resolver decodes
/// integer/octal IPv4 spellings into the addresses checked here on
/// common platforms, and a spelling it cannot resolve fails closed
/// below). There is deliberately no "the scope named it" exception in
/// this helper: its signature carries no grant scope (the Lua/JS
/// callers in `lua.rs`/`js.rs` pass only the URL), and a wildcard
/// grant must never be able to authorise a metadata address, so the
/// denial is unconditional and fail-closed. Extensions that need a
/// LAN or loopback service are refused until a scope-aware exception
/// can be plumbed through every tier.
///
/// HTTPS itself rides the same rustls-backed `ureq` stack as the
/// registry transport (feature `registry-http`, on for the desktop
/// faces), with `https_only`, zero redirects (a redirect to any other
/// host would be a fresh, unchecked egress) and a global timeout;
/// without that feature every fetch fails closed. Residual limit,
/// honestly stated: the egress check resolves the host and `ureq`
/// resolves it again to connect, so a hostile DNS answer that flips
/// between the two lookups (rebinding) is not fully excluded — pinning
/// the checked socket address into the TLS dial would close it, but
/// `ureq` exposes no such hook. The check still removes the direct
/// and same-answer cases, which is the exploitable bulk of SSRF here.
pub(crate) fn host_net_fetch(url: &str) -> Result<String, ExtError> {
    if url.chars().any(|c| c.is_control() || c == ' ') {
        return Err(io_error(format!("malformed URL: {url}")));
    }
    let lower = url.to_ascii_lowercase();
    if lower.starts_with("http://") {
        return Err(io_error(
            "cleartext http:// net.fetch is refused; https:// is required",
        ));
    }
    if !lower.starts_with("https://") {
        return Err(io_error(format!(
            "only https:// URLs are supported for net.fetch: {url}"
        )));
    }
    let rest = &url["https://".len()..];
    let authority = rest.split('/').next().unwrap_or(rest);
    if authority.contains('@') {
        return Err(io_error(format!(
            "userinfo in net.fetch URLs is refused: {url}"
        )));
    }
    let (host, port) = parse_url_authority(authority, url)?;
    let _resolved = resolve_and_check_egress(&host, port)?;
    fetch_https(url)
}

/// Performs the https GET itself (the egress policy above has
/// already passed). Behind the `registry-http` feature this is the
/// rustls-backed `ureq` stack; without it every fetch fails closed.
#[cfg(feature = "registry-http")]
fn fetch_https(url: &str) -> Result<String, ExtError> {
    let config = ureq::Agent::config_builder()
        .https_only(true)
        .max_redirects(0)
        .timeout_global(Some(NET_TIMEOUT))
        .build();
    let agent = ureq::Agent::new_with_config(config);
    let mut response = agent
        .get(url)
        .call()
        .map_err(|error| io_error(format!("net.fetch {url}: {error}")))?;
    let status = response.status().as_u16();
    if !(200..300).contains(&status) {
        return Err(io_error(format!("net.fetch {url}: http status {status}")));
    }
    let bytes = response
        .body_mut()
        .with_config()
        .limit(HOST_CALL_MAX_BYTES + 1)
        .read_to_vec()
        .map_err(|error| io_error(format!("net.fetch {url}: {error}")))?;
    if bytes.len() as u64 > HOST_CALL_MAX_BYTES {
        return Err(io_error(format!(
            "net.fetch {url}: response exceeds the {HOST_CALL_MAX_BYTES} byte cap"
        )));
    }
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

/// Without `registry-http` there is no TLS client in this build, so
/// https fetches fail closed rather than downgrading to cleartext.
#[cfg(not(feature = "registry-http"))]
fn fetch_https(url: &str) -> Result<String, ExtError> {
    let _ = url;
    Err(io_error(
        "https net.fetch is not available in this build \
         (the registry-http feature is disabled)",
    ))
}

/// Splits a URL authority into `(host, port)`, defaulting the port to
/// 443 (https). Bracketed IPv6 literals keep their inner address as
/// the host; anything malformed (empty host, a stray bracket, an
/// unbracketed multi-colon host, a non-numeric or zero port) is refused.
fn parse_url_authority(authority: &str, url: &str) -> Result<(String, u16), ExtError> {
    let malformed = || io_error(format!("malformed URL authority in {url}"));
    if let Some(rest) = authority.strip_prefix('[') {
        let (inner, tail) = rest.split_once(']').ok_or_else(malformed)?;
        if inner.parse::<IpAddr>().is_err() {
            return Err(malformed());
        }
        let port = if tail.is_empty() {
            443
        } else {
            tail.strip_prefix(':')
                .ok_or_else(malformed)?
                .parse::<u16>()
                .map_err(|_| malformed())?
        };
        if port == 0 {
            return Err(malformed());
        }
        return Ok((inner.to_owned(), port));
    }
    if authority.contains('[') || authority.contains(']') {
        return Err(malformed());
    }
    let (host, port) = match authority.rsplit_once(':') {
        Some((host, port)) => {
            if host.contains(':') {
                return Err(malformed());
            }
            let port: u16 = port.parse().map_err(|_| malformed())?;
            (host, port)
        }
        None => (authority, 443),
    };
    if host.is_empty() || port == 0 {
        return Err(malformed());
    }
    Ok((host.to_owned(), port))
}

/// Resolves `(host, port)` and refuses the fetch when *any* answer is
/// a non-global address (checking all answers, not just the one the
/// dial might pick, keeps a mixed DNS answer from smuggling a private
/// address past the check).
fn resolve_and_check_egress(host: &str, port: u16) -> Result<Vec<SocketAddr>, ExtError> {
    let addrs: Vec<SocketAddr> = (host, port)
        .to_socket_addrs()
        .map_err(|error| io_error(format!("net.fetch: cannot resolve {host}:{port}: {error}")))?
        .collect();
    if addrs.is_empty() {
        return Err(io_error(format!("net.fetch: no addresses for {host}")));
    }
    for addr in &addrs {
        if is_non_global_ip(addr.ip()) {
            return Err(io_error(format!(
                "net.fetch egress refused: {host} resolves to non-global address {}",
                addr.ip()
            )));
        }
    }
    Ok(addrs)
}

/// Whether `ip` is outside globally routable space: unspecified,
/// loopback, private, link-local, shared/CGNAT, documentation,
/// benchmarking, multicast or reserved — in either family. IPv4-mapped
/// IPv6 addresses are judged by their embedded IPv4 address, so
/// `::ffff:127.0.0.1` cannot slip past as a "v6" address.
fn is_non_global_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_non_global_ipv4(v4),
        IpAddr::V6(v6) => {
            let s = v6.segments();
            // IPv4-mapped ::ffff:a.b.c.d is judged by its embedded
            // IPv4 address, never by its v6 spelling.
            if s[0] == 0 && s[1] == 0 && s[2] == 0 && s[3] == 0 && s[4] == 0 && s[5] == 0xffff {
                let embedded = Ipv4Addr::new(
                    (s[6] >> 8) as u8,
                    (s[6] & 0xff) as u8,
                    (s[7] >> 8) as u8,
                    (s[7] & 0xff) as u8,
                );
                return is_non_global_ipv4(embedded);
            }
            // Only 2000::/3 is global unicast; everything else
            // (::/128, ::1, fc00::/7, fe80::/10, ff00::/8, 100::/64,
            // ...) is non-global by construction.
            !((s[0] & 0xe000) == 0x2000)
                // Documentation, benchmarking and Teredo space inside
                // 2000::/3, plus 6to4 (embeds an IPv4 address) and
                // ORCHIDv2 identifiers.
                || (s[0] == 0x2001 && (s[1] == 0x0db8 || s[1] <= 0x0002))
                || s[0] == 0x2002
                || (s[0] == 0x2001 && (s[1] & 0xfff0) == 0x0020)
        }
    }
}

/// The IPv4 half of [`is_non_global_ip`], by CIDR block.
fn is_non_global_ipv4(ip: Ipv4Addr) -> bool {
    let [a, b, c, _] = ip.octets();
    a == 0 // 0.0.0.0/8 "this network"
        || a == 10 // 10.0.0.0/8 private
        || a == 127 // 127.0.0.0/8 loopback
        || (a == 100 && (64..=127).contains(&b)) // 100.64.0.0/10 CGNAT
        || (a == 169 && b == 254) // 169.254.0.0/16 link-local (cloud metadata)
        || (a == 172 && (16..=31).contains(&b)) // 172.16.0.0/12 private
        || (a == 192 && b == 168) // 192.168.0.0/16 private
        || (a == 192 && b == 0 && c == 0) // 192.0.0.0/24 IETF special
        || (a == 192 && b == 0 && c == 2) // 192.0.2.0/24 TEST-NET-1
        || (a == 198 && (b == 18 || b == 19)) // 198.18.0.0/15 benchmarking
        || (a == 198 && b == 51 && c == 100) // 198.51.100.0/24 TEST-NET-2
        || (a == 203 && b == 0 && c == 113) // 203.0.113.0/24 TEST-NET-3
        || a >= 224 // 224.0.0.0/4 multicast + 240.0.0.0/4 reserved/broadcast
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

    /// Queues an observability audit row on the store's FIFO audit
    /// writer and returns immediately (see
    /// `Store::append_audit_queued`): rows flush in order before
    /// chain verification and on store shutdown. Reserved for
    /// hook-decision records, whose writers must not stall on the
    /// commit inside a budgeted hook call; invoke/deny records above
    /// stay synchronous.
    pub fn audit_queued(&self, action: &str, detail: &str) {
        self.store.append_audit_queued(action, detail);
    }

    /// Checks whether extension `ext_id` may exercise `capability` on
    /// `scope` (a path, a URL, or a literal such as `palette`).
    ///
    /// The capability value's own scope string is advisory; `scope` is
    /// the concrete requested scope that must match both the manifest
    /// declaration and a user grant. Matching canonicalises scopes
    /// lexically ([`scope_matches`]), and the filesystem host helpers
    /// additionally resolve local symlinks before calling this, so the
    /// checked string is the resolved path that gets opened.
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

    use super::{CapabilityGateway, host_net_fetch, is_non_global_ip};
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

    #[test]
    fn symlink_target_absoluteness_matches_platform_rules() {
        use super::symlink_target_is_absolute;

        // `/`-leading targets are absolute on every platform.
        assert!(symlink_target_is_absolute("/etc/passwd"));
        assert!(symlink_target_is_absolute("/"));

        #[cfg(windows)]
        {
            // Root-relative, UNC and drive spellings must never be
            // parent-joined on Windows (audit SG-L1(a)).
            assert!(symlink_target_is_absolute("\\foo"));
            assert!(symlink_target_is_absolute("\\\\server\\share\\file"));
            assert!(symlink_target_is_absolute("C:\\foo"));
            assert!(symlink_target_is_absolute("C:foo"));
            assert!(!symlink_target_is_absolute("relative\\path"));
            assert!(!symlink_target_is_absolute("..\\up"));
        }
        #[cfg(not(windows))]
        {
            // Unix: backslashes are ordinary filename characters,
            // so only `/`-leading targets are absolute.
            assert!(!symlink_target_is_absolute("\\foo"));
            assert!(!symlink_target_is_absolute("C:\\foo"));
            assert!(!symlink_target_is_absolute("relative/path"));
        }
    }

    #[test]
    fn traversal_spellings_are_denied_by_check_and_host_calls() {
        use serde_json::json;
        use sovera_core::MountTable;
        use sovera_testkit::MemoryVfs;
        use sovera_vfs::VfsBackend;

        let (gateway, grants, _store) = setup();
        gateway.register_manifest(manifest(
            "dev.example.test",
            vec![
                Capability::FsRead("/data/**".to_owned()),
                Capability::FsWrite("/data/**".to_owned()),
            ],
        ));
        gateway.set_enabled("dev.example.test", true);
        grants
            .grant_subject("dev.example.test", CoreCapability::FsRead, "/data/**")
            .expect("grant read");
        grants
            .grant_subject("dev.example.test", CoreCapability::FsWrite, "/data/**")
            .expect("grant write");

        // Direct checks canonicalise too: even a caller that bypasses
        // the host helpers cannot smuggle `..` past the scope rule.
        for escaped in [
            "/data/../secret.txt",
            "/data/../../.ssh/id_rsa",
            "/data-evil/secret.txt",
        ] {
            let checked = gateway.check(
                "dev.example.test",
                &Capability::FsRead(escaped.to_owned()),
                escaped,
            );
            assert!(
                matches!(checked, Err(ExtError::NotGranted(_))),
                "{escaped} must be denied by check: {checked:?}"
            );
        }

        let mut vfs = MemoryVfs::new();
        vfs.insert_dir("/data");
        vfs.insert_file("/data/alpha.txt", b"hello");
        vfs.insert_file("/secret.txt", b"secret");
        let mounts = MountTable::with_default_backend(Arc::new(vfs) as Arc<dyn VfsBackend>);

        for escaped in [
            "/data/../secret.txt",
            "/data/sub/../../secret.txt",
            "/data/../",
        ] {
            let read = gateway.host_call(
                &mounts,
                "dev.example.test",
                "fs.read",
                &json!({"path": escaped}),
            );
            assert!(
                matches!(read, Err(ExtError::NotGranted(_))),
                "{escaped} must be denied: {read:?}"
            );
        }
        let written = gateway.host_call(
            &mounts,
            "dev.example.test",
            "fs.write",
            &json!({"path": "/data/sub/../../evil.txt", "content": "x"}),
        );
        assert!(matches!(written, Err(ExtError::NotGranted(_))));

        // The same logical inside paths spelled with dot segments are
        // still served — the opened path is the canonical one checked.
        for inside in ["/data/alpha.txt", "/data/./alpha.txt", "/data//alpha.txt"] {
            let read = gateway.host_call(
                &mounts,
                "dev.example.test",
                "fs.read",
                &json!({"path": inside}),
            );
            assert_eq!(read.expect("inside read"), json!("hello"), "{inside}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn symlink_components_are_resolved_before_the_grant_check() {
        use serde_json::json;
        use sovera_core::MountTable;
        use sovera_vfs::{LocalBackend, VfsBackend};

        let dir = tempfile::tempdir().expect("temp dir");
        // Canonical root first, so grant spellings and resolved paths
        // agree even where the system temp dir itself is a symlink
        // (for example /var -> /private/var on macOS).
        let root = std::fs::canonicalize(dir.path()).expect("canonical root");
        let docs = root.join("docs");
        let outside = root.join("outside");
        std::fs::create_dir_all(&docs).expect("create docs");
        std::fs::create_dir_all(&outside).expect("create outside");
        std::fs::write(docs.join("real.txt"), b"real").expect("write real file");
        std::fs::write(outside.join("secret.txt"), b"secret").expect("write secret file");
        std::os::unix::fs::symlink(&outside, docs.join("link")).expect("directory symlink");
        std::os::unix::fs::symlink(outside.join("secret.txt"), docs.join("file-link"))
            .expect("file symlink");

        let (gateway, grants, _store) = setup();
        let docs_scope = format!("{}/**", docs.display());
        gateway.register_manifest(manifest(
            "dev.example.test",
            vec![
                Capability::FsRead(docs_scope.clone()),
                Capability::FsWrite(docs_scope.clone()),
            ],
        ));
        gateway.set_enabled("dev.example.test", true);
        grants
            .grant_subject("dev.example.test", CoreCapability::FsRead, &docs_scope)
            .expect("grant read");
        grants
            .grant_subject("dev.example.test", CoreCapability::FsWrite, &docs_scope)
            .expect("grant write");
        let mounts =
            MountTable::with_default_backend(Arc::new(LocalBackend::new()) as Arc<dyn VfsBackend>);

        let read = |path: &std::path::Path| {
            gateway.host_call(
                &mounts,
                "dev.example.test",
                "fs.read",
                &json!({"path": path.display().to_string()}),
            )
        };
        assert_eq!(
            read(&docs.join("real.txt")).expect("real read"),
            json!("real")
        );
        // Through a symlinked directory, and through a file symlink:
        // the lexical path is inside the grant, the resolved path is
        // not, so both must be denied before any open.
        for escaped in [docs.join("link").join("secret.txt"), docs.join("file-link")] {
            let result = read(&escaped);
            assert!(
                matches!(result, Err(ExtError::NotGranted(_))),
                "{} must be denied: {result:?}",
                escaped.display()
            );
        }
        let link_new = docs.join("link").join("new.txt");
        let written = gateway.host_call(
            &mounts,
            "dev.example.test",
            "fs.write",
            &json!({"path": link_new.display().to_string(), "content": "x"}),
        );
        assert!(matches!(written, Err(ExtError::NotGranted(_))));
        assert!(
            !outside.join("new.txt").exists(),
            "denied symlink write must not create the target file"
        );

        // A plain write inside the granted tree still works.
        let written = gateway.host_call(
            &mounts,
            "dev.example.test",
            "fs.write",
            &json!({"path": docs.join("made.txt").display().to_string(), "content": "made"}),
        );
        assert_eq!(written.expect("inside write"), json!(true));
        assert_eq!(
            std::fs::read(docs.join("made.txt")).expect("read back"),
            b"made"
        );
    }

    #[test]
    fn non_global_ip_classification_covers_both_families() {
        use std::net::IpAddr;

        for denied in [
            "0.0.0.0",
            "10.1.2.3",
            "100.64.0.1",
            "100.127.255.255",
            "127.0.0.1",
            "127.255.0.1",
            "169.254.169.254",
            "172.16.0.1",
            "172.31.255.255",
            "192.168.0.1",
            "192.0.2.10",
            "198.18.0.1",
            "198.51.100.10",
            "203.0.113.10",
            "224.0.0.1",
            "255.255.255.255",
            "::",
            "::1",
            "fe80::1",
            "fc00::1",
            "fd12::1",
            "ff02::1",
            "100::1",
            "2001:db8::1",
            "2001:2::1",
            "::ffff:127.0.0.1",
            "::ffff:169.254.169.254",
        ] {
            let ip: IpAddr = denied.parse().expect("parse test address");
            assert!(
                is_non_global_ip(ip),
                "{denied} must be classified non-global"
            );
        }
        for allowed in [
            "8.8.8.8",
            "93.184.216.34",
            "11.0.0.1",
            "100.128.0.1",
            "172.32.0.1",
            "192.169.0.1",
            "2606:2800:220:1:248:1893:25c8:1946",
            "::ffff:93.184.216.34",
        ] {
            let ip: IpAddr = allowed.parse().expect("parse test address");
            assert!(!is_non_global_ip(ip), "{allowed} must stay global");
        }
    }

    #[test]
    fn net_fetch_refuses_cleartext_userinfo_and_non_global_targets() {
        // Cleartext is refused before any resolution happens.
        let http = host_net_fetch("http://93.184.216.34/feed").expect_err("http refused");
        assert!(
            matches!(&http, ExtError::Io(msg) if msg.contains("cleartext")),
            "{http:?}"
        );

        // Userinfo smuggling is refused outright.
        let userinfo =
            host_net_fetch("https://user@93.184.216.34/feed").expect_err("userinfo refused");
        assert!(
            matches!(&userinfo, ExtError::Io(msg) if msg.contains("userinfo")),
            "{userinfo:?}"
        );

        // Literal non-global https targets are refused from the
        // resolved address, without any connection attempt (parsing a
        // literal needs no DNS, so these stay fast and offline).
        for url in [
            "https://127.0.0.1/admin",
            "https://169.254.169.254/latest/meta-data/",
            "https://10.0.0.5/",
            "https://192.168.1.1/",
            "https://[::1]/",
            "https://[::ffff:127.0.0.1]/",
        ] {
            let err = host_net_fetch(url).expect_err("non-global https refused");
            assert!(
                matches!(&err, ExtError::Io(msg) if msg.contains("non-global")),
                "{url}: {err:?}"
            );
        }
    }

    #[test]
    fn granted_cleartext_loopback_fetch_still_fails_at_the_egress_policy() {
        use serde_json::json;
        use sovera_core::MountTable;

        // A manifest and grant that *do* cover cleartext loopback
        // still cannot fetch: the gateway scope check passes, then
        // the egress policy refuses cleartext/non-global targets.
        let (gateway, grants, _store) = setup();
        gateway.register_manifest(manifest(
            "dev.example.net",
            vec![Capability::NetFetch("http://127.0.0.1/**".to_owned())],
        ));
        gateway.set_enabled("dev.example.net", true);
        grants
            .grant_subject(
                "dev.example.net",
                CoreCapability::NetFetch,
                "http://127.0.0.1/**",
            )
            .expect("grant net");

        let mounts = MountTable::new();
        let fetched = gateway.host_call(
            &mounts,
            "dev.example.net",
            "net.fetch",
            &json!({"url": "http://127.0.0.1/feed"}),
        );
        assert!(
            matches!(&fetched, Err(ExtError::Io(msg)) if msg.contains("cleartext")),
            "granted cleartext loopback must fail closed: {fetched:?}"
        );

        let fetched = gateway.host_call(
            &mounts,
            "dev.example.net",
            "net.fetch",
            &json!({"url": "https://127.0.0.1/feed"}),
        );
        // The https loopback URL is outside the http manifest scope,
        // so the gateway denies it before egress is even consulted.
        assert!(matches!(fetched, Err(ExtError::NotGranted(_))));
    }
}
