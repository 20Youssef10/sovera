// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

//! Extension manager face for the CLI (`sovera ext ...`, `sovera doctor`).
//!
//! Operates on workstream B's [`ExtensionManager`] (ADR-0017 D5) rooted at
//! the config extensions directory: `<config-dir>/extensions`, where the
//! config directory comes from `sovera_core::config::default_path()`'s
//! parent (`$SOVERA_CONFIG_DIR`, else `dirs::config_dir()/sovera`, else
//! `./.sovera`). Grants and the audit chain live in `<config-dir>/state.db`
//! (core exposes no store-path helper, so the database sits beside
//! `config.toml`); the grant store and audit store are opened on that path
//! and shared with the capability gateway, as B's gateway docs prescribe.
//!
//! Face-specific behaviour on top of the manager:
//!
//! - `install` without `--yes-grant-all` prints the manifest
//!   capabilities and installs nothing — the same print-and-stop consent
//!   gate as the registry paths (`--yes-grant-all` is the scripted
//!   consent flag for the grant step, for this non-interactive face).
//!   With the flag it installs, grants every scoped manifest capability
//!   and enables the extension. `--dry-run` copies and grants nothing
//!   either way.
//! - `install`/`update`/`enable` refuse the native tier with B's
//!   `TierNotImplemented` message before any state changes (the JS tier
//!   loads in this build via sovera-ext's default `js` feature — see
//!   [`ExtensionManager::check_loadable`]).
//! - Install-time grants are per-extension subjects (M6): every scoped
//!   manifest capability is granted via
//!   [`ExtensionManager::grant_extension`] under the extension's id.
//! - `ext registry install <index_url> <id>` fetches through
//!   sovera-ext's registry transport (pinned verification + verified
//!   cache); see [`run_ext_registry_install`].
//! - The enabled set itself is session-scoped in B's gateway, so a fresh
//!   CLI process lists disk-installed extensions as disabled until enabled
//!   in that process; install/update enable within their own invocation.
//!
//! Exit codes follow ADR-0017 D5 via [`ext_to_cli`]: not-granted /
//! signature / hash 4, tier / companion / timeout / protocol / script /
//! registry-unconfigured 5, invalid manifest 2, unknown extension 6, I/O 3.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::Serialize;
use sovera_core::{Capability as CoreCapability, GrantStore, Store, scope_matches};
use sovera_ext::{
    Capability as ExtCapability, CapabilityGateway, ExtError, ExtStatus, ExtensionManager,
    ExtensionManifest, ExtensionTier, PRODUCTION_REGISTRY_PUBKEY, RegistryClient, RegistryEntry,
    RegistryIndex, UreqTransport, install_from_index, parse_manifest, verify_index,
};

use crate::{CliError, render_command_json};

/// Directory holding user configuration and state.
///
/// Derived from `sovera_core::config::default_path()` (that is,
/// `$SOVERA_CONFIG_DIR/config.toml`, else `dirs::config_dir()/sovera/
/// config.toml`, else `./.sovera/config.toml`) by taking its parent, so the
/// CLI resolves the same directory core configuration does.
pub fn config_dir() -> PathBuf {
    sovera_core::config::default_path()
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from(".sovera"))
}

/// Directory extensions are installed into: `<config-dir>/extensions`.
pub fn extensions_root() -> PathBuf {
    config_dir().join("extensions")
}

/// State database holding grants and the audit chain: `<config-dir>/state.db`.
pub fn state_db_path() -> PathBuf {
    config_dir().join("state.db")
}

/// Stable lowercase label for an extension tier.
fn tier_label(tier: ExtensionTier) -> &'static str {
    match tier {
        ExtensionTier::Wasm => "wasm",
        ExtensionTier::Script => "script",
        ExtensionTier::Native => "native",
        ExtensionTier::Js => "js",
    }
}

/// Stable label for one requested capability, `"<kind> <scope>"` or the bare
/// kind for scope-less capabilities such as `ui.palette`.
fn capability_label(capability: &ExtCapability) -> String {
    match capability {
        ExtCapability::FsRead(scope) => format!("fs.read {scope}"),
        ExtCapability::FsWrite(scope) => format!("fs.write {scope}"),
        ExtCapability::UiPalette => "ui.palette".to_owned(),
        ExtCapability::NetFetch(origin) => format!("net.fetch {origin}"),
    }
}

/// Maps a manifest capability to its grant-store counterpart and scope.
/// `UiPalette` has no core counterpart (ADR-0017 D4) and needs no grant.
fn core_capability(capability: &ExtCapability) -> Option<(CoreCapability, &str)> {
    match capability {
        ExtCapability::FsRead(scope) => Some((CoreCapability::FsRead, scope)),
        ExtCapability::FsWrite(scope) => Some((CoreCapability::FsWrite, scope)),
        ExtCapability::NetFetch(origin) => Some((CoreCapability::NetFetch, origin)),
        ExtCapability::UiPalette => None,
    }
}

/// Whether any scoped capability in `capabilities` lacks an exact-subject
/// grant for `ext_id` (a wildcard-only satisfaction still counts as
/// needing a regrant, mirroring `ExtStatus::needs_regrant`).
fn needs_regrant_for(grants: &GrantStore, ext_id: &str, capabilities: &[ExtCapability]) -> bool {
    let exact_rows = grants.list_subject(ext_id).unwrap_or_default();
    capabilities
        .iter()
        .filter_map(core_capability)
        .any(|(capability, scope)| {
            !exact_rows
                .iter()
                .any(|row| row.capability == capability && scope_matches(&row.scope, scope))
        })
}

/// Grants every scoped capability in `manifest` to the extension's own
/// subject (M6 per-extension grants); returns how many grants were
/// written. Core-subject rows are never written for extension installs.
fn grant_manifest(
    manager: &ExtensionManager,
    manifest: &ExtensionManifest,
) -> Result<usize, CliError> {
    let mut granted = 0;
    for capability in &manifest.capabilities {
        if let Some((_core, scope)) = core_capability(capability) {
            manager
                .grant_extension(&manifest.id, capability, scope)
                .map_err(|error| ext_to_cli(&error))?;
            granted += 1;
        }
    }
    Ok(granted)
}

/// Maps B's [`ExtError`] onto the stable CLI exit-code table (ADR-0017 D5).
fn ext_to_cli(error: &ExtError) -> CliError {
    match error {
        ExtError::NotGranted(_)
        | ExtError::InvalidSignature(_)
        | ExtError::HashMismatch(_)
        | ExtError::RegistryInsecureUrl(_)
        | ExtError::HostCallDenied(_) => CliError::PermissionDenied(error.to_string()),
        ExtError::RegistryUnconfigured => CliError::Backend(error.to_string()),
        ExtError::TierNotImplemented(_)
        | ExtError::Timeout
        | ExtError::CompanionUnavailable(_)
        | ExtError::CompanionExited
        | ExtError::Protocol(_)
        | ExtError::Script(_) => CliError::Backend(error.to_string()),
        ExtError::UnknownExtension(id) => CliError::NotFound(format!("extension '{id}'")),
        ExtError::InvalidManifest(_) => CliError::Usage(error.to_string()),
        ExtError::Io(message) => CliError::Io(message.clone()),
    }
}

/// Opens a manager on `root` with grants/audit in the database at
/// `state_db` (created, with parent directories, when missing).
///
/// # Errors
///
/// Returns [`CliError::Io`] when either store cannot be opened.
pub fn open_manager_at(root: &Path, state_db: &Path) -> Result<ExtensionManager, CliError> {
    let grants =
        Arc::new(GrantStore::open(state_db).map_err(|error| CliError::Io(error.to_string()))?);
    let store = Arc::new(Store::open(state_db).map_err(|error| CliError::Io(error.to_string()))?);
    let gateway = Arc::new(CapabilityGateway::new(grants, Arc::clone(&store)));
    // Wire the gateway's mount table at construction (audit H2), so
    // WASM guest→host filesystem callbacks resolve through the core
    // mount seam in normal runs instead of failing closed with
    // "no mount table configured".
    gateway.set_mounts(sovera_core::MountTable::with_local_backend());
    Ok(ExtensionManager::new(root.to_path_buf(), gateway, store))
}

/// Opens the manager at the default locations ([`extensions_root`] and
/// [`state_db_path`]).
///
/// # Errors
///
/// Returns [`CliError::Io`] when a store cannot be opened.
pub fn open_default_manager() -> Result<ExtensionManager, CliError> {
    open_manager_at(&extensions_root(), &state_db_path())
}

/// JSON projection of B's [`ExtStatus`] with string tier/capability labels,
/// keeping the CLI document identical in shape to the TUI snapshot fields.
#[derive(Serialize)]
struct ExtStatusJson {
    id: String,
    name: String,
    version: String,
    tier: String,
    enabled: bool,
    needs_regrant: bool,
    capabilities: Vec<String>,
}

