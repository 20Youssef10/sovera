// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

//! Installed-extension lifecycle: install, list, enable/disable, update,
//! remove (ADR-0017 D4/D5).
//!
//! [`ExtensionManager`] owns a root directory holding one subdirectory per
//! installed extension (`<root>/<id>/sovera.toml`, …). Registration state,
//! the enabled set and user grants live in the [`CapabilityGateway`] and
//! its stores, so the manager is a thin, audited facade over them:
//!
//! - install copies a directory tree into the root and registers its
//!   manifest (the JS tier loads iff the `js` feature is compiled in;
//!   native stays refused — see [`ExtensionManager::check_loadable`]);
//! - disable is an instant revoke: the gateway flips its enabled set
//!   first, and every later host call is denied. The enabled flag is
//!   persisted in store meta (`ext.enabled.<id>` = `"1"`/`"0"`) and
//!   restored when a manager is constructed over an existing root +
//!   store, so a fresh process does not lose enable/disable choices
//!   (absent meta means disabled, the deny-by-default)
//! - update replaces the installed tree and manifest; scopes whose grants
//!   are missing report `needs_regrant` in [`ExtStatus`] until a face
//!   re-grants them, and removed scopes deny by manifest intersection;
//! - remove deletes the directory, revokes the manifest's grants and
//!   unregisters the extension.
//!
//! Every lifecycle step appends a hash-chained audit entry
//! (`ext.install`, `ext.enable`, …) through the shared [`Store`].

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sovera_core::{HookDecision, MountTable, OpContext, OpHook, Store, scope_matches};

use crate::gateway::{CapabilityGateway, capability_scope, core_capability};
use crate::{Capability, ExtensionManifest, ExtensionTier, parse_manifest};

/// Errors surfaced by the extension host.
///
/// Variants are stable and serialisable so faces can map them onto exit
/// codes and UI states without string matching: `NotGranted`,
/// `InvalidSignature` and `HashMismatch` are user-actionable refusals,
/// `TierNotImplemented` and `CompanionUnavailable` mean the execution
/// backend is absent from this build/install.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
pub enum ExtError {
    /// A required capability, scope, grant or enabled flag was missing.
    #[error("extension capability not granted: {0}")]
    NotGranted(String),
    /// The extension tier has no loader in this build (message follows
    /// ADR-0017: `extension tier '<t>' is not available in this build`).
    #[error("{0}")]
    TierNotImplemented(String),
    /// A script or companion call exceeded its time/instruction budget.
    #[error("extension execution timed out")]
    Timeout,
    /// The `sovera-extwasm` companion binary is missing or unstartable.
    #[error("extension companion unavailable: {0}")]
    CompanionUnavailable(String),
    /// The companion process exited (before answering, or while answering).
    #[error("extension companion exited")]
    CompanionExited,
    /// The pinned registry pubkey is zeroed: no registry is configured.
    #[error("signed registry is not configured")]
    RegistryUnconfigured,
    /// A manifest (or package claiming to hold one) is invalid.
    #[error("invalid manifest: {0}")]
    InvalidManifest(String),
    /// Registry index signature verification failed.
    #[error("invalid registry signature: {0}")]
    InvalidSignature(String),
    /// A package's size or SHA-256 does not match its registry entry.
    #[error("package hash mismatch: {0}")]
    HashMismatch(String),
    /// Framing/protocol failure speaking to the companion or registry.
    #[error("extension protocol error: {0}")]
    Protocol(String),
    /// A Lua script failed at runtime.
    #[error("extension script error: {0}")]
    Script(String),
    /// A guest host call named a method outside the whitelist, or was denied
    /// by the host-call handler (ADR-0018 D2).
    #[error("extension host call denied: {0}")]
    HostCallDenied(String),
    /// A registry transport URL is not `https://` (cleartext refused).
    #[error("registry url must use https: {0}")]
    RegistryInsecureUrl(String),
    /// No extension with this id is registered or installed.
    #[error("unknown extension: {0}")]
    UnknownExtension(String),
    /// Underlying I/O or backend failure.
    #[error("extension io error: {0}")]
    Io(String),
}

/// Builds an [`ExtError::Io`] from an error's display text.
pub(crate) fn io_error(error: impl std::fmt::Display) -> ExtError {
    ExtError::Io(error.to_string())
}

/// Lowercase tier name, matching the manifest spelling.
pub(crate) fn tier_name(tier: ExtensionTier) -> &'static str {
    match tier {
        ExtensionTier::Wasm => "wasm",
        ExtensionTier::Script => "script",
        ExtensionTier::Native => "native",
        ExtensionTier::Js => "js",
    }
}

/// The face-facing snapshot of one extension (ADR-0017 D5).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtStatus {
    /// Reverse-DNS identifier.
    pub id: String,
    /// Human-readable display name.
    pub name: String,
    /// Declared version.
    pub version: String,
    /// Execution tier.
    pub tier: ExtensionTier,
    /// Whether the gateway currently lets this extension act.
    pub enabled: bool,
    /// Whether any declared capability scope lacks an exact-subject user
    /// grant (fresh install, or new/widened scopes after an update). Also
    /// `true` when a scope is satisfied only by a wildcard-subject (`'*'`)
    /// grant: such access works, but faces should copy it onto the
    /// extension subject via
    /// [`ExtensionManager::migrate_wildcard_grants`] once the user accepts.
    pub needs_regrant: bool,
    /// Capabilities declared by the current manifest.
    pub capabilities: Vec<Capability>,
}

/// Owns the installed-extension root and drives lifecycle operations
/// through the gateway. Cheap to share behind an `Arc` for faces.
pub struct ExtensionManager {
    root: PathBuf,
    gateway: Arc<CapabilityGateway>,
    store: Arc<Store>,
}

impl ExtensionManager {
    /// Creates a manager rooted at `root` (created if missing), enforcing
    /// through `gateway` and auditing through `store` (in production the
    /// gateway's audit store and this store are the same shared store).
    pub fn new(root: PathBuf, gateway: Arc<CapabilityGateway>, store: Arc<Store>) -> Self {
        let _ = fs::create_dir_all(&root);
        let manager = Self {
            root,
            gateway,
            store,
        };
        manager.restore_enabled_state();
        manager
    }

