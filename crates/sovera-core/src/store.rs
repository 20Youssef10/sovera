// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

//! SQLite state store: key/value metadata, bookmarks and the audit chain.
//!
//! One store is one SQLite database file. [`Store::open`] creates the parent
//! directories and applies the schema, so a fresh install needs no separate
//! migration step; every statement is `IF NOT EXISTS`, which makes reopening
//! an existing database a no-op.
//!
//! # Audit chain
//!
//! Each audit row commits to the row before it:
//!
//! - `created_at` is Unix seconds.
//! - The genesis `prev_hash` is [`GENESIS_PREV_HASH`]: 64 `'0'` characters.
//! - `hash` is the lowercase hex SHA-256 of `prev_hash || action || detail ||
//!   created_at`, with `created_at` rendered in decimal.
//!
//! [`Store::verify_audit_chain`] recomputes every row in `id` order and fails
//! on the first mismatch, so an edit, a deletion, a reordering or an inserted
//! row is detected. The chain is unkeyed: it proves internal consistency, not
//! authorship, and a writer with database access can rewrite the whole chain.
//!
//! The store assumes a single writing process. Two processes appending audit
//! rows at the same instant can both read the same `prev_hash` and fork the
//! chain, which verification then reports as broken.

use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, mpsc};
use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::{Connection, OptionalExtension, params};
use sha2::{Digest, Sha256};
use thiserror::Error;

use crate::roots::NetworkLocation;

/// `prev_hash` of the first audit row: 64 zeros.
pub const GENESIS_PREV_HASH: &str =
    "0000000000000000000000000000000000000000000000000000000000000000";

