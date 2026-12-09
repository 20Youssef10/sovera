// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

//! Extension manifest model and host for SOVERA (ADR-0017).
//!
//! This crate parses `sovera.toml` manifests and validates the extension
//! identifier, and (since M5) hosts extensions: the [`CapabilityGateway`]
//! is the sole authority path for host calls, the Lua host (`LuaHost`,
//! with the default `lua` feature) runs sandboxed Lua scripts through
//! it, [`WasmClient`] talks to the out-of-process `sovera-extwasm`
//! companion over the length-framed [`protocol`], and
//! [`ExtensionManager`] owns the installed-extension lifecycle. The JS
//! tier loads in-process behind the `js` feature (M6); the native tier
//! still parses and registers but refuses to load in this build
//! (see [`ExtensionManager::check_loadable`]).
//!
//! # Features
//!
//! - `lua` (**default-on**): the sandboxed Lua host (`LuaHost` module).
//! - `js` (**default-on**): the in-process QuickJS host (`JsHost`
//!   module, `rquickjs`).
//! - `registry-http` (**default-on**): the live registry transport
//!   (`UreqTransport`, `ureq` with rustls) behind
//!   [`registry_transport::RegistryClient`].
//!
//! Faces (CLI/TUI) should use the default features. With
//! `--no-default-features` none of `mlua`/`rquickjs`/`ureq` link at all:
//! the `sovera-extwasm` companion uses `default-features = false` so no
//! script host ever links into the companion binary (ADR-0012), and the
//! GUI builds it that way too — the JS tier then returns the stable
//! `TierNotImplemented` from `check_loadable`.
//!
//! M6 also adds per-extension grant subjects (the gateway checks
//! `subject = ext_id`, then `'*'`) and protocol-v2 guest→host callbacks
//! (see [`protocol`] and [`WasmClient::with_handler`]).

#![forbid(unsafe_code)]

pub mod gateway;
#[cfg(feature = "js")]
pub mod js;
#[cfg(feature = "lua")]
pub mod lua;
pub mod manager;
pub mod protocol;
pub mod registry;
pub mod registry_transport;
pub mod wasm_client;

pub use gateway::CapabilityGateway;
#[cfg(feature = "js")]
pub use js::JsHost;
#[cfg(feature = "lua")]
pub use lua::LuaHost;
pub use manager::{ExtError, ExtStatus, ExtensionHooks, ExtensionManager};
pub use protocol::{
    HostCallFrame, HostCallResultFrame, MAX_FRAME_BYTES, MAX_HOST_CALLS, MAX_RESUME_STATE_BYTES,
    Request, Response,
};
pub use registry::{
    PRODUCTION_REGISTRY_PUBKEY, RegistryEntry, RegistryIndex, install_from_index, verify_index,
};
#[cfg(feature = "registry-http")]
pub use registry_transport::UreqTransport;
pub use registry_transport::{IndexTransport, RegistryClient};
pub use wasm_client::{HostCallHandler, WasmClient};

use serde::{Deserialize, Serialize};

/// Execution tier an extension is loaded into.
///
/// Serialised as a lowercase string, matching the `tier` field of
/// `sovera.toml` (`wasm`, `script`, `native`, `js`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ExtensionTier {
    /// WebAssembly, executed out of process in the `sovera-extwasm` companion.
    Wasm,
    /// Sandboxed scripting (Lua, later JS), executed in-process.
    Script,
    /// Platform dylib loaded in-process behind the native trust gate.
    Native,
    /// JavaScript, executed in-process by the [`JsHost`] when the `js`
    /// feature is compiled in; without it, loading is refused
    /// (`ExtError::TierNotImplemented`).
    Js,
}

/// A capability an extension requests.
///
/// The wire representation is tagged by `kind` and carries the variant payload
/// under `value`, for example `{ kind = "fs-read", value = "sovera://s3/*/" }`.
/// The `value` key is required because serde cannot internally tag a newtype
/// variant whose payload is a bare string.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "kebab-case")]
pub enum Capability {
    /// Read access to the given path scope.
    FsRead(String),
    /// Write access to the given path scope.
    FsWrite(String),
    /// Permission to register commands in the command palette.
    UiPalette,
    /// Network access to the given origin.
    NetFetch(String),
}

/// Parsed `sovera.toml` manifest.
///
/// Unknown fields are ignored so that manifests written for a newer host still
/// parse; forward compatibility is negotiated through [`ExtensionManifest::api`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtensionManifest {
    /// Reverse-DNS identifier, unique per extension (for example `dev.example.s3-report`).
    pub id: String,
    /// Human-readable display name.
    pub name: String,
    /// Extension version, as declared by the publisher.
    pub version: String,
    /// Host API major version the extension targets.
    pub api: String,
    /// Tier the extension is loaded into.
    pub tier: ExtensionTier,
    /// Entry artefact relative to the extension root (`plugin.wasm`, `main.lua`, ...).
    pub entry: String,
    /// Capabilities requested by the extension; empty means no ambient authority.
    #[serde(default)]
    pub capabilities: Vec<Capability>,
}