    /// Store meta key holding the persisted enabled flag for `id`.
    fn enabled_key(id: &str) -> String {
        format!("ext.enabled.{id}")
    }

    /// Re-populates the gateway from disk + store: registers manifests
    /// installed under the root and restores each one's persisted
    /// enabled flag (absent meta = disabled). Runs once at construction
    /// so a fresh process picks up the previous process's choices;
    /// restoring does not audit.
    fn restore_enabled_state(&self) {
        let mut ids: Vec<String> = Vec::new();
        for manifest in self.disk_manifests() {
            self.gateway.register_manifest(manifest.clone());
            ids.push(manifest.id);
        }
        for manifest in self.gateway.manifests() {
            if !ids.contains(&manifest.id) {
                ids.push(manifest.id);
            }
        }
        for id in ids {
            let enabled = matches!(
                self.store.get_meta(&Self::enabled_key(&id)),
                Ok(Some(value)) if value == "1"
            );
            self.gateway.restore_enabled(&id, enabled);
        }
    }

    /// Returns the installation root.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Returns the capability gateway backing this manager.
    pub fn gateway(&self) -> &Arc<CapabilityGateway> {
        &self.gateway
    }

    /// Installs the extension directory at `path` into the root as
    /// `<root>/<id>/`, registers its manifest and audits `ext.install`.
    ///
    /// Re-installing an id replaces the previous tree. The extension
    /// starts disabled (deny by default) until
    /// [`ExtensionManager::set_enabled`] and any needed grants.
    ///
    /// # Errors
    ///
    /// Returns [`ExtError::InvalidManifest`] when `path` has no parseable
    /// `sovera.toml`, carries an unsafe id, or contains a symlink.
    pub fn install_dir(&self, path: &Path) -> Result<ExtensionManifest, ExtError> {
        self.install_dir_inner(path, "ext.install", "install")
    }

    /// Updates extension `id` from the newly packaged directory at
    /// `new_dir`, auditing `ext.update`.
    ///
    /// The new manifest must declare the same id. Grants for unchanged
    /// scopes keep working; new or widened scopes report
    /// `needs_regrant` in [`ExtStatus`] until a face re-grants them.
    ///
    /// # Errors
    ///
    /// Returns [`ExtError::UnknownExtension`] when `id` is not installed,
    /// and [`ExtError::InvalidManifest`] when the new package is invalid
    /// or declares a different id.
    pub fn update(&self, id: &str, new_dir: &Path) -> Result<ExtensionManifest, ExtError> {
        if self.lookup_manifest(id).is_none() {
            return Err(ExtError::UnknownExtension(id.to_owned()));
        }
        let manifest_path = new_dir.join("sovera.toml");
        let text = fs::read_to_string(&manifest_path).map_err(|error| {
            ExtError::InvalidManifest(format!("cannot read {}: {error}", manifest_path.display()))
        })?;
        let manifest =
            parse_manifest(&text).map_err(|error| ExtError::InvalidManifest(error.to_string()))?;
        if manifest.id != id {
            return Err(ExtError::InvalidManifest(format!(
                "update manifest id '{}' does not match '{}'",
                manifest.id, id
            )));
        }
        self.install_dir_inner(new_dir, "ext.update", "update")
    }

    /// Lists every known extension: those installed under the root plus
    /// those registered with the gateway this session, sorted by id.
    pub fn list(&self) -> Vec<ExtStatus> {
        let mut by_id: BTreeMap<String, ExtensionManifest> = BTreeMap::new();
        for manifest in self.disk_manifests() {
            by_id.insert(manifest.id.clone(), manifest);
        }
        for manifest in self.gateway.manifests() {
            by_id.insert(manifest.id.clone(), manifest);
        }
        by_id.into_values().map(|m| self.status_for(&m)).collect()
    }

    /// Returns the status of extension `id`.
    ///
    /// # Errors
    ///
    /// Returns [`ExtError::UnknownExtension`] when `id` is neither
    /// registered nor installed.
    pub fn status(&self, id: &str) -> Result<ExtStatus, ExtError> {
        let manifest = self
            .lookup_manifest(id)
            .ok_or_else(|| ExtError::UnknownExtension(id.to_owned()))?;
        Ok(self.status_for(&manifest))
    }

    /// Alias for [`ExtensionManager::status`] (the face-facing `info`
    /// command reads the same snapshot).
    pub fn info(&self, id: &str) -> Result<ExtStatus, ExtError> {
        self.status(id)
    }

    /// Enables or disables extension `id`, auditing `ext.enable` /
    /// `ext.disable` and persisting the flag in store meta
    /// (`ext.enabled.<id>`) so a fresh process restores it. Disabling
    /// is an instant revoke: the gateway checks the enabled set before
    /// anything else. The meta write happens first; if it fails the
    /// gateway is left untouched.
    ///
    /// # Errors
    ///
    /// Returns [`ExtError::UnknownExtension`] when `id` is not known,
    /// and [`ExtError::Io`] when the persisted flag cannot be written.
    pub fn set_enabled(&self, id: &str, enabled: bool) -> Result<(), ExtError> {
        if self.lookup_manifest(id).is_none() {
            return Err(ExtError::UnknownExtension(id.to_owned()));
        }
        self.store
            .set_meta(&Self::enabled_key(id), if enabled { "1" } else { "0" })
            .map_err(io_error)?;
        self.gateway.set_enabled(id, enabled);
        Ok(())
    }

    /// Removes extension `id`: deletes its installed directory, revokes
    /// its manifest's grants, unregisters it, clears its persisted
    /// enabled flag and audits `ext.remove`.
    ///
    /// # Errors
    ///
    /// Returns [`ExtError::UnknownExtension`] when `id` is not known.
    pub fn remove(&self, id: &str) -> Result<(), ExtError> {
        let manifest = self
            .lookup_manifest(id)
            .ok_or_else(|| ExtError::UnknownExtension(id.to_owned()))?;
        validate_path_safe_id(id)?;
        let dir = self.root.join(id);
        if dir.exists() {
            if dir.is_dir() {
                fs::remove_dir_all(&dir).map_err(io_error)?;
            } else {
                fs::remove_file(&dir).map_err(io_error)?;
            }
        }
        for capability in &manifest.capabilities {
            if let Some(core) = core_capability(capability) {
                // Per-extension rows only: wildcard-subject rows are shared
                // and must survive this extension's removal.
                let _ =
                    self.gateway
                        .grants()
                        .revoke_subject(id, core, capability_scope(capability));
            }
        }
        self.gateway.unregister_manifest(id);
        // Clear the persisted enabled flag so a later reinstall of the
        // same id starts disabled; best-effort like the other
        // bookkeeping here (the directory is already gone).
        let _ = self.store.delete_meta(&Self::enabled_key(id));
        self.audit("ext.remove", &format!("{id} remove allow"));
        Ok(())
    }