const SCHEMA: &str = "\
CREATE TABLE IF NOT EXISTS meta (
    key   TEXT PRIMARY KEY,
    value TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS bookmarks (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    path       TEXT NOT NULL,
    label      TEXT NOT NULL,
    created_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS audit (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    prev_hash  TEXT NOT NULL,
    hash       TEXT NOT NULL,
    action     TEXT NOT NULL,
    detail     TEXT NOT NULL,
    created_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS root_pins (
    root_id   TEXT PRIMARY KEY,
    pinned_at INTEGER
);
CREATE TABLE IF NOT EXISTS network_locations (
    uri      TEXT PRIMARY KEY,
    label    TEXT NOT NULL,
    added_at INTEGER NOT NULL
);";

/// A saved location shown in the sidebar and the bookmark picker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bookmark {
    /// Row identifier, stable for the lifetime of the row.
    pub id: i64,
    /// Location as written by the user, usually a normalised `VfsPath` string.
    pub path: String,
    /// Display label; never empty by construction in the faces.
    pub label: String,
    /// Creation time in Unix seconds.
    pub created_at: i64,
}

/// Errors produced by the state store.
///
/// SQLite's own error type is deliberately not exposed: faces map these
/// variants onto stable exit codes and GUI states, and keeping the dependency
/// out of the signature lets the storage engine change without a breaking
/// release.
#[derive(Debug, Error)]
pub enum StoreError {
    /// The database rejected a statement or query.
    #[error("state database error: {0}")]
    Sql(String),
    /// The database file or its directory could not be touched, or the system
    /// clock is unusable.
    #[error("state database I/O error: {0}")]
    Io(String),
}

/// The SQLite-backed state store.
///
/// Holds the connection for the lifetime of the store. A
/// `rusqlite::Connection` is `Send` but not `Sync`, so the connection
/// sits behind a [`Mutex`]: every method locks it for the duration of
/// the call, which makes `Store` itself `Send + Sync` and shareable
/// across threads (for example behind an `Arc` on a blocking thread)
/// while preserving single-writer semantics in-process — concurrent
/// calls are serialised, never interleaved on the connection. The
/// single-writing-*process* assumption for the audit chain still
/// applies across processes (see the module docs).
pub struct Store {
    conn: Arc<Mutex<Connection>>,
    audit_queue: Option<AuditQueue>,
}

/// FIFO queue feeding the background audit writer (see
/// [`Store::append_audit_queued`]). The writer thread owns a clone of
/// the connection arc and appends queued rows in enqueue order, so the
/// hash chain stays single-writer and internally ordered even though
/// the rows are written off the caller's path.
struct AuditQueue {
    tx: mpsc::Sender<AuditMsg>,
    handle: Option<std::thread::JoinHandle<()>>,
    /// First writer/fallback failure since the last flush, shared with
    /// the writer thread. `flush_audit_queue` consumes (takes) it, so
    /// the first flush/verify after a failure reports it fail-closed.
    error: Arc<Mutex<Option<String>>>,
}

enum AuditMsg {
    Row {
        action: String,
        detail: String,
        created_at: i64,
    },
    Flush(mpsc::Sender<()>),
}

impl Store {
    /// Opens (or creates) the database at `path` and applies the schema.
    ///
    /// # Errors
    ///
    /// Returns [`StoreError::Io`] when the parent directory cannot be created
    /// and [`StoreError::Sql`] when the file cannot be opened or the schema
    /// cannot be applied.
    pub fn open(path: &Path) -> Result<Self, StoreError> {
        if let Some(parent) = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
        {
            std::fs::create_dir_all(parent).map_err(|err| StoreError::Io(err.to_string()))?;
        }
        let conn = Connection::open(path).map_err(sql)?;
        Self::from_connection(conn)
    }

    /// Opens an empty in-memory database with the schema applied.
    ///
    /// # Errors
    ///
    /// Returns [`StoreError::Sql`] when SQLite cannot create the database or
    /// the schema cannot be applied.
    pub fn open_in_memory() -> Result<Self, StoreError> {
        let conn = Connection::open_in_memory().map_err(sql)?;
        Self::from_connection(conn)
    }

    fn from_connection(conn: Connection) -> Result<Self, StoreError> {
        let conn = Arc::new(Mutex::new(conn));
        conn.lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .execute_batch(SCHEMA)
            .map_err(sql)?;
        let audit_queue = spawn_audit_writer(Arc::clone(&conn));
        Ok(Self { conn, audit_queue })
    }

    /// Locks the connection for one operation, recovering the inner
    /// value if a previous holder panicked while holding the lock.
    fn lock(&self) -> MutexGuard<'_, Connection> {
        self.conn
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Returns a guard on the underlying connection for crate-internal
    /// modules. The guard serialises against every other store access
    /// while held; callers must not hold it across calls that lock the
    /// store again (the mutex is not re-entrant).
    ///
    /// Not part of the public API: the crate keeps `rusqlite` types out of its
    /// surface so the storage engine stays an implementation detail.
    pub(crate) fn connection(&self) -> MutexGuard<'_, Connection> {
        self.lock()
    }

    /// Stores `value` under `key`, replacing any existing value.
    ///
    /// # Errors
    ///
    /// Returns [`StoreError::Sql`] when the write fails.
    pub fn set_meta(&self, key: &str, value: &str) -> Result<(), StoreError> {
        self.lock()
            .execute(
                "INSERT INTO meta (key, value) VALUES (?1, ?2) \
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                params![key, value],
            )
            .map_err(sql)?;
        Ok(())
    }

    /// Returns the value stored under `key`, or `None` when it is unset.
    ///
    /// # Errors
    ///
    /// Returns [`StoreError::Sql`] when the read fails.
    pub fn get_meta(&self, key: &str) -> Result<Option<String>, StoreError> {
        self.lock()
            .query_row(
                "SELECT value FROM meta WHERE key = ?1",
                params![key],
                |row| row.get::<_, String>(0),
            )
            .optional()
            .map_err(sql)
    }

    /// Deletes `key`, returning `true` when a value was present.
    ///
    /// # Errors
    ///
    /// Returns [`StoreError::Sql`] when the delete fails.
    pub fn delete_meta(&self, key: &str) -> Result<bool, StoreError> {
        let removed = self
            .lock()
            .execute("DELETE FROM meta WHERE key = ?1", params![key])
            .map_err(sql)?;
        Ok(removed > 0)
    }

    /// Adds a bookmark and returns its row identifier.
    ///
    /// Duplicate paths are allowed: the same folder may be bookmarked under two
    /// labels.
    ///
    /// # Errors
    ///
    /// Returns [`StoreError::Sql`] when the insert fails and [`StoreError::Io`]
    /// when the system clock cannot be read.
    pub fn add_bookmark(&self, path: &str, label: &str) -> Result<i64, StoreError> {
        let created_at = unix_now()?;
        let conn = self.lock();
        conn.execute(
            "INSERT INTO bookmarks (path, label, created_at) VALUES (?1, ?2, ?3)",
            params![path, label, created_at],
        )
        .map_err(sql)?;
        Ok(conn.last_insert_rowid())
    }

    /// Returns every bookmark in insertion order.
    ///
    /// # Errors
    ///
    /// Returns [`StoreError::Sql`] when the query fails.
    pub fn list_bookmarks(&self) -> Result<Vec<Bookmark>, StoreError> {
        let conn = self.lock();
        let mut stmt = conn
            .prepare("SELECT id, path, label, created_at FROM bookmarks ORDER BY id")
            .map_err(sql)?;
        let rows = stmt
            .query_map([], |row| {
                Ok(Bookmark {
                    id: row.get(0)?,
                    path: row.get(1)?,
                    label: row.get(2)?,
                    created_at: row.get(3)?,
                })
            })
            .map_err(sql)?;

        let mut bookmarks = Vec::new();
        for row in rows {
            bookmarks.push(row.map_err(sql)?);
        }
        Ok(bookmarks)
    }

    /// Pins a storage root by its storage key (see
    /// `RootId::as_storage_key`), recording the pin time in Unix
    /// seconds.
    ///
    /// Pinning an already pinned root is a no-op: the original
    /// `pinned_at` is preserved, so a re-pin never reorders the
    /// pinned set.
    ///
    /// # Errors
    ///
    /// Returns [`StoreError::Sql`] when the insert fails and
    /// [`StoreError::Io`] when the system clock cannot be read.
    pub fn pin_root(&self, root_id: &str) -> Result<(), StoreError> {
        let pinned_at = unix_now()?;
        self.lock()
            .execute(
                "INSERT INTO root_pins (root_id, pinned_at) VALUES (?1, ?2) \
                 ON CONFLICT(root_id) DO NOTHING",
                params![root_id, pinned_at],
            )
            .map_err(sql)?;
        Ok(())
    }

    /// Removes the pin for `root_id`, returning `true` when a pin was
    /// present.
    ///
    /// # Errors
    ///
    /// Returns [`StoreError::Sql`] when the delete fails.
    pub fn unpin_root(&self, root_id: &str) -> Result<bool, StoreError> {
        let removed = self
            .lock()
            .execute("DELETE FROM root_pins WHERE root_id = ?1", params![root_id])
            .map_err(sql)?;
        Ok(removed > 0)
    }

    /// Returns every pinned root storage key, oldest pin first.
    ///
    /// Pins recorded in the same second are tie-broken by storage
    /// key, so the order is always deterministic.
    ///
    /// # Errors
    ///
    /// Returns [`StoreError::Sql`] when the query fails.
    pub fn pinned_roots(&self) -> Result<Vec<String>, StoreError> {
        let conn = self.lock();
        let mut stmt = conn
            .prepare("SELECT root_id FROM root_pins ORDER BY pinned_at ASC, root_id ASC")
            .map_err(sql)?;
        let rows = stmt
            .query_map([], |row| row.get::<_, String>(0))
            .map_err(sql)?;

        let mut pinned = Vec::new();
        for row in rows {
            pinned.push(row.map_err(sql)?);
        }
        Ok(pinned)
    }

    /// Saves a network location under its URI, recorded with the
    /// current time in Unix seconds.
    ///
    /// Saving is an idempotent upsert keyed by `uri`: saving the same
    /// URI again updates its `label` but preserves the original
    /// `added_at`, so a relabel never reorders
    /// [`Store::list_network_locations`]. The URI is stored verbatim
    /// as opaque user data; no scheme validation or protocol contact
    /// happens here (see `roots::network_location_entries` for how a
    /// stored URI becomes a catalogue entry).
    ///
    /// # Errors
    ///
    /// Returns [`StoreError::Sql`] when the insert fails and
    /// [`StoreError::Io`] when the system clock cannot be read.
    pub fn add_network_location(&self, uri: &str, label: &str) -> Result<(), StoreError> {
        let added_at = unix_now()?;
        self.lock()
            .execute(
                "INSERT INTO network_locations (uri, label, added_at) VALUES (?1, ?2, ?3) \
                 ON CONFLICT(uri) DO UPDATE SET label = excluded.label",
                params![uri, label, added_at],
            )
            .map_err(sql)?;
        Ok(())
    }

    /// Removes the saved network location for `uri`, returning `true`
    /// when a location was present.
    ///
    /// # Errors
    ///
    /// Returns [`StoreError::Sql`] when the delete fails.
    pub fn remove_network_location(&self, uri: &str) -> Result<bool, StoreError> {
        let removed = self
            .lock()
            .execute("DELETE FROM network_locations WHERE uri = ?1", params![uri])
            .map_err(sql)?;
        Ok(removed > 0)
    }

    /// Returns every saved network location, oldest first.
    ///
    /// Locations saved in the same second are tie-broken by URI, so
    /// the order is always deterministic.
    ///
    /// # Errors
    ///
    /// Returns [`StoreError::Sql`] when the query fails.
    pub fn list_network_locations(&self) -> Result<Vec<NetworkLocation>, StoreError> {
        let conn = self.lock();
        let mut stmt = conn
            .prepare(
                "SELECT uri, label FROM network_locations \
                 ORDER BY added_at ASC, uri ASC",
            )
            .map_err(sql)?;
        let rows = stmt
            .query_map([], |row| {
                Ok(NetworkLocation {
                    uri: row.get(0)?,
                    label: row.get(1)?,
                })
            })
            .map_err(sql)?;

        let mut locations = Vec::new();
        for row in rows {
            locations.push(row.map_err(sql)?);
        }
        Ok(locations)
    }

    /// Appends an audit row and returns its identifier.
    ///
    /// The row is chained to the current tail; reading the tail and
    /// inserting happen under one lock acquisition, so concurrent
    /// in-process appends cannot fork the chain. Across processes this
    /// store must still be the sole writer (see the module docs).
    ///
    /// # Errors
    ///
    /// Returns [`StoreError::Sql`] when the tail cannot be read or the insert
    /// fails, and [`StoreError::Io`] when the system clock cannot be read.
    pub fn append_audit(&self, action: &str, detail: &str) -> Result<i64, StoreError> {
        let created_at = unix_now()?;
        self.append_audit_at(action, detail, created_at)
    }

    fn append_audit_at(
        &self,
        action: &str,
        detail: &str,
        created_at: i64,
    ) -> Result<i64, StoreError> {
        let conn = self.lock();
        append_audit_conn(&conn, action, detail, created_at)
    }

    /// Queues an audit row on the FIFO audit writer instead of
    /// appending synchronously, returning immediately. Rows land in
    /// enqueue order (single writer thread, same connection lock and
    /// hash chain as [`Store::append_audit`]) and are flushed
    /// deterministically before [`Store::verify_audit_chain`], on
    /// [`Store::flush_audit_queue`], and as the store is dropped.
    ///
    /// This is for observability rows whose writers must not stall on
    /// the commit (extension-hook decisions): a process death before
    /// the flush loses queued rows. Synchronous callers that need a
    /// row durable before proceeding keep using
    /// [`Store::append_audit`]; grant/revoke writes never take this
    /// path. Falls back to a synchronous append when no writer thread
    /// could be spawned or the writer channel is disconnected; writer
    /// failures are recorded and surfaced by
    /// [`Store::flush_audit_queue`] / [`Store::verify_audit_chain`]
    /// instead of being swallowed.
    pub fn append_audit_queued(&self, action: &str, detail: &str) {
        let created_at = match unix_now() {
            Ok(created_at) => created_at,
            Err(error) => {
                if let Some(queue) = &self.audit_queue {
                    record_audit_error(&queue.error, error.to_string());
                }
                return;
            }
        };
        match &self.audit_queue {
            Some(queue) => {
                let row = AuditMsg::Row {
                    action: action.to_owned(),
                    detail: detail.to_owned(),
                    created_at,
                };
                if queue.tx.send(row).is_err() {
                    // Writer thread gone: never drop the row silently —
                    // append synchronously (same fallback as a missing
                    // writer) and record the failure for flush/verify.
                    if let Err(error) = self.append_audit_at(action, detail, created_at) {
                        record_audit_error(&queue.error, error.to_string());
                    }
                }
            }
            None => {
                let _ = self.append_audit_at(action, detail, created_at);
            }
        }
    }

    /// Blocks until every audit row queued so far has been appended
    /// (FIFO barrier).
    ///
    /// Returns `Err` when the writer thread is gone, or when the
    /// writer recorded a failure since the last flush (the recorded
    /// error is consumed by the flush that reports it). With no
    /// writer thread running there is nothing outstanding — queued
    /// appends already fell back to the synchronous path — so this
    /// is `Ok`.
    pub fn flush_audit_queue(&self) -> Result<(), StoreError> {
        let Some(queue) = &self.audit_queue else {
            return Ok(());
        };
        let (ack_tx, ack_rx) = mpsc::channel();
        queue
            .tx
            .send(AuditMsg::Flush(ack_tx))
            .map_err(|_| unavailable_writer())?;
        ack_rx.recv().map_err(|_| unavailable_writer())?;
        let mut slot = queue
            .error
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        match slot.take() {
            Some(message) => Err(StoreError::Io(message)),
            None => Ok(()),
        }
    }

    /// Recomputes the audit chain and reports whether it is intact.
    ///
    /// An empty chain is valid. Any mismatch, and any query failure, returns
    /// `false`: verification fails closed, so a database that cannot be read is
    /// never reported as trustworthy.
    pub fn verify_audit_chain(&self) -> bool {
        // Queued rows are part of the chain once flushed; verify only
        // ever reports over committed rows, never a partial queue. A
        // flush failure (dead writer, recorded append error) fails
        // verification closed rather than passing over a partial chain.
        if self.flush_audit_queue().is_err() {
            return false;
        }
        self.verify_audit_chain_inner().unwrap_or(false)
    }

    fn verify_audit_chain_inner(&self) -> Result<bool, StoreError> {
        let conn = self.lock();
        let mut stmt = conn
            .prepare("SELECT prev_hash, hash, action, detail, created_at FROM audit ORDER BY id")
            .map_err(sql)?;
        let mut rows = stmt.query([]).map_err(sql)?;

        let mut expected_prev = GENESIS_PREV_HASH.to_owned();
        while let Some(row) = rows.next().map_err(sql)? {
            let prev_hash: String = row.get(0).map_err(sql)?;
            let hash: String = row.get(1).map_err(sql)?;
            let action: String = row.get(2).map_err(sql)?;
            let detail: String = row.get(3).map_err(sql)?;
            let created_at: i64 = row.get(4).map_err(sql)?;

            if prev_hash != expected_prev {
                return Ok(false);
            }
            if hash != audit_hash(&prev_hash, &action, &detail, created_at) {
                return Ok(false);
            }
            expected_prev = hash;
        }
        Ok(true)
    }
}

