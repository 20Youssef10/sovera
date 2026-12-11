// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

//! Capability grant store v0, backed by [`Store`].
//!
//! This is Layer 2 of the capability model: user-facing, revocable grants on
//! path scopes. Faces and extension hosts call [`GrantStore::check`] before
//! they act; Layer 1 (the core facade) and Layer 3 (extension manifests) sit
//! outside this module. A missing grant is a denial, never an implicit allow.
//!
//! Since M6 (ADR-0018 D1B/D3) every grant also carries a *subject*: an
//! extension id for per-extension grants, [`CORE_SUBJECT`] for the core faces
//! (the legacy `check`/`grant`/`revoke`/`list` APIs delegate there), or
//! [`WILDCARD_SUBJECT`] (`"*"`) for a grant that applies to every subject.
//! Legacy rows written before per-extension grants existed are migrated to
//! the wildcard subject in one transaction, guarded by `PRAGMA user_version`.
//!
//! Grant changes are not audited here. Callers that need a hash-chained
//! record can reach the backing store through [`GrantStore::store`] and append
//! an entry with [`Store::append_audit`].

use std::fmt;
use std::path::Path;
use std::str::FromStr;

use rusqlite::params;
use serde::{Deserialize, Serialize};
use sovera_vfs::VfsPath;
use thiserror::Error;

use crate::store::{Store, StoreError, sql, unix_now};

const SCHEMA: &str = "\
CREATE TABLE IF NOT EXISTS grants (
    subject    TEXT NOT NULL,
    capability TEXT NOT NULL,
    scope      TEXT NOT NULL,
    granted_at INTEGER NOT NULL,
    PRIMARY KEY (subject, capability, scope)
);";

/// Scope that grants access to every path.
const WILDCARD_ALL: &str = "*";

/// Subject the legacy (pre-M6) grant APIs delegate to: the core faces
/// themselves. Core checks use this subject (ADR-0018 D3).
pub const CORE_SUBJECT: &str = "sovera:core";

/// Subject that matches every requesting subject, like the `"*"` scope but
/// on the subject axis. Rows migrated from the pre-M6 schema land here, so
/// existing access keeps working until a face copies them onto an extension
/// subject (`migrate_wildcard_grants` in `sovera-ext`).
pub const WILDCARD_SUBJECT: &str = "*";

