// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

//! Android Storage Access Framework backend (ADR-0016 §D4, ADR-0006).
//!
//! This module is enabled by the `saf` feature on **Unix/Android targets
//! only** (`std::os::fd` and `fcntl` do not exist on Windows) and is **off by
//! default**. It contains no JNI types: [`SafJni`] is a synchronous, host-testable seam
//! implemented in `sovera-gui-native`'s Android JNI adapter. Every slow or
//! framework call is made through [`SafBackend::call`] on `spawn_blocking`, so
//! the async runtime is never blocked.
//!
//! # Opaque URI handling
//!
//! SAF locations are opaque `content://` tokens, never filesystem paths.
//! [`VfsPath::saf`] stores `sovera://saf/<uri>` and [`VfsPath::join`] appends
//! descendants with `!` because the URI itself contains `/`. [`SafBackend`]
//! splits off that trail and resolves each display name with [`SafJni::list`],
//! so the JNI facade only ever receives real `content://` URI strings.
//!
//! Display names are presentation data, not identity: a provider may return
//! sibling documents with the same display name (WS8 HIGH-5). Resolution
//! therefore refuses ambiguous matches instead of guessing the first row, and
//! every later step of an operation uses the resolved document URI (the
//! stable identity), never the name again. Carrying document ids in the path
//! encoding itself is a `path.rs` change, deliberately out of scope here.
//!
//! # Root scoping
//!
//! [`SafBackend`] keeps an allow-list of persistable roots. Only the explicit
//! [`SafBackend::register_root`] call from the Activity Result callback path
//! adds a root; paths from users or from cursor rows never do. Each operation
//! checks that its URI shares the root's authority and lies under its document
//! id, and `persist_grant` accepts exact roots only. Virtual documents
//! (`FLAG_VIRTUAL_DOCUMENT`) are rejected before `SafJni::open`: a raw
//! detached descriptor has no stable offset/length for them.
//!
//! # Per-app `Android/data` / `Android/obb` trees
//!
//! A granted tree whose document id is `<volume>:Android/data` (or `obb`),
//! `<volume>:Android/data/<pkg>`, or a deeper folder inside one package is
//! an ordinary registered root — there is intentionally no second alias
//! registry. [`SafBackend::saf_path_for_android_data`] (and its `obb`
//! sibling) derives the `sovera://saf/…` path for one package from the
//! registered roots at call time: a whole-area root contributes a `!<pkg>`
//! trail, a per-package (or deeper) root is itself the starting point, and
//! no covering root means `None`. [`SafBackend::saf_path_for_local_android_path`]
//! does the same translation for a volume path such as
//! `<primary>/Android/data/<pkg>/files/…`, and the backend itself accepts
//! such a local path by translating it the same way before every
//! authorisation check — translation never registers a root, so a missing
//! or revoked grant still fails closed (`PermissionDenied` for an
//! Android-shaped local path, `None` from the helpers).
//!
//! # Exact Java bridge contract
//!
//! The Android side is `com.exapps.sovera.SafBridge` (Java, API 26+). The JNI
//! adapter in `sovera-gui-native` translates between the [`SafJni`] methods
//! and these static Java methods:
//!
//! | Rust method | Java method | Framework operation |
//! |---|---|---|
//! | [`SafJni::open`] | `static int open(String uri, String mode)` | `ContentResolver.openFileDescriptor(uri, mode)` where `mode` is `"r"` or `"w"`; `ParcelFileDescriptor.detachFd()`; return the `jint` fd |
//! | [`SafJni::list`] | `static String[] list(String uri)` | query `DocumentsContract.buildChildDocumentsUriUsingTree(tree, docId)` with columns `DOCUMENT_ID, DISPLAY_NAME, MIME_TYPE, SIZE, LAST_MODIFIED, FLAGS` |
//! | [`SafJni::persist`] | `static void persist(String uri)` | `takePersistableUriPermission(uri, flags)` where `flags` are only the READ/WRITE bits actually held for that URI (checked live); a refused take throws rather than being masked as success |
//! | [`SafJni::delete`] | `static void delete(String uri)` | `DocumentsContract.deleteDocument(resolver, uri)` |
//! | [`SafJni::create`] | `static String create(String parent, String name, String kind)` | `DocumentsContract.createDocument(resolver, parent, mime, name)` with `kind` = `"dir"` → `Document.MIME_TYPE_DIR`, else `"*/*"` (the Java signature carries no caller MIME type) |
//! | [`SafJni::rename`] | `static String rename(String uri, String name)` | `DocumentsContract.renameDocument(resolver, uri, name)`; return the (possibly updated) URI. Same-parent only: the Rust backend rejects cross-parent moves instead of silently landing in the source directory |
//! | [`SafJni::copy`] | `static String copy(String source, String parent, String name)` | `createDocument` under `parent`, then stream `openInputStream(source)` → `openOutputStream(target)`; return the new document URI |
//! | [`SafJni::stage_for_trash`] | `static String stageForTrash(String uri)` | copy the document bytes into the app-private `.sovera-trash` staging dir plus a JSON sidecar; return the stage id (`""` on failure). Never deletes the origin |
//! | [`SafJni::list_staging`] | `static String listStaging()` | JSON array `[{stageId,name,originUri,deletedAt,size}]` read from the sidecars (`"[]"` when empty/unavailable) |
//! | [`SafJni::restore_staging`] | `static boolean restoreStaging(String stageId)` | `createDocument` under the recorded origin parent with the recorded name/mime, stream the staged bytes in, verify the landed size, then delete payload + sidecar; a name collision refuses and keeps staging |
//! | [`SafJni::discard_staging`] | `static boolean discardStaging(String stageId)` | delete payload + sidecar (idempotent) |
//! | [`SafJni::empty_staging`] | `static boolean emptyStaging()` | purge every staged entry |
//!
//! `list` returns a tagged, flattened array. Success is
//! `["ok", name, childUri, kind, size, modified, writable, deletable, ...]`
//! repeated per child, where `kind` is `file`, `dir` or `virtual`, `modified`
//! is Unix seconds or the empty string, and the two flags are `"1"`/`"0"`.
//! Every method reports failure as `["err", CODE, message]` with `CODE` one of
//! `NOT_FOUND`, `PERMISSION_DENIED`, `UNSUPPORTED`, `IO`; the JNI adapter maps
//! these to [`VfsError`] variants. A `SecurityException` (expired persistable
//! grant) must map to `PERMISSION_DENIED`.
//!
//! Mime/flags caveats the Java side must honour:
//!
//! - `DocumentFile.canWrite()` means *delete **or** write*; writability in the
//!   cursor must come from `Document.FLAG_SUPPORTS_WRITE`, deletion from
//!   `FLAG_SUPPORTS_DELETE`. Rust reads them separately.
//! - `Document.FLAG_VIRTUAL_DOCUMENT` maps to [`SafKind::Virtual`] and is never
//!   writable; it becomes [`EntryKind::Other`] on the Rust side.
//! - `Document.FLAG_DIR` / `MIME_TYPE_DIR` map to [`SafKind::Dir`].
//! - Picker entry points use the Activity Result API
//!   (`ACTION_OPEN_DOCUMENT`, `ACTION_OPEN_DOCUMENT_TREE`,
//!   `ACTION_CREATE_DOCUMENT`) and call `persist` on the returned URI before
//!   handing it to `JniFacade.on_saf_result`.
//!
//! # File descriptor ownership
//!
//! `open` returns a detached fd. Java must not close or reuse it after
//! `detachFd()`. [`owned_fd_from_jint`] is the single unsafe site in this
//! crate; it is an `unsafe fn` (WS2 C-1: a safe wrapper around
//! `OwnedFd::from_raw_fd` would let safe callers double-own a descriptor)
//! and returns `Result`, closing the fd on the error path instead of leaking
//! it. Rust then builds a `tokio::fs::File` with `File::from_std` (Tokio
//! performs file I/O on its blocking pool, so the fd stays blocking;
//! seekable regular-file fds are preferred over provider pipes).

use std::collections::BTreeSet;
use std::os::fd::{FromRawFd, OwnedFd};
use std::sync::{Arc, RwLock};

use async_trait::async_trait;
use tokio::io::{AsyncRead, AsyncWrite};

use crate::entry::{BackendCaps, Entry, EntryKind, WatchLevel};
use crate::error::VfsError;
use crate::path::{SAF_URI_PREFIX, VfsPath, valid_saf_uri};
use crate::{ConflictPolicy, RemoveMode, TrashCaps, TrashEntry, TrashId, VfsBackend};

const SAF_SCHEME: &str = "saf";
const MAX_RENAME_CANDIDATES: u32 = 10_000;

// Linux/Android and macOS agree on these values; no libc dependency is added.
const F_SETFD: i32 = 2;
const FD_CLOEXEC: i32 = 1;

// Used only by the test-only `fd_flags` diagnostic below.
#[cfg(all(test, unix))]
const F_GETFD: i32 = 1;

#[cfg(unix)]
#[allow(unsafe_code)] // Sole FFI declaration for fcntl; the call site carries its SAFETY comment.
unsafe extern "C" {
    fn fcntl(fd: i32, cmd: i32, ...) -> i32;
}

/// Reads descriptor flags for diagnostics and host tests (read-only `F_GETFD`).
#[cfg(all(test, unix))]
#[allow(unsafe_code)] // Test-only, read-only fcntl; production has one unsafe function.
fn fd_flags(fd: i32) -> i32 {
    // SAFETY: `F_GETFD` only reads flags of a caller-owned, still-open fd.
    unsafe { fcntl(fd, F_GETFD, 0) }
}

/// Kind of a SAF document as reported by `DocumentsContract`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SafKind {
    /// A regular document (`FLAG_SUPPORTS_WRITE` may still be absent).
    File,
    /// A directory document (`FLAG_DIR` / `MIME_TYPE_DIR`).
    Dir,
    /// `FLAG_VIRTUAL_DOCUMENT`: a search result with no stable backing file.
    Virtual,
}

impl SafKind {
    /// Wire token used by `SafBridge.list` and `SafBridge.create`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::File => "file",
            Self::Dir => "dir",
            Self::Virtual => "virtual",
        }
    }
}

/// Mode passed to `ContentResolver.openFileDescriptor`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SafMode {
    /// `"r"`: read-only descriptor.
    Read,
    /// `"w"`: write descriptor; SAF truncates on open.
    Write,
}

impl SafMode {
    /// JNI payload (`"r"` or `"w"`).
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Read => "r",
            Self::Write => "w",
        }
    }
}

/// One direct child from a `DocumentsContract` cursor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SafChild {
    /// `COLUMN_DISPLAY_NAME`.
    pub name: String,
    /// Opaque `content://` URI of the child document.
    pub uri: String,
    pub kind: SafKind,
    /// `COLUMN_SIZE` (0 for virtual documents).
    pub size: u64,
    /// `COLUMN_LAST_MODIFIED` in Unix seconds, when reported.
    pub modified: Option<i64>,
    /// `FLAG_SUPPORTS_WRITE` specifically — not `DocumentFile.canWrite()`.
    pub writable: bool,
    /// `FLAG_SUPPORTS_DELETE`.
    pub deletable: bool,
}

/// Cursor metadata for a single document.
///
/// `SafJni` has no separate metadata call; the JNI adapter builds this from
/// the same `DocumentsContract` columns used by [`SafJni::list`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SafMeta {
    pub name: String,
    pub kind: SafKind,
    pub size: u64,
    pub modified: Option<i64>,
    pub writable: bool,
    pub deletable: bool,
}

/// One entry of the app-private SAF staging bin, as parsed from the
/// `SafBridge.listStaging()` JSON sidecars (see [`SafJni::list_staging`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SafStagedEntry {
    /// Stage id issued by `stageForTrash` (the payload/sidecar file stem).
    pub stage_id: String,
    /// Display name recorded at staging time.
    pub name: String,
    /// Opaque `content://` URI of the origin document. Internal only:
    /// it is never logged and never surfaced as a `VfsPath` (restore
    /// routes by stage id, never by a reconstructed path).
    pub origin_uri: String,
    /// Deletion time as Unix seconds, when the sidecar carried one.
    pub deleted_at: Option<i64>,
    /// Staged size in bytes as recorded at staging time.
    pub size: Option<u64>,
}

/// Capability envelope supplied by the picked root (ADR-0016 §D4).
///
/// The Java side knows these from the grant flags and the cursor's
/// `FLAG_SUPPORTS_*` bits. When a capability is absent, [`SafBackend`] returns
/// [`VfsError::Unsupported`] instead of attempting the operation, so the UI
/// can degrade to "copy into app storage".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SafCaps {
    /// `FLAG_SUPPORTS_WRITE` on the root/tree.
    pub write: bool,
    /// A persistable URI permission was taken for this root.
    pub persist: bool,
    /// `ACTION_OPEN_DOCUMENT_TREE` granted tree listing.
    pub list_tree: bool,
}

impl SafCaps {
    /// Builds a capability envelope.
    pub const fn new(write: bool, persist: bool, list_tree: bool) -> Self {
        Self {
            write,
            persist,
            list_tree,
        }
    }

    /// Full capabilities (writable, persisted, tree listable).
    pub const fn all() -> Self {
        Self::new(true, true, true)
    }

    /// No capabilities; every gated operation returns `Unsupported`.
    pub const fn none() -> Self {
        Self::new(false, false, false)
    }
}

/// Synchronous JNI facade seam implemented by `sovera-gui-native`.
///
/// All arguments are opaque `content://` URI strings. Implementations must be
/// `Send + Sync` and must not cache a `JNIEnv`: native threads attach through
/// `JavaVM` and borrow the environment only for the duration of a call. Every
/// method must return typed errors rather than panicking.
pub trait SafJni: Send + Sync {
    /// Opens a document and returns the detached fd as a JNI `jint`.
    ///
    /// The Java method `open(uri, mode)` must throw on failure; the adapter
    /// maps the throwable to a `VfsError` and never returns a negative fd.
    fn open(&self, uri: &str, mode: SafMode) -> Result<i32, VfsError>;

    /// Lists the direct children of a document or tree URI.
    fn list(&self, uri: &str) -> Result<Vec<SafChild>, VfsError>;

    /// Calls `takePersistableUriPermission` for a picked URI.
    fn persist(&self, uri: &str) -> Result<(), VfsError>;

    /// Releases a persisted URI grant (`releasePersistableUriPermission`).
    ///
    /// Default impl reports [`VfsError::Unsupported`] so adapters that
    /// predate this method keep compiling; [`SafBackend::unregister_root`]
    /// treats that specific refusal as "allow-list removal only" (see its
    /// docs). A real adapter overrides this to hand the grant budget back
    /// to the system (WS8 MEDIUM-4: persisted grants are a finite resource).
    fn release(&self, _uri: &str) -> Result<(), VfsError> {
        Err(VfsError::Unsupported(
            "this SAF adapter cannot release persisted grants".to_owned(),
        ))
    }

    /// Permanently deletes a document (`DocumentsContract.deleteDocument`).
    fn delete(&self, uri: &str) -> Result<(), VfsError>;

    /// Creates a child document or directory and returns its URI.
    fn create(&self, parent: &str, name: &str, kind: SafKind) -> Result<String, VfsError>;

    /// Renames a document and returns its (possibly updated) URI.
    fn rename(&self, uri: &str, name: &str) -> Result<String, VfsError>;

    /// Streams `source` into a new document named `name` under `target_parent`.
    ///
    /// The caller chooses the destination name and handles conflicts; this
    /// method must create a new document and return its URI.
    fn copy(&self, source: &str, target_parent: &str, name: &str) -> Result<String, VfsError>;

    /// Whether this adapter offers the app-private staging bin
    /// (`SafBridge.stageForTrash` and friends, present in the shipped
    /// Java). The default is `false`, so adapters predating staging keep
    /// compiling and `SafBackend` reports unsupported trash caps and
    /// keeps the documented permanent-delete degradation. This is a
    /// cheap static probe (no JNI call): `trash_caps()` is synchronous,
    /// and a detached bridge surfaces as a typed error from the staging
    /// calls themselves instead.
    fn staging_available(&self) -> bool {
        false
    }

    /// Copies the document at `uri` into staging (payload + sidecar) and
    /// returns its stage id. Must never delete the origin: the caller
    /// deletes it only after this succeeds (copy-verify-delete order).
    /// The default reports [`VfsError::Unsupported`] (see
    /// [`Self::staging_available`]).
    fn stage_for_trash(&self, _uri: &str) -> Result<String, VfsError> {
        Err(VfsError::Unsupported(
            "this SAF adapter has no staging recycle bin".to_owned(),
        ))
    }

    /// Returns the staging listing as the raw JSON array string emitted
    /// by `SafBridge.listStaging()`
    /// (`[{stageId,name,originUri,deletedAt,size}]`, `"[]"` when empty).
    /// [`SafBackend`] parses it with `parse_staging_json` — the same
    /// "Java emits JSON, Rust parses" split as the volumes snapshot.
    /// The default reports [`VfsError::Unsupported`].
    fn list_staging(&self) -> Result<String, VfsError> {
        Err(VfsError::Unsupported(
            "this SAF adapter has no staging recycle bin".to_owned(),
        ))
    }

    /// Restores the staged entry `stage_id` to its recorded origin
    /// parent/name (create + copy + size-verify + staging cleanup). A
    /// name collision must refuse and keep the staged entry. The
    /// default reports [`VfsError::Unsupported`].
    fn restore_staging(&self, _stage_id: &str) -> Result<(), VfsError> {
        Err(VfsError::Unsupported(
            "this SAF adapter has no staging recycle bin".to_owned(),
        ))
    }