fn status_json(status: &ExtStatus) -> ExtStatusJson {
    ExtStatusJson {
        id: status.id.clone(),
        name: status.name.clone(),
        version: status.version.clone(),
        tier: tier_label(status.tier).to_owned(),
        enabled: status.enabled,
        needs_regrant: status.needs_regrant,
        capabilities: status.capabilities.iter().map(capability_label).collect(),
    }
}

/// Result document for `ext list`.
#[derive(Serialize)]
struct ExtListResult {
    extensions: Vec<ExtStatusJson>,
    total: usize,
}

/// Result document for `ext info` (status fields plus the entry artefact).
#[derive(Serialize)]
struct ExtInfoResult {
    #[serde(flatten)]
    status: ExtStatusJson,
    entry: String,
}

/// Result document for `ext install`.
#[derive(Serialize)]
struct ExtInstallResult {
    id: String,
    installed: bool,
    granted: bool,
    enabled: bool,
    root: String,
    capabilities: Vec<String>,
}

/// Result document for `ext enable` / `ext disable`.
#[derive(Serialize)]
struct ExtToggleResult {
    id: String,
    enabled: bool,
}

/// Result document for `ext remove`.
#[derive(Serialize)]
struct ExtRemoveResult {
    id: String,
    removed: bool,
}

/// Result document for `ext update`.
#[derive(Serialize)]
struct ExtUpdateResult {
    id: String,
    updated: bool,
    needs_regrant: bool,
    capabilities: Vec<String>,
    /// Enabled state after the update. Without `--yes-grant-all` an
    /// actual update always reports `false` (see `installed_disabled`).
    enabled: bool,
    /// True when new code was installed without `--yes-grant-all`
    /// and deliberately left disabled pending fresh consent: the
    /// swapped code must not run immediately under the old grants
    /// (audit SG-L2).
    installed_disabled: bool,
}

/// Entry artefact for `id`: the gateway registration when present in this
/// process, else the on-disk manifest. Unsafe ids never reach the disk
/// fallback.
fn entry_of(manager: &ExtensionManager, id: &str) -> String {
    if let Some(manifest) = manager.gateway().manifest(id) {
        return manifest.entry;
    }
    if id.contains('/') || id.contains('\\') || id.contains('\0') {
        return String::new();
    }
    let path = manager.root().join(id).join("sovera.toml");
    std::fs::read_to_string(path)
        .ok()
        .and_then(|text| parse_manifest(&text).ok())
        .map(|manifest| manifest.entry)
        .unwrap_or_default()
}

/// Refuses the native tier with B's stable message, before any state
/// change. The JS tier loads in this build (sovera-ext default `js`
/// feature); native stays a refuse-load stub for GA.
fn refuse_unavailable_tier(manifest: &ExtensionManifest) -> Result<(), CliError> {
    match manifest.tier {
        ExtensionTier::Native => Err(ext_to_cli(&ExtError::TierNotImplemented(format!(
            "extension tier '{}' is not available in this build",
            tier_label(manifest.tier)
        )))),
        ExtensionTier::Wasm | ExtensionTier::Script | ExtensionTier::Js => Ok(()),
    }
}

fn require_entry_file(src_dir: &Path, manifest: &ExtensionManifest) -> Result<(), CliError> {
    if !src_dir.join(&manifest.entry).is_file() {
        return Err(CliError::Usage(format!(
            "manifest entry '{}' not found in {}",
            manifest.entry,
            src_dir.display()
        )));
    }
    Ok(())
}

/// Resolves an install/update source (directory or `sovera.toml` file) to
/// its directory plus parsed manifest.
fn read_source(src: &Path) -> Result<(PathBuf, ExtensionManifest), CliError> {
    let src_dir = if src.is_dir() {
        src.to_path_buf()
    } else if src.is_file() {
        src.parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .map(Path::to_path_buf)
            .ok_or_else(|| {
                CliError::Usage(format!(
                    "cannot determine extension directory for {}",
                    src.display()
                ))
            })?
    } else {
        return Err(CliError::NotFound(src.display().to_string()));
    };
    let manifest_path = src_dir.join("sovera.toml");
    if !manifest_path.is_file() {
        return Err(CliError::NotFound(manifest_path.display().to_string()));
    }
    let text = std::fs::read_to_string(&manifest_path)
        .map_err(|error| CliError::Io(format!("{}: {error}", manifest_path.display())))?;
    let manifest = parse_manifest(&text).map_err(|error| {
        CliError::Usage(format!(
            "invalid manifest {}: {error}",
            manifest_path.display()
        ))
    })?;
    Ok((src_dir, manifest))
}

// ---------------------------------------------------------------------------
// Command runners (default manager) and their manager-parameterised cores
// ---------------------------------------------------------------------------

fn with_default<T>(
    run: impl FnOnce(&ExtensionManager) -> Result<T, CliError>,
) -> Result<T, CliError> {
    let manager = open_default_manager()?;
    run(&manager)
}

/// `sovera ext list`.
pub fn run_ext_list(json: bool) -> Result<String, CliError> {
    with_default(|manager| list_with(manager, json))
}

fn list_with(manager: &ExtensionManager, json: bool) -> Result<String, CliError> {
    let statuses = manager.list();
    if json {
        let extensions: Vec<ExtStatusJson> = statuses.iter().map(status_json).collect();
        let total = extensions.len();
        render_command_json("ext.list", false, &ExtListResult { extensions, total })
    } else if statuses.is_empty() {
        Ok("no extensions installed\n".to_owned())
    } else {
        let mut output = String::new();
        for status in &statuses {
            output.push_str(&format!(
                "{} {} {} {} enabled={} regrant={}\n",
                status.id,
                status.name,
                status.version,
                tier_label(status.tier),
                status.enabled,
                status.needs_regrant
            ));
        }
        Ok(output)
    }
}

/// `sovera ext info <id>`.
pub fn run_ext_info(id: &str, json: bool) -> Result<String, CliError> {
    with_default(|manager| info_with(manager, id, json))
}

fn info_with(manager: &ExtensionManager, id: &str, json: bool) -> Result<String, CliError> {
    let status = manager.info(id).map_err(|error| ext_to_cli(&error))?;
    let entry = entry_of(manager, id);
    if json {
        render_command_json(
            "ext.info",
            false,
            &ExtInfoResult {
                status: status_json(&status),
                entry,
            },
        )
    } else {
        Ok(format!(
            "{} {} {} {} enabled={} regrant={} entry={}\n",
            status.id,
            status.name,
            status.version,
            tier_label(status.tier),
            status.enabled,
            status.needs_regrant,
            entry
        ))
    }
}

/// `sovera ext install <path> [--dry-run] [--yes-grant-all]`.
///
/// Without `--yes-grant-all` this only prints the manifest
/// capabilities and installs nothing (dry-run-shaped output, exit 0),
/// exactly like the registry install paths; with the flag it
/// installs, grants every scoped capability and enables the
/// extension. `--dry-run` never installs or grants.
pub fn run_ext_install(
    path: &str,
    dry_run: bool,
    grant_all: bool,
    json: bool,
) -> Result<String, CliError> {
    with_default(|manager| install_with(manager, Path::new(path), dry_run, grant_all, json))
}

fn install_with(
    manager: &ExtensionManager,
    src: &Path,
    dry_run: bool,
    grant_all: bool,
    json: bool,
) -> Result<String, CliError> {
    let (src_dir, manifest) = read_source(src)?;
    refuse_unavailable_tier(&manifest)?;
    require_entry_file(&src_dir, &manifest)?;
    let dest = manager.root().join(&manifest.id);
    let capabilities: Vec<String> = manifest.capabilities.iter().map(capability_label).collect();
    if dry_run || !grant_all {
        // Print-and-stop, exactly like the registry install paths
        // below: without the consent flag the capabilities are shown
        // but nothing is installed, granted or enabled. Printing a
        // list to a non-interactive stdout is not consent, so the
        // unconditional grant this replaced silently persisted
        // fs.write/net.fetch grants for an untrusted local extension.
        let result = ExtInstallResult {
            id: manifest.id.clone(),
            installed: false,
            granted: false,
            enabled: false,
            root: dest.display().to_string(),
            capabilities,
        };
        return render_install(&result, true, !grant_all, json);
    }
    let installed = manager
        .install_dir(&src_dir)
        .map_err(|error| ext_to_cli(&error))?;
    let granted = grant_manifest(manager, &installed)? > 0;
    manager
        .set_enabled(&installed.id, true)
        .map_err(|error| ext_to_cli(&error))?;
    let enabled = manager
        .info(&installed.id)
        .map(|status| status.enabled)
        .unwrap_or(false);
    let result = ExtInstallResult {
        id: installed.id.clone(),
        installed: true,
        granted,
        enabled,
        root: dest.display().to_string(),
        capabilities,
    };
    render_install(&result, false, false, json)
}

