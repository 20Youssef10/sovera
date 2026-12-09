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
use std::sync::{Mutex, MutexGuard};
use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::{Connection, OptionalExtension, params};
use sha2::{Digest, Sha256};
use thiserror::Error;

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
    conn: Mutex<Connection>,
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
        let store = Self {
            conn: Mutex::new(conn),
        };
        store.lock().execute_batch(SCHEMA).map_err(sql)?;
        Ok(store)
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
        let conn = self.lock();
        let prev_hash = last_audit_hash(&conn)?;
        let hash = audit_hash(&prev_hash, action, detail, created_at);

        conn.execute(
            "INSERT INTO audit (prev_hash, hash, action, detail, created_at) \
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![prev_hash, hash, action, detail, created_at],
        )
        .map_err(sql)?;
        Ok(conn.last_insert_rowid())
    }

    /// Recomputes the audit chain and reports whether it is intact.
    ///
    /// An empty chain is valid. Any mismatch, and any query failure, returns
    /// `false`: verification fails closed, so a database that cannot be read is
    /// never reported as trustworthy.
    pub fn verify_audit_chain(&self) -> bool {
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
    use super::{GENESIS_PREV_HASH, Store};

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
}