/// `PRAGMA user_version` value stamped once the grants table has the
/// per-subject shape. Guard for the one-transaction migration in
/// [`GrantStore::from_store`]: a database at version 0 with a `subject`
/// column already present (interrupted after the rebuild, before the
/// stamp) is recognised and only re-stamped.
const GRANTS_USER_VERSION: i32 = 1;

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
    /// Who holds the grant: an extension id, [`CORE_SUBJECT`] for the core
    /// faces, or [`WILDCARD_SUBJECT`] for every subject.
    pub subject: String,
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
        ensure_schema(&store)?;
        Ok(Self { store })
    }

    /// Returns the backing state store, for example to append an audit entry.
    pub fn store(&self) -> &Store {
        &self.store
    }

    /// Grants `capability` on `scope` to the core subject ([`CORE_SUBJECT`]);
    /// legacy delegate of [`GrantStore::grant_subject`].
    ///
    /// # Errors
    ///
    /// Returns [`GrantError::Store`] when the insert fails or the system clock
    /// cannot be read.
    pub fn grant(&self, capability: Capability, scope: &str) -> Result<(), GrantError> {
        self.grant_subject(CORE_SUBJECT, capability, scope)
    }

    /// Grants `capability` on `scope` to `subject`.
    ///
    /// Re-granting an existing triple is a no-op: the original `granted_at`
    /// is preserved so the record continues to describe when access was first
    /// given.
    ///
    /// # Errors
    ///
    /// Returns [`GrantError::Store`] when the insert fails or the system clock
    /// cannot be read.
    pub fn grant_subject(
        &self,
        subject: &str,
        capability: Capability,
        scope: &str,
    ) -> Result<(), GrantError> {
        self.store
            .connection()
            .execute(
                "INSERT INTO grants (subject, capability, scope, granted_at) \
                 VALUES (?1, ?2, ?3, ?4) \
                 ON CONFLICT(subject, capability, scope) DO NOTHING",
                params![subject, capability.as_str(), scope, unix_now()?],
            )
            .map_err(sql)?;
        Ok(())
    }

    /// Revokes `capability` on exactly `scope` from the core subject;
    /// legacy delegate of [`GrantStore::revoke_subject`].
    ///
    /// Returns `true` when a grant was removed and `false` when no such pair
    /// existed. Other scopes for the same capability are untouched.
    ///
    /// # Errors
    ///
    /// Returns [`GrantError::Store`] when the delete fails.
    pub fn revoke(&self, capability: Capability, scope: &str) -> Result<bool, GrantError> {
        self.revoke_subject(CORE_SUBJECT, capability, scope)
    }

    /// Revokes `capability` on exactly `scope` from `subject` only; rows for
    /// other subjects (including [`WILDCARD_SUBJECT`]) are untouched.
    ///
    /// Returns `true` when a grant was removed.
    ///
    /// # Errors
    ///
    /// Returns [`GrantError::Store`] when the delete fails.
    pub fn revoke_subject(
        &self,
        subject: &str,
        capability: Capability,
        scope: &str,
    ) -> Result<bool, GrantError> {
        let removed = self.store.connection().execute(
            "DELETE FROM grants WHERE subject = ?1 AND capability = ?2 AND scope = ?3",
            params![subject, capability.as_str(), scope],
        );
        Ok(removed.map_err(sql)? > 0)
    }

    /// Lists every grant held by the core subject ([`CORE_SUBJECT`]),
    /// ordered by capability then scope; legacy delegate of
    /// [`GrantStore::list_subject`]. Wildcard-subject rows are *not*
    /// included — list [`WILDCARD_SUBJECT`] for those.
    ///
    /// # Errors
    ///
    /// Returns [`GrantError::Store`] when the query fails and
    /// [`GrantError::UnknownCapability`] when a stored capability name is not
    /// recognised by this build.
    pub fn list(&self) -> Result<Vec<Grant>, GrantError> {
        self.list_subject(CORE_SUBJECT)
    }

    /// Lists every grant held by exactly `subject` (no wildcard expansion),
    /// ordered by capability then scope.
    ///
    /// # Errors
    ///
    /// Returns [`GrantError::Store`] when the query fails and
    /// [`GrantError::UnknownCapability`] when a stored capability name is not
    /// recognised by this build.
    pub fn list_subject(&self, subject: &str) -> Result<Vec<Grant>, GrantError> {
        let conn = self.store.connection();
        let mut stmt = conn
            .prepare(
                "SELECT subject, capability, scope, granted_at FROM grants \
                 WHERE subject = ?1 ORDER BY capability, scope",
            )
            .map_err(sql)?;
        let rows = stmt
            .query_map(params![subject], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, i64>(3)?,
                ))
            })
            .map_err(sql)?;

        let mut grants = Vec::new();
        for row in rows {
            let (subject, name, scope, granted_at) = row.map_err(sql)?;
            grants.push(Grant {
                subject,
                capability: Capability::from_str(&name)?,
                scope,
                granted_at,
            });
        }
        Ok(grants)
    }

    /// Reports whether `capability` is granted for `path` to the core
    /// subject; legacy delegate of [`GrantStore::check_subject`].
    ///
    /// # Errors
    ///
    /// Returns [`GrantError::Store`] when the query fails.
    pub fn check(&self, capability: Capability, path: &str) -> Result<bool, GrantError> {
        self.check_subject(CORE_SUBJECT, capability, path)
    }

    /// Reports whether `capability` is granted for `path` to `subject`,
    /// either directly (subject rows for exactly `subject`) or via a
    /// [`WILDCARD_SUBJECT`] row.
    ///
    /// Scopes and the requested path are lexically canonicalised before
    /// comparison (see [`canonicalise_path_lexically`] and
    /// [`scope_matches`]), so a path spelled with `.`/`..` segments or a
    /// trailing slash resolves to the same target a caller would open.
    /// Canonicalisation is textual only: it does not resolve symbolic
    /// links, so a path *through* a symlinked directory onto a target
    /// outside every granted prefix can still pass this check. Hosts
    /// that open local paths for an extension must resolve backend
    /// symlinks themselves and check the resolved path (the extension
    /// gateway does); see the residual-risk note on
    /// [`canonicalise_path_lexically`]. Deny by default: no matching
    /// grant means `false`. Rows held by other subjects — including
    /// [`CORE_SUBJECT`] rows when `subject` is an extension id — never
    /// satisfy the check.
    ///
    /// # Errors
    ///
    /// Returns [`GrantError::Store`] when the query fails.
    pub fn check_subject(
        &self,
        subject: &str,
        capability: Capability,
        path: &str,
    ) -> Result<bool, GrantError> {
        let conn = self.store.connection();
        let mut stmt = conn
            .prepare(
                "SELECT scope FROM grants WHERE capability = ?1 \
                 AND (subject = ?2 OR subject = ?3)",
            )
            .map_err(sql)?;
        let rows = stmt
            .query_map(
                params![capability.as_str(), subject, WILDCARD_SUBJECT],
                |row| row.get::<_, String>(0),
            )
            .map_err(sql)?;

        let mut scopes = Vec::new();
        for row in rows {
            scopes.push(row.map_err(sql)?);
        }
        Ok(scopes.iter().any(|scope| scope_matches(scope, path)))
    }
}