/// Renders an install outcome. `dry_run` is the preview rendering (the
/// JSON envelope's `dry_run` flag, and "would install" in human
/// output); `needs_consent` marks the preview taken because
/// `--yes-grant-all` was missing, so the human line says how to
/// actually install instead of implying the grants already happened.
fn render_install(
    result: &ExtInstallResult,
    dry_run: bool,
    needs_consent: bool,
    json: bool,
) -> Result<String, CliError> {
    if json {
        render_command_json("ext.install", dry_run, result)
    } else {
        let mut output = String::new();
        for capability in &result.capabilities {
            output.push_str(&format!("grant {capability}\n"));
        }
        if dry_run {
            output.push_str(&format!("would install {} {}", result.id, result.root));
            if needs_consent {
                output.push_str("; re-run with --yes-grant-all to install and grant");
            }
            output.push('\n');
        } else {
            output.push_str(&format!(
                "installed {} {} (enabled={})\n",
                result.id, result.root, result.enabled
            ));
        }
        Ok(output)
    }
}

/// `sovera ext disable <id>`.
pub fn run_ext_disable(id: &str, json: bool) -> Result<String, CliError> {
    with_default(|manager| toggle_with(manager, id, false, json))
}

/// `sovera ext enable <id>`.
pub fn run_ext_enable(id: &str, json: bool) -> Result<String, CliError> {
    with_default(|manager| toggle_with(manager, id, true, json))
}

fn toggle_with(
    manager: &ExtensionManager,
    id: &str,
    enable: bool,
    json: bool,
) -> Result<String, CliError> {
    manager.info(id).map_err(|error| ext_to_cli(&error))?;
    if enable {
        // Loading-adjacent: refuse unloadable tiers here too (exit 5).
        manager
            .check_loadable(id)
            .map_err(|error| ext_to_cli(&error))?;
    }
    manager
        .set_enabled(id, enable)
        .map_err(|error| ext_to_cli(&error))?;
    let enabled = manager
        .info(id)
        .map(|status| status.enabled)
        .unwrap_or(enable);
    if json {
        render_command_json(
            if enable { "ext.enable" } else { "ext.disable" },
            false,
            &ExtToggleResult {
                id: id.to_owned(),
                enabled,
            },
        )
    } else {
        Ok(format!("{id} enabled={enabled}\n"))
    }
}

/// Converts installed extensions into the TUI panel snapshot rows.
pub fn tui_snapshot(manager: &ExtensionManager) -> Vec<sovera_tui::ExtStatus> {
    manager.list()
}

/// `sovera ext remove <id>`.
pub fn run_ext_remove(id: &str, json: bool) -> Result<String, CliError> {
    with_default(|manager| remove_with(manager, id, json))
}

fn remove_with(manager: &ExtensionManager, id: &str, json: bool) -> Result<String, CliError> {
    manager.remove(id).map_err(|error| ext_to_cli(&error))?;
    if json {
        render_command_json(
            "ext.remove",
            false,
            &ExtRemoveResult {
                id: id.to_owned(),
                removed: true,
            },
        )
    } else {
        Ok(format!("removed {id}\n"))
    }
}

/// `sovera ext update <path> [--dry-run] [--yes-grant-all]`.
///
/// The new code is installed either way (unless `--dry-run`). With
/// `--yes-grant-all`, newly requested scopes are granted and the
/// previous enabled state is restored; without it, no new scopes are
/// granted and the updated extension is left **disabled** until
/// granted and enabled again (audit SG-L2).
pub fn run_ext_update(
    path: &str,
    dry_run: bool,
    grant_all: bool,
    json: bool,
) -> Result<String, CliError> {
    with_default(|manager| update_with(manager, Path::new(path), dry_run, grant_all, json))
}

fn update_with(
    manager: &ExtensionManager,
    src: &Path,
    dry_run: bool,
    grant_all: bool,
    json: bool,
) -> Result<String, CliError> {
    let (src_dir, manifest) = read_source(src)?;
    refuse_unavailable_tier(&manifest)?;
    require_entry_file(&src_dir, &manifest)?;
    let previous = manager
        .info(&manifest.id)
        .map_err(|error| ext_to_cli(&error))?;
    let capabilities: Vec<String> = manifest.capabilities.iter().map(capability_label).collect();
    if dry_run {
        let result = ExtUpdateResult {
            id: manifest.id.clone(),
            updated: false,
            needs_regrant: needs_regrant_for(
                manager.gateway().grants(),
                &manifest.id,
                &manifest.capabilities,
            ),
            capabilities,
            enabled: previous.enabled,
            installed_disabled: false,
        };
        return render_update(&result, true, false, json);
    }
    let updated = manager
        .update(&manifest.id, &src_dir)
        .map_err(|error| ext_to_cli(&error))?;
    if grant_all {
        grant_manifest(manager, &updated)?;
        manager
            .set_enabled(&updated.id, previous.enabled)
            .map_err(|error| ext_to_cli(&error))?;
    } else {
        // SG-L2: the code was swapped without fresh consent, so it
        // must not run immediately under the old grants. Leave the
        // extension disabled (regardless of its previous state) until
        // the user grants/enables it again; new scopes already deny
        // via manifest intersection, this closes the code-swap half.
        manager
            .set_enabled(&updated.id, false)
            .map_err(|error| ext_to_cli(&error))?;
    }
    let status = manager.info(&updated.id).ok();
    let result = ExtUpdateResult {
        id: updated.id.clone(),
        updated: true,
        needs_regrant: status.as_ref().map(|s| s.needs_regrant).unwrap_or(true),
        capabilities,
        enabled: status.map(|s| s.enabled).unwrap_or(false),
        installed_disabled: !grant_all,
    };
    render_update(&result, false, !grant_all, json)
}

/// Renders an update outcome. `needs_consent` marks an actual update
/// taken without `--yes-grant-all`: the human line says the extension
/// was left disabled instead of implying it kept running (SG-L2),
/// mirroring `render_install`'s preview wording.
fn render_update(
    result: &ExtUpdateResult,
    dry_run: bool,
    needs_consent: bool,
    json: bool,
) -> Result<String, CliError> {
    if json {
        render_command_json("ext.update", dry_run, result)
    } else if needs_consent {
        Ok(format!(
            "updated {} regrant={} enabled=false (left disabled: \
             re-run with --yes-grant-all to grant, then enable)\n",
            result.id, result.needs_regrant
        ))
    } else {
        Ok(format!(
            "{} {} regrant={} enabled={}\n",
            if dry_run { "would update" } else { "updated" },
            result.id,
            result.needs_regrant,
            result.enabled
        ))
    }
}

/// Result document for `ext invoke`.
#[derive(Serialize)]
struct ExtInvokeResult {
    id: String,
    result: serde_json::Value,
}

/// `sovera ext invoke <id> [--payload <json>] [--json]`.
///
/// Runs the installed, enabled extension `id` through its tier host
/// ([`ExtensionManager::invoke`]) with the gateway's mount table
/// wired to the local scheme; every host call the guest makes still
/// passes the gateway's manifest+grant checks, and a disabled or
/// ungranted extension is denied exactly as in the library hosts.
/// `payload` is JSON text for the JS/WASM tiers (Lua scripts take
/// no payload).
pub async fn run_ext_invoke(id: &str, payload: &str, json: bool) -> Result<String, CliError> {
    let payload: serde_json::Value = serde_json::from_str(payload)
        .map_err(|error| CliError::Usage(format!("invalid --payload JSON: {error}")))?;
    let manager = open_default_manager()?;
    invoke_with(&manager, id, payload, json).await
}

async fn invoke_with(
    manager: &ExtensionManager,
    id: &str,
    payload: serde_json::Value,
    json: bool,
) -> Result<String, CliError> {
    let result = manager
        .invoke(id, sovera_core::MountTable::with_local_backend(), payload)
        .await
        .map_err(|error| ext_to_cli(&error))?;
    if json {
        render_command_json(
            "ext.invoke",
            false,
            &ExtInvokeResult {
                id: id.to_owned(),
                result,
            },
        )
    } else {
        // Lua results are scalar strings and print bare; structured
        // JS/WASM results print as JSON text.
        let mut text = match &result {
            serde_json::Value::String(text) => text.clone(),
            other => other.to_string(),
        };
        if !text.ends_with('\n') {
            text.push('\n');
        }
        Ok(text)
    }
}

// ---------------------------------------------------------------------------
// Signed registry v0 (`ext registry verify`, `ext install-registry`)
// ---------------------------------------------------------------------------

/// JSON projection of one registry entry.
#[derive(Serialize)]
struct RegistryEntryJson {
    id: String,
    name: String,
    version: String,
    api: String,
    tier: String,
    capabilities: Vec<String>,
    sha256: String,
    size: u64,
    url: String,
    publisher: String,
}

fn entry_json(entry: &RegistryEntry) -> RegistryEntryJson {
    RegistryEntryJson {
        id: entry.id.clone(),
        name: entry.name.clone(),
        version: entry.version.clone(),
        api: entry.api.clone(),
        tier: tier_label(entry.tier).to_owned(),
        capabilities: entry.capabilities.iter().map(capability_label).collect(),
        sha256: entry.sha256.clone(),
        size: entry.size,
        url: entry.url.clone(),
        publisher: entry.publisher.clone(),
    }
}