/// Failure while reading a manifest.
#[derive(Debug, thiserror::Error)]
pub enum ManifestError {
    /// The input is not valid TOML, or does not match the manifest schema.
    #[error("invalid manifest TOML: {0}")]
    Toml(#[from] toml::de::Error),
    /// The `id` field is not a plausible reverse-DNS identifier.
    #[error("invalid extension id {0:?}: expected a reverse-DNS id such as `dev.example.plugin`")]
    InvalidId(String),
}

/// Parse and validate a `sovera.toml` manifest.
///
/// The identifier must contain at least one `.` and no whitespace.
///
/// # Errors
///
/// Returns [`ManifestError::Toml`] when the input is malformed or misses a
/// required field, and [`ManifestError::InvalidId`] when the identifier fails
/// validation.
pub fn parse_manifest(input: &str) -> Result<ExtensionManifest, ManifestError> {
    let manifest: ExtensionManifest = toml::from_str(input)?;
    validate_id(&manifest.id)?;
    Ok(manifest)
}

/// Check that `id` looks like a reverse-DNS identifier.
fn validate_id(id: &str) -> Result<(), ManifestError> {
    if !id.contains('.') || id.chars().any(char::is_whitespace) {
        return Err(ManifestError::InvalidId(id.to_owned()));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{Capability, ExtensionTier, ManifestError, parse_manifest};

    const VALID: &str = r#"
id = "dev.example.s3-report"
name = "S3 Report"
version = "1.4.0"
api = "0"
tier = "wasm"
entry = "plugin.wasm"

[[capabilities]]
kind = "fs-read"
value = "sovera://s3/*/"

[[capabilities]]
kind = "ui-palette"
"#;

    #[test]
    fn parses_valid_manifest_with_two_capabilities() {
        let manifest = parse_manifest(VALID).expect("valid manifest should parse");

        assert_eq!(manifest.id, "dev.example.s3-report");
        assert_eq!(manifest.name, "S3 Report");
        assert_eq!(manifest.version, "1.4.0");
        assert_eq!(manifest.api, "0");
        assert_eq!(manifest.tier, ExtensionTier::Wasm);
        assert_eq!(manifest.entry, "plugin.wasm");
        assert_eq!(
            manifest.capabilities,
            vec![
                Capability::FsRead("sovera://s3/*/".to_owned()),
                Capability::UiPalette,
            ]
        );
    }

    #[test]
    fn parses_js_tier() {
        let input = r#"
id = "dev.example.js-plugin"
name = "JS Plugin"
version = "0.1.0"
api = "0"
tier = "js"
entry = "main.js"
"#;

        let manifest = parse_manifest(input).expect("js tier should parse");
        assert_eq!(manifest.tier, ExtensionTier::Js);
        assert_eq!(
            serde_json::to_string(&manifest.tier).expect("serialize tier"),
            "\"js\""
        );
    }

    #[test]
    fn capabilities_default_to_empty() {
        let input = r#"
id = "dev.example.minimal"
name = "Minimal"
version = "0.1.0"
api = "0"
tier = "script"
entry = "main.lua"
"#;

        let manifest = parse_manifest(input).expect("manifest without capabilities should parse");
        assert!(manifest.capabilities.is_empty());
    }

    #[test]
    fn rejects_id_without_dot() {
        let input = r#"
id = "notreverse-dns"
name = "Broken"
version = "0.1.0"
api = "0"
tier = "script"
entry = "main.lua"
"#;

        let error = parse_manifest(input).expect_err("id without a dot must be rejected");
        assert!(
            matches!(error, ManifestError::InvalidId(ref id) if id == "notreverse-dns"),
            "expected InvalidId(\"notreverse-dns\"), got {error:?}"
        );
    }

    #[test]
    fn rejects_id_with_whitespace() {
        let input = r#"
id = "dev. example"
name = "Broken"
version = "0.1.0"
api = "0"
tier = "script"
entry = "main.lua"
"#;

        assert!(matches!(
            parse_manifest(input),
            Err(ManifestError::InvalidId(_))
        ));
    }

    #[test]
    fn rejects_malformed_toml() {
        let input = "id = \"dev.example.unterminated";

        assert!(matches!(parse_manifest(input), Err(ManifestError::Toml(_))));
    }

    #[test]
    fn rejects_missing_required_field() {
        let input = r#"
id = "dev.example.missing-entry"
name = "Missing entry"
version = "0.1.0"
api = "0"
tier = "script"
"#;

        assert!(matches!(parse_manifest(input), Err(ManifestError::Toml(_))));
    }
}