/// Creates the grants table at the current shape, or migrates a pre-M6
/// table in place (ADR-0018 D3).
///
/// Guarded by `PRAGMA user_version` plus a `PRAGMA table_info(grants)`
/// inspection, so it is idempotent and resumable: a fresh database gets the
/// current schema; an old-shaped table (no `subject` column) is rebuilt in
/// one transaction — add the column defaulting existing rows to `'*'`, copy
/// into a table whose primary key is `(subject, capability, scope)`, swap —
/// and only then is `user_version` stamped. An interruption rolls the
/// rebuild back; a re-run either finds the old shape again or finds the
/// column present and merely stamps the version.
fn ensure_schema(store: &Store) -> Result<(), GrantError> {
    let mut conn = store.connection();
    let version: i32 = conn
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .map_err(sql)?;
    let table_exists: i64 = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master \
             WHERE type = 'table' AND name = 'grants')",
            [],
            |row| row.get(0),
        )
        .map_err(sql)?;

    if table_exists == 0 {
        conn.execute_batch(SCHEMA).map_err(sql)?;
    } else {
        let has_subject = {
            let mut stmt = conn.prepare("PRAGMA table_info(grants)").map_err(sql)?;
            let names = stmt
                .query_map([], |row| row.get::<_, String>(1))
                .map_err(sql)?;
            let mut found = false;
            for name in names {
                if name.map_err(sql)? == "subject" {
                    found = true;
                }
            }
            found
        };
        if !has_subject {
            let tx = conn.transaction().map_err(sql)?;
            tx.execute_batch(
                "ALTER TABLE grants ADD COLUMN subject TEXT NOT NULL DEFAULT '*'; \
                 CREATE TABLE grants_next ( \
                     subject    TEXT NOT NULL, \
                     capability TEXT NOT NULL, \
                     scope      TEXT NOT NULL, \
                     granted_at INTEGER NOT NULL, \
                     PRIMARY KEY (subject, capability, scope) \
                 ); \
                 INSERT INTO grants_next (subject, capability, scope, granted_at) \
                     SELECT subject, capability, scope, granted_at FROM grants; \
                 DROP TABLE grants; \
                 ALTER TABLE grants_next RENAME TO grants;",
            )
            .map_err(sql)?;
            tx.commit().map_err(sql)?;
        }
    }

    if version < GRANTS_USER_VERSION {
        conn.execute_batch(&format!("PRAGMA user_version = {GRANTS_USER_VERSION};"))
            .map_err(sql)?;
    }
    Ok(())
}