/// Spawns the FIFO audit writer for `conn`. Returns `None` when the
/// thread cannot be spawned; queued appends then fall back to the
/// synchronous path in [`Store::append_audit_queued`].
fn spawn_audit_writer(conn: Arc<Mutex<Connection>>) -> Option<AuditQueue> {
    let (tx, rx) = mpsc::channel::<AuditMsg>();
    let error: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    let handle = std::thread::Builder::new()
        .name("sovera-audit-writer".to_owned())
        .spawn({
            let error = Arc::clone(&error);
            move || {
                while let Ok(message) = rx.recv() {
                    match message {
                        AuditMsg::Row {
                            action,
                            detail,
                            created_at,
                        } => {
                            let conn = conn.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                            if let Err(write_error) =
                                append_audit_conn(&conn, &action, &detail, created_at)
                            {
                                record_audit_error(&error, write_error.to_string());
                            }
                        }
                        AuditMsg::Flush(ack) => {
                            let _ = ack.send(());
                        }
                    }
                }
            }
        })
        .ok()?;
    Some(AuditQueue {
        tx,
        handle: Some(handle),
        error,
    })
}

/// Appends one audit row on an already-locked connection, chaining to
/// the current head hash read under the same lock.
fn append_audit_conn(
    conn: &Connection,
    action: &str,
    detail: &str,
    created_at: i64,
) -> Result<i64, StoreError> {
    let prev_hash = last_audit_hash(conn)?;
    let hash = audit_hash(&prev_hash, action, detail, created_at);
    conn.execute(
        "INSERT INTO audit (prev_hash, hash, action, detail, created_at) \
         VALUES (?1, ?2, ?3, ?4, ?5)",
        params![prev_hash, hash, action, detail, created_at],
    )
    .map_err(sql)?;
    Ok(conn.last_insert_rowid())
}

