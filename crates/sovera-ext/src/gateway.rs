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
//! 3. the user [`GrantStore`] holds a matching grant, mapping ext
//!    `FsRead`/`FsWrite`/`NetFetch` onto core `fs.read`/`fs.write`/
//!    `net.fetch`. `UiPalette` has no core counterpart and needs only
//!    steps 1–2.
//!
//! Every decision is appended to the audit chain (`ext.invoke` on allow,
//! `ext.deny` on refusal) with detail `"<id> <cap> <scope> <outcome>"`.
//!
//! Grants are global (capability+scope), not per-extension; the manifest
//! intersection in step 2 is the mitigation until a per-extension table
//! lands post-M5 (ADR-0017 risks).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, MutexGuard, RwLock, RwLockReadGuard, RwLockWriteGuard};

use sovera_core::{Capability as CoreCapability, GrantStore, Store, scope_matches};

use crate::manager::ExtError;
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

/// The sole enforcement point between extensions and host authority.
///
/// Interior-locked (`&self` methods throughout) so hosts and the manager
/// can share one gateway behind an `Arc` from several threads.
///
/// The grant/audit stores sit behind [`Mutex`]es: `Store` wraps a
/// rusqlite connection and is `Send` but not `Sync`, so a bare
/// `Arc<Store>` field would make the gateway `!Sync` — unusable from
/// the Lua host's `spawn_blocking` thread. The mutex serialises access
/// (matching the store's single-writer design); it is held only across
/// the one store/grant call it guards, never across audit calls or any
/// other code, so lock ordering stays trivial (one lock at a time).
pub struct CapabilityGateway {
    grants: Mutex<Arc<GrantStore>>,
    store: Mutex<Arc<Store>>,
    enabled: RwLock<BTreeSet<String>>,
    manifests: RwLock<BTreeMap<String, ExtensionManifest>>,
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
            grants: Mutex::new(grants),
            store: Mutex::new(store),
            enabled: RwLock::new(BTreeSet::new()),
            manifests: RwLock::new(BTreeMap::new()),
        }
    }

    /// Returns a shared handle to the backing grant store (faces
    /// grant/revoke through it). The gateway's own paths serialise
    /// through its mutex; callers using the returned handle directly
    /// are responsible for not racing the same store.
    pub fn grants(&self) -> Arc<GrantStore> {
        Arc::clone(&self.lock_grants())
    }

    /// Returns a shared handle to the audit store.
    pub fn store(&self) -> Arc<Store> {
        Arc::clone(&self.lock_store())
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
        // Hold the store lock across the append: `Store` is !Sync, so
        // concurrent `&self` appends must be serialised by this mutex.
        // append_audit calls no gateway code, so this cannot deadlock.
        let store = self.lock_store();
        let _ = store.append_audit(action, detail);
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
            // Lock scoped to the check call only; released before any
            // audit (deny paths below audit through the store lock).
            let result = {
                let grants = self.lock_grants();
                grants.check(core, scope)
            };
            match result {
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

    fn lock_grants(&self) -> MutexGuard<'_, Arc<GrantStore>> {
        self.grants
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn lock_store(&self) -> MutexGuard<'_, Arc<Store>> {
        self.store
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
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
            .grant(CoreCapability::FsRead, "/data/**")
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
        grants.grant(CoreCapability::FsRead, "*").expect("grant");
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
            .grant(CoreCapability::FsRead, "/data/**")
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
        grants.grant(CoreCapability::FsRead, "*").expect("grant");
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

        grants.grant(CoreCapability::NetFetch, "*").expect("grant");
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
            .grant(CoreCapability::FsRead, "/data/**")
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
}