/// Lexically canonicalises a scope or requested path for matching.
///
/// This is the textual half of [`VfsPath::canonicalise_path_lexically`],
/// exposed for scope-shaped strings (filesystem paths, but also origin
/// URLs such as `https://api.example.com/**` prefixes): `.` components
/// are dropped, `..` pops the previous component (clamping at the root
/// or at a pinned scheme authority), duplicate separators collapse and
/// a trailing separator is dropped. `/docs/../../.ssh/id_rsa`
/// canonicalises to `/.ssh/id_rsa`, so it cannot match a `/docs/**`
/// scope, and `/docs-evil` stays a sibling of — never inside — `/docs`
/// because the `/` boundary is checked after canonicalisation.
///
/// Residual limits, honestly: canonicalisation is lexical and does not
/// resolve symbolic links, does not treat `\` as a separator (a
/// backslash-bearing Windows spelling therefore fails closed against
/// `/`-separated scopes rather than being normalised), and resolving
/// `link/..` can differ from the kernel when `link` is a symlink.
/// Filesystem-aware hosts must resolve symlinks through their backend
/// and run [`scope_matches`] (via the grant check) on the resolved
/// path; the extension gateway does exactly that for local backends.
pub fn canonicalise_path_lexically(input: &str) -> String {
    VfsPath::canonicalise_path_lexically(input)
}

/// Unfolds a `sovera://local` URI to the bare absolute path `VfsPath`
/// stores for the local scheme (`sovera://local/docs` and `/docs` are
/// the same path), so URI-spelled local scopes compare equal to the
/// bare paths hosts actually open. Other schemes keep their URI form
/// on both sides. A merely similar authority (`sovera://localdocs`)
/// is left untouched and therefore never matches a bare path.
fn strip_local_uri_prefix(input: &str) -> &str {
    const LOCAL: &str = "sovera://local";
    if input == LOCAL {
        return "/";
    }
    match input.strip_prefix(LOCAL) {
        Some(rest) if rest.starts_with('/') => rest,
        _ => input,
    }
}

/// Strips the recursive wildcard suffix: `/**` everywhere, plus
/// `\\**` on Windows, where scopes are commonly spelled with
/// backslash separators. On Unix a backslash is an ordinary filename
/// byte, so the backslash spellings stay inert there.
fn strip_recursive_suffix(scope: &str) -> Option<&str> {
    if let Some(prefix) = scope.strip_suffix("/**") {
        return Some(prefix);
    }
    #[cfg(windows)]
    if let Some(prefix) = scope.strip_suffix("\\**") {
        return Some(prefix);
    }
    None
}

/// Strips the direct-child wildcard suffix: `/*` everywhere, plus
/// `\\*` on Windows (see [`strip_recursive_suffix`]).
fn strip_direct_child_suffix(scope: &str) -> Option<&str> {
    if let Some(prefix) = scope.strip_suffix("/*") {
        return Some(prefix);
    }
    #[cfg(windows)]
    if let Some(prefix) = scope.strip_suffix("\\*") {
        return Some(prefix);
    }
    None
}

