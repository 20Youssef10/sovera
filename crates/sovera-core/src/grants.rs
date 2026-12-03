// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

//! Capability grant store v0, backed by [`Store`].
//!
//! This is Layer 2 of the capability model: user-facing, revocable grants on
//! path scopes. Faces and extension hosts call [`GrantStore::check`] before
//! they act; Layer 1 (the core facade) and Layer 3 (extension manifests) sit
//! outside this module. A missing grant is a denial, never an implicit allow.
//!
//! Grant changes are not audited here. Callers that need a hash-chained
//! record can reach the backing store through [`GrantStore::store`] and append
//! an entry with [`Store::append_audit`].

use std::fmt;
use std::path::Path;
use std::str::FromStr;

use rusqlite::params;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::store::{Store, StoreError, sql, unix_now};

const SCHEMA: &str = "\
CREATE TABLE IF NOT EXISTS grants (
    capability TEXT NOT NULL,
    scope      TEXT NOT NULL,
    granted_at INTEGER NOT NULL,
    PRIMARY KEY (capability, scope)
);";

/// Scope that grants access to every path.
const WILDCARD_ALL: &str = "*";

/// A permission a face or extension may hold.
///
/// The wire and database spelling is the dotted form used by the capability
/// model, for example `fs.read`; the serde representation matches
/// [`Capability::as_str`] exactly.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Capability {
    /// Read files and list directories.
    #[serde(rename = "fs.read")]
    FsRead,
    /// Create, modify and delete files.
    #[serde(rename = "fs.write")]
    FsWrite,
    /// Send files to the platform trash.
    #[serde(rename = "fs.trash")]
    FsTrash,
    /// Add, remove and reconfigure mounts.
    #[serde(rename = "mount.manage")]
    MountManage,
    /// Make network requests; extensions only.
    #[serde(rename = "net.fetch")]
    NetFetch,
    /// Use entries from the credential store.
    #[serde(rename = "secrets.use")]
    SecretsUse,
    /// Load a native extension library.
    #[serde(rename = "ext.load.native")]
    ExtLoadNative,
}

impl Capability {
    /// Returns the stable dotted name of this capability.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::FsRead => "fs.read",
            Self::FsWrite => "fs.write",
            Self::FsTrash => "fs.trash",
            Self::MountManage => "mount.manage",
            Self::NetFetch => "net.fetch",
            Self::SecretsUse => "secrets.use",
            Self::ExtLoadNative => "ext.load.native",
        }
    }
}

impl fmt::Display for Capability {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for Capability {
    type Err = GrantError;

    /// Parses a dotted capability name.
    ///
    /// # Errors
    ///
    /// Returns [`GrantError::UnknownCapability`] when `text` is not one of the
    /// names returned by [`Capability::as_str`].
    fn from_str(text: &str) -> Result<Self, Self::Err> {
        match text {
            "fs.read" => Ok(Self::FsRead),
            "fs.write" => Ok(Self::FsWrite),
            "fs.trash" => Ok(Self::FsTrash),
            "mount.manage" => Ok(Self::MountManage),
            "net.fetch" => Ok(Self::NetFetch),
            "secrets.use" => Ok(Self::SecretsUse),
            "ext.load.native" => Ok(Self::ExtLoadNative),
            other => Err(GrantError::UnknownCapability(other.to_owned())),
        }
    }
}

/// A single stored, revocable permission.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Grant {
    /// Capability that was granted.
    pub capability: Capability,
    /// Scope it was granted on, as written by the user.
    pub scope: String,
    /// Grant time in Unix seconds.
    pub granted_at: i64,
}

