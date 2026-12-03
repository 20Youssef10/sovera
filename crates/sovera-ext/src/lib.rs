// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

//! Extension manifest model for SOVERA.
//!
//! At M0 this crate only parses `sovera.toml` manifests and validates the
//! extension identifier. The grant gateway, the Lua/JS hosts and the stdio
//! client for the W-tier companion process land in later milestones
//! (docs/04-architecture.md, docs/09-extensions.md).

#![forbid(unsafe_code)]

use serde::{Deserialize, Serialize};

/// Execution tier an extension is loaded into.
///
/// Serialised as a lowercase string, matching the `tier` field of
/// `sovera.toml` (`wasm`, `script`, `native`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ExtensionTier {
    /// WebAssembly, executed out of process in the `sovera-extwasm` companion.
    Wasm,
    /// Sandboxed scripting (Lua, later JS), executed in-process.
    Script,
    /// Platform dylib loaded in-process behind the native trust gate.
    Native,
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