/// Matches a stored `scope` against a requested `path`.
///
/// Both sides are lexically canonicalised first (see
/// [`canonicalise_path_lexically`]), so traversal spellings resolve to
/// their real target before the rule below applies — in particular a
/// `/docs/**` scope does not authorise `/docs/../../.ssh/id_rsa`,
/// `/docs/../etc/passwd` or the sibling prefix `/docs-evil`, while
/// `/docs/./a.txt`, `/docs/sub/../a.txt` and `/docs/a.txt/` do match
/// as the same file the caller would open.
///
/// The rule, in order:
///
/// 1. `"*"` matches every path.
/// 2. An exact scope matches that (canonical) path and nothing below it.
/// 3. A scope ending in `"/**"` matches its prefix itself and everything
///    below it, at any depth. `/home/sam/**` matches `/home/sam`,
///    `/home/sam/Downloads` and `/home/sam/Downloads/a.txt`, but not
///    `/home/samantha/a.txt`.
/// 4. A scope ending in `"/*"` matches only direct children of its prefix.
///    `/home/sam/*` matches `/home/sam/a.txt` but not
///    `/home/sam/Downloads/a.txt`.
/// 5. Anything else does not match.
///
/// Local scopes spelled as `sovera://local/...` URIs compare in bare
/// absolute-path space (the form [`VfsPath`](sovera_vfs::VfsPath) stores
/// for the local scheme), so `sovera://local/**` matches `/` and every
/// bare absolute path, and `sovera://local/docs/**` matches
/// `/docs/a.txt` but not `/etc/passwd`. Other schemes keep their URI
/// form on both sides.
///
/// Matching is textual and path-separator aware; it does not touch the
/// filesystem, so a grant on a path that no longer exists still matches.
/// Symlink traversal is *not* covered here (see
/// [`canonicalise_path_lexically`]): a path through a symlinked
/// component must be resolved by the opening host before it is checked.
pub fn scope_matches(scope: &str, path: &str) -> bool {
    if scope == WILDCARD_ALL {
        return true;
    }
    let scope = strip_local_uri_prefix(scope);
    let path = strip_local_uri_prefix(path);
    if let Some(prefix) = strip_recursive_suffix(scope) {
        let prefix = canonicalise_path_lexically(prefix);
        let path = canonicalise_path_lexically(path);
        return scope_prefix_contains(&prefix, &path);
    }
    if let Some(prefix) = strip_direct_child_suffix(scope) {
        let prefix = canonicalise_path_lexically(prefix);
        let path = canonicalise_path_lexically(path);
        return is_direct_child_of(&prefix, &path);
    }
    canonicalise_path_lexically(scope) == canonicalise_path_lexically(path)
}

/// Whether canonical `path` is canonical `prefix` itself or lies below
/// it at a `/` boundary (so `/docs` contains neither `/docs-evil` nor,
/// after canonicalisation, anything a `..` segment smuggled out).
fn scope_prefix_contains(prefix: &str, path: &str) -> bool {
    if prefix.is_empty() || prefix == "/" {
        // A `/**` scope: every absolute path is below the root.
        return path.starts_with('/');
    }
    let prefix = prefix.strip_suffix('/').unwrap_or(prefix);
    path == prefix || (path.starts_with(prefix) && path[prefix.len()..].starts_with('/'))
}