    /// Grants `capability` on `scope` to extension `ext_id` specifically
    /// (per-extension subject, ADR-0018 D1B), auditing `ext.grant`.
    ///
    /// Scopeless capabilities (`UiPalette`) have no core grant counterpart
    /// and are a no-op. The grant only ever takes effect together with the
    /// manifest declaration and the enabled flag in
    /// [`CapabilityGateway::check`].
    ///
    /// # Errors
    ///
    /// Returns [`ExtError::Io`] when the grant store write fails.
    pub fn grant_extension(
        &self,
        ext_id: &str,
        capability: &Capability,
        scope: &str,
    ) -> Result<(), ExtError> {
        let Some(core) = core_capability(capability) else {
            return Ok(());
        };
        self.gateway
            .grants()
            .grant_subject(ext_id, core, scope)
            .map_err(|error| ExtError::Io(error.to_string()))?;
        self.gateway
            .audit("ext.grant", &format!("{ext_id} {core} {scope} allow"));
        Ok(())
    }

    /// Revokes `capability` on exactly `scope` from extension `ext_id`,
    /// auditing `ext.revoke` when a row was removed. Wildcard-subject rows
    /// are never touched.
    ///
    /// # Errors
    ///
    /// Returns [`ExtError::Io`] when the grant store delete fails.
    pub fn revoke_extension(
        &self,
        ext_id: &str,
        capability: &Capability,
        scope: &str,
    ) -> Result<bool, ExtError> {
        let Some(core) = core_capability(capability) else {
            return Ok(false);
        };
        let removed = self
            .gateway
            .grants()
            .revoke_subject(ext_id, core, scope)
            .map_err(|error| ExtError::Io(error.to_string()))?;
        if removed {
            self.gateway
                .audit("ext.revoke", &format!("{ext_id} {core} {scope} allow"));
        }
        Ok(removed)
    }

    /// Copies wildcard-subject (`'*'`) grants onto `ext_id` for every scope
    /// its manifest declares exactly, returning how many rows were newly
    /// copied. The wildcard rows themselves are never deleted, so other
    /// subjects keep working (ADR-0018 D3).
    ///
    /// # Errors
    ///
    /// Returns [`ExtError::UnknownExtension`] when `ext_id` is not known,
    /// and [`ExtError::Io`] when the grant store fails.
    pub fn migrate_wildcard_grants(&self, ext_id: &str) -> Result<usize, ExtError> {
        let manifest = self
            .lookup_manifest(ext_id)
            .ok_or_else(|| ExtError::UnknownExtension(ext_id.to_owned()))?;
        let grants = self.gateway.grants();
        let wildcard = grants
            .list_subject(sovera_core::grants::WILDCARD_SUBJECT)
            .map_err(|error| ExtError::Io(error.to_string()))?;
        let existing = grants
            .list_subject(ext_id)
            .map_err(|error| ExtError::Io(error.to_string()))?;
        let mut copied = 0;
        for capability in &manifest.capabilities {
            let Some(core) = core_capability(capability) else {
                continue;
            };
            let scope = capability_scope(capability);
            let wildcard_covers = wildcard
                .iter()
                .any(|row| row.capability == core && row.scope == scope);
            let already_exact = existing
                .iter()
                .any(|row| row.capability == core && row.scope == scope);
            if wildcard_covers && !already_exact {
                grants
                    .grant_subject(ext_id, core, scope)
                    .map_err(|error| ExtError::Io(error.to_string()))?;
                copied += 1;
            }
        }
        if copied > 0 {
            self.gateway.audit(
                "ext.migrate-grants",
                &format!("{ext_id} migrate {copied} allow"),
            );
        }
        Ok(copied)
    }

    /// Installs package `id` fetched through the registry transport client
    /// (ADR-0018 D2): fetch + pinned-verify the index, fetch the package
    /// (size/hash checked against its entry), then run the existing
    /// signed-index install path. Audits `ext.install`, plus
    /// `ext.registry_cache_hit` when the index came from the verified cache.
    ///
    /// Grants are *not* touched: faces print the manifest capabilities and
    /// grant per-extension ([`ExtensionManager::grant_extension`]) only on
    /// accepted consent, mirroring the CLI `install` flow.
    ///
    /// # Errors
    ///
    /// Propagates transport/verification errors from
    /// [`crate::registry_transport::RegistryClient`] and
    /// [`ExtError::UnknownExtension`] when `id` is not in the index.
    pub fn install_from_registry(
        &self,
        client: &crate::registry_transport::RegistryClient,
        id: &str,
    ) -> Result<ExtensionManifest, ExtError> {
        let (index, from_cache) = client.fetch_index()?;
        let entry = index
            .entries
            .iter()
            .find(|candidate| candidate.id == id)
            .cloned()
            .ok_or_else(|| ExtError::UnknownExtension(id.to_owned()))?;
        let bytes = client.fetch_package(&entry)?;

        fs::create_dir_all(&self.root).map_err(io_error)?;
        let tmp = self
            .root
            .join(format!(".registry-download-{}.zip", std::process::id()));
        let installed = fs::write(&tmp, &bytes)
            .map_err(io_error)
            .and_then(|()| crate::registry::install_from_index(&tmp, &entry, &self.root));
        let _ = fs::remove_file(&tmp);
        let manifest = installed?;

        self.gateway.register_manifest(manifest.clone());
        self.audit("ext.install", &format!("{} install allow", manifest.id));
        if from_cache {
            self.gateway.audit(
                "ext.registry_cache_hit",
                &format!("{} registry-cache allow", manifest.id),
            );
        }
        Ok(manifest)
    }