impl Drop for Store {
    /// Drains queued audit rows through the writer thread (channel
    /// close still delivers already-queued rows in order) and joins
    /// it, so a clean shutdown loses nothing that was queued.
    fn drop(&mut self) {
        if let Some(queue) = self.audit_queue.take() {
            let AuditQueue {
                tx,
                handle,
                error: _,
            } = queue;
            drop(tx);
            if let Some(handle) = handle {
                let _ = handle.join();
            }
        }
    }
}

/// Records the first queued-audit failure in a writer error slot;
/// later failures do not overwrite it (the first is the one a flush
/// reports).
fn record_audit_error(slot: &Mutex<Option<String>>, message: String) {
    let mut slot = slot.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    if slot.is_none() {
        *slot = Some(message);
    }
}

/// Builds the writer-unavailable error returned by
/// [`Store::flush_audit_queue`] when the writer thread is gone.
fn unavailable_writer() -> StoreError {
    StoreError::Io("audit writer unavailable".to_owned())
}

/// Returns the current audit tail hash on an already-locked connection,
/// or the genesis hash when the chain is empty. Split out as a free
/// helper so [`Store::append_audit`] can read the tail and insert under
/// a single lock acquisition (the store mutex is not re-entrant).
fn last_audit_hash(conn: &Connection) -> Result<String, StoreError> {
    let found: Option<String> = conn
        .query_row(
            "SELECT hash FROM audit ORDER BY id DESC LIMIT 1",
            [],
            |row| row.get::<_, String>(0),
        )
        .optional()
        .map_err(sql)?;
    Ok(found.unwrap_or_else(|| GENESIS_PREV_HASH.to_owned()))
}