/// Result document for `ext registry verify`.
#[derive(Serialize)]
struct RegistryVerifyResult {
    entries: Vec<RegistryEntryJson>,
    total: usize,
}

/// Result document for `ext install-registry`.
#[derive(Serialize)]
struct RegistryInstallResult {
    id: String,
    installed: bool,
    granted: bool,
    enabled: bool,
    root: String,
    capabilities: Vec<String>,
}

fn read_index_bytes(file: &str) -> Result<Vec<u8>, CliError> {
    std::fs::read(Path::new(file)).map_err(|error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            CliError::NotFound(file.to_owned())
        } else {
            CliError::Io(format!("{file}: {error}"))
        }
    })
}

fn render_registry_verify(index: &RegistryIndex, json: bool) -> Result<String, CliError> {
    if json {
        let entries: Vec<RegistryEntryJson> = index.entries.iter().map(entry_json).collect();
        let total = entries.len();
        render_command_json(
            "ext.registry.verify",
            false,
            &RegistryVerifyResult { entries, total },
        )
    } else if index.entries.is_empty() {
        Ok("no registry entries\n".to_owned())
    } else {
        let mut output = String::new();
        for entry in &index.entries {
            output.push_str(&format!(
                "{} {} {} sha256={} size={} url={}\n",
                entry.id,
                entry.version,
                tier_label(entry.tier),
                entry.sha256,
                entry.size,
                entry.url
            ));
        }
        Ok(output)
    }
}

/// `sovera ext registry verify <signed-index-file>`.
///
/// Verifies the Ed25519 signature over the exact index bytes against the
/// pinned production pubkey ([`sovera_ext::registry::verify_index_pinned`])
/// and prints the entries. Signature failure exits 4; a zeroed (unconfigured)
/// pinned key exits 5, fail-closed.
pub fn run_ext_registry_verify(file: &str, json: bool) -> Result<String, CliError> {
    let bytes = read_index_bytes(file)?;
    let index =
        sovera_ext::registry::verify_index_pinned(&bytes).map_err(|error| ext_to_cli(&error))?;
    render_registry_verify(&index, json)
}

/// Library-level verify against an explicit pubkey; the CLI wrapper above
/// always uses the pinned key. Tests pass the seed-key pubkey here (the
/// pinned production key would reject test-signed fixtures).
pub fn run_ext_registry_verify_with_pubkey(
    file: &str,
    pubkey: [u8; 32],
    json: bool,
) -> Result<String, CliError> {
    let bytes = read_index_bytes(file)?;
    let index = verify_index(&bytes, pubkey).map_err(|error| ext_to_cli(&error))?;
    render_registry_verify(&index, json)
}

/// Resolves a registry entry `url` to a local package path.
///
/// Plain paths and `file://` URLs are supported. `http(s)://` URLs are
/// refused (exit 5): this build does not fetch packages over the network.
fn registry_package_path(url: &str) -> Result<PathBuf, CliError> {
    let lower = url.to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") {
        return Err(CliError::Backend(
            "registry http(s) package downloads are not available in this build (M5); \
             point the entry url at a local package path"
                .to_owned(),
        ));
    }
    Ok(PathBuf::from(url.strip_prefix("file://").unwrap_or(url)))
}

/// `sovera ext install-registry <signed-index-file> <id> [--yes-grant-all]`.
///
/// Verifies the signed index against the pinned pubkey, finds `id`, and —
/// only with `--yes-grant-all` — installs its package (local path or
/// `file://` URL; http(s) is refused), grants the manifest capabilities
/// and enables it, mirroring `ext install`. Without the flag it prints the
/// entry's capabilities and installs nothing (dry-run style, exit 0).
pub fn run_ext_install_registry(
    index_file: &str,
    id: &str,
    grant_all: bool,
    json: bool,
) -> Result<String, CliError> {
    with_default(|manager| {
        install_registry_with_pubkey(
            manager,
            index_file,
            id,
            grant_all,
            PRODUCTION_REGISTRY_PUBKEY,
            json,
        )
    })
}

fn install_registry_with_pubkey(
    manager: &ExtensionManager,
    index_file: &str,
    id: &str,
    grant_all: bool,
    pubkey: [u8; 32],
    json: bool,
) -> Result<String, CliError> {
    let bytes = read_index_bytes(index_file)?;
    let index = verify_index(&bytes, pubkey).map_err(|error| ext_to_cli(&error))?;
    let entry = index
        .entries
        .iter()
        .find(|candidate| candidate.id == id)
        .cloned()
        .ok_or_else(|| CliError::NotFound(format!("registry entry '{id}'")))?;
    if entry.tier == ExtensionTier::Native {
        return Err(ext_to_cli(&ExtError::TierNotImplemented(format!(
            "extension tier '{}' is not available in this build",
            tier_label(entry.tier)
        ))));
    }
    let capabilities: Vec<String> = entry.capabilities.iter().map(capability_label).collect();
    let root = manager.root().join(&entry.id);
    if !grant_all {
        let result = RegistryInstallResult {
            id: entry.id.clone(),
            installed: false,
            granted: false,
            enabled: false,
            root: root.display().to_string(),
            capabilities,
        };
        return render_registry_install(&result, true, json);
    }
    let package_path = registry_package_path(&entry.url)?;
    if !package_path.is_file() {
        return Err(CliError::NotFound(package_path.display().to_string()));
    }
    let manifest = install_from_index(&package_path, &entry, manager.root())
        .map_err(|error| ext_to_cli(&error))?;
    manager.gateway().register_manifest(manifest.clone());
    let granted = grant_manifest(manager, &manifest)? > 0;
    manager
        .set_enabled(&manifest.id, true)
        .map_err(|error| ext_to_cli(&error))?;
    let enabled = manager
        .info(&manifest.id)
        .map(|status| status.enabled)
        .unwrap_or(false);
    let result = RegistryInstallResult {
        id: manifest.id.clone(),
        installed: true,
        granted,
        enabled,
        root: root.display().to_string(),
        capabilities,
    };
    render_registry_install(&result, false, json)
}

fn render_registry_install(
    result: &RegistryInstallResult,
    dry_run: bool,
    json: bool,
) -> Result<String, CliError> {
    if json {
        render_command_json("ext.registry.install", dry_run, result)
    } else {
        let mut output = String::new();
        for capability in &result.capabilities {
            output.push_str(&format!("grant {capability}\n"));
        }
        if dry_run {
            output.push_str(&format!(
                "would install {} {}; re-run with --yes-grant-all to install and grant\n",
                result.id, result.root
            ));
        } else {
            output.push_str(&format!(
                "installed {} {} (enabled={})\n",
                result.id, result.root, result.enabled
            ));
        }
        Ok(output)
    }
}

/// `sovera ext registry install <index_url> <id> [--yes-grant-all]`.
///
/// Fetches the signed index through sovera-ext's registry transport
/// (`ureq`/rustls, pinned verification before parse, verified cache in
/// `<config-dir>/registry-cache/`), then — mirroring
/// `ext install-registry` — prints the entry capabilities and installs
/// nothing without `--yes-grant-all`. With the flag it installs via
/// [`ExtensionManager::install_from_registry`], grants every scoped
/// capability to the extension's own subject, and enables it. Cleartext
/// `http://` index/package URLs are refused (exit 4).
///
/// The clap wiring (`RegistryAction::Install`) lives in `main.rs` and is
/// outside this face module's file surface; this is the command core it
/// dispatches to.
pub fn run_ext_registry_install(
    index_url: &str,
    id: &str,
    grant_all: bool,
    json: bool,
) -> Result<String, CliError> {
    with_default(|manager| {
        let client = RegistryClient::new(
            Arc::new(UreqTransport::new()),
            index_url.to_owned(),
            config_dir().join("registry-cache"),
        );
        registry_install_network_with(manager, &client, id, grant_all, json)
    })
}

fn registry_install_network_with(
    manager: &ExtensionManager,
    client: &RegistryClient,
    id: &str,
    grant_all: bool,
    json: bool,
) -> Result<String, CliError> {
    let (index, _from_cache) = client.fetch_index().map_err(|error| ext_to_cli(&error))?;
    let entry = index
        .entries
        .iter()
        .find(|candidate| candidate.id == id)
        .cloned()
        .ok_or_else(|| CliError::NotFound(format!("registry entry '{id}'")))?;
    if entry.tier == ExtensionTier::Native {
        return Err(ext_to_cli(&ExtError::TierNotImplemented(format!(
            "extension tier '{}' is not available in this build",
            tier_label(entry.tier)
        ))));
    }
    let capabilities: Vec<String> = entry.capabilities.iter().map(capability_label).collect();
    let root = manager.root().join(&entry.id);
    if !grant_all {
        let result = RegistryInstallResult {
            id: entry.id.clone(),
            installed: false,
            granted: false,
            enabled: false,
            root: root.display().to_string(),
            capabilities,
        };
        return render_registry_install(&result, true, json);
    }
    let manifest = manager
        .install_from_registry(client, id)
        .map_err(|error| ext_to_cli(&error))?;
    let granted = grant_manifest(manager, &manifest)? > 0;
    manager
        .set_enabled(&manifest.id, true)
        .map_err(|error| ext_to_cli(&error))?;
    let enabled = manager
        .info(&manifest.id)
        .map(|status| status.enabled)
        .unwrap_or(false);
    let result = RegistryInstallResult {
        id: manifest.id.clone(),
        installed: true,
        granted,
        enabled,
        root: root.display().to_string(),
        capabilities,
    };
    render_registry_install(&result, false, json)
}