/// Errors produced by the grant store.
#[derive(Debug, Error)]
pub enum GrantError {
    /// The backing state store failed.
    #[error(transparent)]
    Store(#[from] StoreError),
    /// A capability name was not recognised, for example while reading a row
    /// written by a newer build or parsing user input.
    #[error("unknown capability: {0}")]
    UnknownCapability(String),
}

/// SQLite-backed grant store.
pub struct GrantStore {
    store: Store,
}

impl GrantStore {
    /// Opens (or creates) the grant table in the database at `path`.
    ///
    /// Parent directories are created by [`Store::open`].
    ///
    /// # Errors
    ///
    /// Returns [`GrantError::Store`] when the database or table cannot be
    /// created.
    pub fn open(path: &Path) -> Result<Self, GrantError> {
        Self::from_store(Store::open(path)?)
    }

    /// Opens an empty in-memory grant store.
    ///
    /// # Errors
    ///
    /// Returns [`GrantError::Store`] when SQLite cannot create the database or
    /// the table.
    pub fn open_in_memory() -> Result<Self, GrantError> {
        Self::from_store(Store::open_in_memory()?)
    }

    fn from_store(store: Store) -> Result<Self, GrantError> {
        store.connection().execute_batch(SCHEMA).map_err(sql)?;
        Ok(Self { store })
    }

    /// Returns the backing state store, for example to append an audit entry.
    pub fn store(&self) -> &Store {
        &self.store
    }

    /// Grants `capability` on `scope`.
    ///
    /// Re-granting an existing pair is a no-op: the original `granted_at` is
    /// preserved so the record continues to describe when access was first
    /// given.
    ///
    /// # Errors
    ///
    /// Returns [`GrantError::Store`] when the insert fails or the system clock
    /// cannot be read.
    pub fn grant(&self, capability: Capability, scope: &str) -> Result<(), GrantError> {
        self.store
            .connection()
            .execute(
                "INSERT INTO grants (capability, scope, granted_at) VALUES (?1, ?2, ?3) \
                 ON CONFLICT(capability, scope) DO NOTHING",
                params![capability.as_str(), scope, unix_now()?],
            )
            .map_err(sql)?;
        Ok(())
    }

    /// Revokes `capability` on exactly `scope`.
    ///
    /// Returns `true` when a grant was removed and `false` when no such pair
    /// existed. Other scopes for the same capability are untouched.
    ///
    /// # Errors
    ///
    /// Returns [`GrantError::Store`] when the delete fails.
    pub fn revoke(&self, capability: Capability, scope: &str) -> Result<bool, GrantError> {
        let removed = self
            .store
            .connection()
            .execute(
                "DELETE FROM grants WHERE capability = ?1 AND scope = ?2",
                params![capability.as_str(), scope],
            )
            .map_err(sql)?;
        Ok(removed > 0)
    }

    /// Lists every grant, ordered by capability then scope.
    ///
    /// # Errors
    ///
    /// Returns [`GrantError::Store`] when the query fails and
    /// [`GrantError::UnknownCapability`] when a stored capability name is not
    /// recognised by this build.
    pub fn list(&self) -> Result<Vec<Grant>, GrantError> {
        let conn = self.store.connection();
        let mut stmt = conn
            .prepare("SELECT capability, scope, granted_at FROM grants ORDER BY capability, scope")
            .map_err(sql)?;
        let rows = stmt
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, i64>(2)?,
                ))
            })
            .map_err(sql)?;

        let mut grants = Vec::new();
        for row in rows {
            let (name, scope, granted_at) = row.map_err(sql)?;
            grants.push(Grant {
                capability: Capability::from_str(&name)?,
                scope,
                granted_at,
            });
        }
        Ok(grants)
    }

    /// Reports whether `capability` is granted for `path`.
    ///
    /// Scopes are compared as written, with no normalisation: callers must
    /// pass a normalised path (as produced by [`sovera_vfs::VfsPath`]) and a
    /// scope in the same form. See [`scope_matches`] for the matching rule.
    /// Deny by default: no matching grant means `false`.
    ///
    /// # Errors
    ///
    /// Returns [`GrantError::Store`] when the query fails.
    pub fn check(&self, capability: Capability, path: &str) -> Result<bool, GrantError> {
        let conn = self.store.connection();
        let mut stmt = conn
            .prepare("SELECT scope FROM grants WHERE capability = ?1")
            .map_err(sql)?;
        let rows = stmt
            .query_map(params![capability.as_str()], |row| row.get::<_, String>(0))
            .map_err(sql)?;

        let mut scopes = Vec::new();
        for row in rows {
            scopes.push(row.map_err(sql)?);
        }
        Ok(scopes.iter().any(|scope| scope_matches(scope, path)))
    }
}