/// Computes the chained hash for one audit row.
fn audit_hash(prev_hash: &str, action: &str, detail: &str, created_at: i64) -> String {
    let created_at = created_at.to_string();
    let mut material =
        String::with_capacity(prev_hash.len() + action.len() + detail.len() + created_at.len());
    material.push_str(prev_hash);
    material.push_str(action);
    material.push_str(detail);
    material.push_str(&created_at);

    let digest = Sha256::digest(material.as_bytes());
    hex_lower(digest.as_slice())
}

/// Renders bytes as lowercase hexadecimal.
fn hex_lower(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";

    let mut out = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        out.push(HEX[usize::from(byte >> 4)] as char);
        out.push(HEX[usize::from(byte & 0x0f)] as char);
    }
    out
}

/// Returns the current time in Unix seconds.
pub(crate) fn unix_now() -> Result<i64, StoreError> {
    let elapsed = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|err| StoreError::Io(format!("system clock is before the Unix epoch: {err}")))?;
    i64::try_from(elapsed.as_secs())
        .map_err(|err| StoreError::Io(format!("system clock is out of range: {err}")))
}

/// Narrows a SQLite error to a [`StoreError`].
///
/// Crate-internal so sibling modules can map their own statements without
/// repeating the string conversion or leaking `rusqlite` into the public API.
pub(crate) fn sql(err: rusqlite::Error) -> StoreError {
    StoreError::Sql(err.to_string())
}