    /// Permanently purges the staged entry `stage_id` (payload +
    /// sidecar). The default reports [`VfsError::Unsupported`].
    fn discard_staging(&self, _stage_id: &str) -> Result<(), VfsError> {
        Err(VfsError::Unsupported(
            "this SAF adapter has no staging recycle bin".to_owned(),
        ))
    }

    /// Permanently purges every staged entry. The default reports
    /// [`VfsError::Unsupported`].
    fn empty_staging(&self) -> Result<(), VfsError> {
        Err(VfsError::Unsupported(
            "this SAF adapter has no staging recycle bin".to_owned(),
        ))
    }
}

/// Wraps a detached `jint` fd from [`SafJni::open`] in [`OwnedFd`].
///
/// # Safety
///
/// The caller must guarantee that:
///
/// - `fd` is a valid, open descriptor (negative values are rejected with an
///   error, but validity of non-negative values cannot be checked here);
/// - ownership was transferred exclusively to Rust by Java's
///   `ParcelFileDescriptor.detachFd()`: no other object, thread or std owner
///   will close, reuse or duplicate this descriptor; and
/// - `fd` is not a descriptor already owned by std (such as stdin/stdout/
///   stderr), whose double-close would be undefined behaviour.
///
/// This function is `unsafe` precisely because none of that is enforceable
/// by the type system (WS2 C-1): a safe wrapper would let any safe caller
/// manufacture a second owner of an arbitrary descriptor. The production
/// callers are the `open` closures in [`SafBackend`], which satisfy the
/// contract via the [`SafJni::open`] detach-and-transfer terms.
///
/// On success Rust sets `FD_CLOEXEC` with `fcntl(F_SETFD, FD_CLOEXEC)` so
/// the descriptor cannot be inherited by a child process on `exec`, then
/// takes sole ownership; [`OwnedFd`] closes it exactly once on drop and
/// Java must never close or reuse it. On `fcntl` failure the descriptor is
/// closed before the error is returned, so the error path cannot leak it
/// (the previous panicking version leaked it and was reachable from safe
/// code).
#[allow(unsafe_code)] // ADR-0016 §D5: the single production unsafe site in sovera-vfs.
pub unsafe fn owned_fd_from_jint(fd: i32) -> Result<OwnedFd, VfsError> {
    // Negative descriptors are errors, not values: reject without touching
    // the descriptor table (there is nothing valid to close).
    if fd < 0 {
        return Err(VfsError::Io(format!(
            "SafJni::open returned a negative fd ({fd}); failures must be reported as Err"
        )));
    }
    // SAFETY: `fcntl(F_SETFD, ...)` only changes descriptor flags. Per the
    // caller contract above, `fd` is valid and exclusively owned (returned
    // by `detachFd()`); no other thread or Java object may close or mutate
    // it until ownership is taken below.
    let result = unsafe { fcntl(fd, F_SETFD, FD_CLOEXEC) };
    if result < 0 {
        let error = std::io::Error::last_os_error();
        // Close the descriptor now: the caller has transferred ownership to
        // us, so dropping it undisclosed would leak it on this error path.
        // SAFETY: same contract as above — this is the sole owner, dropping
        // the wrapper closes the fd exactly once.
        drop(unsafe { OwnedFd::from_raw_fd(fd) });
        return Err(VfsError::Io(format!(
            "fcntl(F_SETFD, FD_CLOEXEC) failed for detached fd {fd}: {error}"
        )));
    }
    // SAFETY: `ContentResolver.openFileDescriptor(...).detachFd()` transfers
    // sole ownership of this non-negative descriptor to Rust. We have just set
    // `FD_CLOEXEC` on it, so it cannot leak into a child process on exec. The
    // Java bridge never closes or reuses it after detaching, and `OwnedFd`
    // closes it exactly once when dropped.
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

/// A SAF-backed [`VfsBackend`].
///
/// Cloneable and cheap to share: an `Arc` to the JNI facade, the capability
/// envelope, and an `Arc`-shared allow-list of persistable root URIs. All
/// facade calls run on `spawn_blocking`. No operation touches a URI outside a
/// registered root subtree, and roots are recorded only by the explicit
/// [`SafBackend::register_root`] call from the Activity Result callback path.
///
/// Documented degradations (WS2 M-15, Explorer slices 7+8): SAF itself
/// has no recycle bin. When the JNI facade offers app-private staging
/// ([`SafJni::staging_available`]), [`RemoveMode::Trash`] on a regular
/// file first copies it into staging (copy-verify-delete: the origin is
/// deleted only after the staged copy succeeds, and a failed delete
/// rolls the staged copy back), `trash_caps()` reports full support,
/// and list/restore/discard/empty delegate to the staging bin with
/// `TrashId`s of the form `staging:<stageId>`. Directories and virtual
/// documents are not stageable (staging is file-only), and adapters
/// without staging keep the original behaviour: both remove modes
/// degrade to a permanent `deleteDocument`, reported honestly by
/// unsupported trash caps. [`SafBackend::rename`] replaces nothing: it
/// refuses destination collisions and cross-parent moves (see its docs)
/// rather than silently overwriting or landing in the wrong directory.
#[derive(Clone)]
pub struct SafBackend {
    jni: Arc<dyn SafJni>,
    caps: SafCaps,
    roots: Arc<RwLock<BTreeSet<String>>>,
}

impl SafBackend {
    /// Creates a backend over a JNI facade and the capabilities of its root.
    ///
    /// The root allow-list starts empty; the JNI/Activity glue must call
    /// [`Self::register_root`] for each URI delivered by a picker before any
    /// VFS operation is attempted.
    pub fn new(jni: Arc<dyn SafJni>, caps: SafCaps) -> Self {
        Self {
            jni,
            caps,
            roots: Arc::new(RwLock::new(BTreeSet::new())),
        }
    }

    /// Registers a persistable SAF root obtained from the Activity Result
    /// callback (an `ACTION_OPEN_DOCUMENT[_TREE]` / `ACTION_CREATE_DOCUMENT`
    /// grant). This is the **only** way to add a root: user-supplied paths and
    /// URIs returned by the backend never register themselves.
    ///
    /// Returns [`VfsError::InvalidPath`] unless `uri` is a well-formed
    /// `content://` URI with a non-empty authority.
    pub fn register_root(&self, uri: &str) -> Result<(), VfsError> {
        if !valid_saf_uri(uri) {
            return Err(VfsError::InvalidPath(format!(
                "'{uri}' is not a valid SAF root URI"
            )));
        }
        let mut roots = self
            .roots
            .write()
            .map_err(|error| VfsError::Io(format!("SAF root lock poisoned: {error}")))?;
        roots.insert(uri.trim_end_matches('/').to_owned());
        Ok(())
    }

    /// Lists the registered root URIs (diagnostics only).
    ///
    /// A poisoned lock is an error, not an empty list: "no roots" and "lock
    /// poisoned" must stay distinguishable, failing closed like every other
    /// lock acquisition in this backend (WS2 L-7).
    pub fn roots(&self) -> Result<Vec<String>, VfsError> {
        let roots = self
            .roots
            .read()
            .map_err(|error| VfsError::Io(format!("SAF root lock poisoned: {error}")))?;
        Ok(roots.iter().cloned().collect())
    }

    /// Returns the `sovera://saf/…` path opening `package`'s
    /// `Android/data/<package>` folder under the primary volume at
    /// `primary_path` (for example `/storage/emulated/0`), translated
    /// through a registered SAF tree root — or `None` when no registered
    /// root covers that package on that volume.
    ///
    /// Covering roots are found by decoding each registered root's
    /// document id (`<volume>:Android/data[/<pkg>…]`, with `%3A`/`%2F`
    /// escapes recognised): a whole-`Android/data` root yields the trail
    /// `!<package>`, while a per-package (or deeper) root for this package
    /// is returned itself, since navigation then starts at its children
    /// and SAF offers no parent step. When both shapes are held the most
    /// specific (deepest) root wins. `primary_path` is a volume *mount
    /// path*, never a URI: `/storage/emulated/0` maps to the provider
    /// volume segment `primary` and `/storage/<segment>` to `<segment>`
    /// (the ExternalStorageProvider convention the Java picker's
    /// `buildTreeUriForPath` also uses); a bare volume segment such as
    /// `primary` is accepted as-is. Any other mount shape, an invalid
    /// package name (empty, `.`/`..`, or containing `/`, `\`, `!` or a
    /// control character), a poisoned root lock, or the absence of a
    /// covering grant is `None` — callers must then run the grant flow
    /// (or report the denied state), never fall back to opening the
    /// volume path directly, which scoped storage refuses on API 30+.
    /// Building the string checks no capability: a following listing
    /// still enforces `caps.list_tree`, and every operation re-checks
    /// the root allow-list.
    pub fn saf_path_for_android_data(&self, primary_path: &str, package: &str) -> Option<String> {
        self.saf_path_for_android_app(primary_path, AndroidAppArea::Data, package)
    }

    /// The `Android/obb` counterpart of
    /// [`Self::saf_path_for_android_data`]; the translation rules are
    /// identical, only the area segment differs.
    pub fn saf_path_for_android_obb(&self, primary_path: &str, package: &str) -> Option<String> {
        self.saf_path_for_android_app(primary_path, AndroidAppArea::Obb, package)
    }

    /// Shared implementation of the per-package helpers above.
    fn saf_path_for_android_app(
        &self,
        primary_path: &str,
        area: AndroidAppArea,
        package: &str,
    ) -> Option<String> {
        if !valid_android_app_component(package) {
            return None;
        }
        let volume = volume_id_for_mount_path(primary_path)?;
        let location = match self.android_location(&volume, area, Some(package), &[]) {
            Ok(location) => location?,
            Err(_) => return None,
        };
        saf_location_to_path_string(&location)
    }

    /// Translates a volume path under `Android/data` or `Android/obb`
    /// (for example `/storage/emulated/0/Android/data/<pkg>/files/a.txt`)
    /// into the `sovera://saf/…` path addressing the same document
    /// through a registered tree root, or `None` when the path is not
    /// such a volume path, carries an invalid component, or no
    /// registered root covers it. The whole-area corner
    /// (`…/Android/data` itself) translates only through a whole-area
    /// root, to that root's own path. This is the general form of the
    /// per-package helpers: seed paths built by joining a primary mount
    /// path with `Android/data/<pkg>` can be passed verbatim, and any
    /// deeper local sub-path keeps its remaining components as the SAF
    /// name trail. Like the helpers, `None` is fail-closed — the caller
    /// must request a grant or report denial, not open the local path.
    pub fn saf_path_for_local_android_path(&self, local_path: &str) -> Option<String> {
        let parsed = parse_android_local_path(local_path)?;
        let location = match self.android_location(
            &parsed.volume,
            parsed.area,
            parsed.package.as_deref(),
            &parsed.subpath,
        ) {
            Ok(location) => location?,
            Err(_) => return None,
        };
        saf_location_to_path_string(&location)
    }

    /// Finds the most specific registered `Android/data`/`obb` root
    /// covering `package` (or, with `package: None`, the whole area) on
    /// `volume`, returning the location whose trail is that root's base
    /// trail plus `subpath`. Specificity is the root's remaining
    /// document-id depth beyond the area segment, so a per-package root
    /// beats a whole-area root for the same package; ties keep
    /// registration (sorted) order, making the choice deterministic.
    fn android_location(
        &self,
        volume: &str,
        area: AndroidAppArea,
        package: Option<&str>,
        subpath: &[String],
    ) -> Result<Option<SafLocation>, VfsError> {
        let roots = self
            .roots
            .read()
            .map_err(|error| VfsError::Io(format!("SAF root lock poisoned: {error}")))?;
        let mut best: Option<(usize, SafLocation)> = None;
        for root in roots.iter() {
            let Some(parsed) = android_app_root(root) else {
                continue;
            };
            if parsed.volume != volume || parsed.area != area {
                continue;
            }
            let base: Vec<String> = match (package, parsed.rest.first()) {
                (None, None) => Vec::new(),
                (None, Some(_)) => continue,
                (Some(pkg), None) => vec![pkg.to_owned()],
                (Some(pkg), Some(first)) if first.as_str() == pkg => Vec::new(),
                (Some(_), Some(_)) => continue,
            };
            let specificity = parsed.rest.len();
            let replace = match &best {
                None => true,
                Some((best_specificity, _)) => specificity > *best_specificity,
            };
            if replace {
                let mut names = base;
                names.extend(subpath.iter().cloned());
                best = Some((
                    specificity,
                    SafLocation {
                        uri: root.clone(),
                        names,
                    },
                ));
            }
        }
        Ok(best.map(|(_, location)| location))
    }

    /// Translates a local `Android/data`/`obb` volume path (already
    /// canonicalised by [`VfsPath`]) to the registered root covering it,
    /// returning `None` for every other local path. Used by
    /// `location_for`, so direct backend calls with a volume path serve
    /// through SAF exactly like calls with the translated
    /// `sovera://saf/…` string.
    fn android_location_for_local(&self, raw: &str) -> Result<Option<SafLocation>, VfsError> {
        let Some(parsed) = parse_android_local_path(raw) else {
            return Ok(None);
        };
        self.android_location(
            &parsed.volume,
            parsed.area,
            parsed.package.as_deref(),
            &parsed.subpath,
        )
    }

    /// Removes a root from the allow-list and releases its persisted grant.
    ///
    /// The allow-list entry is removed first (fail-closed: subsequent
    /// operations are refused even if releasing then fails), then
    /// [`SafJni::release`] hands the grant back to the system. Adapters
    /// that predate `release` report [`VfsError::Unsupported`]; that one
    /// refusal is treated as success here because the security-relevant
    /// part (the allow-list removal) has already happened and the stale
    /// system grant is inert until the user revokes it — any other release
    /// error is propagated.
    pub async fn unregister_root(&self, uri: &str) -> Result<(), VfsError> {
        let trimmed = uri.trim_end_matches('/');
        {
            let mut roots = self
                .roots
                .write()
                .map_err(|error| VfsError::Io(format!("SAF root lock poisoned: {error}")))?;
            roots.remove(trimmed);
        }
        let owned = trimmed.to_owned();
        match self.call("release", move |jni| jni.release(&owned)).await {
            Ok(()) | Err(VfsError::Unsupported(_)) => Ok(()),
            Err(error) => Err(error),
        }
    }

    /// Checks that `uri` is a registered root or lies inside a registered
    /// subtree. The `/` boundary prevents `.../root2` from inheriting `.../root`.
    fn authorised(&self, uri: &str) -> Result<(), VfsError> {
        if !valid_saf_uri(uri) {
            return Err(VfsError::InvalidPath(format!(
                "'{uri}' is not a valid content:// URI"
            )));
        }
        let roots = self
            .roots
            .read()
            .map_err(|error| VfsError::Io(format!("SAF root lock poisoned: {error}")))?;
        let within = roots.iter().any(|root| within_root(uri, root));
        if within {
            Ok(())
        } else {
            Err(VfsError::PermissionDenied(format!(
                "{uri}: outside every registered SAF root"
            )))
        }
    }

    /// Parses a path and checks its root URI against the allow-list.
    ///
    /// SAF paths parse as before. A *local* path under a volume's
    /// `Android/data` or `Android/obb` area is first translated through
    /// the registered roots (see
    /// [`Self::saf_path_for_local_android_path`]) and then authorised
    /// exactly like the resulting SAF location — translation registers
    /// nothing, it only re-addresses the document. An Android-shaped
    /// local path with no covering grant is `PermissionDenied` (the
    /// honest denied state for a missing/revoked grant); every other
    /// local path keeps the existing `Unsupported` refusal from
    /// `location_of`, before any JNI call.
    fn location_for(&self, path: &VfsPath) -> Result<SafLocation, VfsError> {
        // Only local-scheme paths are eligible for translation; SAF
        // paths parse below as before and every other scheme keeps its
        // existing typed refusal.
        if path.scheme() == "local" {
            if let Some(location) = self.android_location_for_local(path.as_str())? {
                self.authorised(&location.uri)?;
                return Ok(location);
            }
            if looks_like_android_app_path(path.as_str()) {
                return Err(VfsError::PermissionDenied(format!(
                    "{path}: no registered SAF root covers this Android app-storage path"
                )));
            }
            // Fall through to `location_of` for the existing typed
            // refusal of non-SAF paths.
        }
        let location = location_of(path)?;
        self.authorised(&location.uri)?;
        Ok(location)
    }

    /// Returns the capability envelope supplied by the caller.
    pub fn caps(&self) -> SafCaps {
        self.caps
    }

    /// Creates an empty document at `path`.
    ///
    /// SAF has no "open and create" mode: `ACTION_CREATE_DOCUMENT` /
    /// `DocumentsContract.createDocument` creates the document first, then
    /// `open` with `"w"` writes it. This helper is also used by conformance
    /// fixtures to seed files through the same JNI seam.
    pub async fn create_file(&self, path: &VfsPath) -> Result<(), VfsError> {
        self.require_write(path)?;
        let location = self.location_for(path)?;
        if location.names.is_empty() {
            return Err(VfsError::Unsupported(format!(
                "{path}: cannot create a SAF tree root"
            )));
        }
        let parent = self.resolve(&location, location.names.len() - 1).await?;
        let name = location.names.last().cloned().unwrap_or_default();
        // WS2 M-12: providers may auto-rename on collision (`name (1)`), so
        // refuse an occupied name up front and verify afterwards that what
        // landed is really at the requested name.
        if self.find_child(&parent, &name).await?.is_some() {
            return Err(VfsError::Io(format!(
                "{path}: a document named '{name}' already exists"
            )));
        }
        let created = self
            .call("create", {
                let parent = parent.clone();
                let name = name.clone();
                move |jni| jni.create(&parent, &name, SafKind::File)
            })
            .await?;
        self.verify_created(&parent, &created, &name, SafKind::File)
            .await?;
        Ok(())
    }

    /// Persists the grant for a picked URI, degrading gracefully when the
    /// grant cannot be persisted (the UI then offers "copy into app storage").
    pub async fn persist_grant(&self, uri: &str) -> Result<(), VfsError> {
        if !self.caps.persist {
            return Err(VfsError::Unsupported(format!(
                "{uri}: this SAF grant cannot be persisted"
            )));
        }
        // Exact root membership, not just subtree membership: only a URI
        // delivered by the Activity Result API and registered there may be
        // persisted.
        let is_root = self
            .roots
            .read()
            .map_err(|error| VfsError::Io(format!("SAF root lock poisoned: {error}")))?
            .contains(uri.trim_end_matches('/'));
        if !is_root {
            return Err(VfsError::PermissionDenied(format!(
                "{uri}: not a registered SAF root"
            )));
        }
        let owned = uri.to_owned();
        self.call("persist", move |jni| jni.persist(&owned)).await
    }

    /// Runs one synchronous facade call off the async worker threads.
    async fn call<T, F>(&self, operation: &str, call: F) -> Result<T, VfsError>
    where
        T: Send + 'static,
        F: FnOnce(&dyn SafJni) -> Result<T, VfsError> + Send + 'static,
    {
        let jni = Arc::clone(&self.jni);
        let operation = operation.to_owned();
        let task = tokio::task::spawn_blocking(move || call(jni.as_ref()));
        match task.await {
            Ok(result) => result,
            Err(error) => Err(VfsError::Io(format!(
                "{operation}: SAF host worker failed: {error}"
            ))),
        }
    }

    /// Resolves a path's `!`-separated name trail to a document URI.
    async fn resolve(&self, location: &SafLocation, depth: usize) -> Result<String, VfsError> {
        let (uri, _) = self.resolve_step(location, depth).await?;
        Ok(uri)
    }

    /// Walks `depth` trail components, returning the final URI and — when
    /// the walk ends on a named component — that component's cursor row.
    ///
    /// Returning the final row lets `entry_at`/`open_*` avoid resolving the
    /// same trail twice (WS2 M-13: each level is a binder IPC `list` call).
    async fn resolve_step(
        &self,
        location: &SafLocation,
        depth: usize,
    ) -> Result<(String, Option<SafChild>), VfsError> {
        let mut uri = location.uri.clone();
        let mut last: Option<SafChild> = None;
        for name in location.names.iter().take(depth) {
            let query = uri.clone();
            let children = self.call("list", move |jni| jni.list(&query)).await?;
            let child = unique_named_child(children, name, &uri)?;
            self.authorised(&child.uri)?;
            uri = child.uri.clone();
            last = Some(child);
        }
        Ok((uri, last))
    }

    /// Resolves the full trail and returns `(uri, final child row)`.
    ///
    /// Only meaningful for non-empty trails; callers check `names` first.
    async fn resolve_final(&self, location: &SafLocation) -> Result<(String, SafChild), VfsError> {
        let (uri, child) = self.resolve_step(location, location.names.len()).await?;
        match child {
            Some(child) => Ok((uri, child)),
            None => Err(VfsError::InvalidPath(
                "SAF path has no final component".to_owned(),
            )),
        }
    }

    /// Lists `parent` and returns the unique child named `name`, if any.
    ///
    /// Ambiguous names (two or more rows with that display name) are an
    /// error, never a guessed first match (WS8 HIGH-5).
    async fn find_child(&self, parent: &str, name: &str) -> Result<Option<SafChild>, VfsError> {
        let children = self.list_children(parent).await?;
        self.authorised_children(&children)?;
        let mut matches = children.into_iter().filter(|child| child.name == name);
        match (matches.next(), matches.next()) {
            (None, _) => Ok(None),
            (Some(only), None) => Ok(Some(only)),
            (Some(_), Some(_)) => Err(VfsError::Io(format!(
                "{parent}/{name}: ambiguous SAF display name; refusing to guess"
            ))),
        }
    }

    /// Verifies a provider `create` really landed at the requested name.
    ///
    /// Providers may auto-rename on collision, so the returned URI alone is
    /// not proof: the parent listing must contain the returned URI under
    /// exactly `name` with the expected kind (WS2 M-12). A mismatch reports
    /// the provider's chosen name instead of leaving the caller believing a
    /// document exists at a path where nothing is (or a same-named later
    /// document silently takes its place).
    async fn verify_created(
        &self,
        parent: &str,
        created_uri: &str,
        name: &str,
        kind: SafKind,
    ) -> Result<(), VfsError> {
        self.authorised(created_uri)?;
        match self.find_child(parent, name).await? {
            Some(child) if child.uri == created_uri && child.kind == kind => Ok(()),
            Some(child) => Err(VfsError::Io(format!(
                "{parent}/{name}: provider created a different document than requested (found '{}')",
                child.name
            ))),
            None => {
                // The requested name is absent: the provider renamed the
                // new document. Name the actual row so the caller can
                // debug the provider's choice instead of guessing.
                let children = self.list_children(parent).await?;
                self.authorised_children(&children)?;
                let landed = children
                    .iter()
                    .find(|child| child.uri == created_uri)
                    .map(|child| child.name.as_str())
                    .unwrap_or("unknown name");
                Err(VfsError::Io(format!(
                    "{parent}/{name}: provider created '{landed}' instead of the requested name"
                )))
            }
        }
    }

    /// Validates every URI returned by a cursor before it is used further.
    fn authorised_children(&self, children: &[SafChild]) -> Result<(), VfsError> {
        for child in children {
            self.authorised(&child.uri)?;
        }
        Ok(())
    }

    /// Finds the cursor row addressed by a path, if it names a document.
    ///
    /// Resolves the trail once and returns the final row (WS2 M-13);
    /// a missing final component is `None`, an ambiguous one is an error
    /// (WS8 HIGH-5).
    async fn child_at(&self, path: &VfsPath) -> Result<Option<SafChild>, VfsError> {
        let location = self.location_for(path)?;
        if location.names.is_empty() {
            return Ok(None);
        }
        let wanted = location.names.last().cloned().unwrap_or_default();
        let (_, child) = self.resolve_step(&location, location.names.len()).await?;
        match child {
            Some(child) if child.name == wanted => Ok(Some(child)),
            Some(_) => Ok(None),
            None => Ok(None),
        }
    }

    /// Resolves `path` for opening, rejecting virtual documents before any
    /// `openFileDescriptor` call.
    ///
    /// `FLAG_VIRTUAL_DOCUMENT` rows are search results: a raw detached
    /// descriptor for them has no stable offset/length semantics. The
    /// trail is resolved exactly once (WS2 M-13) and the final row reused
    /// for the virtual check. A root path (empty trail) keeps the previous
    /// behaviour of opening the root URI directly.
    async fn resolve_openable(&self, path: &VfsPath) -> Result<String, VfsError> {
        let location = self.location_for(path)?;
        if location.names.is_empty() {
            return Ok(location.uri);
        }
        let (uri, child) = self.resolve_final(&location).await?;
        if child.kind == SafKind::Virtual {
            return Err(VfsError::Unsupported(format!(
                "{path}: virtual SAF documents cannot be opened as streams"
            )));
        }
        Ok(uri)
    }

    /// Resolves a path and returns the entry for its final document.
    ///
    /// A tree/document root has no cursor row of its own, so its metadata is
    /// synthesised. The kind is probed rather than assumed (WS2 L-7): a
    /// listable root is a directory, a root the provider reports as having
    /// no children is a single document, and any other listing error
    /// (including permission loss) propagates instead of being masked by a
    /// plausible-looking synthesised directory.
    async fn entry_at(&self, path: &VfsPath) -> Result<Entry, VfsError> {
        let location = self.location_for(path)?;
        if location.names.is_empty() {
            let kind = match self.list_children(&location.uri).await {
                Ok(_) => EntryKind::Dir,
                Err(VfsError::NotFound(_)) => EntryKind::File,
                Err(error) => return Err(error),
            };
            return Ok(Entry {
                name: location.uri.rsplit('/').next().unwrap_or("root").to_owned(),
                kind,
                size: 0,
                modified: None,
                read_only: !self.caps.write,
                hidden: false,
                extension: None,
            });
        }
        self.child_at(path)
            .await?
            .map(SafChild::into_entry)
            .ok_or_else(|| VfsError::NotFound(path.to_string()))
    }

    /// Rejects mutations when the root has no write capability.
    fn require_write(&self, path: &VfsPath) -> Result<(), VfsError> {
        if self.caps.write {
            Ok(())
        } else {
            Err(VfsError::Unsupported(format!(
                "{path}: this SAF root does not support write"
            )))
        }
    }
}

#[async_trait]
impl VfsBackend for SafBackend {
    fn scheme(&self) -> &'static str {
        SAF_SCHEME
    }

    fn capabilities(&self) -> BackendCaps {
        BackendCaps {
            watch: WatchLevel::None,
            random_write: self.caps.write,
            atomic_rename: false,
            symlink: false,
            hardlink: false,
        }
    }

    async fn read_dir(&self, path: &VfsPath) -> Result<Vec<Entry>, VfsError> {
        if !self.caps.list_tree {
            return Err(VfsError::Unsupported(format!(
                "{path}: tree listing is not available for this SAF grant"
            )));
        }
        let location = self.location_for(path)?;
        let uri = self.resolve(&location, location.names.len()).await?;
        let children = self.call("list", move |jni| jni.list(&uri)).await?;
        self.authorised_children(&children)?;
        Ok(children.into_iter().map(SafChild::into_entry).collect())
    }

    async fn metadata(&self, path: &VfsPath) -> Result<Entry, VfsError> {
        self.entry_at(path).await
    }

    async fn create_dir(&self, path: &VfsPath, recursive: bool) -> Result<(), VfsError> {
        self.require_write(path)?;
        let location = self.location_for(path)?;
        if location.names.is_empty() {
            return Err(VfsError::Unsupported(format!(
                "{path}: cannot create a SAF tree root"
            )));
        }
        if !recursive {
            let parent = self.resolve(&location, location.names.len() - 1).await?;
            let name = location.names.last().cloned().unwrap_or_default();
            if self.find_child(&parent, &name).await?.is_some() {
                return Err(VfsError::Io(format!(
                    "{path}: a document named '{name}' already exists"
                )));
            }
            let created = self
                .call("create", {
                    let parent = parent.clone();
                    let name = name.clone();
                    move |jni| jni.create(&parent, &name, SafKind::Dir)
                })
                .await?;
            self.verify_created(&parent, &created, &name, SafKind::Dir)
                .await?;
            return Ok(());
        }

        let mut parent = location.uri.clone();
        let mut children = self.list_children(&parent).await?;
        for name in &location.names {
            self.authorised_children(&children)?;
            // Count matches by name first: two directories with the same
            // display name are ambiguous (WS8 HIGH-5) and must not be
            // guessed between, and a same-named non-directory is a hard
            // error rather than a duplicate create beside it.
            let mut dirs = children
                .iter()
                .filter(|child| child.name == name.as_str() && child.kind == SafKind::Dir);
            let existing = dirs.next();
            let ambiguous = dirs.next().is_some();
            if ambiguous {
                return Err(VfsError::Io(format!(
                    "{parent}/{name}: ambiguous SAF directory name; refusing to guess"
                )));
            }
            if let Some(existing) = existing {
                self.authorised(&existing.uri)?;
                parent = existing.uri.clone();
                // Refresh the cursor for the NEW parent before searching
                // the next component (WS2 H-2): searching the previous
                // directory's listing creates duplicates in the wrong
                // subtree on every idempotent re-run.
                children = self.list_children(&parent).await?;
                continue;
            }
            if children.iter().any(|child| child.name == name.as_str()) {
                return Err(VfsError::Io(format!(
                    "{parent}/{name}: exists and is not a directory"
                )));
            }
            let target_parent = parent.clone();
            let child_name = name.clone();
            let target_parent_for_call = target_parent.clone();
            let child_name_for_call = child_name.clone();
            let created = self
                .call("create", move |jni| {
                    jni.create(&target_parent_for_call, &child_name_for_call, SafKind::Dir)
                })
                .await?;
            self.verify_created(&target_parent, &created, &child_name, SafKind::Dir)
                .await?;
            parent = created;
            children = self.list_children(&parent).await?;
            self.authorised_children(&children)?;
        }
        Ok(())
    }

    async fn remove(&self, path: &VfsPath, mode: RemoveMode) -> Result<(), VfsError> {
        self.require_write(path)?;
        let location = self.location_for(path)?;
        if location.names.is_empty() {
            // WS2 M-15: a registered root must never remove itself.
            return Err(VfsError::Unsupported(format!(
                "{path}: cannot remove a SAF root"
            )));
        }
        // Trash with staging available: regular files are copied into
        // the app-private staging bin first, and the origin is deleted
        // only after the staged copy succeeds. If that delete then
        // fails, the staged copy is discarded again (best effort) so
        // the user is never left with a silent duplicate. Directories
        // and virtual documents cannot be staged (file-only bin) and
        // keep the permanent degradation below, as does every remove
        // through an adapter without staging.
        if mode == RemoveMode::Trash && self.jni.staging_available() {
            let (uri, child) = self.resolve_final(&location).await?;
            if child.kind == SafKind::File {
                let staged = self
                    .call("stage_for_trash", {
                        let uri = uri.clone();
                        move |jni| jni.stage_for_trash(&uri)
                    })
                    .await?;
                let deleted = self
                    .call("delete", {
                        let uri = uri.clone();
                        move |jni| jni.delete(&uri)
                    })
                    .await;
                return match deleted {
                    Ok(()) => Ok(()),
                    Err(error) => {
                        let _ = self
                            .call("discard_staging", move |jni| jni.discard_staging(&staged))
                            .await;
                        Err(error)
                    }
                };
            }
            // Directory/virtual: permanent degradation (documented above).
            return self.call("delete", move |jni| jni.delete(&uri)).await;
        }
        let uri = self.resolve(&location, location.names.len()).await?;
        // SAF has no provider recycle bin. Without staging (or for
        // Permanent) both modes are a permanent
        // DocumentsContract.deleteDocument; document the choice for callers.
        let _ = mode;
        self.call("delete", move |jni| jni.delete(&uri)).await
    }

    /// Renames within the same directory only (WS2 H-3).
    ///
    /// `DocumentsContract.renameDocument` changes the display name inside
    /// the source parent; it cannot move a document between directories.
    /// The previous implementation resolved the target parent, discarded
    /// it, and reported `Ok(())` while the document stayed in the source
    /// directory under the new name — the caller believed it was at `to`.
    /// Cross-parent moves are therefore rejected with
    /// [`VfsError::Unsupported`] (a copy+delete move is a `copy_file` +
    /// `remove` by the caller, never a silent partial rename), an occupied
    /// target name is rejected instead of composing with provider
    /// auto-renaming, and the provider's returned URI is verified against
    /// the parent listing afterwards.
    async fn rename(&self, from: &VfsPath, to: &VfsPath) -> Result<(), VfsError> {
        self.require_write(from)?;
        self.require_write(to)?;
        let source = self.location_for(from)?;
        let target = self.location_for(to)?;
        if target.names.is_empty() {
            return Err(VfsError::Unsupported(format!(
                "{to}: cannot rename a document to a SAF tree root"
            )));
        }
        if source.names.is_empty() {
            return Err(VfsError::Unsupported(format!(
                "{from}: cannot rename a SAF root"
            )));
        }
        // Same-parent test on the name trails (the roots themselves are
        // already scope-checked by `location_for`). Trails of length 1
        // share the root parent, so `[..len-1]` is empty for both.
        let source_parent_trail = &source.names[..source.names.len() - 1];
        let target_parent_trail = &target.names[..target.names.len() - 1];
        if source_parent_trail != target_parent_trail {
            return Err(VfsError::Unsupported(format!(
                "{from} -> {to}: SAF rename cannot move documents between directories"
            )));
        }
        let (source_uri, _source_child) = self.resolve_final(&source).await?;
        let parent_uri = self.resolve(&target, target.names.len() - 1).await?;
        let name = target.names.last().cloned().unwrap_or_default();
        // Collision check before touching anything: renaming onto an
        // existing sibling would either overwrite it or be auto-renamed
        // by the provider, desynchronising the caller's view either way.
        // (The trait's "existing destination is replaced" cannot be
        // honoured atomically through `renameDocument`, so this backend
        // refuses instead — documented on the impl.)
        match self.find_child(&parent_uri, &name).await? {
            Some(existing) if existing.uri != source_uri => {
                return Err(VfsError::Io(format!(
                    "{to}: a document with that name already exists"
                )));
            }
            Some(_) => {
                // Renaming a document onto its own name: already there.
                return Ok(());
            }
            None => {}
        }
        let renamed = self
            .call("rename", {
                let source_uri = source_uri.clone();
                let name = name.clone();
                move |jni| jni.rename(&source_uri, &name)
            })
            .await?;
        self.authorised(&renamed)?;
        // Verify the provider really landed the document at the new name:
        // list the (shared) parent and require the returned URI to be the
        // row carrying `name`. Some providers keep the URI, some return a
        // fresh one — either way the listing is the ground truth.
        match self.find_child(&parent_uri, &name).await? {
            Some(child) if child.uri == renamed || child.uri == source_uri => Ok(()),
            Some(child) => Err(VfsError::Io(format!(
                "{to}: rename landed on a different document ('{}')",
                child.name
            ))),
            None => Err(VfsError::Io(format!(
                "{to}: rename did not land at the requested name"
            ))),
        }
    }

    async fn copy_file(
        &self,
        from: &VfsPath,
        to: &VfsPath,
        policy: ConflictPolicy,
    ) -> Result<u64, VfsError> {
        self.require_write(to)?;
        let source = self.location_for(from)?;
        let target = self.location_for(to)?;
        if target.names.is_empty() {
            return Err(VfsError::Unsupported(format!(
                "{to}: cannot copy onto a SAF tree root"
            )));
        }
        // Resolve the source once, reusing its final cursor row as the
        // entry instead of resolving the trail a second time (WS2 M-13).
        // A root source has no row; `entry_at` synthesises it (and the
        // kind check below rejects it, as before).
        let (source_uri, source_entry) = if source.names.is_empty() {
            (source.uri.clone(), self.entry_at(from).await?)
        } else {
            let (uri, child) = self.resolve_final(&source).await?;
            (uri, child.into_entry())
        };
        if source_entry.kind != EntryKind::File {
            return Err(VfsError::Io(format!("{from}: not a regular SAF document")));
        }

        let parent = self.resolve(&target, target.names.len() - 1).await?;
        let children = self.list_children(&parent).await?;
        self.authorised_children(&children)?;
        let wanted = target.names.last().cloned().unwrap_or_default();
        // WS8 HIGH-5: an ambiguous destination name must never be acted on
        // (in particular, Overwrite must not delete a guessed first row).
        let mut named = children.iter().filter(|child| child.name == wanted);
        let existing = named.next().cloned();
        if named.next().is_some() {
            return Err(VfsError::Io(format!(
                "{to}: ambiguous SAF display name; refusing to guess"
            )));
        }

        // Decide the landing name and, for overwrite-style policies, the
        // incumbent document to swap out afterwards. The incumbent is
        // deleted only AFTER the replacement copy exists and is verified
        // (WS2 M-11): the previous delete-first order left the user with
        // neither file when the copy then failed.
        let (name, incumbent): (String, Option<SafChild>) = match existing {
            None => (wanted.clone(), None),
            Some(existing) => match policy {
                ConflictPolicy::Skip => return Ok(0),
                ConflictPolicy::Compare => {
                    if existing.size == source_entry.size
                        && existing.modified == source_entry.modified
                    {
                        return Ok(0);
                    }
                    self.authorised(&existing.uri)?;
                    (wanted.clone(), Some(existing))
                }
                ConflictPolicy::Overwrite => {
                    self.authorised(&existing.uri)?;
                    (wanted.clone(), Some(existing))
                }
                ConflictPolicy::Rename => {
                    let taken: BTreeSet<String> =
                        children.iter().map(|child| child.name.clone()).collect();
                    (free_numbered_name(&wanted, &taken)?, None)
                }
            },
        };

        let created = self
            .call("copy", {
                let source_owned = source_uri.clone();
                let parent_owned = parent.clone();
                let name_owned = name.clone();
                move |jni| jni.copy(&source_owned, &parent_owned, &name_owned)
            })
            .await?;
        self.authorised(&created)?;
        let mut final_uri = created.clone();

        if let Some(incumbent) = incumbent {
            // Swap: remove the old document, then rename the replacement
            // onto the wanted name if the provider auto-renamed it while
            // the incumbent still occupied that name. Until the rename
            // lands the replacement is simply an extra sibling —
            // recoverable, unlike a deleted-first destination.
            let landed_name = self
                .child_by_uri(&parent, &created)
                .await?
                .map(|child| child.name)
                .unwrap_or_else(|| name.clone());
            let victim = incumbent.uri.clone();
            self.call("delete", move |jni| jni.delete(&victim)).await?;
            if landed_name != wanted {
                let created_for_rename = created.clone();
                let wanted_for_rename = wanted.clone();
                final_uri = self
                    .call("rename", move |jni| {
                        jni.rename(&created_for_rename, &wanted_for_rename)
                    })
                    .await?;
                self.authorised(&final_uri)?;
            }
        }

        // WS2 M-11: never report the source's indexed size blindly. Verify
        // the landed document's provider-reported size, clean it up on
        // mismatch, and return the verified count.
        let landed = self.child_by_uri(&parent, &final_uri).await?;
        match landed {
            Some(child) if child.size == source_entry.size => Ok(child.size),
            Some(child) => {
                let bad = child.uri.clone();
                let _ = self.call("delete", move |jni| jni.delete(&bad)).await;
                Err(VfsError::Io(format!(
                    "{to}: copied size {} does not match source size {}",
                    child.size, source_entry.size
                )))
            }
            None => Err(VfsError::Io(format!(
                "{to}: provider did not land the copied document"
            ))),
        }
    }

    #[allow(unsafe_code)] // Sole caller-side `unsafe` block: wraps the detached fd inside the blocking closure (see body).
    async fn open_read(
        &self,
        path: &VfsPath,
    ) -> Result<Box<dyn AsyncRead + Unpin + Send>, VfsError> {
        let uri = self.resolve_openable(path).await?;
        // The fd is wrapped in `OwnedFd` INSIDE the blocking closure, not
        // after the await (WS2 M-14): if this future is cancelled while the
        // blocking task is detached, the task still runs to completion and
        // its `OwnedFd` is dropped (closing the descriptor) instead of the
        // raw `jint` being silently lost and leaked.
        let owned = self
            .call("open", move |jni| {
                let fd = jni.open(&uri, SafMode::Read)?;
                // SAFETY: `SafJni::open` returns a descriptor detached by
                // Java (`ParcelFileDescriptor.detachFd()`) whose ownership
                // transfers exclusively to this caller; Java never closes
                // or reuses it. See `owned_fd_from_jint`.
                unsafe { owned_fd_from_jint(fd) }
            })
            .await?;
        let file = std::fs::File::from(owned);
        Ok(Box::new(tokio::fs::File::from_std(file)))
    }

    #[allow(unsafe_code)] // Sole caller-side `unsafe` block: wraps the detached fd inside the blocking closure (see body).
    async fn open_write(
        &self,
        path: &VfsPath,
    ) -> Result<Box<dyn AsyncWrite + Unpin + Send>, VfsError> {
        self.require_write(path)?;
        let uri = self.resolve_openable(path).await?;
        // See `open_read` for why the fd is wrapped inside the closure.
        let owned = self
            .call("open", move |jni| {
                let fd = jni.open(&uri, SafMode::Write)?;
                // SAFETY: same detach-and-transfer contract as `open_read`.
                unsafe { owned_fd_from_jint(fd) }
            })
            .await?;
        let file = std::fs::File::from(owned);
        Ok(Box::new(tokio::fs::File::from_std(file)))
    }

    fn trash_caps(&self) -> TrashCaps {
        // The staging bin is app-private: it needs no root grant, so the
        // caps key on adapter staging availability alone. Operations
        // that touch a root stay gated by `require_write` and the
        // Java-side live permission probes regardless.
        if self.jni.staging_available() {
            TrashCaps::full()
        } else {
            TrashCaps::unsupported()
        }
    }

    async fn list_trash(&self) -> Result<Vec<TrashEntry>, VfsError> {
        let payload = self
            .call("list_staging", move |jni| jni.list_staging())
            .await?;
        let staged = parse_staging_json(&payload)?;
        Ok(staged
            .into_iter()
            .map(|entry| TrashEntry {
                id: TrashId::new(format!("staging:{}", entry.stage_id)),
                name: entry.name,
                // The sidecar's origin is an opaque content URI, not a
                // display-name trail this backend could honestly
                // reconstruct as a VfsPath without listing the parent
                // chain — restore routes by id alone (see TrashEntry).
                original_path: None,
                // Unnormalisable (pre-epoch) times never reach a face.
                deleted_at: entry.deleted_at.filter(|value| *value >= 0),
                size: entry.size,
                backend_scheme: SAF_SCHEME,
            })
            .collect())
    }

    async fn restore_trash(&self, id: &TrashId) -> Result<(), VfsError> {
        let stage_id = staging_stage_id(id)?.to_owned();
        self.call("restore_staging", move |jni| jni.restore_staging(&stage_id))
            .await
    }

    async fn discard_trash(&self, ids: &[TrashId]) -> Result<(), VfsError> {
        // Validate every id before discarding anything: a foreign id
        // fails the batch up front instead of half-purging it.
        let mut stage_ids = Vec::with_capacity(ids.len());
        for id in ids {
            stage_ids.push(staging_stage_id(id)?.to_owned());
        }
        let mut first_error: Option<VfsError> = None;
        for stage_id in stage_ids {
            if let Err(error) = self
                .call("discard_staging", move |jni| jni.discard_staging(&stage_id))
                .await
                && first_error.is_none()
            {
                first_error = Some(error);
            }
        }
        match first_error {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }

    async fn empty_trash(&self) -> Result<(), VfsError> {
        self.call("empty_staging", move |jni| jni.empty_staging())
            .await
    }
}

/// Extracts the stage id from a `staging:<stageId>` trash id.
///
/// Any other shape (foreign backend id, empty stage id) is `NotFound`:
/// the id simply does not name an entry in this bin.
fn staging_stage_id(id: &TrashId) -> Result<&str, VfsError> {
    match id.as_str().strip_prefix("staging:") {
        Some(stage_id) if !stage_id.is_empty() => Ok(stage_id),
        _ => Err(VfsError::NotFound(format!("{id}: not a SAF staging entry"))),
    }
}

impl SafBackend {
    /// Lists children of a resolved URI (small helper used by the backend).
    async fn list_children(&self, uri: &str) -> Result<Vec<SafChild>, VfsError> {
        let owned = uri.to_owned();
        self.call("list", move |jni| jni.list(&owned)).await
    }

    /// Finds a child of `parent` by its stable document URI (identity),
    /// authorising every row in the listing first. Used after provider
    /// `create`/`copy`/`rename` calls, where the returned URI — not the
    /// display name, which the provider may have auto-adjusted — is the
    /// ground truth for what landed.
    async fn child_by_uri(&self, parent: &str, uri: &str) -> Result<Option<SafChild>, VfsError> {
        let children = self.list_children(parent).await?;
        self.authorised_children(&children)?;
        Ok(children.into_iter().find(|child| child.uri == uri))
    }
}

impl SafChild {
    /// Maps cursor columns onto the shared entry model.
    fn into_entry(self) -> Entry {
        let extension = std::path::Path::new(&self.name)
            .extension()
            .and_then(|extension| extension.to_str())
            .map(str::to_owned);
        Entry {
            hidden: self.name.starts_with('.'),
            read_only: !self.writable,
            size: self.size,
            name: self.name,
            kind: match self.kind {
                SafKind::File => EntryKind::File,
                SafKind::Dir => EntryKind::Dir,
                SafKind::Virtual => EntryKind::Other,
            },
            modified: self.modified,
            extension,
        }
    }
}

/// A parsed SAF path: an opaque URI plus a display-name trail.
#[derive(Debug, Clone, PartialEq, Eq)]
struct SafLocation {
    uri: String,
    names: Vec<String>,
}

/// Splits a `content://` URI into `(authority, document id)`.
///
/// Both `buildChildDocumentsUriUsingTree` (a `/tree/<docId>/children` URI) and
/// document URIs (`/document/<docId>`) are reduced to their document id so a
/// subtree can be compared independently of the URI kind.
fn uri_parts(uri: &str) -> Option<(&str, &str)> {
    let rest = uri.strip_prefix("content://")?;
    let (authority, path) = rest.split_once('/')?;
    let document = match path.split_once('/') {
        Some((kind, id)) if kind == "tree" || kind == "document" => id,
        _ => path,
    };
    Some((authority, document))
}

/// Checks whether `uri` is a registered root or one of its descendants.
///
/// Requires the same authority and a document id equal to, or nested under,
/// the root's document id. Both `/` and percent-encoded `%2F` separators are
/// accepted because provider implementations use either form.
fn within_root(uri: &str, root: &str) -> bool {
    if uri == root {
        return true;
    }
    let (Some((uri_authority, uri_doc)), Some((root_authority, root_doc))) =
        (uri_parts(uri), uri_parts(root))
    else {
        return false;
    };
    uri_authority == root_authority
        && (uri_doc == root_doc
            || uri_doc.strip_prefix(root_doc).is_some_and(|rest| {
                rest.starts_with('/') || rest.starts_with("%2F") || rest.starts_with("%2f")
            }))
}

/// The two app-specific areas a tree grant can cover (`Android/data`,
/// `Android/obb`). The segment is the literal directory name in both the
/// volume path and (decoded) document id.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AndroidAppArea {
    Data,
    Obb,
}