    /// Checks that `id` can actually be loaded in this build.
    ///
    /// Script (Lua) and Wasm tiers load; the JS tier loads iff the `js`
    /// feature is compiled in; the native tier stays a refuse-load stub
    /// for GA (ADR-0018 D1B).
    ///
    /// # Errors
    ///
    /// Returns [`ExtError::TierNotImplemented`] with the ADR message for
    /// the native tier (always) and the JS tier (without the feature), and
    /// [`ExtError::UnknownExtension`] for unknown ids.
    pub fn check_loadable(&self, id: &str) -> Result<(), ExtError> {
        let manifest = self
            .lookup_manifest(id)
            .ok_or_else(|| ExtError::UnknownExtension(id.to_owned()))?;
        match manifest.tier {
            ExtensionTier::Native => Err(ExtError::TierNotImplemented(format!(
                "extension tier '{}' is not available in this build",
                tier_name(manifest.tier)
            ))),
            ExtensionTier::Js if cfg!(feature = "js") => Ok(()),
            ExtensionTier::Js => Err(ExtError::TierNotImplemented(format!(
                "extension tier '{}' is not available in this build",
                tier_name(manifest.tier)
            ))),
            ExtensionTier::Script | ExtensionTier::Wasm => Ok(()),
        }
    }

    /// Resolves the entry artefact of `manifest` to a canonical path
    /// inside its installed extension directory.
    ///
    /// The manifest `entry` string is publisher-controlled, so it is
    /// treated as untrusted here: the id must be a single path
    /// component and the canonicalised entry must stay under the
    /// extension's own directory, whatever `..` or absolute spellings
    /// the manifest carries.
    fn entry_path(&self, manifest: &ExtensionManifest) -> Result<PathBuf, ExtError> {
        validate_path_safe_id(&manifest.id)?;
        let canonical_root = fs::canonicalize(&self.root).map_err(io_error)?;
        let ext_dir = canonical_root.join(&manifest.id);
        let entry = ext_dir.join(&manifest.entry);
        let canonical = fs::canonicalize(&entry).map_err(|error| {
            ExtError::Io(format!(
                "cannot read entry '{}' for {}: {error}",
                manifest.entry, manifest.id
            ))
        })?;
        if !canonical.starts_with(&ext_dir) {
            return Err(ExtError::InvalidManifest(format!(
                "entry '{}' escapes the extension directory",
                manifest.entry
            )));
        }
        Ok(canonical)
    }

    /// Runs the installed extension `id` through its tier host and
    /// returns the invocation result as JSON.
    ///
    /// This is the execution entry point faces were missing (audit
    /// H3): the gateway remains the sole authority path — every
    /// filesystem/network host call the guest makes still goes
    /// through `CapabilityGateway::check` with this extension's
    /// manifest scopes and user grants — and this method adds the
    /// invoke-level gate the hosts do not share: the extension must
    /// be registered, loadable in this build and *enabled*
    /// (deny by default, audited as `ext.deny`). `mounts` becomes
    /// the gateway's mount table for the duration of the call (via
    /// `set_mounts`), so Lua/JS host calls and protocol-v2 WASM
    /// callbacks resolve paths through it; faces should pass the
    /// same table they wire at construction
    /// (`MountTable::with_local_backend()` today).
    ///
    /// Tier behaviour: Lua (`script`) runs the entry source and its
    /// scalar return becomes a JSON string (`payload` is unused —
    /// Lua scripts take no payload); JS runs the entry source with
    /// `sovera.invoke(payload)` and returns its JSON result; WASM
    /// spawns the companion with the gateway as protocol-v2 callback
    /// handler and returns the guest result JSON. The entry artefact
    /// must resolve inside the extension directory (see
    /// `entry_path`).
    ///
    /// # Errors
    ///
    /// Returns [`ExtError::UnknownExtension`] for unknown ids,
    /// [`ExtError::NotGranted`] when disabled, [`ExtError::TierNotImplemented`]
    /// for tiers this build cannot load (native always; lua/js without
    /// their features), [`ExtError::CompanionUnavailable`] when the
    /// WASM companion binary cannot be found, and the host's own
    /// errors (`Script`/`Timeout`/`Protocol`/…) otherwise. Grant
    /// semantics are exactly the gateway's: consent is never widened
    /// here.
    pub async fn invoke(
        &self,
        id: &str,
        mounts: MountTable,
        payload: Value,
    ) -> Result<Value, ExtError> {
        let manifest = self
            .lookup_manifest(id)
            .ok_or_else(|| ExtError::UnknownExtension(id.to_owned()))?;
        self.check_loadable(id)?;
        if !self.gateway.is_enabled(id) {
            self.audit(
                "ext.deny",
                &format!("{id} invoke deny: extension is not enabled"),
            );
            return Err(ExtError::NotGranted(format!(
                "{id}: extension is not enabled"
            )));
        }
        let entry_path = self.entry_path(&manifest)?;
        self.audit(
            "ext.invoke",
            &format!("{id} invoke allow tier={}", tier_name(manifest.tier)),
        );
        self.gateway.set_mounts(mounts.clone());
        match manifest.tier {
            ExtensionTier::Script => {
                run_lua_entry(Arc::clone(&self.gateway), mounts, id, &entry_path).await
            }
            ExtensionTier::Js => {
                run_js_entry(Arc::clone(&self.gateway), mounts, id, &entry_path, payload).await
            }
            ExtensionTier::Wasm => {
                let companion = crate::wasm_client::default_companion_path();
                let is_file = fs::metadata(&companion)
                    .map(|m| m.is_file())
                    .unwrap_or(false);
                if !is_file {
                    return Err(ExtError::CompanionUnavailable(format!(
                        "{} (set $SOVERA_EXTWASM to the sovera-extwasm companion)",
                        companion.display()
                    )));
                }
                let client = crate::WasmClient::with_handler(
                    companion,
                    Arc::clone(&self.gateway) as Arc<dyn crate::HostCallHandler>,
                );
                client
                    .call_method(
                        "invoke",
                        serde_json::json!({
                            "ext_id": manifest.id,
                            "wasm_path": entry_path.display().to_string(),
                            "payload": payload,
                        }),
                    )
                    .await
            }
            // Unreachable in practice: `check_loadable` above already
            // refused the native tier. Kept exhaustive without a panic.
            ExtensionTier::Native => Err(ExtError::TierNotImplemented(format!(
                "extension tier '{}' is not available in this build",
                tier_name(manifest.tier)
            ))),
        }
    }