#[cfg(test)]
mod tests {
    use super::{AuditQueue, GENESIS_PREV_HASH, Store};

    #[test]
    fn genesis_hash_is_sixty_four_zeros() {
        assert_eq!(GENESIS_PREV_HASH.len(), 64);
        assert!(GENESIS_PREV_HASH.chars().all(|c| c == '0'));
    }

    #[test]
    fn meta_round_trips_and_missing_keys_are_none() {
        let store = Store::open_in_memory().expect("open store");

        assert_eq!(store.get_meta("first_run").expect("read unset key"), None);

        store.set_meta("first_run", "done").expect("write meta");
        assert_eq!(
            store.get_meta("first_run").expect("read meta"),
            Some("done".to_owned())
        );

        store
            .set_meta("first_run", "skipped")
            .expect("overwrite meta");
        assert_eq!(
            store.get_meta("first_run").expect("read overwritten meta"),
            Some("skipped".to_owned())
        );

        assert!(store.delete_meta("first_run").expect("delete meta"));
        assert_eq!(store.get_meta("first_run").expect("read deleted key"), None);
        assert!(
            !store
                .delete_meta("first_run")
                .expect("second delete is a no-op")
        );
    }

    #[test]
    fn bookmarks_are_listed_in_insertion_order() {
        let store = Store::open_in_memory().expect("open store");

        let first = store.add_bookmark("/home/sam", "Home").expect("add first");
        let second = store
            .add_bookmark("/home/sam/Downloads", "Downloads")
            .expect("add second");

        assert!(second > first, "identifiers must increase");

        let bookmarks = store.list_bookmarks().expect("list bookmarks");
        assert_eq!(bookmarks.len(), 2);
        assert_eq!(bookmarks[0].id, first);
        assert_eq!(bookmarks[0].path, "/home/sam");
        assert_eq!(bookmarks[0].label, "Home");
        assert_eq!(bookmarks[1].id, second);
        assert_eq!(bookmarks[1].label, "Downloads");
        assert!(bookmarks[0].created_at > 0);
    }