impl AndroidAppArea {
    fn from_segment(segment: &str) -> Option<Self> {
        match segment {
            "data" => Some(Self::Data),
            "obb" => Some(Self::Obb),
            _ => None,
        }
    }
}

/// A registered root decoded as an app-area tree: the provider volume
/// segment plus the document-id segments beyond `Android/<area>` (empty
/// for a whole-area root, one package for a per-package root, deeper for
/// a root picked inside a package).
#[derive(Debug, Clone, PartialEq, Eq)]
struct AndroidAppRoot {
    volume: String,
    area: AndroidAppArea,
    rest: Vec<String>,
}

/// A local volume path decoded the same way: the volume segment for its
/// mount, the area, the package segment when present, and any deeper
/// sub-path segments (already clean components).
#[derive(Debug, Clone, PartialEq, Eq)]
struct AndroidLocalPath {
    volume: String,
    area: AndroidAppArea,
    package: Option<String>,
    subpath: Vec<String>,
}

/// Decodes only the separator escapes in a document id (`%3A` → `:`,
/// `%2F` → `/`, either case). Everything else stays byte-for-byte: a
/// document id is an opaque token, and package/volume segments never
/// need general percent-decoding — inventing decoded names here could
/// address a different document than the provider granted.
fn decode_document_separators(document_id: &str) -> String {
    document_id
        .replace("%3A", ":")
        .replace("%3a", ":")
        .replace("%2F", "/")
        .replace("%2f", "/")
}