// ---------------------------------------------------------------------------
// Doctor: companion (sovera-extwasm) availability probe
// ---------------------------------------------------------------------------

/// Minimal `sovera doctor` report.
///
/// Serialised inside the common command envelope (audit M-15), so
/// the JSON document is `{schema_version, command, dry_run, result}`
/// with this struct as `result` — the envelope carries the schema
/// version, so the report itself no longer duplicates it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DoctorReport {
    /// `"available"` when the companion binary resolves, else `"absent"`.
    pub wasm_host: String,
    /// Resolved companion path, when available.
    pub companion_path: Option<String>,
    /// SOVERA version (workspace version via `sovera_core::version`).
    pub version: String,
}

/// Resolves the companion binary: an explicit override wins, otherwise the
/// sibling of `exe`. Returns `Some(path)` only for an existing executable
/// file.
pub fn resolve_companion(exe: &Path, override_path: Option<&Path>) -> Option<PathBuf> {
    if let Some(path) = override_path {
        return is_executable_file(path).then(|| path.to_path_buf());
    }
    let candidate = exe.parent()?.join(companion_name());
    is_executable_file(&candidate).then_some(candidate)
}

fn companion_name() -> &'static str {
    if cfg!(windows) {
        "sovera-extwasm.exe"
    } else {
        "sovera-extwasm"
    }
}

/// Whether `path` is a regular file the current user could execute.
pub fn is_executable_file(path: &Path) -> bool {
    let Ok(metadata) = std::fs::metadata(path) else {
        return false;
    };
    metadata.is_file() && {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            metadata.permissions().mode() & 0o111 != 0
        }
        #[cfg(not(unix))]
        {
            true
        }
    }
}

/// Builds a doctor report for the binary at `exe` with an optional
/// `$SOVERA_EXTWASM`-style override. Pure apart from filesystem probes, so
/// tests can drive it with fixture paths and never mutate the environment.
pub fn doctor_report(exe: &Path, override_path: Option<&Path>) -> DoctorReport {
    let companion = resolve_companion(exe, override_path);
    DoctorReport {
        wasm_host: if companion.is_some() {
            "available"
        } else {
            "absent"
        }
        .to_owned(),
        companion_path: companion.map(|path| path.display().to_string()),
        version: sovera_core::version().to_owned(),
    }
}

/// Renders a doctor report (JSON in the common envelope, or the
/// human `wasm_host:` lines).
///
/// Exit-code honesty (audit H-15): an absent companion is a failed
/// gate, not a successful report — the rendered output is still
/// returned, wrapped in [`CliError::Partial`] with a
/// [`CliError::Backend`] error (exit 5, the same mapping
/// `ext_to_cli` gives an unavailable companion) so `sovera doctor`
/// can gate scripts and CI. Split from [`run_doctor`] so tests can
/// drive both outcomes with fabricated reports.
fn render_doctor(report: &DoctorReport, json: bool) -> Result<String, CliError> {
    let output = if json {
        render_command_json("doctor", false, report)?
    } else {
        format!(
            "wasm_host: {}\ncompanion_path: {}\nversion: {}\n",
            report.wasm_host,
            report.companion_path.as_deref().unwrap_or("-"),
            report.version
        )
    };
    if report.wasm_host == "absent" {
        Err(CliError::with_output(
            output,
            CliError::Backend(
                "sovera-extwasm companion is absent (no executable companion found)".to_owned(),
            ),
        ))
    } else {
        Ok(output)
    }
}