    #[test]
    fn root_pins_round_trip_and_unpin() {
        let store = Store::open_in_memory().expect("open store");

        assert!(store.pinned_roots().expect("list empty pins").is_empty());

        store.pin_root("home").expect("pin home");
        store.pin_root("volume:/mnt/data").expect("pin volume");
        // Re-pinning is idempotent: one row per root, never a duplicate.
        store.pin_root("home").expect("re-pin home");

        let mut pinned = store.pinned_roots().expect("list pins");
        pinned.sort();
        assert_eq!(pinned, vec!["home", "volume:/mnt/data"]);

        assert!(store.unpin_root("home").expect("unpin home"));
        assert!(
            !store.unpin_root("home").expect("second unpin is a no-op"),
            "unpinning an absent root reports false"
        );
        assert_eq!(
            store.pinned_roots().expect("list remaining pins"),
            vec!["volume:/mnt/data"]
        );
    }

    #[test]
    fn network_locations_round_trip_relabel_and_remove() {
        let store = Store::open_in_memory().expect("open store");

        assert!(
            store
                .list_network_locations()
                .expect("list empty locations")
                .is_empty()
        );

        // Insert in URI order as well as time order, so the expected
        // list order below is the same whether or not the two saves
        // land in the same second (`added_at ASC, uri ASC`).
        store
            .add_network_location("file:///srv/shared", "Shared")
            .expect("add file location");
        store
            .add_network_location("smb://server/share", "Server share")
            .expect("add smb location");

        let added_at: i64 = {
            let conn = store.lock();
            conn.query_row(
                "SELECT added_at FROM network_locations WHERE uri = ?1",
                rusqlite::params!["file:///srv/shared"],
                |row| row.get(0),
            )
            .expect("read added_at")
        };
        assert!(added_at > 0);

        let locations = store.list_network_locations().expect("list locations");
        assert_eq!(locations.len(), 2);
        assert_eq!(locations[0].uri, "file:///srv/shared");
        assert_eq!(locations[0].label, "Shared");
        assert_eq!(locations[1].uri, "smb://server/share");
        assert_eq!(locations[1].label, "Server share");

        // Re-adding the same URI is an idempotent relabel: one row,
        // the new label, and the original `added_at` preserved.
        store
            .add_network_location("file:///srv/shared", "Shared folder")
            .expect("relabel file location");
        let relabelled_at: i64 = {
            let conn = store.lock();
            conn.query_row(
                "SELECT added_at FROM network_locations WHERE uri = ?1",
                rusqlite::params!["file:///srv/shared"],
                |row| row.get(0),
            )
            .expect("read relabelled added_at")
        };
        assert_eq!(relabelled_at, added_at, "relabel must preserve added_at");

        let locations = store.list_network_locations().expect("list relabelled");
        assert_eq!(locations.len(), 2, "relabel must not duplicate the row");
        assert_eq!(locations[0].uri, "file:///srv/shared");
        assert_eq!(locations[0].label, "Shared folder");
        assert_eq!(locations[1].uri, "smb://server/share");

        assert!(
            store
                .remove_network_location("smb://server/share")
                .expect("remove smb location")
        );
        assert!(
            !store
                .remove_network_location("smb://server/share")
                .expect("second remove is a no-op"),
            "removing an absent location reports false"
        );
        let locations = store.list_network_locations().expect("list remaining");
        assert_eq!(locations.len(), 1);
        assert_eq!(locations[0].uri, "file:///srv/shared");
    }