/// Parses a root URI as an app-area tree root, when its document id has
/// the shape `<volume>:Android/<area>[/…]`. Raw separators and
/// percent-encoded separators are both recognised (providers differ);
/// the volume is the segment before the first `:`. Anything else —
/// including every non-app-area root — is `None`, so ordinary roots
/// never gain translation behaviour.
fn android_app_root(uri: &str) -> Option<AndroidAppRoot> {
    let (_, document_id) = uri_parts(uri)?;
    let decoded = decode_document_separators(document_id);
    let (volume, relative) = decoded.split_once(':')?;
    if volume.is_empty() || relative.is_empty() || !valid_android_app_component(volume) {
        return None;
    }
    let mut segments = relative.split('/');
    if segments.next()? != "Android" {
        return None;
    }
    let area = AndroidAppArea::from_segment(segments.next()?)?;
    let rest: Vec<String> = segments.map(str::to_owned).collect();
    if rest
        .iter()
        .any(|segment| !valid_android_app_component(segment))
    {
        return None;
    }
    Some(AndroidAppRoot {
        volume: volume.to_owned(),
        area,
        rest,
    })
}

/// Whether `segment` can be a package name or a sub-path component in a
/// translated app-storage path: one clean, non-empty component with no
/// separator, SAF trail marker, backslash or control character.
fn valid_android_app_component(segment: &str) -> bool {
    !segment.is_empty()
        && segment != "."
        && segment != ".."
        && !segment
            .chars()
            .any(|c| c == '/' || c == '\\' || c == '!' || c.is_control())
}

/// Splits a raw path into its non-empty `/` segments, refusing `!`,
/// backslash, control and `.`/`..` segments outright. Trailing or
/// duplicate separators are tolerated (they normalise away). This
/// validates *input* strings; `VfsPath` values reaching the backend
/// were already canonicalised by `VfsPath::parse`.
fn clean_path_segments(raw: &str) -> Option<Vec<&str>> {
    if raw.is_empty()
        || raw.contains('!')
        || raw.contains('\\')
        || raw.chars().any(|c| c.is_control())
    {
        return None;
    }
    let segments: Vec<&str> = raw
        .split('/')
        .filter(|segment| !segment.is_empty())
        .collect();
    if segments
        .iter()
        .any(|segment| *segment == "." || *segment == "..")
    {
        return None;
    }
    Some(segments)
}

/// Maps a volume mount's segments to the ExternalStorageProvider
/// volume segment used in document ids: the primary volume
/// (`storage/emulated/0`) is `primary`, a direct `/storage/<segment>`
/// mount keeps its segment (the SD/USB volume UUID spelling), and a
/// single segment is taken as an already-derived volume id. Every other
/// mount shape is unknown to this mapping and fails closed (`None`) —
/// the Java picker's longest-prefix volume match remains the authority
/// when a grant is first taken.
fn volume_id_for_mount(mount: &[&str]) -> Option<String> {
    match mount {
        ["storage", "emulated", "0"] => Some("primary".to_owned()),
        ["storage", segment] => Some((*segment).to_owned()),
        [segment] => Some((*segment).to_owned()),
        _ => None,
    }
}

/// The provider volume segment for a primary *mount path* argument
/// (see [`SafBackend::saf_path_for_android_data`]).
fn volume_id_for_mount_path(primary_path: &str) -> Option<String> {
    let segments = clean_path_segments(primary_path)?;
    volume_id_for_mount(&segments)
}