/// Matches a stored `scope` against a normalised `path`.
///
/// The rule, in order:
///
/// 1. `"*"` matches every path.
/// 2. An exact scope matches that path and nothing below it.
/// 3. A scope ending in `"/**"` matches its prefix itself and everything
///    below it, at any depth. `/home/sam/**` matches `/home/sam`,
///    `/home/sam/Downloads` and `/home/sam/Downloads/a.txt`.
/// 4. A scope ending in `"/*"` matches only direct children of its prefix.
///    `/home/sam/*` matches `/home/sam/a.txt` but not
///    `/home/sam/Downloads/a.txt`.
/// 5. Anything else does not match.
///
/// Matching is textual and path-separator aware; it does not touch the
/// filesystem, so a grant on a path that no longer exists still matches.
pub fn scope_matches(scope: &str, path: &str) -> bool {
    if scope == WILDCARD_ALL {
        return true;
    }
    if scope == path {
        return true;
    }
    if let Some(prefix) = scope.strip_suffix("/**") {
        return path == prefix
            || (path.starts_with(prefix) && path[prefix.len()..].starts_with('/'));
    }
    if let Some(prefix) = scope.strip_suffix("/*") {
        let Some(rest) = path.strip_prefix(prefix) else {
            return false;
        };
        let Some(child) = rest.strip_prefix('/') else {
            return false;
        };
        return !child.is_empty() && !child.contains('/');
    }
    false
}

#[cfg(test)]
mod tests {
    use std::str::FromStr;

    use super::{Capability, GrantError, GrantStore, scope_matches};

    #[test]
    fn capability_names_round_trip() {
        let all = [
            (Capability::FsRead, "fs.read"),
            (Capability::FsWrite, "fs.write"),
            (Capability::FsTrash, "fs.trash"),
            (Capability::MountManage, "mount.manage"),
            (Capability::NetFetch, "net.fetch"),
            (Capability::SecretsUse, "secrets.use"),
            (Capability::ExtLoadNative, "ext.load.native"),
        ];

        for (capability, name) in all {
            assert_eq!(capability.as_str(), name);
            assert_eq!(
                Capability::from_str(name).expect("parse capability"),
                capability
            );
            assert_eq!(capability.to_string(), name);
        }
    }

    #[test]
    fn unknown_capability_is_rejected() {
        assert!(matches!(
            Capability::from_str("fs.execute"),
            Err(GrantError::UnknownCapability(_))
        ));
    }

    #[test]
    fn scope_matching_follows_the_documented_rule() {
        assert!(scope_matches("*", "anything/at/all"));
        assert!(scope_matches("/home/sam", "/home/sam"));
        assert!(!scope_matches("/home/sam", "/home/sam/a.txt"));

        assert!(scope_matches("/home/sam/**", "/home/sam"));
        assert!(scope_matches("/home/sam/**", "/home/sam/Downloads"));
        assert!(scope_matches("/home/sam/**", "/home/sam/Downloads/a.txt"));
        assert!(!scope_matches("/home/sam/**", "/home/samantha/a.txt"));

        assert!(scope_matches("/home/sam/*", "/home/sam/a.txt"));
        assert!(!scope_matches("/home/sam/*", "/home/sam/Downloads/a.txt"));
        assert!(!scope_matches("/home/sam/*", "/home/sam"));

        assert!(!scope_matches("/home/sam", "/home/sam/../etc/passwd"));
    }