    fn install_dir_inner(
        &self,
        path: &Path,
        audit_action: &str,
        audit_verb: &str,
    ) -> Result<ExtensionManifest, ExtError> {
        let manifest_path = path.join("sovera.toml");
        let text = fs::read_to_string(&manifest_path).map_err(|error| {
            ExtError::InvalidManifest(format!("cannot read {}: {error}", manifest_path.display()))
        })?;
        let manifest =
            parse_manifest(&text).map_err(|error| ExtError::InvalidManifest(error.to_string()))?;
        validate_path_safe_id(&manifest.id)?;

        fs::create_dir_all(&self.root).map_err(io_error)?;
        let staging = self.root.join(format!(
            ".{}.installing-{}",
            manifest.id,
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&staging);
        if let Err(error) = copy_tree(path, &staging) {
            let _ = fs::remove_dir_all(&staging);
            return Err(error);
        }
        let dest = self.root.join(&manifest.id);
        if dest.exists() {
            let removed = if dest.is_dir() {
                fs::remove_dir_all(&dest)
            } else {
                fs::remove_file(&dest)
            };
            if let Err(error) = removed {
                let _ = fs::remove_dir_all(&staging);
                return Err(io_error(error));
            }
        }
        if let Err(error) = fs::rename(&staging, &dest) {
            let _ = fs::remove_dir_all(&staging);
            return Err(io_error(error));
        }
        self.gateway.register_manifest(manifest.clone());
        self.audit(audit_action, &format!("{} {audit_verb} allow", manifest.id));
        Ok(manifest)
    }

    fn lookup_manifest(&self, id: &str) -> Option<ExtensionManifest> {
        self.gateway
            .manifest(id)
            .or_else(|| self.disk_manifests().into_iter().find(|m| m.id == id))
    }

    fn disk_manifests(&self) -> Vec<ExtensionManifest> {
        let Ok(entries) = fs::read_dir(&self.root) else {
            return Vec::new();
        };
        let mut manifests = Vec::new();
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            if let Ok(text) = fs::read_to_string(path.join("sovera.toml"))
                && let Ok(manifest) = parse_manifest(&text)
            {
                manifests.push(manifest);
            }
        }
        manifests
    }

    fn status_for(&self, manifest: &ExtensionManifest) -> ExtStatus {
        // Exact-subject rows only: a scope satisfied solely by a
        // wildcard-subject grant still reports needs_regrant (the access
        // works today, but has not been accepted onto this extension).
        let exact_rows = self
            .gateway
            .grants()
            .list_subject(&manifest.id)
            .unwrap_or_default();
        let needs_regrant =
            manifest
                .capabilities
                .iter()
                .any(|capability| match core_capability(capability) {
                    Some(core) => !exact_rows.iter().any(|row| {
                        row.capability == core
                            && scope_matches(&row.scope, capability_scope(capability))
                    }),
                    None => false,
                });
        ExtStatus {
            id: manifest.id.clone(),
            name: manifest.name.clone(),
            version: manifest.version.clone(),
            tier: manifest.tier,
            enabled: self.gateway.is_enabled(&manifest.id),
            needs_regrant,
            capabilities: manifest.capabilities.clone(),
        }
    }

    fn audit(&self, action: &str, detail: &str) {
        let _ = self.store.append_audit(action, detail);
    }
}

/// Runs a Lua entry source through a fresh [`crate::LuaHost`], for
/// [`ExtensionManager::invoke`]. The scalar script result becomes a
/// JSON string. Without the `lua` feature the tier is unimplemented
/// in this build, matching `check_loadable`'s contract.
#[cfg(feature = "lua")]
async fn run_lua_entry(
    gateway: Arc<CapabilityGateway>,
    mounts: MountTable,
    id: &str,
    entry_path: &Path,
) -> Result<Value, ExtError> {
    let source = fs::read_to_string(entry_path).map_err(io_error)?;
    let host = crate::LuaHost::new(gateway, mounts);
    Ok(Value::String(host.run_script(id, &source).await?))
}

/// Lua-less builds cannot run script-tier entries (see above).
#[cfg(not(feature = "lua"))]
async fn run_lua_entry(
    _gateway: Arc<CapabilityGateway>,
    _mounts: MountTable,
    _id: &str,
    _entry_path: &Path,
) -> Result<Value, ExtError> {
    Err(ExtError::TierNotImplemented(format!(
        "extension tier '{}' is not available in this build",
        tier_name(ExtensionTier::Script)
    )))
}

/// Runs a JS entry source through a fresh [`crate::JsHost`], for
/// [`ExtensionManager::invoke`], returning its JSON result.
#[cfg(feature = "js")]
async fn run_js_entry(
    gateway: Arc<CapabilityGateway>,
    mounts: MountTable,
    id: &str,
    entry_path: &Path,
    payload: Value,
) -> Result<Value, ExtError> {
    let source = fs::read_to_string(entry_path).map_err(io_error)?;
    let host = crate::JsHost::new(gateway, mounts);
    host.run_script(id, &source, &payload).await
}

/// JS-less builds cannot run JS entries (see above).
#[cfg(not(feature = "js"))]
async fn run_js_entry(
    _gateway: Arc<CapabilityGateway>,
    _mounts: MountTable,
    _id: &str,
    _entry_path: &Path,
    _payload: Value,
) -> Result<Value, ExtError> {
    Err(ExtError::TierNotImplemented(format!(
        "extension tier '{}' is not available in this build",
        tier_name(ExtensionTier::Js)
    )))
}