/// `sovera doctor`. The companion is `$SOVERA_EXTWASM` when set, else the
/// sibling of the current executable. Exits 5 (via
/// [`CliError::Partial`], output still printed) when the companion is
/// absent, so the command can gate on companion availability.
pub fn run_doctor(json: bool) -> Result<String, CliError> {
    let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("sovera"));
    let override_path = std::env::var_os("SOVERA_EXTWASM").map(PathBuf::from);
    let report = doctor_report(&exe, override_path.as_deref());
    render_doctor(&report, json)
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};
    use std::sync::Arc;

    use super::{
        DoctorReport, doctor_report, info_with, install_registry_with_pubkey, install_with,
        is_executable_file, list_with, needs_regrant_for, render_doctor, resolve_companion,
        run_ext_registry_verify_with_pubkey, toggle_with, update_with,
    };
    use crate::CliError;
    use sovera_core::{Capability as CoreCapability, GrantStore, Store};
    use sovera_ext::{
        Capability as ExtCapability, CapabilityGateway, ExtensionManager, ExtensionTier,
        RegistryEntry, RegistryIndex,
    };

    fn test_manager(root: &Path) -> ExtensionManager {
        let grants = Arc::new(GrantStore::open_in_memory().expect("grants"));
        let store = Arc::new(Store::open_in_memory().expect("store"));
        let gateway = Arc::new(CapabilityGateway::new(grants, Arc::clone(&store)));
        ExtensionManager::new(root.to_path_buf(), gateway, store)
    }

    fn write_source_ext(
        parent: &Path,
        dirname: &str,
        id: &str,
        version: &str,
        tier: &str,
        entry: &str,
        extra_capabilities: &str,
    ) -> PathBuf {
        let dir = parent.join(dirname);
        std::fs::create_dir_all(&dir).expect("create source dir");
        std::fs::write(dir.join(entry), b"-- entry\n").expect("write entry");
        let manifest = format!(
            "id = \"{id}\"\nname = \"Example {id}\"\nversion = \"{version}\"\napi = \"0\"\ntier = \"{tier}\"\nentry = \"{entry}\"\n{extra_capabilities}"
        );
        std::fs::write(dir.join("sovera.toml"), manifest).expect("write manifest");
        dir
    }

    /// Escapes a filesystem path for interpolation into a TOML basic
    /// string: Windows temp paths contain backslashes (`C:\\Users\\...`),
    /// which TOML would otherwise read as escape sequences (invalid
    /// unicode escapes included).
    fn toml_escape(value: &str) -> String {
        value.replace('\\', "\\\\").replace('"', "\\\"")
    }

    /// Escapes a filesystem path for interpolation into a Lua
    /// single-quoted string: Windows temp paths contain backslashes
    /// (`C:\Users\...`), which Lua would otherwise read as escape
    /// sequences (invalid ones such as `\U` included).
    fn lua_escape(value: &str) -> String {
        value.chars().flat_map(|ch| ch.escape_debug()).collect()
    }

    fn read_capability_block(scope: &str) -> String {
        format!(
            "[[capabilities]]\nkind = \"fs-read\"\nvalue = \"{}\"\n",
            toml_escape(scope)
        )
    }

    #[test]
    fn install_grants_then_list_disable_enable_round_trip() {
        let dir = tempfile::tempdir().expect("temp dir");
        let scope = format!("{}/**", dir.path().display());
        let src = write_source_ext(
            dir.path(),
            "src-v1",
            "dev.example.tagger",
            "0.1.0",
            "script",
            "main.lua",
            &read_capability_block(&scope),
        );
        let root = dir.path().join("extensions");
        let manager = test_manager(&root);

        // Real installs require the consent flag (see the gate test
        // below); this round-trip drives the granted path.
        let output = install_with(&manager, &src, false, true, true).expect("install");
        let document: serde_json::Value = serde_json::from_str(&output).expect("valid JSON");
        assert_eq!(document["schema_version"], 1);
        assert_eq!(document["command"], "ext.install");
        assert_eq!(document["result"]["id"], "dev.example.tagger");
        assert_eq!(document["result"]["installed"], true);
        assert_eq!(document["result"]["granted"], true);
        assert_eq!(document["result"]["enabled"], true);

        let status = manager.info("dev.example.tagger").expect("status");
        assert!(status.enabled && !status.needs_regrant);
        assert!(
            manager
                .gateway()
                .grants()
                .check_subject(
                    "dev.example.tagger",
                    CoreCapability::FsRead,
                    &format!("{scope}/a.txt")
                )
                .expect("per-extension grant check")
        );
        assert!(
            !manager
                .gateway()
                .grants()
                .check(CoreCapability::FsRead, &format!("{scope}/a.txt"))
                .expect("core grant check")
        );

        let listed = list_with(&manager, true).expect("list json");
        let document: serde_json::Value = serde_json::from_str(&listed).expect("valid JSON");
        assert_eq!(document["command"], "ext.list");
        assert_eq!(document["result"]["total"], 1);
        assert_eq!(document["result"]["extensions"][0]["tier"], "script");
        assert_eq!(
            document["result"]["extensions"][0]["capabilities"][0],
            format!("fs.read {scope}")
        );

        let info = info_with(&manager, "dev.example.tagger", true).expect("info json");
        let document: serde_json::Value = serde_json::from_str(&info).expect("valid JSON");
        assert_eq!(document["result"]["entry"], "main.lua");

        let disabled = toggle_with(&manager, "dev.example.tagger", false, true).expect("disable");
        let document: serde_json::Value = serde_json::from_str(&disabled).expect("valid JSON");
        assert_eq!(document["result"]["enabled"], false);
        let enabled = toggle_with(&manager, "dev.example.tagger", true, false).expect("enable");
        assert_eq!(enabled, "dev.example.tagger enabled=true\n");
    }

    #[test]
    fn install_without_grant_flag_prints_capabilities_and_installs_nothing() {
        let dir = tempfile::tempdir().expect("temp dir");
        let scope = format!("{}/**", dir.path().display());
        let src = write_source_ext(
            dir.path(),
            "src-v1",
            "dev.example.tagger",
            "0.1.0",
            "script",
            "main.lua",
            &read_capability_block(&scope),
        );
        let root = dir.path().join("extensions");
        let manager = test_manager(&root);

        // JSON preview: capabilities listed, dry-run shaped, and no
        // state changes behind it — nothing installed, granted or
        // enabled (the ws3 H-1 regression: printing is not consent).
        let output = install_with(&manager, &src, false, false, true).expect("install preview");
        let document: serde_json::Value = serde_json::from_str(&output).expect("valid JSON");
        assert_eq!(document["command"], "ext.install");
        assert_eq!(document["dry_run"], true);
        assert_eq!(document["result"]["installed"], false);
        assert_eq!(document["result"]["granted"], false);
        assert_eq!(document["result"]["enabled"], false);
        assert_eq!(
            document["result"]["capabilities"][0],
            format!("fs.read {scope}")
        );
        assert!(
            manager.list().is_empty(),
            "nothing installed without the flag"
        );
        assert!(
            !manager
                .gateway()
                .grants()
                .check_subject(
                    "dev.example.tagger",
                    CoreCapability::FsRead,
                    &format!("{scope}/a.txt")
                )
                .expect("grant check"),
            "no grant may be persisted without the flag"
        );
        assert!(
            !root.join("dev.example.tagger").exists(),
            "no extension tree may be copied without the flag"
        );

        // Human preview lists the would-be grants and says how to
        // consent, without claiming an install happened.
        let human = install_with(&manager, &src, false, false, false).expect("human preview");
        assert!(
            human.contains(&format!("grant fs.read {scope}\n")),
            "{human}"
        );
        assert!(
            human.contains("would install dev.example.tagger"),
            "{human}"
        );
        assert!(
            human.contains("re-run with --yes-grant-all to install and grant"),
            "{human}"
        );
        assert!(manager.list().is_empty(), "human preview installs nothing");

        // With the flag, the same source installs, grants and enables.
        let output = install_with(&manager, &src, false, true, true).expect("consented install");
        let document: serde_json::Value = serde_json::from_str(&output).expect("valid JSON");
        assert_eq!(document["dry_run"], false);
        assert_eq!(document["result"]["installed"], true);
        assert_eq!(document["result"]["granted"], true);
        assert_eq!(document["result"]["enabled"], true);
        let status = manager.info("dev.example.tagger").expect("status");
        assert!(status.enabled && !status.needs_regrant);
    }

    #[test]
    fn dry_run_install_and_update_raise_no_writes_and_new_scopes_need_regrant() {
        let dir = tempfile::tempdir().expect("temp dir");
        let scope = format!("{}/**", dir.path().display());
        let src = write_source_ext(
            dir.path(),
            "src-v1",
            "dev.example.tagger",
            "0.1.0",
            "script",
            "main.lua",
            &read_capability_block(&scope),
        );
        let root = dir.path().join("extensions");
        let manager = test_manager(&root);

        let preview = install_with(&manager, &src, true, false, true).expect("dry install");
        let document: serde_json::Value = serde_json::from_str(&preview).expect("valid JSON");
        assert_eq!(document["dry_run"], true);
        assert_eq!(document["result"]["installed"], false);
        assert!(manager.list().is_empty(), "dry run must not install");

        install_with(&manager, &src, false, true, true).expect("install");

        let widened_caps = format!(
            "[[capabilities]]\nkind = \"fs-write\"\nvalue = \"{}/out/**\"\n",
            toml_escape(&dir.path().display().to_string())
        );
        let src_v2 = write_source_ext(
            dir.path(),
            "src-v2",
            "dev.example.tagger",
            "0.2.0",
            "script",
            "main.lua",
            &format!("{}{widened_caps}", read_capability_block(&scope)),
        );
        let preview = update_with(&manager, &src_v2, true, false, true).expect("dry update");
        let document: serde_json::Value = serde_json::from_str(&preview).expect("valid JSON");
        assert_eq!(document["result"]["updated"], false);
        assert_eq!(document["result"]["needs_regrant"], true);
        assert_eq!(
            document["result"]["enabled"], true,
            "dry update reports the unchanged enabled state"
        );
        assert_eq!(document["result"]["installed_disabled"], false);

        // Without the consent flag the new code is installed but the
        // extension is left disabled (audit SG-L2): swapped code must
        // not run under the old grants without fresh consent.
        let updated = update_with(&manager, &src_v2, false, false, true).expect("update");
        let document: serde_json::Value = serde_json::from_str(&updated).expect("valid JSON");
        assert_eq!(document["result"]["updated"], true);
        assert_eq!(document["result"]["needs_regrant"], true);
        assert_eq!(document["result"]["enabled"], false);
        assert_eq!(document["result"]["installed_disabled"], true);

        let status = manager
            .info("dev.example.tagger")
            .expect("status after update");
        assert_eq!(status.version, "0.2.0");
        assert!(
            !status.enabled,
            "update without --yes-grant-all leaves the extension disabled"
        );
        assert!(needs_regrant_for(
            manager.gateway().grants(),
            "dev.example.tagger",
            &status.capabilities
        ));

        // The human line says so distinctly instead of implying the
        // extension kept running.
        let human = update_with(&manager, &src_v2, false, false, false).expect("human update");
        assert!(human.contains("updated dev.example.tagger"), "{human}");
        assert!(human.contains("enabled=false"), "{human}");
        assert!(human.contains("left disabled"), "{human}");

        let granted =
            update_with(&manager, &src_v2, false, true, true).expect("update --yes-grant-all");
        let document: serde_json::Value = serde_json::from_str(&granted).expect("valid JSON");
        assert_eq!(document["result"]["needs_regrant"], false);
        assert_eq!(document["result"]["installed_disabled"], false);

        // Restoring the previous enabled state only applies when the
        // flag accompanies the swapping update: enabling first, then
        // updating with the flag, keeps it enabled.
        toggle_with(&manager, "dev.example.tagger", true, false).expect("enable");
        let human = update_with(&manager, &src_v2, false, true, false)
            .expect("human update --yes-grant-all");
        assert!(human.contains("enabled=true"), "{human}");
    }

    #[test]
    fn missing_ids_and_unavailable_tiers_map_to_stable_exit_codes() {
        let dir = tempfile::tempdir().expect("temp dir");
        let manager = test_manager(&dir.path().join("extensions"));

        let missing = info_with(&manager, "dev.example.absent", true).expect_err("missing id");
        assert!(matches!(missing, CliError::NotFound(_)));
        assert_eq!(missing.exit_code(), 6);

        // Traversal-shaped ids simply do not resolve (lookup is by id
        // equality, never by joining the id onto a path first).
        let unsafe_id = info_with(&manager, "../escape", true).expect_err("unsafe id");
        assert!(matches!(unsafe_id, CliError::NotFound(_)));
        assert_eq!(unsafe_id.exit_code(), 6);

        let tier = "native";
        let src = write_source_ext(
            dir.path(),
            &format!("src-{tier}"),
            &format!("dev.example.{tier}"),
            "0.1.0",
            tier,
            "entry.bin",
            "",
        );
        let error = install_with(&manager, &src, false, false, true)
            .expect_err("unavailable tier must be refused before install");
        assert!(matches!(error, CliError::Backend(_)), "{tier}: {error:?}");
        assert_eq!(error.exit_code(), 5);
        assert!(manager.list().is_empty(), "refused tiers are not installed");

        // The JS tier loads in this build (sovera-ext default `js`
        // feature): installing it succeeds and reports tier `js`.
        let src_js = write_source_ext(
            dir.path(),
            "src-js-ok",
            "dev.example.js",
            "0.1.0",
            "js",
            "main.js",
            "",
        );
        install_with(&manager, &src_js, false, true, true).expect("js tier installs");
        let status = manager.info("dev.example.js").expect("js info");
        assert_eq!(status.tier, ExtensionTier::Js);
        manager.remove("dev.example.js").expect("remove js");
        assert!(manager.list().is_empty());
    }

    fn registry_key() -> ed25519_dalek::SigningKey {
        ed25519_dalek::SigningKey::from_bytes(&[7u8; 32])
    }

    fn signed_registry_file(dir: &Path, name: &str, index: &RegistryIndex) -> String {
        use ed25519_dalek::Signer as _;
        let payload = serde_json::to_vec(index).expect("encode registry index");
        let signature = registry_key().sign(&payload);
        let mut bytes = signature.to_bytes().to_vec();
        bytes.extend_from_slice(&payload);
        let path = dir.join(name);
        std::fs::write(&path, &bytes).expect("write signed index");
        path.to_str().expect("UTF-8 path").to_owned()
    }

    fn registry_package_zip(dir: &Path, scope: &str) -> (PathBuf, String) {
        use std::io::{Cursor, Write as _};
        let manifest = format!(
            "id = \"dev.example.regged\"\nname = \"Regged\"\nversion = \"2.0.0\"\napi = \"0\"\ntier = \"script\"\nentry = \"main.lua\"\n\n[[capabilities]]\nkind = \"fs-read\"\nvalue = \"{}\"\n",
            toml_escape(scope)
        );
        let mut cursor = Cursor::new(Vec::new());
        {
            let options = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Stored);
            let mut writer = zip::ZipWriter::new(&mut cursor);
            writer
                .start_file("sovera.toml", options)
                .expect("manifest entry");
            writer
                .write_all(manifest.as_bytes())
                .expect("write manifest");
            writer.start_file("main.lua", options).expect("entry file");
            writer.write_all(b"-- regged").expect("write entry");
            writer.finish().expect("finish zip");
        }
        let bytes = cursor.into_inner();
        let sha256 = sovera_hash::hash_bytes(&bytes, sovera_hash::Algorithm::Sha256).hex;
        let path = dir.join("package.zip");
        std::fs::write(&path, &bytes).expect("write package zip");
        (path, sha256)
    }

    fn registry_entry(package: &Path, sha256: &str, scope: &str) -> RegistryEntry {
        RegistryEntry {
            id: "dev.example.regged".to_owned(),
            name: "Regged".to_owned(),
            version: "2.0.0".to_owned(),
            api: "0".to_owned(),
            tier: ExtensionTier::Script,
            capabilities: vec![ExtCapability::FsRead(scope.to_owned())],
            sha256: sha256.to_owned(),
            size: std::fs::metadata(package).expect("package metadata").len(),
            url: package.to_str().expect("UTF-8 package path").to_owned(),
            publisher: "dev.example".to_owned(),
        }
    }

    #[test]
    fn registry_verify_with_seed_key_lists_entries_and_refuses_tampering() {
        let dir = tempfile::tempdir().expect("temp dir");
        let scope = format!("{}/**", dir.path().display());
        let (package, sha256) = registry_package_zip(dir.path(), &scope);
        let index = RegistryIndex {
            schema: 1,
            entries: vec![registry_entry(&package, &sha256, &scope)],
        };
        let signed = signed_registry_file(dir.path(), "index.signed", &index);
        let pubkey = registry_key().verifying_key().to_bytes();

        let out = run_ext_registry_verify_with_pubkey(&signed, pubkey, true)
            .expect("seed-signed index verifies");
        let document: serde_json::Value = serde_json::from_str(&out).expect("valid JSON");
        assert_eq!(document["schema_version"], 1);
        assert_eq!(document["command"], "ext.registry.verify");
        assert_eq!(document["result"]["total"], 1);
        assert_eq!(document["result"]["entries"][0]["id"], "dev.example.regged");
        assert_eq!(document["result"]["entries"][0]["tier"], "script");
        assert_eq!(
            document["result"]["entries"][0]["capabilities"][0],
            format!("fs.read {scope}")
        );

        // Tampered payload: signature failure maps to exit 4.
        let mut tampered = std::fs::read(&signed).expect("read signed index");
        let last = tampered.len() - 1;
        tampered[last] ^= 0xff;
        let bad_path = dir.path().join("index-tampered.signed");
        std::fs::write(&bad_path, &tampered).expect("write tampered index");
        let error = run_ext_registry_verify_with_pubkey(
            bad_path.to_str().expect("UTF-8 path"),
            pubkey,
            true,
        )
        .expect_err("tampered index must be refused");
        assert!(matches!(error, CliError::PermissionDenied(_)), "{error:?}");
        assert_eq!(error.exit_code(), 4);

        // Zero pubkey: unconfigured, fail-closed at exit 5.
        let error = run_ext_registry_verify_with_pubkey(&signed, [0u8; 32], true)
            .expect_err("zero pubkey must fail closed");
        assert!(matches!(error, CliError::Backend(_)), "{error:?}");
        assert_eq!(error.exit_code(), 5);
    }

    #[test]
    fn registry_install_waits_for_grant_flag_then_grants_and_enables() {
        let dir = tempfile::tempdir().expect("temp dir");
        let scope = format!("{}/**", dir.path().display());
        let (package, sha256) = registry_package_zip(dir.path(), &scope);
        let entry = registry_entry(&package, &sha256, &scope);
        let index = RegistryIndex {
            schema: 1,
            entries: vec![entry.clone()],
        };
        let signed = signed_registry_file(dir.path(), "index.signed", &index);
        let pubkey = registry_key().verifying_key().to_bytes();
        let manager = test_manager(&dir.path().join("extensions"));

        // Unknown id: not found (exit 6) even before the grant flag matters.
        let missing = install_registry_with_pubkey(
            &manager,
            &signed,
            "dev.example.absent",
            true,
            pubkey,
            true,
        )
        .expect_err("unknown registry entry");
        assert!(matches!(missing, CliError::NotFound(_)), "{missing:?}");
        assert_eq!(missing.exit_code(), 6);

        // Without --yes-grant-all: capabilities printed, nothing installed.
        let preview = install_registry_with_pubkey(
            &manager,
            &signed,
            "dev.example.regged",
            false,
            pubkey,
            true,
        )
        .expect("dry registry install");
        let document: serde_json::Value = serde_json::from_str(&preview).expect("valid JSON");
        assert_eq!(document["dry_run"], true);
        assert_eq!(document["result"]["installed"], false);
        assert_eq!(document["result"]["granted"], false);
        assert!(
            manager.list().is_empty(),
            "nothing installed without the flag"
        );

        // With the flag: installed, granted, enabled.
        let installed = install_registry_with_pubkey(
            &manager,
            &signed,
            "dev.example.regged",
            true,
            pubkey,
            true,
        )
        .expect("registry install");
        let document: serde_json::Value = serde_json::from_str(&installed).expect("valid JSON");
        assert_eq!(document["result"]["installed"], true);
        assert_eq!(document["result"]["granted"], true);
        assert_eq!(document["result"]["enabled"], true);
        let status = manager.info("dev.example.regged").expect("status");
        assert!(status.enabled && !status.needs_regrant);

        // http(s) entry urls are refused at M5 (exit 5), before any fetch.
        let mut http_entry = entry;
        http_entry.url = "https://registry.invalid/pkg.zip".to_owned();
        let http_index = RegistryIndex {
            schema: 1,
            entries: vec![http_entry],
        };
        let http_signed = signed_registry_file(dir.path(), "http.signed", &http_index);
        let error = install_registry_with_pubkey(
            &manager,
            &http_signed,
            "dev.example.regged",
            true,
            pubkey,
            true,
        )
        .expect_err("http registry url must be refused");
        assert!(matches!(error, CliError::Backend(_)), "{error:?}");
        assert_eq!(error.exit_code(), 5);
    }

    /// In-memory registry transport serving fixture bytes by URL.
    struct FakeTransport(std::collections::HashMap<String, Vec<u8>>);

    impl sovera_ext::registry_transport::IndexTransport for FakeTransport {
        fn get(&self, url: &str, cap: usize) -> Result<Vec<u8>, sovera_ext::ExtError> {
            self.0
                .get(url)
                .filter(|bytes| bytes.len() <= cap)
                .cloned()
                .ok_or_else(|| {
                    sovera_ext::ExtError::Io(format!("fake transport: no fixture for {url}"))
                })
        }
    }

    #[test]
    fn registry_network_install_via_fake_transport_grants_and_enables() {
        let dir = tempfile::tempdir().expect("temp dir");
        let scope = format!("{}/**", dir.path().display());
        let (package, sha256) = registry_package_zip(dir.path(), &scope);
        let package_bytes = std::fs::read(&package).expect("read package zip");
        let mut entry = registry_entry(&package, &sha256, &scope);
        entry.url = "https://registry.invalid/pkg.zip".to_owned();
        let index = RegistryIndex {
            schema: 1,
            entries: vec![entry],
        };
        let signed_path = signed_registry_file(dir.path(), "index.signed", &index);
        let signed_bytes = std::fs::read(&signed_path).expect("read signed index");
        let pubkey = registry_key().verifying_key().to_bytes();

        let mut fixtures = std::collections::HashMap::new();
        fixtures.insert(
            "https://registry.invalid/index.signed".to_owned(),
            signed_bytes,
        );
        fixtures.insert("https://registry.invalid/pkg.zip".to_owned(), package_bytes);
        let client = sovera_ext::registry_transport::RegistryClient::with_pubkey(
            Arc::new(FakeTransport(fixtures)),
            "https://registry.invalid/index.signed",
            dir.path().join("registry-cache"),
            pubkey,
        );
        let manager = test_manager(&dir.path().join("extensions"));

        // Unknown id: not found (exit 6) before any grant question.
        let missing = super::registry_install_network_with(
            &manager,
            &client,
            "dev.example.absent",
            true,
            true,
        )
        .expect_err("unknown registry entry");
        assert!(matches!(missing, CliError::NotFound(_)), "{missing:?}");
        assert_eq!(missing.exit_code(), 6);

        // Without the flag: capabilities printed, nothing installed.
        let preview = super::registry_install_network_with(
            &manager,
            &client,
            "dev.example.regged",
            false,
            true,
        )
        .expect("dry network registry install");
        let document: serde_json::Value = serde_json::from_str(&preview).expect("valid JSON");
        assert_eq!(document["dry_run"], true);
        assert_eq!(document["result"]["installed"], false);
        assert!(
            manager.list().is_empty(),
            "nothing installed without the flag"
        );

        // With the flag: fetched, hash-verified, installed, granted, enabled.
        let installed = super::registry_install_network_with(
            &manager,
            &client,
            "dev.example.regged",
            true,
            true,
        )
        .expect("network registry install");
        let document: serde_json::Value = serde_json::from_str(&installed).expect("valid JSON");
        assert_eq!(document["result"]["installed"], true);
        assert_eq!(document["result"]["granted"], true);
        assert_eq!(document["result"]["enabled"], true);
        let status = manager.info("dev.example.regged").expect("status");
        assert!(status.enabled && !status.needs_regrant);

        // Cleartext index URL: refused by the client's https gate
        // (RegistryInsecureUrl -> exit 4 in ext_to_cli).
        let insecure = sovera_ext::registry_transport::RegistryClient::with_pubkey(
            Arc::new(FakeTransport(std::collections::HashMap::new())),
            "http://registry.invalid/index.signed",
            dir.path().join("registry-cache"),
            pubkey,
        );
        let error = super::registry_install_network_with(
            &manager,
            &insecure,
            "dev.example.regged",
            true,
            true,
        )
        .expect_err("http index url must be refused");
        assert!(matches!(error, CliError::PermissionDenied(_)), "{error:?}");
        assert_eq!(error.exit_code(), 4);
    }

    #[cfg(unix)]
    fn make_executable(path: &Path) {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755))
            .expect("chmod fixture");
    }

    #[cfg(not(unix))]
    fn make_executable(_path: &Path) {}

    #[test]
    fn doctor_resolves_sibling_and_override_and_reports_absent() {
        let dir = tempfile::tempdir().expect("temp dir");
        let exe = dir.path().join("sovera");
        std::fs::write(&exe, b"fake-binary").expect("write fake exe");

        // Nothing beside the fake exe and no override: absent, no path.
        let absent = doctor_report(&exe, None);
        assert_eq!(absent.wasm_host, "absent");
        assert_eq!(absent.companion_path, None);
        assert!(!absent.version.is_empty());

        // Executable sibling appears: resolved without an override.
        let sibling = dir.path().join(super::companion_name());
        std::fs::write(&sibling, b"fake-companion").expect("write sibling");
        make_executable(&sibling);
        assert!(is_executable_file(&sibling));
        let present = doctor_report(&exe, None);
        assert_eq!(present.wasm_host, "available");
        assert_eq!(
            present.companion_path.as_deref(),
            Some(sibling.display().to_string().as_str())
        );

        // An explicit override (the $SOVERA_EXTWASM path) wins over the sibling.
        let other = dir.path().join("elsewhere").join("companion");
        std::fs::create_dir_all(other.parent().expect("parent")).expect("mkdir");
        std::fs::write(&other, b"fake-companion").expect("write override target");
        make_executable(&other);
        assert_eq!(resolve_companion(&exe, Some(&other)), Some(other.clone()));

        // A dangling override is absent even though the sibling exists.
        let dangling = dir.path().join("does-not-exist");
        let report = doctor_report(&exe, Some(&dangling));
        assert_eq!(report.wasm_host, "absent");
        assert_eq!(report.companion_path, None);
    }

    #[tokio::test]
    async fn invoke_with_runs_enabled_extension_and_denies_disabled() {
        let dir = tempfile::tempdir().expect("temp dir");
        // Canonical root first: the mounts walk resolves symlinks, so
        // scopes and request paths must agree on the resolved prefix
        // (e.g. /var -> /private/var on macOS).
        let root = std::fs::canonicalize(dir.path()).expect("canonical root");
        let data_file = root.join("data.txt");
        std::fs::write(&data_file, b"hello invoke").expect("write data file");
        let scope = format!("{}/**", root.display());
        let src = write_source_ext(
            dir.path(),
            "src-invoke",
            "dev.example.invoker",
            "0.1.0",
            "script",
            "main.lua",
            &read_capability_block(&scope),
        );
        std::fs::write(
            src.join("main.lua"),
            format!(
                "return sovera.fs.read('{}')",
                lua_escape(&data_file.display().to_string())
            ),
        )
        .expect("write entry script");

        let manager = test_manager(&dir.path().join("extensions"));
        manager.install_dir(&src).expect("install");
        manager
            .grant_extension(
                "dev.example.invoker",
                &ExtCapability::FsRead(scope.clone()),
                &scope,
            )
            .expect("grant");

        let denied = super::invoke_with(
            &manager,
            "dev.example.invoker",
            serde_json::json!(null),
            true,
        )
        .await;
        assert!(
            matches!(denied, Err(CliError::PermissionDenied(_))),
            "disabled extension must be denied: {denied:?}"
        );

        manager
            .set_enabled("dev.example.invoker", true)
            .expect("enable");
        let output = super::invoke_with(
            &manager,
            "dev.example.invoker",
            serde_json::json!(null),
            true,
        )
        .await
        .expect("enabled invoke succeeds");
        let document: serde_json::Value = serde_json::from_str(&output).expect("valid JSON");
        assert_eq!(document["command"], "ext.invoke");
        assert_eq!(document["result"]["id"], "dev.example.invoker");
        assert_eq!(document["result"]["result"], "hello invoke");

        let human = super::invoke_with(
            &manager,
            "dev.example.invoker",
            serde_json::json!(null),
            false,
        )
        .await
        .expect("human invoke succeeds");
        assert_eq!(human, "hello invoke\n");
    }

    #[test]
    fn doctor_json_is_enveloped_and_absent_companion_fails() {
        // Absent: report still produced (enveloped like every other
        // command, audit M-15) but the status is the backend failure
        // (exit 5) carried by CliError::Partial (audit H-15).
        let absent = DoctorReport {
            wasm_host: "absent".to_owned(),
            companion_path: None,
            version: "test-version".to_owned(),
        };
        let error = render_doctor(&absent, true).expect_err("absent companion must fail");
        assert_eq!(error.exit_code(), 5);
        let CliError::Partial { output, .. } = error else {
            panic!("expected partial output, got {error:?}");
        };
        let document: serde_json::Value = serde_json::from_str(&output).expect("valid JSON");
        assert_eq!(document["schema_version"], 1);
        assert_eq!(document["command"], "doctor");
        assert_eq!(document["dry_run"], false);
        assert_eq!(document["result"]["wasm_host"], "absent");
        assert_eq!(
            document["result"]["companion_path"],
            serde_json::Value::Null
        );
        assert_eq!(document["result"]["version"], "test-version");
        assert!(
            document["result"]["schema_version"].is_null(),
            "the envelope carries the schema version, not the result"
        );

        let human_error = render_doctor(&absent, false).expect_err("absent human must fail");
        let CliError::Partial { output, .. } = human_error else {
            panic!("expected partial output, got {human_error:?}");
        };
        assert!(output.contains("wasm_host: absent"), "{output}");

        // Available: plain success with the same envelope.
        let present = DoctorReport {
            wasm_host: "available".to_owned(),
            companion_path: Some("/opt/sovera-extwasm".to_owned()),
            version: "test-version".to_owned(),
        };
        let output = render_doctor(&present, true).expect("available doctor succeeds");
        let document: serde_json::Value = serde_json::from_str(&output).expect("valid JSON");
        assert_eq!(document["result"]["wasm_host"], "available");
        assert_eq!(document["result"]["companion_path"], "/opt/sovera-extwasm");
    }
}