/// Parses `<mount>/Android/<area>[/<pkg>[/…]]` into its volume segment,
/// area, package and remaining sub-path. The mount is everything before
/// the first `Android/<area>` pair; app-area names deeper in a sub-path
/// are ordinary components after that first pair.
fn parse_android_local_path(raw: &str) -> Option<AndroidLocalPath> {
    let segments = clean_path_segments(raw)?;
    let android_at = (0..segments.len().saturating_sub(1)).find(|&index| {
        segments[index] == "Android" && AndroidAppArea::from_segment(segments[index + 1]).is_some()
    })?;
    let area = AndroidAppArea::from_segment(segments[android_at + 1])?;
    let volume = volume_id_for_mount(&segments[..android_at])?;
    let rest = &segments[android_at + 2..];
    let package = rest.first().map(|segment| (*segment).to_owned());
    if let Some(package) = package.as_deref()
        && !valid_android_app_component(package)
    {
        return None;
    }
    let subpath: Vec<String> = rest
        .iter()
        .skip(usize::from(package.is_some()))
        .map(|segment| (*segment).to_owned())
        .collect();
    if subpath
        .iter()
        .any(|segment| !valid_android_app_component(segment))
    {
        return None;
    }
    Some(AndroidLocalPath {
        volume,
        area,
        package,
        subpath,
    })
}

/// Whether a path at least *looks* like an app-area volume path
/// (an `Android/data|obb` segment pair), regardless of whether its
/// mount shape maps to a volume segment. Used only to choose the
/// denied-state error for an untranslated local path.
fn looks_like_android_app_path(raw: &str) -> bool {
    let Some(segments) = clean_path_segments(raw) else {
        return false;
    };
    segments
        .windows(2)
        .any(|pair| pair[0] == "Android" && AndroidAppArea::from_segment(pair[1]).is_some())
}

/// Renders a translated location back as a `sovera://saf/…` path string:
/// the root URI plus the `!`-joined name trail. A name the trail cannot
/// carry (for example one containing `!`, impossible for a validated
/// component) makes the whole translation `None` rather than a wrong
/// address.
fn saf_location_to_path_string(location: &SafLocation) -> Option<String> {
    let mut path = VfsPath::try_saf(&location.uri).ok()?;
    if !location.names.is_empty() {
        path = path.join(&location.names.join("/")).ok()?;
    }
    Some(path.as_str().to_owned())
}

/// Pure translation for a caller that already holds a tree URI (for
/// example the Activity Result delivery): the `sovera://saf/…` path
/// opening `package` under that `Android/data` *or* `Android/obb` tree
/// URI, or `None` when the URI is not an app-area tree, does not cover
/// this package, or the package name is invalid. A whole-area tree
/// contributes a `!<package>` trail; a per-package (or deeper) tree for
/// this package returns itself. This performs no registration check —
/// it only re-addresses a URI the caller obtained from the picker;
/// every backend operation still authorises against the registered
/// roots. Callers holding only a backend should prefer
/// [`SafBackend::saf_path_for_android_data`], which consults the
/// registered roots itself.
pub fn saf_path_for_android_tree_uri(tree_uri: &str, package: &str) -> Option<String> {
    if !valid_android_app_component(package) || !valid_saf_uri(tree_uri) {
        return None;
    }
    let parsed = android_app_root(tree_uri)?;
    let location = SafLocation {
        uri: tree_uri.trim_end_matches('/').to_owned(),
        names: match parsed.rest.first() {
            None => vec![package.to_owned()],
            Some(first) if first.as_str() == package => Vec::new(),
            Some(_) => return None,
        },
    };
    saf_location_to_path_string(&location)
}

/// Selects the unique child row named `name` from a listing (WS8 HIGH-5).
///
/// Zero matches is [`VfsError::NotFound`]; two or more rows sharing a
/// display name is an [`VfsError::Io`] refusal — display names are not
/// unique keys, and guessing the first row would open, truncate, rename or
/// delete whichever document happened to sort first. Callers compare by
/// the returned row's stable URI from then on.
fn unique_named_child(
    children: Vec<SafChild>,
    name: &str,
    parent_uri: &str,
) -> Result<SafChild, VfsError> {
    let mut matches = children.into_iter().filter(|child| child.name == name);
    match (matches.next(), matches.next()) {
        (Some(only), None) => Ok(only),
        (Some(_), Some(_)) => Err(VfsError::Io(format!(
            "{parent_uri}/{name}: ambiguous SAF display name; refusing to guess"
        ))),
        (None, _) => Err(VfsError::NotFound(format!("{parent_uri}/{name}"))),
    }
}

/// Splits a SAF path into its opaque URI and `!`-separated descendant names.
fn location_of(path: &VfsPath) -> Result<SafLocation, VfsError> {
    if path.scheme() != SAF_SCHEME {
        return Err(VfsError::Unsupported(format!(
            "{path}: SafBackend only handles sovera://saf URIs"
        )));
    }
    let payload = path
        .as_str()
        .strip_prefix(SAF_URI_PREFIX)
        .ok_or_else(|| VfsError::InvalidPath(format!("{path}: malformed SAF URI prefix")))?;
    let mut segments = payload.split('!');
    let uri = segments.next().unwrap_or("").to_owned();
    if !valid_saf_uri(&uri) {
        return Err(VfsError::InvalidPath(format!(
            "{path}: not a valid content:// URI with a non-empty authority"
        )));
    }
    let names: Vec<String> = segments.map(str::to_owned).collect();
    if names.iter().any(|name| name.is_empty()) {
        return Err(VfsError::InvalidPath(format!(
            "{path}: empty SAF name component"
        )));
    }
    // WS2 L-6: parsed paths must not smuggle traversal components past the
    // checks `VfsPath::join` already applies. `.`/`..` can never be real
    // SAF display names in a listing, so reaching one means a crafted path.
    if names.iter().any(|name| name == "." || name == "..") {
        return Err(VfsError::InvalidPath(format!(
            "{path}: '.' and '..' are not valid SAF name components"
        )));
    }
    Ok(SafLocation { uri, names })
}

/// Parses the `SafBridge.listStaging()` JSON array
/// `[{"stageId":String,"name":String,"originUri":String,
///   "deletedAt":number|null,"size":number|null}, ...]`.
///
/// All-or-nothing (the library payload parser's discipline): `"[]"` or
/// empty is an empty bin; any malformation — a missing required key, a
/// bad escape, trailing garbage — is [`VfsError::Io`]. Unknown keys are
/// skipped with a depth cap. A negative `size` reads as unknown
/// (`None`); `deletedAt` passes through raw (the `list_trash` mapping
/// filters pre-epoch values to `None`).
fn parse_staging_json(payload: &str) -> Result<Vec<SafStagedEntry>, VfsError> {
    fn malformed() -> VfsError {
        VfsError::Io("malformed SAF staging payload".to_owned())
    }
    let trimmed = payload.trim();
    if trimmed.is_empty() || trimmed == "[]" {
        return Ok(Vec::new());
    }
    let mut parser = StagingParser::new(trimmed);
    parser.skip_whitespace();
    parser.expect(b'[').ok_or_else(malformed)?;
    parser.skip_whitespace();
    let mut entries = Vec::new();
    if parser.expect(b']').is_none() {
        loop {
            entries.push(parser.parse_entry().ok_or_else(malformed)?);
            parser.skip_whitespace();
            if parser.expect(b',').is_some() {
                continue;
            }
            parser.expect(b']').ok_or_else(malformed)?;
            break;
        }
    }
    parser.skip_whitespace();
    if !parser.at_end() {
        return Err(malformed());
    }
    Ok(entries)
}

/// Minimal strict JSON cursor for the fixed staging payload shape,
/// mirroring the MediaStore payload parser in `gui/android`.
struct StagingParser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> StagingParser<'a> {
    fn new(input: &'a str) -> Self {
        Self {
            bytes: input.as_bytes(),
            pos: 0,
        }
    }

    fn at_end(&self) -> bool {
        self.pos >= self.bytes.len()
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn skip_whitespace(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\n' | b'\r' | b'\t')) {
            self.pos += 1;
        }
    }

    fn expect(&mut self, byte: u8) -> Option<()> {
        if self.peek() == Some(byte) {
            self.pos += 1;
            Some(())
        } else {
            None
        }
    }

    fn consume_literal(&mut self, literal: &[u8]) -> Option<()> {
        let rest = self.bytes.get(self.pos..)?;
        if rest.starts_with(literal) {
            self.pos += literal.len();
            Some(())
        } else {
            None
        }
    }

    fn parse_entry(&mut self) -> Option<SafStagedEntry> {
        self.skip_whitespace();
        self.expect(b'{')?;
        let (mut stage_id, mut name, mut origin_uri) = (None, None, None);
        let mut deleted_at: Option<i64> = None;
        let mut size: Option<u64> = None;
        self.skip_whitespace();
        if self.expect(b'}').is_none() {
            loop {
                self.skip_whitespace();
                let key = self.parse_string()?;
                self.skip_whitespace();
                self.expect(b':')?;
                self.skip_whitespace();
                match key.as_str() {
                    "stageId" => stage_id = Some(self.parse_string()?),
                    "name" => name = Some(self.parse_string()?),
                    "originUri" => origin_uri = Some(self.parse_string()?),
                    "deletedAt" => {
                        deleted_at = self.parse_number_or_null()?;
                    }
                    "size" => {
                        size = self
                            .parse_number_or_null()?
                            .filter(|value| *value >= 0)
                            .map(|value| value as u64);
                    }
                    _ => self.skip_value(0)?,
                }
                self.skip_whitespace();
                if self.expect(b',').is_some() {
                    continue;
                }
                self.expect(b'}')?;
                break;
            }
        }
        Some(SafStagedEntry {
            stage_id: stage_id?,
            name: name?,
            origin_uri: origin_uri?,
            deleted_at,
            size,
        })
    }

    /// Parses a JSON integer or `null`. Outer `None` = malformed; inner
    /// `None` = explicit JSON `null`.
    fn parse_number_or_null(&mut self) -> Option<Option<i64>> {
        self.skip_whitespace();
        if self.peek() == Some(b'n') {
            self.consume_literal(b"null")?;
            return Some(None);
        }
        let start = self.pos;
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        let digits_start = self.pos;
        while matches!(self.peek(), Some(b'0'..=b'9')) {
            self.pos += 1;
        }
        if self.pos == digits_start {
            return None;
        }
        std::str::from_utf8(self.bytes.get(start..self.pos)?)
            .ok()?
            .parse::<i64>()
            .ok()
            .map(Some)
    }

    fn parse_string(&mut self) -> Option<String> {
        self.expect(b'"')?;
        let mut decoded: Vec<u8> = Vec::new();
        loop {
            let byte = self.peek()?;
            self.pos += 1;
            match byte {
                b'"' => return String::from_utf8(decoded).ok(),
                b'\\' => {
                    let escape = self.peek()?;
                    self.pos += 1;
                    match escape {
                        b'"' => decoded.push(b'"'),
                        b'\\' => decoded.push(b'\\'),
                        b'/' => decoded.push(b'/'),
                        b'b' => decoded.push(0x08),
                        b'f' => decoded.push(0x0C),
                        b'n' => decoded.push(b'\n'),
                        b'r' => decoded.push(b'\r'),
                        b't' => decoded.push(b'\t'),
                        b'u' => {
                            let character = self.parse_unicode_escape()?;
                            let mut buffer = [0u8; 4];
                            decoded
                                .extend_from_slice(character.encode_utf8(&mut buffer).as_bytes());
                        }
                        _ => return None,
                    }
                }
                0x00..=0x1F => return None,
                _ => decoded.push(byte),
            }
        }
    }

    fn parse_unicode_escape(&mut self) -> Option<char> {
        let first = self.parse_hex4()?;
        if (0xD800..=0xDBFF).contains(&first) {
            self.expect(b'\\')?;
            self.expect(b'u')?;
            let second = self.parse_hex4()?;
            if !(0xDC00..=0xDFFF).contains(&second) {
                return None;
            }
            let code_point = 0x1_0000 + ((first - 0xD800) << 10) + (second - 0xDC00);
            char::from_u32(code_point)
        } else if (0xDC00..=0xDFFF).contains(&first) {
            None
        } else {
            char::from_u32(first)
        }
    }

    fn parse_hex4(&mut self) -> Option<u32> {
        let mut value = 0u32;
        for _ in 0..4 {
            let byte = self.peek()?;
            self.pos += 1;
            value = value * 16 + (byte as char).to_digit(16)?;
        }
        Some(value)
    }

    /// Skips any JSON value (for unknown keys), depth-capped.
    fn skip_value(&mut self, depth: usize) -> Option<()> {
        const MAX_SKIP_DEPTH: usize = 16;
        if depth > MAX_SKIP_DEPTH {
            return None;
        }
        self.skip_whitespace();
        match self.peek()? {
            b'"' => {
                self.parse_string()?;
                Some(())
            }
            b'{' => {
                self.pos += 1;
                self.skip_whitespace();
                if self.expect(b'}').is_some() {
                    return Some(());
                }
                loop {
                    self.skip_whitespace();
                    self.parse_string()?;
                    self.skip_whitespace();
                    self.expect(b':')?;
                    self.skip_value(depth + 1)?;
                    self.skip_whitespace();
                    if self.expect(b',').is_some() {
                        continue;
                    }
                    self.expect(b'}')?;
                    return Some(());
                }
            }
            b'[' => {
                self.pos += 1;
                self.skip_whitespace();
                if self.expect(b']').is_some() {
                    return Some(());
                }
                loop {
                    self.skip_value(depth + 1)?;
                    self.skip_whitespace();
                    if self.expect(b',').is_some() {
                        continue;
                    }
                    self.expect(b']')?;
                    return Some(());
                }
            }
            b't' => self.consume_literal(b"true"),
            b'f' => self.consume_literal(b"false"),
            b'n' => self.consume_literal(b"null"),
            _ => self.skip_number(),
        }
    }

    fn skip_number(&mut self) -> Option<()> {
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        let mut saw_digit = false;
        while matches!(self.peek(), Some(b'0'..=b'9')) {
            saw_digit = true;
            self.pos += 1;
        }
        if self.peek() == Some(b'.') {
            self.pos += 1;
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            self.pos += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
        }
        saw_digit.then_some(())
    }
}

/// Finds the first free `name (n).ext` sibling not present in `taken`.
fn free_numbered_name(name: &str, taken: &BTreeSet<String>) -> Result<String, VfsError> {
    let path = std::path::Path::new(name);
    let stem = path
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or(name);
    let extension = path
        .extension()
        .and_then(|extension| extension.to_str())
        .filter(|extension| !extension.is_empty());
    for number in 2..=MAX_RENAME_CANDIDATES {
        let candidate = match extension {
            Some(extension) => format!("{stem} ({number}).{extension}"),
            None => format!("{stem} ({number})"),
        };
        if !taken.contains(&candidate) {
            return Ok(candidate);
        }
    }
    Err(VfsError::Io(format!(
        "{name}: no free numbered SAF copy target"
    )))
}

#[cfg(test)]
mod tests {
    use super::{
        FD_CLOEXEC, SAF_URI_PREFIX, SafBackend, SafCaps, SafChild, SafJni, SafKind, SafMeta,
        SafMode, fd_flags, owned_fd_from_jint, saf_path_for_android_tree_uri,
    };
    use crate::entry::{EntryKind, WatchLevel};
    use crate::{ConflictPolicy, RemoveMode, TrashCaps, TrashId, VfsBackend, VfsError, VfsPath};
    use std::collections::{BTreeMap, BTreeSet};
    use std::os::fd::{AsRawFd, IntoRawFd};
    use std::sync::Arc;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    const ROOT: &str = "content://fake/tree/root";

    /// Realistic ExternalStorageProvider tree URIs for the app-area
    /// translation tests: whole-area and per-package `Android/data`
    /// trees, and a whole-area `Android/obb` tree, all on `primary`.
    const ANDROID_DATA_TREE: &str =
        "content://com.android.externalstorage.documents/tree/primary%3AAndroid%2Fdata";
    const ANDROID_DATA_PKG_TREE: &str = "content://com.android.externalstorage.documents/tree/primary%3AAndroid%2Fdata%2Fcom.example.alpha";
    const ANDROID_OBB_TREE: &str =
        "content://com.android.externalstorage.documents/tree/primary%3AAndroid%2Fobb";
    const PRIMARY_MOUNT: &str = "/storage/emulated/0";
    const APP_PACKAGE: &str = "com.example.alpha";

    #[derive(Clone)]
    struct Node {
        name: String,
        kind: SafKind,
        size: u64,
        modified: Option<i64>,
        writable: bool,
        deletable: bool,
        content: Vec<u8>,
    }

    #[derive(Default)]
    struct State {
        nodes: BTreeMap<String, Node>,
        children: BTreeMap<String, Vec<String>>,
        next: u64,
        staged: BTreeMap<String, Staged>,
        next_stage: u64,
    }

    #[derive(Clone)]
    struct Staged {
        name: String,
        origin_uri: String,
        deleted_at: Option<i64>,
        content: Vec<u8>,
    }

    #[derive(Default)]
    struct Faults {
        revoked: bool,
        denied: BTreeSet<String>,
        unsupported: BTreeSet<String>,
    }

    /// In-memory `SafJni` fake: no Android headers, no device, no JNI.
    struct MemoryJni {
        state: Mutex<State>,
        faults: Mutex<Faults>,
        temp: tempfile::TempDir,
        open_calls: AtomicUsize,
        released: Mutex<Vec<String>>,
        staging_enabled: AtomicBool,
    }

    fn io_error(error: std::io::Error) -> VfsError {
        VfsError::Io(error.to_string())
    }

    fn json_escape(value: &str) -> String {
        let mut out = String::new();
        for c in value.chars() {
            match c {
                '"' => out.push_str("\\\""),
                '\\' => out.push_str("\\\\"),
                '\n' => out.push_str("\\n"),
                '\r' => out.push_str("\\r"),
                '\t' => out.push_str("\\t"),
                c if (c as u32) < 0x20 => {
                    out.push_str(&format!("\\u{:04x}", c as u32));
                }
                c => out.push(c),
            }
        }
        out
    }