    #[test]
    fn check_uses_the_stored_scope() {
        let store = GrantStore::open_in_memory().expect("open store");

        store
            .grant(Capability::FsRead, "/home/sam")
            .expect("grant exact");
        assert!(
            store
                .check(Capability::FsRead, "/home/sam")
                .expect("check exact")
        );
        assert!(
            !store
                .check(Capability::FsRead, "/home/sam/a.txt")
                .expect("exact scope must not cover descendants")
        );

        store
            .grant(Capability::FsWrite, "/home/sam/**")
            .expect("grant recursive");
        assert!(
            store
                .check(Capability::FsWrite, "/home/sam/Downloads/a.txt")
                .expect("check recursive")
        );

        store
            .grant(Capability::FsTrash, "/home/sam/*")
            .expect("grant direct child");
        assert!(
            store
                .check(Capability::FsTrash, "/home/sam/a.txt")
                .expect("check direct child")
        );
        assert!(
            !store
                .check(Capability::FsTrash, "/home/sam/Downloads/a.txt")
                .expect("direct child scope must not cover grandchildren")
        );
    }

    #[test]
    fn star_scope_grants_every_path() {
        let store = GrantStore::open_in_memory().expect("open store");
        store
            .grant(Capability::NetFetch, "*")
            .expect("grant wildcard");

        assert!(
            store
                .check(Capability::NetFetch, "https://example.invalid/feed")
                .expect("check wildcard")
        );
    }

    #[test]
    fn missing_capability_is_denied() {
        let store = GrantStore::open_in_memory().expect("open store");
        store
            .grant(Capability::FsRead, "/home/sam/**")
            .expect("grant read");

        assert!(
            !store
                .check(Capability::FsWrite, "/home/sam/a.txt")
                .expect("different capability must be denied")
        );
    }

    #[test]
    fn revoke_removes_only_the_named_grant() {
        let store = GrantStore::open_in_memory().expect("open store");
        store
            .grant(Capability::FsRead, "/home/sam/**")
            .expect("grant first");
        store
            .grant(Capability::FsRead, "/tmp/**")
            .expect("grant second");

        assert!(
            store
                .revoke(Capability::FsRead, "/home/sam/**")
                .expect("revoke first")
        );
        assert!(
            !store
                .check(Capability::FsRead, "/home/sam/a.txt")
                .expect("revoked scope must be denied")
        );
        assert!(
            store
                .check(Capability::FsRead, "/tmp/a.txt")
                .expect("other scope must survive")
        );
        assert!(
            !store
                .revoke(Capability::FsRead, "/home/sam/**")
                .expect("second revoke is a no-op")
        );
    }

    #[test]
    fn list_returns_the_stored_grants() {
        let store = GrantStore::open_in_memory().expect("open store");
        store
            .grant(Capability::FsRead, "/home/sam/**")
            .expect("grant read");
        store
            .grant(Capability::SecretsUse, "sovera/core")
            .expect("grant secrets");

        let grants = store.list().expect("list grants");
        assert_eq!(grants.len(), 2);
        assert_eq!(grants[0].capability, Capability::FsRead);
        assert_eq!(grants[0].scope, "/home/sam/**");
        assert!(grants[0].granted_at > 0);
        assert_eq!(grants[1].capability, Capability::SecretsUse);
        assert_eq!(grants[1].scope, "sovera/core");

        // Granting again must not change the original timestamp.
        store
            .grant(Capability::FsRead, "/home/sam/**")
            .expect("re-grant");
        assert_eq!(store.list().expect("list grants again"), grants);
    }

    #[test]
    fn file_backed_grants_persist_across_reopen() {
        let dir = tempfile::tempdir().expect("create temp dir");
        let path = dir.path().join("grants").join("state.db");

        {
            let store = GrantStore::open(&path).expect("open store");
            store
                .grant(Capability::ExtLoadNative, "/opt/sovera/ext/**")
                .expect("grant native load");
        }

        let reopened = GrantStore::open(&path).expect("reopen store");
        assert!(
            reopened
                .check(Capability::ExtLoadNative, "/opt/sovera/ext/sample.so")
                .expect("check persisted grant")
        );
        assert_eq!(reopened.list().expect("list persisted grants").len(), 1);
    }
}