/// The extension host's operation hook (ADR-0017 D4): the handle faces
/// register with `OpsEngine::set_hooks` / `TransferManager::set_hooks`,
/// constructed trivially as `ExtensionHooks(Arc<ExtensionManager>)`
/// (tuple field) or via [`ExtensionHooks::new`].
///
/// Behaviour: every `before_op`/`after_op` decision is appended to
/// the audit chain through the gateway (`ext.op.before` /
/// `ext.op.after` with the operation kind and primary path), so face
/// operations driven while extensions are installed leave the same
/// hash-chained record as extension host calls. The appends are
/// queued on the store's FIFO audit writer and flushed before chain
/// verification and on shutdown: the decision path itself performs
/// no audit IO, so a slow commit can never consume the hook budget
/// (a process death before the flush may lose queued rows — these
/// rows are observability only; no veto policy exists yet). The decision itself
/// remains `Allow` by construction: `OpContext` carries no
/// invoking-extension identity, so there is no per-extension veto
/// policy to enforce yet — registering the hook is observability,
/// never a silent widening or narrowing of grants. Per-file
/// `before_transfer` stays unaudited deliberately: bulk transfers
/// would otherwise flood the chain one row per file.
/// Holding the manager is sound now that `Store` is `Sync`
/// (mutex-wrapped connection), which makes `ExtensionManager` itself
/// `Send + Sync` as `OpHook` requires.
pub struct ExtensionHooks(pub Arc<ExtensionManager>);

impl ExtensionHooks {
    /// Wraps `manager` (the named form of the tuple construction).
    pub fn new(manager: Arc<ExtensionManager>) -> Self {
        Self(manager)
    }
}

impl OpHook for ExtensionHooks {
    fn before_op(&self, ctx: &OpContext) -> HookDecision {
        self.0
            .gateway()
            .audit_queued("ext.op.before", &format!("{} {} allow", ctx.op, ctx.path));
        HookDecision::Allow
    }

    fn after_op(&self, ctx: &OpContext) -> HookDecision {
        self.0
            .gateway()
            .audit_queued("ext.op.after", &format!("{} {} allow", ctx.op, ctx.path));
        HookDecision::Allow
    }
}

/// Rejects ids that cannot be a single path component under the root.
fn validate_path_safe_id(id: &str) -> Result<(), ExtError> {
    if id.is_empty()
        || id == "."
        || id == ".."
        || id.contains('/')
        || id.contains('\\')
        || id.contains('\0')
    {
        return Err(ExtError::InvalidManifest(format!(
            "extension id {id:?} is not safe to use as a directory name"
        )));
    }
    Ok(())
}