    #[test]
    fn empty_audit_chain_verifies() {
        let store = Store::open_in_memory().expect("open store");

        assert!(store.verify_audit_chain());
    }

    #[test]
    fn audit_chain_verifies_after_appends() {
        let store = Store::open_in_memory().expect("open store");

        store
            .append_audit("grant.add", "fs.read /home/sam/**")
            .expect("append one");
        store
            .append_audit("deny", "fs.write /etc")
            .expect("append two");
        store
            .append_audit("ext.load.native", "sample")
            .expect("append three");

        assert!(store.verify_audit_chain());
    }

    #[test]
    fn tampering_breaks_the_audit_chain() {
        let dir = tempfile::tempdir().expect("create temp dir");
        let path = dir.path().join("state.db");
        let store = Store::open(&path).expect("open store");

        store
            .append_audit("grant.add", "fs.read /home/sam/**")
            .expect("append one");
        store
            .append_audit("deny", "fs.write /etc")
            .expect("append two");
        assert!(store.verify_audit_chain());

        {
            let tamper = rusqlite::Connection::open(&path).expect("open second connection");
            tamper
                .execute("UPDATE audit SET detail = 'tampered' WHERE id = 1", [])
                .expect("tamper audit row");
        }

        assert!(!store.verify_audit_chain());
    }

    #[test]
    fn queued_writer_failure_surfaces_in_flush_and_verify() {
        let store = Store::open_in_memory().expect("open store");
        store.append_audit("genesis", "row").expect("append row");

        // Break the writer's INSERTs: queued rows can no longer land.
        {
            let conn = store.lock();
            conn.execute("DROP TABLE audit", [])
                .expect("drop audit table");
        }
        store.append_audit_queued("queued", "row");

        assert!(
            store.flush_audit_queue().is_err(),
            "writer failure must surface on flush"
        );
        assert!(
            !store.verify_audit_chain(),
            "a failed queued append must not pass verification"
        );
    }

    #[test]
    fn queued_append_falls_back_synchronously_without_writer() {
        let mut store = Store::open_in_memory().expect("open store");

        // Simulate a store whose writer thread never spawned (or died
        // and was removed): queued appends take the synchronous path.
        let queue = store.audit_queue.take().expect("writer queue");
        let AuditQueue {
            tx,
            handle,
            error: _,
        } = queue;
        drop(tx);
        if let Some(handle) = handle {
            handle.join().expect("writer exits");
        }

        store.append_audit_queued("fallback", "row");

        let count: i64 = store
            .lock()
            .query_row("SELECT COUNT(*) FROM audit", [], |row| row.get(0))
            .expect("count audit rows");
        assert_eq!(count, 1, "fallback append must land synchronously");
        assert!(store.verify_audit_chain());
    }
}