    /// Fake parent derivation: fake child URIs are `<parent>/doc/<n>`.
    fn fake_parent_uri(uri: &str) -> Option<String> {
        uri.rsplit_once("/doc/")
            .map(|(parent, _)| parent.to_owned())
    }

    fn safe_file_name(uri: &str) -> String {
        uri.chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.' {
                    c
                } else {
                    '_'
                }
            })
            .collect()
    }

    impl MemoryJni {
        fn new() -> Self {
            let jni = Self {
                state: Mutex::new(State::default()),
                faults: Mutex::new(Faults::default()),
                temp: tempfile::tempdir().expect("temp directory"),
                open_calls: AtomicUsize::new(0),
                released: Mutex::new(Vec::new()),
                staging_enabled: AtomicBool::new(true),
            };
            // The tree root is a document in its own right, not a child row
            // of itself. Register it at ROOT with an empty child list: listing
            // ROOT must return only its three real children, and
            // create(parent = ROOT) must find the parent node.
            {
                let mut state = jni.state.lock().expect("state lock");
                state.nodes.insert(
                    ROOT.to_owned(),
                    Node {
                        name: "root".to_owned(),
                        kind: SafKind::Dir,
                        size: 0,
                        modified: Some(1_700_000_000),
                        writable: true,
                        deletable: false,
                        content: Vec::new(),
                    },
                );
                state.children.insert(ROOT.to_owned(), Vec::new());
            }
            jni.insert(ROOT, "alpha.txt", SafKind::File, b"alpha", true, true);
            let beta = jni.insert(ROOT, "beta", SafKind::Dir, b"", true, true);
            jni.insert(&beta, "gamma.md", SafKind::File, b"# gamma", true, true);
            jni.insert(ROOT, "virtual", SafKind::Virtual, b"", false, false);
            jni
        }

        fn insert(
            &self,
            parent: &str,
            name: &str,
            kind: SafKind,
            content: &[u8],
            writable: bool,
            deletable: bool,
        ) -> String {
            let mut state = self.state.lock().expect("state lock");
            state.next += 1;
            // Child URIs stay under their parent so the fake models real SAF
            // subtree scoping (authority + document-id prefix).
            let uri = format!("{parent}/doc/{}", state.next);
            state.nodes.insert(
                uri.clone(),
                Node {
                    name: name.to_owned(),
                    kind,
                    size: content.len() as u64,
                    modified: Some(1_700_000_000),
                    writable,
                    deletable,
                    content: content.to_vec(),
                },
            );
            // A freshly created document must itself be listable: recursive
            // create_dir lists the directory it just made before adding its
            // child. Register an empty cursor for the returned URI, using the
            // same allocated id, then attach it to the parent's cursor.
            state.children.entry(uri.clone()).or_default();
            state
                .children
                .entry(parent.to_owned())
                .or_default()
                .push(uri.clone());
            uri
        }

        fn check(&self, operation: &str, uri: Option<&str>) -> Result<(), VfsError> {
            let faults = self.faults.lock().expect("fault lock");
            if faults.revoked {
                return Err(VfsError::PermissionDenied(
                    "persistable URI permission lost".to_owned(),
                ));
            }
            if let Some(uri) = uri
                && faults.denied.contains(uri)
            {
                return Err(VfsError::PermissionDenied(format!(
                    "{uri}: SecurityException"
                )));
            }
            if faults.unsupported.contains(operation) {
                return Err(VfsError::Unsupported(format!(
                    "{operation}: SAF provider lacks support"
                )));
            }
            Ok(())
        }

        fn revoke(&self) {
            self.faults.lock().expect("fault lock").revoked = true;
        }

        fn deny(&self, uri: &str) {
            self.faults
                .lock()
                .expect("fault lock")
                .denied
                .insert(uri.to_owned());
        }

        fn unsupported(&self, operation: &str) {
            self.faults
                .lock()
                .expect("fault lock")
                .unsupported
                .insert(operation.to_owned());
        }

        fn clear_faults(&self) {
            *self.faults.lock().expect("fault lock") = Faults::default();
        }

        /// Simulates an adapter without the staging bin (the documented
        /// permanent-delete degradation path).
        fn disable_staging(&self) {
            self.staging_enabled.store(false, Ordering::SeqCst);
        }

        /// Registers an additional tree root document in the fake (the
        /// `MemoryJni` analogue of `SafBackend::register_root` on the
        /// provider side), so tests can seed realistic
        /// `Android/data`/`obb` trees next to the default `ROOT`. The
        /// fake's `insert` already builds nested child documents under
        /// any parent URI, so no other fake support is needed for
        /// nested per-package listings.
        fn add_tree_root(&self, uri: &str, name: &str) {
            let mut state = self.state.lock().expect("state lock");
            state.nodes.insert(
                uri.to_owned(),
                Node {
                    name: name.to_owned(),
                    kind: SafKind::Dir,
                    size: 0,
                    modified: Some(1_700_000_000),
                    writable: true,
                    deletable: false,
                    content: Vec::new(),
                },
            );
            state.children.entry(uri.to_owned()).or_default();
        }
    }

    impl SafJni for MemoryJni {
        fn open(&self, uri: &str, mode: SafMode) -> Result<i32, VfsError> {
            self.open_calls.fetch_add(1, Ordering::SeqCst);
            self.check("open", Some(uri))?;
            let content = {
                let state = self.state.lock().expect("state lock");
                let node = state
                    .nodes
                    .get(uri)
                    .ok_or_else(|| VfsError::NotFound(uri.to_owned()))?;
                if node.kind == SafKind::Virtual {
                    return Err(VfsError::Unsupported(format!(
                        "{uri}: virtual documents cannot be opened"
                    )));
                }
                if mode == SafMode::Write && !node.writable {
                    return Err(VfsError::PermissionDenied(format!(
                        "{uri}: FLAG_SUPPORTS_WRITE is absent"
                    )));
                }
                node.content.clone()
            };
            let path = self
                .temp
                .path()
                .join(format!("{}.bin", safe_file_name(uri)));
            let file = match mode {
                SafMode::Read => {
                    if !path.exists() {
                        std::fs::write(&path, content).map_err(io_error)?;
                    }
                    std::fs::OpenOptions::new().read(true).open(&path)
                }
                SafMode::Write => std::fs::OpenOptions::new()
                    .write(true)
                    .create(true)
                    .truncate(true)
                    .open(&path),
            }
            .map_err(io_error)?;
            Ok(file.into_raw_fd())
        }

        fn list(&self, uri: &str) -> Result<Vec<SafChild>, VfsError> {
            self.check("list", Some(uri))?;
            let state = self.state.lock().expect("state lock");
            let children = state
                .children
                .get(uri)
                .ok_or_else(|| VfsError::NotFound(uri.to_owned()))?;
            let mut result = Vec::with_capacity(children.len());
            for child_uri in children {
                let node = state
                    .nodes
                    .get(child_uri)
                    .ok_or_else(|| VfsError::Io(format!("{child_uri}: dangling SAF child")))?;
                result.push(SafChild {
                    name: node.name.clone(),
                    uri: child_uri.clone(),
                    kind: node.kind,
                    size: node.size,
                    modified: node.modified,
                    writable: node.writable,
                    deletable: node.deletable,
                });
            }
            Ok(result)
        }

        fn persist(&self, uri: &str) -> Result<(), VfsError> {
            self.check("persist", Some(uri))
        }

        fn release(&self, uri: &str) -> Result<(), VfsError> {
            self.check("release", Some(uri))?;
            self.released
                .lock()
                .expect("released lock")
                .push(uri.to_owned());
            Ok(())
        }

        fn delete(&self, uri: &str) -> Result<(), VfsError> {
            self.check("delete", Some(uri))?;
            let mut state = self.state.lock().expect("state lock");
            let deletable = state
                .nodes
                .get(uri)
                .ok_or_else(|| VfsError::NotFound(uri.to_owned()))?
                .deletable;
            if !deletable {
                return Err(VfsError::Unsupported(format!(
                    "{uri}: FLAG_SUPPORTS_DELETE is absent"
                )));
            }
            let mut victims = vec![uri.to_owned()];
            let mut index = 0;
            while index < victims.len() {
                if let Some(children) = state.children.get(&victims[index]) {
                    victims.extend(children.iter().cloned());
                }
                index += 1;
            }
            for victim in &victims {
                state.nodes.remove(victim);
                state.children.remove(victim);
            }
            for children in state.children.values_mut() {
                children.retain(|child| !victims.contains(child));
            }
            Ok(())
        }

        fn create(&self, parent: &str, name: &str, kind: SafKind) -> Result<String, VfsError> {
            self.check("create", Some(parent))?;
            let parent_state = self.state.lock().expect("state lock");
            let (is_dir, writable) = {
                let node = parent_state
                    .nodes
                    .get(parent)
                    .ok_or_else(|| VfsError::NotFound(parent.to_owned()))?;
                (node.kind == SafKind::Dir, node.writable)
            };
            if !is_dir || !writable {
                return Err(VfsError::PermissionDenied(format!(
                    "{parent}: directory is not writable"
                )));
            }
            drop(parent_state);
            let uri = self.insert(parent, name, kind, b"", true, true);
            Ok(uri)
        }

        fn rename(&self, uri: &str, name: &str) -> Result<String, VfsError> {
            self.check("rename", Some(uri))?;
            let mut state = self.state.lock().expect("state lock");
            let node = state
                .nodes
                .get_mut(uri)
                .ok_or_else(|| VfsError::NotFound(uri.to_owned()))?;
            if !node.writable {
                return Err(VfsError::PermissionDenied(format!(
                    "{uri}: FLAG_SUPPORTS_WRITE is absent"
                )));
            }
            node.name = name.to_owned();
            Ok(uri.to_owned())
        }

        fn copy(&self, source: &str, target_parent: &str, name: &str) -> Result<String, VfsError> {
            self.check("copy", Some(source))?;
            let state = self.state.lock().expect("state lock");
            let node = state
                .nodes
                .get(source)
                .ok_or_else(|| VfsError::NotFound(source.to_owned()))?;
            let content = node.content.clone();
            drop(state);
            let uri = self.insert(target_parent, name, SafKind::File, &content, true, true);
            Ok(uri)
        }

        fn staging_available(&self) -> bool {
            self.staging_enabled.load(Ordering::SeqCst)
        }

        fn stage_for_trash(&self, uri: &str) -> Result<String, VfsError> {
            if !self.staging_available() {
                return Err(VfsError::Unsupported(
                    "staging disabled in this fake".to_owned(),
                ));
            }
            self.check("stage_for_trash", Some(uri))?;
            let mut state = self.state.lock().expect("state lock");
            let node = state
                .nodes
                .get(uri)
                .ok_or_else(|| VfsError::NotFound(uri.to_owned()))?;
            if node.kind != SafKind::File {
                return Err(VfsError::Unsupported(format!(
                    "{uri}: only regular files can be staged"
                )));
            }
            let staged = Staged {
                name: node.name.clone(),
                origin_uri: uri.to_owned(),
                deleted_at: node.modified,
                content: node.content.clone(),
            };
            state.next_stage += 1;
            let stage_id = format!("stage-{}", state.next_stage);
            state.staged.insert(stage_id.clone(), staged);
            Ok(stage_id)
        }

        fn list_staging(&self) -> Result<String, VfsError> {
            if !self.staging_available() {
                return Err(VfsError::Unsupported(
                    "staging disabled in this fake".to_owned(),
                ));
            }
            let state = self.state.lock().expect("state lock");
            let parts: Vec<String> = state
                .staged
                .iter()
                .map(|(stage_id, entry)| {
                    let deleted_at = entry
                        .deleted_at
                        .map(|value| value.to_string())
                        .unwrap_or_else(|| "null".to_owned());
                    format!(
                        "{{\"stageId\":\"{}\",\"name\":\"{}\",\"originUri\":\"{}\",\"deletedAt\":{},\"size\":{}}}",
                        json_escape(stage_id),
                        json_escape(&entry.name),
                        json_escape(&entry.origin_uri),
                        deleted_at,
                        entry.content.len(),
                    )
                })
                .collect();
            Ok(format!("[{}]", parts.join(",")))
        }

        fn restore_staging(&self, stage_id: &str) -> Result<(), VfsError> {
            if !self.staging_available() {
                return Err(VfsError::Unsupported(
                    "staging disabled in this fake".to_owned(),
                ));
            }
            self.check("restore_staging", None)?;
            let staged = {
                let state = self.state.lock().expect("state lock");
                state
                    .staged
                    .get(stage_id)
                    .cloned()
                    .ok_or_else(|| VfsError::NotFound(stage_id.to_owned()))?
            };
            let parent = fake_parent_uri(&staged.origin_uri).ok_or_else(|| {
                VfsError::Io(format!("{stage_id}: cannot derive the origin parent"))
            })?;
            {
                let state = self.state.lock().expect("state lock");
                if let Some(children) = state.children.get(&parent) {
                    for child_uri in children {
                        if let Some(node) = state.nodes.get(child_uri)
                            && node.name == staged.name
                        {
                            return Err(VfsError::Io(format!(
                                "{stage_id}: name collision in the origin parent"
                            )));
                        }
                    }
                }
            }
            self.insert(
                &parent,
                &staged.name,
                SafKind::File,
                &staged.content,
                true,
                true,
            );
            self.state
                .lock()
                .expect("state lock")
                .staged
                .remove(stage_id);
            Ok(())
        }

        fn discard_staging(&self, stage_id: &str) -> Result<(), VfsError> {
            if !self.staging_available() {
                return Err(VfsError::Unsupported(
                    "staging disabled in this fake".to_owned(),
                ));
            }
            self.state
                .lock()
                .expect("state lock")
                .staged
                .remove(stage_id);
            Ok(())
        }

        fn empty_staging(&self) -> Result<(), VfsError> {
            if !self.staging_available() {
                return Err(VfsError::Unsupported(
                    "staging disabled in this fake".to_owned(),
                ));
            }
            self.state.lock().expect("state lock").staged.clear();
            Ok(())
        }
    }

    fn backend(jni: Arc<MemoryJni>) -> SafBackend {
        let backend = SafBackend::new(jni, SafCaps::all());
        backend.register_root(ROOT).expect("register test root");
        backend
    }

    fn saf(path: &str) -> VfsPath {
        VfsPath::saf(ROOT).join(path).expect("child path")
    }

    #[test]
    fn declares_saf_capabilities() {
        let backend = backend(Arc::new(MemoryJni::new()));
        assert_eq!(VfsBackend::scheme(&backend), "saf");
        assert_eq!(backend.caps(), SafCaps::all());
        let caps = backend.capabilities();
        assert_eq!(caps.watch, WatchLevel::None);
        assert!(caps.random_write);
        assert!(!caps.atomic_rename);
        assert!(!caps.symlink);
        assert!(!caps.hardlink);
        assert_eq!(SafMode::Read.as_str(), "r");
        assert_eq!(SafMode::Write.as_str(), "w");
        assert_eq!(SafKind::Virtual.as_str(), "virtual");
    }

    #[tokio::test]
    async fn read_dir_maps_files_dirs_and_virtual_entries() {
        let backend = backend(Arc::new(MemoryJni::new()));
        let entries = backend
            .read_dir(&VfsPath::saf(ROOT))
            .await
            .expect("read SAF tree");
        assert_eq!(entries.len(), 3);

        let alpha = entries
            .iter()
            .find(|e| e.name == "alpha.txt")
            .expect("alpha");
        assert_eq!(alpha.kind, EntryKind::File);
        assert_eq!(alpha.size, 5);
        assert_eq!(alpha.extension.as_deref(), Some("txt"));
        assert!(!alpha.read_only);

        let beta = entries.iter().find(|e| e.name == "beta").expect("beta");
        assert_eq!(beta.kind, EntryKind::Dir);
        assert!(beta.extension.is_none());

        let virtual_entry = entries
            .iter()
            .find(|e| e.name == "virtual")
            .expect("virtual");
        assert_eq!(virtual_entry.kind, EntryKind::Other);
        assert_eq!(virtual_entry.size, 0);
        assert!(virtual_entry.read_only);
    }

    #[tokio::test]
    async fn metadata_resolves_nested_paths_and_synthesises_the_root() {
        let backend = backend(Arc::new(MemoryJni::new()));
        let root = backend
            .metadata(&VfsPath::saf(ROOT))
            .await
            .expect("root metadata");
        assert_eq!(root.kind, EntryKind::Dir);
        assert_eq!(root.name, "root");

        let nested = saf("beta/gamma.md");
        let entry = backend.metadata(&nested).await.expect("nested metadata");
        assert_eq!(entry.name, "gamma.md");
        assert_eq!(entry.kind, EntryKind::File);
        assert_eq!(entry.size, 7);

        let children = backend.read_dir(&saf("beta")).await.expect("nested list");
        assert_eq!(children.len(), 1);
        assert_eq!(children[0].name, "gamma.md");

        let missing = saf("beta/not-there.md");
        assert!(matches!(
            backend.metadata(&missing).await,
            Err(VfsError::NotFound(_))
        ));
    }

    #[tokio::test]
    async fn create_dir_is_recursive_and_idempotent() {
        let jni = Arc::new(MemoryJni::new());
        let backend = backend(jni.clone());
        let nested = saf("created/deep");
        backend
            .create_dir(&nested, true)
            .await
            .expect("recursive create");
        backend
            .create_dir(&nested, true)
            .await
            .expect("idempotent create");
        let entry = backend.metadata(&nested).await.expect("created metadata");
        assert_eq!(entry.kind, EntryKind::Dir);

        let orphan = saf("missing/child");
        assert!(matches!(
            backend.create_dir(&orphan, false).await,
            Err(VfsError::NotFound(_))
        ));
        assert!(matches!(
            backend.create_dir(&VfsPath::saf(ROOT), false).await,
            Err(VfsError::Unsupported(_))
        ));
        let _ = jni;
    }

    #[tokio::test]
    async fn remove_trash_stages_files_and_propagates_unsupported() {
        let jni = Arc::new(MemoryJni::new());
        let backend = backend(jni.clone());
        // Regular file + Trash: staged copy first, origin deleted after.
        backend
            .remove(&saf("alpha.txt"), RemoveMode::Trash)
            .await
            .expect("trash stages the file then deletes the origin");
        assert!(matches!(
            backend.metadata(&saf("alpha.txt")).await,
            Err(VfsError::NotFound(_))
        ));
        let entries = backend.list_trash().await.expect("staging listing");
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].name, "alpha.txt");
        assert!(
            entries[0].id.as_str().starts_with("staging:"),
            "trash id must carry the staging prefix: {}",
            entries[0].id
        );
        assert_eq!(entries[0].size, Some(5));
        assert_eq!(entries[0].deleted_at, Some(1_700_000_000));
        assert_eq!(entries[0].backend_scheme, "saf");

        backend
            .remove(&saf("beta"), RemoveMode::Permanent)
            .await
            .expect("recursive delete");
        let names: Vec<String> = backend
            .read_dir(&VfsPath::saf(ROOT))
            .await
            .expect("read root")
            .into_iter()
            .map(|entry| entry.name)
            .collect();
        assert_eq!(names, vec!["virtual".to_owned()]);

        jni.unsupported("delete");
        assert!(matches!(
            backend.remove(&saf("virtual"), RemoveMode::Permanent).await,
            Err(VfsError::Unsupported(_))
        ));
    }

    #[tokio::test]
    async fn staging_trash_round_trip_restores_bytes_and_discards() {
        let backend = backend(Arc::new(MemoryJni::new()));
        assert_eq!(backend.trash_caps(), TrashCaps::full());

        backend
            .remove(&saf("alpha.txt"), RemoveMode::Trash)
            .await
            .expect("stage alpha");
        let entries = backend.list_trash().await.expect("list staging");
        let entry = entries.first().expect("one staged entry").clone();

        backend
            .restore_trash(&entry.id)
            .await
            .expect("restore staged alpha");
        let mut reader = backend
            .open_read(&saf("alpha.txt"))
            .await
            .expect("restored file opens");
        let mut content = Vec::new();
        reader
            .read_to_end(&mut content)
            .await
            .expect("read restored");
        assert_eq!(content.as_slice(), b"alpha");
        assert!(backend.list_trash().await.expect("list").is_empty());

        // Trash again, then discard for good.
        backend
            .remove(&saf("alpha.txt"), RemoveMode::Trash)
            .await
            .expect("stage alpha again");
        let entries = backend.list_trash().await.expect("list staging");
        backend
            .discard_trash(std::slice::from_ref(&entries[0].id))
            .await
            .expect("discard staged alpha");
        assert!(backend.list_trash().await.expect("list").is_empty());
        assert!(matches!(
            backend.metadata(&saf("alpha.txt")).await,
            Err(VfsError::NotFound(_))
        ));

        // Empty slice is a no-op; unknown staging ids restore as
        // NotFound and discard idempotently; foreign ids are NotFound
        // before anything is discarded.
        backend
            .discard_trash(&[])
            .await
            .expect("empty discard is a no-op");
        let ghost = TrashId::new("staging:stage-ghost");
        assert!(matches!(
            backend.restore_trash(&ghost).await,
            Err(VfsError::NotFound(_))
        ));
        backend
            .discard_trash(std::slice::from_ref(&ghost))
            .await
            .expect("discard of an absent entry is idempotent");
        assert!(matches!(
            backend
                .discard_trash(std::slice::from_ref(&TrashId::new("memory-trash-1")))
                .await,
            Err(VfsError::NotFound(_))
        ));
    }

    #[tokio::test]
    async fn staging_unavailable_degrades_trash_to_permanent_delete() {
        let jni = Arc::new(MemoryJni::new());
        jni.disable_staging();
        let backend = backend(jni);
        assert_eq!(backend.trash_caps(), TrashCaps::unsupported());
        assert!(matches!(
            backend.list_trash().await,
            Err(VfsError::Unsupported(_))
        ));
        // The documented degradation: Trash is a permanent delete, and
        // nothing is recoverable afterwards.
        backend
            .remove(&saf("alpha.txt"), RemoveMode::Trash)
            .await
            .expect("trash degrades to permanent delete without staging");
        assert!(matches!(
            backend.metadata(&saf("alpha.txt")).await,
            Err(VfsError::NotFound(_))
        ));
    }

    #[test]
    fn staging_json_parses_strictly_and_tolerates_unknown_keys() {
        use super::parse_staging_json;
        let parsed = parse_staging_json(
            r#"[{"stageId":"stage-1","name":"a \"quoted\" name.txt","originUri":"content://fake/tree/root/doc/1","deletedAt":1700000000,"size":5,"extra":[1,true]}]"#,
        )
        .expect("emitter shape");
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].stage_id, "stage-1");
        assert_eq!(parsed[0].name, "a \"quoted\" name.txt");
        assert_eq!(parsed[0].deleted_at, Some(1_700_000_000));
        assert_eq!(parsed[0].size, Some(5));

        let nulls = parse_staging_json(
            r#"[{"stageId":"s","name":"n","originUri":"u","deletedAt":null,"size":null}]"#,
        )
        .expect("nulls parse");
        assert_eq!(nulls[0].deleted_at, None);
        assert_eq!(nulls[0].size, None);

        assert!(parse_staging_json("[]").expect("empty").is_empty());
        for bad in [
            "not json",
            r#"[{"stageId":"s"}]"#, // missing required keys
            r#"[{"stageId":"s","name":"n","originUri":"u"}] trailing"#,
            r#"[{"stageId":"s","name":}]"#, // malformed value
        ] {
            assert!(
                matches!(parse_staging_json(bad), Err(VfsError::Io(_))),
                "payload {bad:?} must be malformed"
            );
        }
    }

    #[tokio::test]
    async fn rename_changes_the_display_name() {
        let backend = backend(Arc::new(MemoryJni::new()));
        backend
            .rename(&saf("alpha.txt"), &saf("renamed.txt"))
            .await
            .expect("rename");
        let names: Vec<String> = backend
            .read_dir(&VfsPath::saf(ROOT))
            .await
            .expect("read root")
            .into_iter()
            .map(|entry| entry.name)
            .collect();
        assert!(names.contains(&"renamed.txt".to_owned()));
        assert!(!names.contains(&"alpha.txt".to_owned()));
        assert!(backend.metadata(&saf("renamed.txt")).await.is_ok());
    }

    #[tokio::test]
    async fn copy_file_honours_all_conflict_policies() {
        let backend = backend(Arc::new(MemoryJni::new()));
        let source = saf("alpha.txt");

        let copied = backend
            .copy_file(&source, &saf("copy.txt"), ConflictPolicy::Overwrite)
            .await
            .expect("first copy");
        assert_eq!(copied, 5);
        assert_eq!(
            backend
                .copy_file(&source, &saf("copy.txt"), ConflictPolicy::Skip)
                .await
                .expect("skip"),
            0
        );
        assert_eq!(
            backend
                .copy_file(&source, &saf("copy.txt"), ConflictPolicy::Compare)
                .await
                .expect("compare"),
            0
        );
        let renamed = backend
            .copy_file(&source, &saf("copy.txt"), ConflictPolicy::Rename)
            .await
            .expect("rename copy");
        assert_eq!(renamed, 5);
        let names: Vec<String> = backend
            .read_dir(&VfsPath::saf(ROOT))
            .await
            .expect("read root")
            .into_iter()
            .map(|entry| entry.name)
            .collect();
        assert!(names.contains(&"copy (2).txt".to_owned()));
        assert_eq!(
            backend
                .copy_file(&source, &saf("copy.txt"), ConflictPolicy::Overwrite)
                .await
                .expect("overwrite"),
            5
        );
        assert!(matches!(
            backend
                .copy_file(
                    &VfsPath::saf(ROOT).join("beta").expect("dir"),
                    &saf("x"),
                    ConflictPolicy::Skip
                )
                .await,
            Err(VfsError::Io(_))
        ));
    }

    #[tokio::test]
    async fn open_read_and_write_own_the_detached_fd() {
        let backend = backend(Arc::new(MemoryJni::new()));
        let path = saf("rw.txt");
        backend.create_file(&path).await.expect("create_file");
        let mut writer = backend.open_write(&path).await.expect("open_write");
        writer.write_all(b"hello SAF").await.expect("write bytes");
        writer.shutdown().await.expect("shutdown");
        drop(writer);

        let mut reader = backend.open_read(&path).await.expect("open_read");
        let mut content = Vec::new();
        reader.read_to_end(&mut content).await.expect("read bytes");
        assert_eq!(content.as_slice(), b"hello SAF");
    }

    #[tokio::test]
    async fn lost_grants_and_denied_uris_are_permission_errors() {
        let jni = Arc::new(MemoryJni::new());
        let backend = backend(jni.clone());
        let root = VfsPath::saf(ROOT);

        jni.deny(ROOT);
        assert!(matches!(
            backend.read_dir(&root).await,
            Err(VfsError::PermissionDenied(_))
        ));
        jni.clear_faults();

        jni.revoke();
        assert!(matches!(
            backend.metadata(&saf("alpha.txt")).await,
            Err(VfsError::PermissionDenied(_))
        ));
        assert!(matches!(
            backend.open_read(&saf("alpha.txt")).await,
            Err(VfsError::PermissionDenied(_))
        ));
        assert!(matches!(
            backend.persist_grant(ROOT).await,
            Err(VfsError::PermissionDenied(_))
        ));
    }

    #[tokio::test]
    async fn missing_capabilities_degrade_to_unsupported() {
        let jni = Arc::new(MemoryJni::new());
        let backend = SafBackend::new(jni, SafCaps::none());
        let root = VfsPath::saf(ROOT);
        assert!(!backend.capabilities().random_write);
        assert!(matches!(
            backend.read_dir(&root).await,
            Err(VfsError::Unsupported(_))
        ));
        assert!(matches!(
            backend.open_write(&saf("x")).await,
            Err(VfsError::Unsupported(_))
        ));
        assert!(matches!(
            backend.create_dir(&saf("x"), true).await,
            Err(VfsError::Unsupported(_))
        ));
        assert!(matches!(
            backend.remove(&saf("alpha.txt"), RemoveMode::Trash).await,
            Err(VfsError::Unsupported(_))
        ));
        assert!(matches!(
            backend.rename(&saf("alpha.txt"), &saf("y")).await,
            Err(VfsError::Unsupported(_))
        ));
        assert!(matches!(
            backend
                .copy_file(&saf("alpha.txt"), &saf("y"), ConflictPolicy::Skip)
                .await,
            Err(VfsError::Unsupported(_))
        ));
        assert!(matches!(
            backend.persist_grant(ROOT).await,
            Err(VfsError::Unsupported(_))
        ));
    }

    #[tokio::test]
    async fn non_saf_paths_are_rejected_before_any_jni_call() {
        let backend = backend(Arc::new(MemoryJni::new()));
        let local = VfsPath::parse("/tmp/example").expect("local path");
        assert!(matches!(
            backend.read_dir(&local).await,
            Err(VfsError::Unsupported(_))
        ));
        assert!(matches!(
            backend.metadata(&local).await,
            Err(VfsError::Unsupported(_))
        ));
        assert!(matches!(
            backend.open_read(&local).await,
            Err(VfsError::Unsupported(_))
        ));
        assert!(matches!(
            backend
                .copy_file(&local, &saf("x"), ConflictPolicy::Skip)
                .await,
            Err(VfsError::Unsupported(_))
        ));
    }

    #[test]
    fn saf_meta_and_prefix_helpers_are_public() {
        let meta = SafMeta {
            name: "alpha.txt".to_owned(),
            kind: SafKind::File,
            size: 5,
            modified: None,
            writable: true,
            deletable: true,
        };
        assert_eq!(meta.kind, SafKind::File);
        assert!(VfsPath::saf(ROOT).as_str().starts_with(SAF_URI_PREFIX));
        // WS2 C-1: the fd wrapper is deliberately NOT a safe fn — taking
        // sole ownership of a raw descriptor cannot be checked by the type
        // system, so callers must opt in via `unsafe`. Its ownership is
        // exercised by the open_read/open_write test above.
        let _wrapper: unsafe fn(i32) -> Result<std::os::fd::OwnedFd, VfsError> = owned_fd_from_jint;
    }

    #[test]
    fn authority_and_malformed_tokens_are_rejected() {
        for bad in [
            "file:///etc/passwd",
            "content:///tree/root",
            "content://fake",
            "content://bad authority/tree/root",
        ] {
            assert!(
                matches!(VfsPath::try_saf(bad), Err(VfsError::InvalidPath(_))),
                "{bad} must be rejected by try_saf"
            );
        }
        let quarantined = VfsPath::saf("file:///etc/passwd");
        assert!(VfsPath::parse(quarantined.as_ref()).is_err());
        assert_eq!(VfsPath::try_saf(ROOT).expect("valid").saf_uri(), Some(ROOT));
        assert_eq!(VfsPath::parse("/tmp/x").expect("local").as_str(), "/tmp/x");
    }

    #[tokio::test]
    async fn unregistered_roots_block_every_operation() {
        let backend = SafBackend::new(Arc::new(MemoryJni::new()), SafCaps::all());
        let root = VfsPath::try_saf(ROOT).expect("valid root");
        let file = root.join("alpha.txt").expect("child");
        let renamed = root.join("renamed.txt").expect("child");
        let copied = root.join("copied.txt").expect("child");

        assert!(matches!(
            backend.read_dir(&root).await,
            Err(VfsError::PermissionDenied(_))
        ));
        assert!(matches!(
            backend.metadata(&file).await,
            Err(VfsError::PermissionDenied(_))
        ));
        assert!(matches!(
            backend.open_read(&file).await,
            Err(VfsError::PermissionDenied(_))
        ));
        assert!(matches!(
            backend.remove(&file, RemoveMode::Permanent).await,
            Err(VfsError::PermissionDenied(_))
        ));
        assert!(matches!(
            backend.rename(&file, &renamed).await,
            Err(VfsError::PermissionDenied(_))
        ));
        assert!(matches!(
            backend
                .copy_file(&file, &copied, ConflictPolicy::Skip)
                .await,
            Err(VfsError::PermissionDenied(_))
        ));
        assert!(matches!(
            backend.persist_grant(ROOT).await,
            Err(VfsError::PermissionDenied(_))
        ));

        backend.register_root(ROOT).expect("register root");
        assert!(backend.read_dir(&root).await.is_ok());
        assert!(backend.persist_grant(ROOT).await.is_ok());
    }

    #[tokio::test]
    async fn roots_are_scoped_by_authority_and_slash_boundary() {
        let backend = backend(Arc::new(MemoryJni::new()));
        let sibling = VfsPath::try_saf("content://fake/tree/root2/file.txt").expect("sibling");
        assert!(matches!(
            backend.metadata(&sibling).await,
            Err(VfsError::PermissionDenied(_))
        ));
        let attacker = VfsPath::try_saf("content://attacker/tree/root/file.txt").expect("foreign");
        assert!(matches!(
            backend.open_read(&attacker).await,
            Err(VfsError::PermissionDenied(_))
        ));
        assert!(backend.metadata(&saf("beta/gamma.md")).await.is_ok());
    }

    #[test]
    fn root_registration_rejects_malformed_uris() {
        let backend = SafBackend::new(Arc::new(MemoryJni::new()), SafCaps::all());
        assert!(matches!(
            backend.register_root("file:///etc"),
            Err(VfsError::InvalidPath(_))
        ));
        assert!(matches!(
            backend.register_root("content:///tree/root"),
            Err(VfsError::InvalidPath(_))
        ));
        assert!(backend.roots().expect("roots").is_empty());
        backend.register_root(ROOT).expect("register root");
        assert_eq!(backend.roots().expect("roots"), vec![ROOT.to_owned()]);
    }

    #[test]
    #[allow(unsafe_code)] // Test-only fd ownership transfer; see SAFETY comments in the body.
    fn detached_fd_rejects_negative_values_and_sets_cloexec() {
        // WS2 C-1: a negative fd is a typed error now, not a panic (and
        // nothing is closed — there is no valid descriptor to close).
        // SAFETY: negative values involve no descriptor; the contract's
        // ownership precondition is vacuous for the rejection case.
        let rejected = unsafe { owned_fd_from_jint(-1) };
        assert!(matches!(rejected, Err(VfsError::Io(_))));
        let file = tempfile::tempfile().expect("temp file");
        // SAFETY: `file` is a live, exclusively owned descriptor created
        // by this test and never aliased; ownership transfers to the wrap.
        let owned = unsafe { owned_fd_from_jint(file.into_raw_fd()) }.expect("valid fd");
        let flags = fd_flags(owned.as_raw_fd());
        assert!(flags >= 0, "F_GETFD must succeed");
        assert_eq!(flags & FD_CLOEXEC, FD_CLOEXEC, "fd must be close-on-exec");
    }

    #[tokio::test]
    async fn virtual_documents_never_reach_jni_open() {
        let jni = Arc::new(MemoryJni::new());
        let backend = backend(jni.clone());
        let virtual_path = saf("virtual");
        assert!(matches!(
            backend.open_read(&virtual_path).await,
            Err(VfsError::Unsupported(_))
        ));
        assert!(matches!(
            backend.open_write(&virtual_path).await,
            Err(VfsError::Unsupported(_))
        ));
        assert_eq!(jni.open_calls.load(Ordering::SeqCst), 0);
    }

    /// Finds a direct child's URI in the fake by display name (test setup
    /// only — production resolution must go through the backend).
    fn fake_child_uri(jni: &MemoryJni, parent: &str, name: &str) -> String {
        let state = jni.state.lock().expect("state lock");
        state
            .children
            .get(parent)
            .expect("parent children")
            .iter()
            .find(|uri| state.nodes[*uri].name == name)
            .expect("child exists")
            .clone()
    }

    #[tokio::test]
    async fn create_dir_recursive_searches_each_level_in_its_own_directory() {
        // WS2 H-2 regression: root and `beta` both contain a `deep`
        // directory. Creating `beta/deep/leaf` must descend into
        // `beta/deep`, not re-search the stale root listing (which finds
        // the root-level `deep` and creates `leaf` in the wrong subtree).
        let jni = Arc::new(MemoryJni::new());
        let backend = backend(jni.clone());
        let beta_uri = fake_child_uri(&jni, ROOT, "beta");
        jni.insert(ROOT, "deep", SafKind::Dir, b"", true, true);
        jni.insert(&beta_uri, "deep", SafKind::Dir, b"", true, true);

        backend
            .create_dir(&saf("beta/deep/leaf"), true)
            .await
            .expect("first recursive create");
        backend
            .create_dir(&saf("beta/deep/leaf"), true)
            .await
            .expect("idempotent re-run");

        assert!(backend.metadata(&saf("beta/deep/leaf")).await.is_ok());
        assert!(matches!(
            backend.metadata(&saf("deep/leaf")).await,
            Err(VfsError::NotFound(_))
        ));
        let beta_names: Vec<String> = backend
            .read_dir(&saf("beta"))
            .await
            .expect("beta listing")
            .into_iter()
            .map(|entry| entry.name)
            .collect();
        assert_eq!(
            beta_names.iter().filter(|name| *name == "deep").count(),
            1,
            "idempotent re-run must not duplicate `deep` under beta"
        );
        let leaf_names: Vec<String> = backend
            .read_dir(&saf("beta/deep"))
            .await
            .expect("beta/deep listing")
            .into_iter()
            .map(|entry| entry.name)
            .collect();
        assert_eq!(
            leaf_names.iter().filter(|name| *name == "leaf").count(),
            1,
            "exactly one leaf under beta/deep"
        );
    }

    #[tokio::test]
    async fn rename_rejects_cross_parent_moves_and_occupied_names() {
        // WS2 H-3: `renameDocument` cannot move between directories, so a
        // cross-parent rename must error instead of reporting success at
        // the wrong location.
        let backend = backend(Arc::new(MemoryJni::new()));
        assert!(matches!(
            backend
                .rename(&saf("alpha.txt"), &saf("beta/renamed.txt"))
                .await,
            Err(VfsError::Unsupported(_))
        ));
        assert!(backend.metadata(&saf("alpha.txt")).await.is_ok());
        assert!(matches!(
            backend.metadata(&saf("beta/renamed.txt")).await,
            Err(VfsError::NotFound(_))
        ));

        // Occupied destination names are refused, not overwritten or
        // silently auto-renamed by the provider.
        assert!(matches!(
            backend.rename(&saf("alpha.txt"), &saf("virtual")).await,
            Err(VfsError::Io(_))
        ));
        assert!(backend.metadata(&saf("alpha.txt")).await.is_ok());

        // Renaming onto its own name is a no-op success.
        backend
            .rename(&saf("alpha.txt"), &saf("alpha.txt"))
            .await
            .expect("same-name rename");
    }

    #[tokio::test]
    async fn ambiguous_display_names_are_refused_never_guessed() {
        // WS8 HIGH-5: two siblings share a display name. Every operation
        // must refuse rather than acting on whichever row comes first —
        // and `open` must not even reach the JNI seam.
        let jni = Arc::new(MemoryJni::new());
        let backend = backend(jni.clone());
        jni.insert(ROOT, "dup.txt", SafKind::File, b"one", true, true);
        jni.insert(ROOT, "dup.txt", SafKind::File, b"two", true, true);

        assert!(matches!(
            backend.metadata(&saf("dup.txt")).await,
            Err(VfsError::Io(_))
        ));
        assert!(matches!(
            backend.open_read(&saf("dup.txt")).await,
            Err(VfsError::Io(_))
        ));
        assert_eq!(jni.open_calls.load(Ordering::SeqCst), 0);
        assert!(matches!(
            backend.remove(&saf("dup.txt"), RemoveMode::Permanent).await,
            Err(VfsError::Io(_))
        ));
    }

    #[tokio::test]
    async fn unregister_root_removes_allow_list_and_releases_grant() {
        // WS8 MEDIUM-4 (Rust half): unregistering fails closed immediately
        // and hands the persisted grant back via `SafJni::release`.
        let jni = Arc::new(MemoryJni::new());
        let backend = backend(jni.clone());
        backend.unregister_root(ROOT).await.expect("unregister");
        assert!(backend.roots().expect("roots").is_empty());
        assert_eq!(
            jni.released.lock().expect("released lock").as_slice(),
            [ROOT.to_owned()]
        );
        assert!(matches!(
            backend.read_dir(&VfsPath::saf(ROOT)).await,
            Err(VfsError::PermissionDenied(_))
        ));
    }

    fn android_backend(jni: &Arc<MemoryJni>, roots: &[&str]) -> SafBackend {
        let jni: Arc<MemoryJni> = Arc::clone(jni);
        let backend = SafBackend::new(jni, SafCaps::all());
        for root in roots {
            backend.register_root(root).expect("register android root");
        }
        backend
    }

    /// Seeds a whole-`Android/data` tree in the fake: one package folder
    /// holding a file and a `files/nested.txt` pair.
    fn seed_whole_android_data_tree(jni: &MemoryJni) {
        jni.add_tree_root(ANDROID_DATA_TREE, "data");
        let package = jni.insert(
            ANDROID_DATA_TREE,
            APP_PACKAGE,
            SafKind::Dir,
            b"",
            true,
            true,
        );
        jni.insert(
            &package,
            "shared.txt",
            SafKind::File,
            b"shared-bytes",
            true,
            true,
        );
        let files = jni.insert(&package, "files", SafKind::Dir, b"", true, true);
        jni.insert(
            &files,
            "nested.txt",
            SafKind::File,
            b"nested-bytes",
            true,
            true,
        );
    }

    #[tokio::test]
    async fn android_data_whole_tree_translation_lists_package_and_reads_files() {
        let jni = Arc::new(MemoryJni::new());
        seed_whole_android_data_tree(&jni);
        let backend = android_backend(&jni, &[ANDROID_DATA_TREE]);

        let expected = format!("sovera://saf/{ANDROID_DATA_TREE}!{APP_PACKAGE}");
        assert_eq!(
            backend.saf_path_for_android_data(PRIMARY_MOUNT, APP_PACKAGE),
            Some(expected.clone())
        );
        assert_eq!(
            backend.saf_path_for_local_android_path(
                "/storage/emulated/0/Android/data/com.example.alpha/files/nested.txt"
            ),
            Some(format!(
                "sovera://saf/{ANDROID_DATA_TREE}!{APP_PACKAGE}!files!nested.txt"
            ))
        );

        let translated = VfsPath::parse(&expected).expect("translated path parses");
        let entries = backend
            .read_dir(&translated)
            .await
            .expect("list package through the whole data tree");
        let names: Vec<String> = entries.into_iter().map(|entry| entry.name).collect();
        assert_eq!(names, vec!["shared.txt".to_owned(), "files".to_owned()]);

        let mut reader = backend
            .open_read(&translated.join("shared.txt").expect("join file"))
            .await
            .expect("open through translated path");
        let mut content = Vec::new();
        reader.read_to_end(&mut content).await.expect("read file");
        assert_eq!(content.as_slice(), b"shared-bytes");

        // The direct local spelling serves through the same translation.
        let local_file =
            VfsPath::parse("/storage/emulated/0/Android/data/com.example.alpha/files/nested.txt")
                .expect("local path parses");
        let mut reader = backend
            .open_read(&local_file)
            .await
            .expect("open through local path");
        let mut content = Vec::new();
        reader.read_to_end(&mut content).await.expect("read nested");
        assert_eq!(content.as_slice(), b"nested-bytes");

        let local_package = VfsPath::parse("/storage/emulated/0/Android/data/com.example.alpha")
            .expect("local package path");
        let metadata = backend
            .metadata(&local_package)
            .await
            .expect("local package metadata");
        assert_eq!(metadata.kind, EntryKind::Dir);
        assert_eq!(metadata.name, APP_PACKAGE);
    }

    #[tokio::test]
    async fn android_data_per_package_tree_translation_starts_at_package_root() {
        let jni = Arc::new(MemoryJni::new());
        // Both shapes held; the per-package root is more specific and wins.
        seed_whole_android_data_tree(&jni);
        jni.add_tree_root(ANDROID_DATA_PKG_TREE, APP_PACKAGE);
        let files = jni.insert(
            ANDROID_DATA_PKG_TREE,
            "files",
            SafKind::Dir,
            b"",
            true,
            true,
        );
        jni.insert(
            &files,
            "only.txt",
            SafKind::File,
            b"per-package-bytes",
            true,
            true,
        );
        let backend = android_backend(&jni, &[ANDROID_DATA_TREE, ANDROID_DATA_PKG_TREE]);

        let expected = format!("sovera://saf/{ANDROID_DATA_PKG_TREE}");
        assert_eq!(
            backend.saf_path_for_android_data(PRIMARY_MOUNT, APP_PACKAGE),
            Some(expected.clone())
        );

        let root = VfsPath::parse(&expected).expect("per-package path parses");
        let entries = backend
            .read_dir(&root)
            .await
            .expect("list the package root itself");
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].name, "files");

        let mut reader = backend
            .open_read(&root.join("files/only.txt").expect("join nested"))
            .await
            .expect("open under the per-package root");
        let mut content = Vec::new();
        reader.read_to_end(&mut content).await.expect("read file");
        assert_eq!(content.as_slice(), b"per-package-bytes");

        // A different package is not covered by a per-package root
        // alone (with the whole-area root also held it would translate
        // through that root instead — coverage, not existence): the
        // helper refuses, the local spelling is denied, and a
        // fabricated SAF trail simply does not exist under the root.
        let per_package_only = android_backend(&jni, &[ANDROID_DATA_PKG_TREE]);
        assert_eq!(
            per_package_only.saf_path_for_android_data(PRIMARY_MOUNT, "com.example.beta"),
            None
        );
        let other_local = VfsPath::parse("/storage/emulated/0/Android/data/com.example.beta")
            .expect("other local path");
        assert!(matches!(
            per_package_only.read_dir(&other_local).await,
            Err(VfsError::PermissionDenied(_))
        ));
        let fabricated = VfsPath::try_saf(ANDROID_DATA_PKG_TREE)
            .expect("valid tree")
            .join("com.example.beta")
            .expect("join fabricated trail");
        assert!(matches!(
            per_package_only.read_dir(&fabricated).await,
            Err(VfsError::NotFound(_))
        ));
    }

    #[tokio::test]
    async fn android_translation_is_denied_without_a_registered_grant() {
        let jni = Arc::new(MemoryJni::new());
        seed_whole_android_data_tree(&jni);
        let backend = android_backend(&jni, &[]);

        assert_eq!(
            backend.saf_path_for_android_data(PRIMARY_MOUNT, APP_PACKAGE),
            None
        );
        assert_eq!(
            backend.saf_path_for_android_obb(PRIMARY_MOUNT, APP_PACKAGE),
            None
        );
        assert_eq!(
            backend.saf_path_for_local_android_path(
                "/storage/emulated/0/Android/data/com.example.alpha"
            ),
            None
        );

        let local_package = VfsPath::parse("/storage/emulated/0/Android/data/com.example.alpha")
            .expect("local package path");
        assert!(matches!(
            backend.read_dir(&local_package).await,
            Err(VfsError::PermissionDenied(_))
        ));
        let local_file =
            VfsPath::parse("/storage/emulated/0/Android/data/com.example.alpha/shared.txt")
                .expect("local file path");
        assert!(matches!(
            backend.open_read(&local_file).await,
            Err(VfsError::PermissionDenied(_))
        ));

        // Existing allow-list semantics: a fabricated SAF path for the
        // (real, but unregistered) tree is denied before any JNI call.
        let fabricated = VfsPath::try_saf(ANDROID_DATA_TREE)
            .expect("valid tree")
            .join(APP_PACKAGE)
            .expect("join trail");
        assert!(matches!(
            backend.read_dir(&fabricated).await,
            Err(VfsError::PermissionDenied(_))
        ));
        assert_eq!(jni.open_calls.load(Ordering::SeqCst), 0);

        // Registering makes the same paths work; unregistering (the
        // revocation path) fails closed again immediately.
        backend
            .register_root(ANDROID_DATA_TREE)
            .expect("register whole data tree");
        assert!(
            backend
                .saf_path_for_android_data(PRIMARY_MOUNT, APP_PACKAGE)
                .is_some()
        );
        backend
            .unregister_root(ANDROID_DATA_TREE)
            .await
            .expect("unregister");
        assert_eq!(
            backend.saf_path_for_android_data(PRIMARY_MOUNT, APP_PACKAGE),
            None
        );
        assert!(matches!(
            backend.read_dir(&fabricated).await,
            Err(VfsError::PermissionDenied(_))
        ));
    }

    #[tokio::test]
    async fn android_obb_translation_is_parity_and_helpers_validate() {
        let jni = Arc::new(MemoryJni::new());
        jni.add_tree_root(ANDROID_OBB_TREE, "obb");
        let package = jni.insert(ANDROID_OBB_TREE, APP_PACKAGE, SafKind::Dir, b"", true, true);
        jni.insert(
            &package,
            "main.obb",
            SafKind::File,
            b"obb-bytes",
            true,
            true,
        );
        let backend = android_backend(&jni, &[ANDROID_OBB_TREE]);

        let expected = format!("sovera://saf/{ANDROID_OBB_TREE}!{APP_PACKAGE}");
        assert_eq!(
            backend.saf_path_for_android_obb(PRIMARY_MOUNT, APP_PACKAGE),
            Some(expected.clone())
        );
        assert_eq!(
            backend.saf_path_for_android_data(PRIMARY_MOUNT, APP_PACKAGE),
            None
        );

        let translated = VfsPath::parse(&expected).expect("obb path parses");
        let mut reader = backend
            .open_read(&translated.join("main.obb").expect("join obb file"))
            .await
            .expect("open obb through translated path");
        let mut content = Vec::new();
        reader.read_to_end(&mut content).await.expect("read obb");
        assert_eq!(content.as_slice(), b"obb-bytes");

        let local_entries = backend
            .read_dir(
                &VfsPath::parse("/storage/emulated/0/Android/obb/com.example.alpha")
                    .expect("local obb path"),
            )
            .await
            .expect("list through local obb path");
        assert_eq!(local_entries.len(), 1);
        assert_eq!(local_entries[0].name, "main.obb");

        // Pure tree-URI translation: whole-area trails gain `!<pkg>`,
        // per-package trees return themselves, raw (unencoded)
        // separators work, and `obb` follows the same code path.
        assert_eq!(
            saf_path_for_android_tree_uri(ANDROID_DATA_TREE, APP_PACKAGE),
            Some(format!("sovera://saf/{ANDROID_DATA_TREE}!{APP_PACKAGE}"))
        );
        assert_eq!(
            saf_path_for_android_tree_uri(ANDROID_DATA_PKG_TREE, APP_PACKAGE),
            Some(format!("sovera://saf/{ANDROID_DATA_PKG_TREE}"))
        );
        assert_eq!(
            saf_path_for_android_tree_uri(ANDROID_OBB_TREE, APP_PACKAGE),
            Some(format!("sovera://saf/{ANDROID_OBB_TREE}!{APP_PACKAGE}"))
        );
        let raw_separator_tree =
            "content://com.android.externalstorage.documents/tree/primary:Android/data";
        assert_eq!(
            saf_path_for_android_tree_uri(raw_separator_tree, APP_PACKAGE),
            Some(format!("sovera://saf/{raw_separator_tree}!{APP_PACKAGE}"))
        );
        assert_eq!(
            saf_path_for_android_tree_uri(ANDROID_DATA_PKG_TREE, "com.example.beta"),
            None
        );

        // Fail-closed validation: no fabricated addresses from invalid
        // input, wrong volumes, or traversal spellings.
        assert_eq!(backend.saf_path_for_android_data("", APP_PACKAGE), None);
        assert_eq!(backend.saf_path_for_android_data(PRIMARY_MOUNT, ""), None);
        assert_eq!(
            backend.saf_path_for_android_data(PRIMARY_MOUNT, "../evil"),
            None
        );
        assert_eq!(
            backend.saf_path_for_android_data(PRIMARY_MOUNT, "bad!name"),
            None
        );
        assert_eq!(
            backend.saf_path_for_android_obb("/storage/1234-5678", APP_PACKAGE),
            None
        );
        assert_eq!(
            saf_path_for_android_tree_uri(ANDROID_DATA_TREE, "a/b"),
            None
        );
        assert_eq!(
            backend.saf_path_for_local_android_path(
                "/storage/emulated/0/Android/data/com.example.alpha/../../etc"
            ),
            None
        );
    }
}