/// Whether canonical `path` is a direct child of canonical `prefix`.
fn is_direct_child_of(prefix: &str, path: &str) -> bool {
    let prefix = if prefix == "/" {
        ""
    } else {
        prefix.strip_suffix('/').unwrap_or(prefix)
    };
    let Some(rest) = path.strip_prefix(prefix) else {
        return false;
    };
    let Some(child) = rest.strip_prefix('/') else {
        return false;
    };
    !child.is_empty() && !child.contains('/')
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

        // Local URI scopes compare in bare-path space (the form
        // `VfsPath` stores), including the scheme root itself.
        assert!(scope_matches("sovera://local/**", "/"));
        assert!(scope_matches("sovera://local/**", "/alpha.txt"));
        assert!(scope_matches(
            "sovera://local/**",
            "sovera://local/alpha.txt"
        ));
        assert!(scope_matches("sovera://local", "/"));
        assert!(scope_matches("sovera://local/docs/**", "/docs/a.txt"));
        assert!(!scope_matches("sovera://local/docs/**", "/etc/passwd"));
        assert!(!scope_matches(
            "sovera://local/docs/**",
            "/docs/../etc/passwd"
        ));
        assert!(!scope_matches(
            "sovera://local/**",
            "sovera://archive/abc123"
        ));
        assert!(!scope_matches("sovera://localdocs/**", "/docs/a.txt"));
    }

    #[cfg(windows)]
    #[test]
    fn scope_matching_windows_backslash_and_extended_paths() {
        assert!(scope_matches(r"C:\data\**", r"C:\data\a.txt"));
        assert!(scope_matches(r"\\?\C:\data\**", r"C:\data\a.txt"));
        assert!(scope_matches(r"\\?\C:\data\**", r"\\?\C:\data\a.txt"));
        assert!(!scope_matches(r"C:\data\**", r"C:\data\..\etc\passwd"));
        assert!(scope_matches(r"C:\data\**", "C:/data/a.txt"));
        assert!(scope_matches(r"C:\data\*", r"C:\data\a.txt"));
        assert!(!scope_matches(r"C:\data\*", r"C:\data\sub\a.txt"));
    }

    #[test]
    fn canonicalise_path_lexically_resolves_dot_segments() {
        let cases = [
            ("/docs/../../.ssh/id_rsa", "/.ssh/id_rsa"),
            ("/docs/../etc/passwd", "/etc/passwd"),
            ("/docs/./a.txt", "/docs/a.txt"),
            ("/docs/sub/../a.txt", "/docs/a.txt"),
            ("/docs//a.txt/", "/docs/a.txt"),
            ("/docs/", "/docs"),
            ("/a/b/../../c", "/c"),
            ("/../../etc/passwd", "/etc/passwd"),
            ("docs/../../etc", "../etc"),
            ("./a", "a"),
            // Scheme authorities stay pinned during resolution.
            ("https://example.com/a/../b", "https://example.com/b"),
            ("sovera://local/docs/../etc", "sovera://local/etc"),
        ];
        for (input, expected) in cases {
            assert_eq!(
                super::canonicalise_path_lexically(input),
                expected,
                "{input}"
            );
        }
    }

    #[test]
    fn scope_matching_resists_traversal_and_prefix_tricks() {
        // `..` climbs out of a recursive scope no matter how it is spelled.
        assert!(!scope_matches("/docs/**", "/docs/../../.ssh/id_rsa"));
        assert!(!scope_matches("/docs/**", "/docs/../etc/passwd"));
        assert!(!scope_matches("/docs/**", "/docs/sub/../../etc/passwd"));
        assert!(!scope_matches("/docs/**", "/./docs/../docs-evil/x"));
        assert!(!scope_matches("/home/sam/**", "/home/sam/../etc/passwd"));
        assert!(!scope_matches("/docs/**", "/../../etc/passwd"));
        assert!(!scope_matches("/docs/**", "docs/../../etc/passwd"));
        // Sibling prefixes share text but not a `/` boundary.
        assert!(!scope_matches("/docs/**", "/docs-evil"));
        assert!(!scope_matches("/docs/**", "/docs-evil/secret"));
        assert!(!scope_matches("/docs/*", "/docs-evil"));
        // Direct-child scopes lose children to `..` climbs too.
        assert!(!scope_matches("/docs/*", "/docs/../docs2/secret"));
        assert!(!scope_matches("/docs/*", "/docs/sub/../sub/a.txt"));
        assert!(!scope_matches("/home/sam/*", "/home/sam/.."));
        // Origin scopes: a different host, or a userinfo-disguised host,
        // is not the granted origin.
        assert!(!scope_matches(
            "https://api.example.com/**",
            "https://api.example.com.evil/feed"
        ));
        assert!(!scope_matches(
            "https://api.example.com/**",
            "https://evil.example.com@api.example.com/feed"
        ));

        // The same logical file spelled with dot segments, duplicate
        // separators or a trailing slash still matches — canonicalising
        // must not over-deny, because the opener resolves these the same
        // way when no symlink component is involved.
        assert!(scope_matches("/docs/**", "/docs/./a.txt"));
        assert!(scope_matches("/docs/**", "/docs/sub/../a.txt"));
        assert!(scope_matches("/docs/**", "/docs//a.txt"));
        assert!(scope_matches("/docs/**", "/docs/a.txt/"));
        assert!(scope_matches("/docs/**", "/docs/"));
        assert!(scope_matches("/docs/*", "/docs/./a.txt"));
        assert!(scope_matches("/docs/*", "/docs/sub/../a.txt"));
        // Exact scopes compare after canonicalisation, trailing slash
        // included.
        assert!(scope_matches("/docs", "/docs/"));
        assert!(scope_matches("/docs/", "/docs"));
        assert!(scope_matches("/docs", "/docs/./"));
        // Dot resolution inside an origin stays inside that origin.
        assert!(scope_matches(
            "https://api.example.com/**",
            "https://api.example.com/./feed"
        ));
        assert!(scope_matches(
            "https://api.example.com/**",
            "https://api.example.com/a/../feed"
        ));
    }

    #[test]
    fn check_subject_resolves_traversal_before_matching() {
        let store = GrantStore::open_in_memory().expect("open store");
        store
            .grant_subject("dev.example.a", Capability::FsRead, "/docs/**")
            .expect("grant docs");

        for escaped in [
            "/docs/../../.ssh/id_rsa",
            "/docs/../etc/passwd",
            "/docs/sub/../../../etc/passwd",
            "/docs-evil/secret",
        ] {
            assert!(
                !store
                    .check_subject("dev.example.a", Capability::FsRead, escaped)
                    .expect("check escaped path"),
                "{escaped} must not be authorised by /docs/**"
            );
        }
        for inside in [
            "/docs/a.txt",
            "/docs/./a.txt",
            "/docs/sub/../a.txt",
            "/docs/",
        ] {
            assert!(
                store
                    .check_subject("dev.example.a", Capability::FsRead, inside)
                    .expect("check inside path"),
                "{inside} must stay authorised by /docs/**"
            );
        }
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

    #[test]
    fn subject_checks_match_exact_subject_or_wildcard_only() {
        use super::WILDCARD_SUBJECT;

        let store = GrantStore::open_in_memory().expect("open store");
        store
            .grant_subject("dev.example.a", Capability::FsRead, "/data/**")
            .expect("grant a");
        assert!(
            store
                .check_subject("dev.example.a", Capability::FsRead, "/data/x.txt")
                .expect("exact subject check")
        );
        assert!(
            !store
                .check_subject("dev.example.b", Capability::FsRead, "/data/x.txt")
                .expect("other subject must not inherit a's grant")
        );
        // Core-subject legacy checks must not see extension-subject rows.
        assert!(
            !store
                .check(Capability::FsRead, "/data/x.txt")
                .expect("core must not see a's grant")
        );

        store
            .grant_subject(WILDCARD_SUBJECT, Capability::FsRead, "/wild/**")
            .expect("grant wildcard subject");
        for subject in ["dev.example.a", "dev.example.b", super::CORE_SUBJECT] {
            assert!(
                store
                    .check_subject(subject, Capability::FsRead, "/wild/x.txt")
                    .expect("wildcard subject check"),
                "wildcard row must satisfy {subject}"
            );
        }
        assert!(
            store
                .check(Capability::FsRead, "/wild/x.txt")
                .expect("legacy core check sees wildcard rows")
        );

        // Legacy grant delegates to the core subject.
        store
            .grant(Capability::FsWrite, "/core/**")
            .expect("legacy grant");
        let core_rows = store
            .list_subject(super::CORE_SUBJECT)
            .expect("list core rows");
        assert_eq!(core_rows.len(), 1);
        assert_eq!(core_rows[0].subject, super::CORE_SUBJECT);
        assert_eq!(store.list().expect("legacy list"), core_rows);
        assert!(
            !store
                .check_subject("dev.example.a", Capability::FsWrite, "/core/x.txt")
                .expect("core rows must not authorise an extension")
        );

        // list_subject is exact-only: a's rows do not leak into b's list,
        // and wildcard rows are listed under "*" itself.
        assert_eq!(
            store.list_subject("dev.example.a").expect("list a").len(),
            1
        );
        assert_eq!(
            store.list_subject("dev.example.b").expect("list b").len(),
            0
        );
        assert_eq!(
            store
                .list_subject(WILDCARD_SUBJECT)
                .expect("list wildcard")
                .len(),
            1
        );

        // Revoking one subject leaves the others untouched.
        assert!(
            store
                .revoke_subject("dev.example.a", Capability::FsRead, "/data/**")
                .expect("revoke a")
        );
        assert!(
            !store
                .check_subject("dev.example.a", Capability::FsRead, "/data/x.txt")
                .expect("a revoked")
        );
        assert!(
            store
                .check_subject("dev.example.b", Capability::FsRead, "/wild/x.txt")
                .expect("wildcard row survives a's revoke")
        );
        assert!(
            !store
                .revoke_subject("dev.example.a", Capability::FsRead, "/data/**")
                .expect("second revoke is a no-op")
        );
    }

    #[test]
    fn pre_subject_schema_migrates_to_wildcard_subject() {
        use crate::store::Store;

        let dir = tempfile::tempdir().expect("create temp dir");
        let path = dir.path().join("legacy-state.db");

        // Build the pre-M6 shape by hand through the store connection:
        // (capability, scope) primary key, no subject column, rows present,
        // user_version untouched (0).
        {
            let store = Store::open(&path).expect("open store");
            let conn = store.connection();
            conn.execute_batch(
                "CREATE TABLE grants ( \
                     capability TEXT NOT NULL, \
                     scope      TEXT NOT NULL, \
                     granted_at INTEGER NOT NULL, \
                     PRIMARY KEY (capability, scope) \
                 ); \
                 INSERT INTO grants (capability, scope, granted_at) \
                     VALUES ('fs.read', '/data/**', 41), ('net.fetch', '*', 42);",
            )
            .expect("build old-shape table");
        }

        let grants = GrantStore::open(&path).expect("open migrates the schema");
        let migrated = grants
            .list_subject(super::WILDCARD_SUBJECT)
            .expect("list migrated rows");
        assert_eq!(migrated.len(), 2);
        assert!(
            migrated.iter().all(|row| row.subject == "*"),
            "legacy rows become wildcard-subject rows: {migrated:?}"
        );
        assert_eq!(migrated[0].capability, Capability::FsRead);
        assert_eq!(migrated[0].granted_at, 41);
        // Migrated rows still authorise checks (exact-or-wildcard), for the
        // core subject too.
        assert!(
            grants
                .check(Capability::FsRead, "/data/x.txt")
                .expect("migrated grant checks")
        );
        assert!(
            grants
                .check_subject(
                    "dev.example.any",
                    Capability::NetFetch,
                    "https://x.invalid/"
                )
                .expect("wildcard subject checks for any subject")
        );
        let version: i32 = grants
            .store()
            .connection()
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .expect("read user_version after migration");
        assert_eq!(version, super::GRANTS_USER_VERSION);
        drop(grants);

        // Reopening is idempotent: the new shape is recognised, rows kept.
        let reopened = GrantStore::open(&path).expect("reopen after migration");
        assert_eq!(
            reopened
                .list_subject(super::WILDCARD_SUBJECT)
                .expect("list after reopen")
                .len(),
            2
        );
        reopened
            .grant_subject("dev.example.a", Capability::FsRead, "/data/**")
            .expect("per-subject grant after migration");
        assert!(
            reopened
                .check_subject("dev.example.a", Capability::FsRead, "/data/x.txt")
                .expect("per-subject check after migration")
        );
        // The new primary key keeps the wildcard and per-subject rows apart.
        assert_eq!(
            reopened
                .list_subject(super::WILDCARD_SUBJECT)
                .expect("wildcard rows survive")
                .len(),
            2
        );
    }
}