/// Copies a directory tree, refusing symlinks anywhere in the package.
fn copy_tree(src: &Path, dst: &Path) -> Result<(), ExtError> {
    fs::create_dir_all(dst).map_err(io_error)?;
    for entry in fs::read_dir(src).map_err(io_error)? {
        let entry = entry.map_err(io_error)?;
        let file_type = entry.file_type().map_err(io_error)?;
        let target = dst.join(entry.file_name());
        if file_type.is_symlink() {
            return Err(ExtError::InvalidManifest(format!(
                "symlink in extension package: {}",
                entry.path().display()
            )));
        } else if file_type.is_dir() {
            copy_tree(&entry.path(), &target)?;
        } else if file_type.is_file() {
            fs::copy(entry.path(), target).map_err(io_error)?;
        } else {
            return Err(ExtError::InvalidManifest(format!(
                "unsupported special file in extension package: {}",
                entry.path().display()
            )));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::sync::Arc;

    use super::{ExtError, ExtensionManager};
    use crate::CapabilityGateway;
    use crate::{Capability, ExtensionTier};
    use sovera_core::{Capability as CoreCapability, GrantStore, Store};

    fn manager(root: &Path) -> (ExtensionManager, Arc<CapabilityGateway>, Arc<Store>) {
        let grants = Arc::new(GrantStore::open_in_memory().expect("grants"));
        let store = Arc::new(Store::open_in_memory().expect("store"));
        let gateway = Arc::new(CapabilityGateway::new(grants, Arc::clone(&store)));
        let manager =
            ExtensionManager::new(root.to_owned(), Arc::clone(&gateway), Arc::clone(&store));
        (manager, gateway, store)
    }

    fn write_extension(dir: &Path, version: &str, scope: &str) {
        std::fs::create_dir_all(dir).expect("extension dir");
        let manifest = format!(
            r#"
id = "dev.example.managed"
name = "Managed"
version = "{version}"
api = "0"
tier = "script"
entry = "main.lua"

[[capabilities]]
kind = "fs-read"
value = "{scope}"
"#
        );
        std::fs::write(dir.join("sovera.toml"), manifest).expect("write manifest");
        std::fs::write(dir.join("main.lua"), b"-- managed").expect("write entry");
    }

    #[test]
    fn install_list_disable_update_remove_flow() {
        let base = tempfile::tempdir().expect("base");
        let source = base.path().join("package");
        write_extension(&source, "1.0.0", "/data/**");
        let root = base.path().join("root");
        let (manager, _gateway, store) = manager(&root);

        let manifest = manager.install_dir(&source).expect("install");
        assert_eq!(manifest.version, "1.0.0");
        assert!(
            root.join("dev.example.managed")
                .join("sovera.toml")
                .exists()
        );

        let listed = manager.list();
        assert_eq!(listed.len(), 1);
        let status = manager.status("dev.example.managed").expect("status");
        assert_eq!(status.name, "Managed");
        assert_eq!(status.tier, ExtensionTier::Script);
        assert!(!status.enabled, "fresh installs start disabled");
        assert!(status.needs_regrant, "no grant yet");
        manager
            .check_loadable("dev.example.managed")
            .expect("script loads");

        manager
            .grant_extension(
                "dev.example.managed",
                &Capability::FsRead("/data/**".to_owned()),
                "/data/**",
            )
            .expect("grant");
        assert!(
            !manager
                .status("dev.example.managed")
                .expect("status")
                .needs_regrant,
            "per-extension grant covers the declared scope"
        );

        manager
            .set_enabled("dev.example.managed", true)
            .expect("enable");
        assert!(
            manager
                .status("dev.example.managed")
                .expect("status")
                .enabled
        );
        manager
            .set_enabled("dev.example.managed", false)
            .expect("disable");
        assert!(
            !manager
                .status("dev.example.managed")
                .expect("status")
                .enabled
        );

        // Update with a widened scope: needs a fresh grant.
        let updated = base.path().join("package-v2");
        write_extension(&updated, "1.1.0", "/other/**");
        manager
            .update("dev.example.managed", &updated)
            .expect("update");
        let status = manager.status("dev.example.managed").expect("status");
        assert_eq!(status.version, "1.1.0");
        assert!(status.needs_regrant, "new scope must need a regrant");
        assert_eq!(
            status.capabilities,
            vec![Capability::FsRead("/other/**".to_owned())]
        );

        manager.remove("dev.example.managed").expect("remove");
        assert!(!root.join("dev.example.managed").exists());
        assert!(manager.list().is_empty());
        assert!(matches!(
            manager.status("dev.example.managed"),
            Err(ExtError::UnknownExtension(_))
        ));

        assert!(store.verify_audit_chain(), "lifecycle audit chain intact");
    }

    #[test]
    fn native_tier_registers_but_refuses_to_load() {
        let base = tempfile::tempdir().expect("base");
        let root = base.path().join("root");
        let (manager, gateway, _store) = manager(&root);

        let dir = base.path().join("pkg-native");
        std::fs::create_dir_all(&dir).expect("dir");
        std::fs::write(
            dir.join("sovera.toml"),
            "id = \"dev.example.native\"\nname = \"T\"\nversion = \"0.1.0\"\napi = \"0\"\ntier = \"native\"\nentry = \"plugin.so\"\n",
        )
        .expect("manifest");
        std::fs::write(dir.join("plugin.so"), b"x").expect("entry");

        manager.install_dir(&dir).expect("install registers");
        assert!(gateway.manifest("dev.example.native").is_some());
        match manager.check_loadable("dev.example.native") {
            Err(ExtError::TierNotImplemented(message)) => {
                assert_eq!(
                    message,
                    "extension tier 'native' is not available in this build"
                );
            }
            other => panic!("expected TierNotImplemented, got {other:?}"),
        }
    }

    #[test]
    fn js_tier_loadable_only_with_js_feature() {
        let base = tempfile::tempdir().expect("base");
        let root = base.path().join("root");
        let (manager, gateway, _store) = manager(&root);

        let dir = base.path().join("pkg-js");
        std::fs::create_dir_all(&dir).expect("dir");
        std::fs::write(
            dir.join("sovera.toml"),
            "id = \"dev.example.js\"\nname = \"T\"\nversion = \"0.1.0\"\napi = \"0\"\ntier = \"js\"\nentry = \"main.js\"\n",
        )
        .expect("manifest");
        std::fs::write(dir.join("main.js"), b"x").expect("entry");

        manager.install_dir(&dir).expect("install registers");
        assert!(gateway.manifest("dev.example.js").is_some());
        match manager.check_loadable("dev.example.js") {
            #[cfg(feature = "js")]
            Ok(()) => {}
            #[cfg(not(feature = "js"))]
            Err(ExtError::TierNotImplemented(message)) => {
                assert_eq!(
                    message,
                    "extension tier 'js' is not available in this build"
                );
            }
            other => panic!("unexpected loadable result: {other:?}"),
        }
    }

    #[test]
    fn wildcard_grants_satisfy_but_still_need_regrant_until_migrated() {
        let base = tempfile::tempdir().expect("base");
        let source = base.path().join("package");
        write_extension(&source, "1.0.0", "/data/**");
        let root = base.path().join("root");
        let id = "dev.example.managed";
        let (manager, gateway, store) = manager(&root);
        manager.install_dir(&source).expect("install");
        manager.set_enabled(id, true).expect("enable");

        // Wildcard-subject row: the gateway lets calls through (exact-or-
        // wildcard), yet the status still reports needs_regrant.
        gateway
            .grants()
            .grant_subject("*", CoreCapability::FsRead, "/data/**")
            .expect("wildcard grant");
        assert!(
            gateway
                .check(
                    id,
                    &Capability::FsRead("/data/a.txt".to_owned()),
                    "/data/a.txt",
                )
                .is_ok(),
            "wildcard grant satisfies the gateway check"
        );
        assert!(
            manager.status(id).expect("status").needs_regrant,
            "wildcard-only satisfaction must report needs_regrant"
        );

        assert_eq!(
            manager.migrate_wildcard_grants(id).expect("migrate"),
            1,
            "one wildcard row copied onto the extension subject"
        );
        assert!(
            !manager.status(id).expect("status").needs_regrant,
            "exact-subject grant clears needs_regrant"
        );
        assert_eq!(
            gateway
                .grants()
                .list_subject("*")
                .expect("wildcard rows")
                .len(),
            1,
            "migration never deletes the wildcard row"
        );
        assert_eq!(
            gateway.grants().list_subject(id).expect("exact rows").len(),
            1
        );
        assert_eq!(
            manager.migrate_wildcard_grants(id).expect("migrate again"),
            0,
            "already-migrated scopes are not copied twice"
        );

        // Revoking the exact row falls back to wildcard-only again.
        assert!(
            manager
                .revoke_extension(id, &Capability::FsRead("/data/**".to_owned()), "/data/**")
                .expect("revoke")
        );
        assert!(manager.status(id).expect("status").needs_regrant);
        assert!(
            !manager
                .revoke_extension(id, &Capability::FsRead("/data/**".to_owned()), "/data/**")
                .expect("revoke again")
        );

        // Removal revokes per-extension rows but leaves wildcard rows alone;
        // re-grant exact, migrate is a no-op, remove, then check the rows.
        manager
            .grant_extension(id, &Capability::FsRead("/data/**".to_owned()), "/data/**")
            .expect("re-grant exact");
        manager.remove(id).expect("remove");
        assert_eq!(
            gateway
                .grants()
                .list_subject(id)
                .expect("rows after remove")
                .len(),
            0,
            "remove revokes the extension's own rows"
        );
        assert_eq!(
            gateway
                .grants()
                .list_subject("*")
                .expect("wildcard rows")
                .len(),
            1,
            "remove never deletes wildcard rows"
        );
        assert!(store.verify_audit_chain());
    }

    fn manager_on_db(
        root: &Path,
        db: &Path,
    ) -> (ExtensionManager, Arc<CapabilityGateway>, Arc<Store>) {
        let grants = Arc::new(GrantStore::open(db).expect("grants"));
        let store = Arc::new(Store::open(db).expect("store"));
        let gateway = Arc::new(CapabilityGateway::new(grants, Arc::clone(&store)));
        let manager =
            ExtensionManager::new(root.to_owned(), Arc::clone(&gateway), Arc::clone(&store));
        (manager, gateway, store)
    }

    #[test]
    fn enabled_state_persists_across_manager_instances() {
        use sovera_core::{HookDecision, OpContext, OpHook};

        let base = tempfile::tempdir().expect("base");
        let source = base.path().join("package");
        write_extension(&source, "1.0.0", "/data/**");
        let root = base.path().join("root");
        let db = base.path().join("state.db");
        let id = "dev.example.managed";

        // Instance 1: install (starts disabled), then enable.
        let (manager1, _gateway1, _store1) = manager_on_db(&root, &db);
        manager1.install_dir(&source).expect("install");
        assert!(
            !manager1.status(id).expect("status").enabled,
            "fresh install starts disabled"
        );
        manager1.set_enabled(id, true).expect("enable");

        // Instance 2 (fresh gateway/store over the same DB + root):
        // construction restores the persisted enable.
        let (manager2, _gateway2, _store2) = manager_on_db(&root, &db);
        assert!(
            manager2.status(id).expect("status").enabled,
            "enable persisted across instances"
        );
        manager2.set_enabled(id, false).expect("disable");

        // Instance 3 sees the persisted disable.
        let (manager3, _gateway3, store3) = manager_on_db(&root, &db);
        assert!(
            !manager3.status(id).expect("status").enabled,
            "disable persisted across instances"
        );

        // ExtensionHooks holds the manager and allows everything.
        let manager3 = Arc::new(manager3);
        let hooks = crate::ExtensionHooks(Arc::clone(&manager3));
        let via_new = crate::ExtensionHooks::new(Arc::clone(&manager3));
        let ctx = OpContext::new("copy", sovera_core::VfsPath::local("/tmp/x"));
        assert_eq!(hooks.before_op(&ctx), HookDecision::Allow);
        assert_eq!(hooks.after_op(&ctx), HookDecision::Allow);
        assert_eq!(
            hooks.before_transfer(&ctx.path, &ctx.path),
            HookDecision::Allow
        );
        assert!(Arc::ptr_eq(&hooks.0, &manager3));
        assert!(Arc::ptr_eq(&via_new.0, &manager3));

        // Remove clears the persisted flag; reinstall starts disabled.
        manager3.remove(id).expect("remove");
        assert_eq!(
            store3
                .get_meta(&format!("ext.enabled.{id}"))
                .expect("read meta"),
            None,
            "remove must clear the persisted enabled flag"
        );
        manager3.install_dir(&source).expect("reinstall");
        assert!(
            !manager3.status(id).expect("status").enabled,
            "reinstall after remove starts disabled"
        );
    }

    #[test]
    fn unknown_ids_are_reported() {
        let base = tempfile::tempdir().expect("base");
        let (manager, _gateway, _store) = manager(&base.path().join("root"));
        assert!(matches!(
            manager.info("dev.example.absent"),
            Err(ExtError::UnknownExtension(_))
        ));
        assert!(matches!(
            manager.set_enabled("dev.example.absent", true),
            Err(ExtError::UnknownExtension(_))
        ));
        assert!(matches!(
            manager.remove("dev.example.absent"),
            Err(ExtError::UnknownExtension(_))
        ));
    }

    /// Writes a Lua extension whose entry reads `/data/a.txt` through
    /// the gateway and returns its contents.
    fn write_lua_reader(dir: &Path) {
        std::fs::create_dir_all(dir).expect("extension dir");
        std::fs::write(
            dir.join("sovera.toml"),
            r#"
id = "dev.example.reader"
name = "Reader"
version = "1.0.0"
api = "0"
tier = "script"
entry = "main.lua"

[[capabilities]]
kind = "fs-read"
value = "/data/**"
"#,
        )
        .expect("write manifest");
        std::fs::write(
            dir.join("main.lua"),
            b"return sovera.fs.read('/data/a.txt')",
        )
        .expect("write entry");
    }

    #[cfg(feature = "lua")]
    #[tokio::test]
    async fn invoke_runs_enabled_lua_extension_through_the_gateway() {
        use sovera_core::MountTable;
        use sovera_testkit::MemoryVfs;

        let base = tempfile::tempdir().expect("base");
        let source = base.path().join("package");
        write_lua_reader(&source);
        let (manager, _gateway, store) = manager(&base.path().join("root"));
        manager.install_dir(&source).expect("install");
        manager
            .grant_extension(
                "dev.example.reader",
                &Capability::FsRead("/data/**".to_owned()),
                "/data/**",
            )
            .expect("grant");

        let mut vfs = MemoryVfs::new();
        vfs.insert_file("/data/a.txt", b"hello");
        let mounts =
            MountTable::with_default_backend(Arc::new(vfs) as Arc<dyn sovera_vfs::VfsBackend>);

        // Disabled extensions are denied at the invoke gate, before
        // any guest code runs.
        let denied = manager
            .invoke(
                "dev.example.reader",
                mounts.clone(),
                serde_json::json!(null),
            )
            .await;
        assert!(
            matches!(denied, Err(ExtError::NotGranted(_))),
            "disabled invoke must be denied: {denied:?}"
        );

        manager
            .set_enabled("dev.example.reader", true)
            .expect("enable");
        let result = manager
            .invoke("dev.example.reader", mounts, serde_json::json!(null))
            .await
            .expect("enabled invoke runs");
        assert_eq!(result, serde_json::json!("hello"));
        assert!(store.verify_audit_chain(), "invoke rows must chain");
    }

    #[test]
    fn extension_hooks_audit_and_allow() {
        use sovera_core::{HookDecision, OpContext, OpHook};

        use super::ExtensionHooks;

        let base = tempfile::tempdir().expect("base");
        let (manager, _gateway, store) = manager(&base.path().join("root"));
        let manager = Arc::new(manager);
        let hooks = ExtensionHooks::new(Arc::clone(&manager));
        let ctx = OpContext::new(
            "copy",
            sovera_vfs::VfsPath::parse("/data/a.txt").expect("path"),
        );

        // Decisions stay Allow (no per-extension identity exists to
        // veto on yet), but every decision lands in the audit chain.
        assert_eq!(hooks.before_op(&ctx), HookDecision::Allow);
        assert_eq!(hooks.after_op(&ctx), HookDecision::Allow);
        assert!(store.verify_audit_chain(), "hook audit rows must chain");
    }
}
