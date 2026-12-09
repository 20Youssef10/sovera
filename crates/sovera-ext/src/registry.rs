// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

//! Signed static registry v0 (ADR-0017 D2): verify a pinned Ed25519
//! signature over the exact index bytes, check a package's SHA-256 and
//! size against its index entry, and install it only when the embedded
//! manifest matches the entry exactly.
//!
//! Wire format for the signed index: the 64-byte Ed25519 signature
//! followed by the UTF-8 JSON [`RegistryIndex`] bytes it signs. Verifying
//! over the trailing bytes verbatim is what "exact index bytes" means —
//! tampering with any byte of the JSON (or the signature) fails.
//!
//! Production key custody: [`PRODUCTION_REGISTRY_PUBKEY`] is pinned in
//! this build. The matching private key never enters the repository or
//! a binary — it lives locally in the gitignored
//! `secrets/registry-ed25519.pem` (outside the repo; see
//! `docs/registry-signing.md`). Rotation therefore means pinning a new
//! pubkey in a new binary release. A zeroed pubkey passed to
//! [`verify_index`] still fails closed with
//! [`ExtError::RegistryUnconfigured`] before any bytes are trusted.

use std::fs;
use std::io::{Read, Write};
use std::path::Path;

use ed25519_dalek::{Signature, Verifier, VerifyingKey};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::manager::{ExtError, io_error};
use crate::{Capability, ExtensionManifest, ExtensionTier, parse_manifest};

/// Pinned production registry pubkey (hex
/// `79f657a2a5f9786b47ae8238b5bd17275a87900e4b97974640887...`).
/// The private key is held outside the repository in gitignored
/// `secrets/registry-ed25519.pem`; rotation = pin a new key in a new
/// binary release (see `docs/registry-signing.md`).
pub const PRODUCTION_REGISTRY_PUBKEY: [u8; 32] = [
    121, 246, 87, 162, 165, 249, 120, 107, 71, 174, 130, 56, 181, 189, 23, 39, 90, 135, 144, 14,
    75, 151, 151, 70, 64, 135, 62, 11, 53, 69, 0, 230,
];

/// The only registry index schema this build understands.
pub const REGISTRY_SCHEMA: u32 = 1;

/// Upper bound on total unpacked package bytes accepted at install.
const MAX_UNPACKED_BYTES: u64 = 512 * 1024 * 1024;

/// A parsed registry index.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RegistryIndex {
    /// Index schema version; must equal [`REGISTRY_SCHEMA`].
    pub schema: u32,
    /// Available extension packages.
    pub entries: Vec<RegistryEntry>,
}

/// One package offered by the registry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RegistryEntry {
    /// Reverse-DNS identifier; must equal the package manifest's id.
    pub id: String,
    /// Display name.
    pub name: String,
    /// Package version; must equal the manifest's version exactly.
    pub version: String,
    /// Host API version; must equal the manifest's api exactly.
    pub api: String,
    /// Execution tier; must equal the manifest's tier exactly.
    pub tier: ExtensionTier,
    /// Capabilities; must equal the manifest's capability set exactly.
    #[serde(default)]
    pub capabilities: Vec<Capability>,
    /// Lowercase hex SHA-256 of the package zip bytes.
    pub sha256: String,
    /// Exact package size in bytes.
    pub size: u64,
    /// Where the package was fetched from (provenance, not fetched here).
    pub url: String,
    /// Publisher identity.
    pub publisher: String,
}

/// Verifies `bytes` (signature ‖ index JSON) against `pubkey` and parses
/// the index.
///
/// # Errors
///
/// Returns [`ExtError::RegistryUnconfigured`] when `pubkey` is all zero
/// (fail-closed, before looking at the bytes),
/// [`ExtError::InvalidSignature`] when the bytes are too short to hold a
/// signature, the key is not a valid point, or verification fails, and
/// [`ExtError::Protocol`] when the signed payload is not a schema-1 index.
pub fn verify_index(bytes: &[u8], pubkey: [u8; 32]) -> Result<RegistryIndex, ExtError> {
    if pubkey == [0u8; 32] {
        return Err(ExtError::RegistryUnconfigured);
    }
    let Some((signature_bytes, payload)) = bytes.split_at_checked(64) else {
        return Err(ExtError::InvalidSignature(
            "signed index is shorter than an Ed25519 signature".to_owned(),
        ));
    };
    let signature = Signature::from_bytes(
        signature_bytes
            .try_into()
            .expect("split guarantees 64 signature bytes"),
    );
    let verifying = VerifyingKey::from_bytes(&pubkey)
        .map_err(|error| ExtError::InvalidSignature(format!("invalid pinned pubkey: {error}")))?;
    verifying
        .verify(payload, &signature)
        .map_err(|error| ExtError::InvalidSignature(format!("signature mismatch: {error}")))?;

    let index: RegistryIndex = serde_json::from_slice(payload)
        .map_err(|error| ExtError::Protocol(format!("index payload is not valid JSON: {error}")))?;
    if index.schema != REGISTRY_SCHEMA {
        return Err(ExtError::Protocol(format!(
            "unsupported registry schema {}, expected {REGISTRY_SCHEMA}",
            index.schema
        )));
    }
    Ok(index)
}

/// Verifies `bytes` against the pinned [`PRODUCTION_REGISTRY_PUBKEY`].
pub fn verify_index_pinned(bytes: &[u8]) -> Result<RegistryIndex, ExtError> {
    verify_index(bytes, PRODUCTION_REGISTRY_PUBKEY)
}

/// Installs the package at `package_zip` under `<ext_root>/<entry.id>/`
/// and returns its manifest, after integrity and identity checks:
///
/// 1. the package size and SHA-256 must equal `entry.size`/`entry.sha256`;
/// 2. every zip entry must have an enclosed (non-escaping) path and no
///    symlinks, and the unpacked total must stay within bounds;
/// 3. the extracted `sovera.toml` must parse and match `entry` exactly
///    on id, version, api, tier and capability set.
///
/// Any refusal removes the staging tree and leaves nothing installed.
/// A successful install replaces a previous tree for the same id.
///
/// # Errors
///
/// Returns [`ExtError::HashMismatch`] for size/hash failures,
/// [`ExtError::InvalidManifest`] for unsafe entries or manifest/entry
/// mismatch, and [`ExtError::Io`] for filesystem failures.
pub fn install_from_index(
    package_zip: &Path,
    entry: &RegistryEntry,
    ext_root: &Path,
) -> Result<ExtensionManifest, ExtError> {
    if entry.id.is_empty()
        || entry.id == "."
        || entry.id == ".."
        || entry.id.contains('/')
        || entry.id.contains('\\')
        || entry.id.contains('\0')
    {
        return Err(ExtError::InvalidManifest(format!(
            "registry entry id {:?} is not safe to use as a directory name",
            entry.id
        )));
    }

    let metadata = fs::metadata(package_zip).map_err(io_error)?;
    if metadata.len() != entry.size {
        return Err(ExtError::HashMismatch(format!(
            "package size {} != registry size {} for {}",
            metadata.len(),
            entry.size,
            entry.id
        )));
    }
    let digest = sha256_file_hex(package_zip)?;
    if !digest.eq_ignore_ascii_case(entry.sha256.trim()) {
        return Err(ExtError::HashMismatch(format!(
            "package sha256 {digest} != registry sha256 {} for {}",
            entry.sha256, entry.id
        )));
    }

    fs::create_dir_all(ext_root).map_err(io_error)?;
    let staging = ext_root.join(format!(".{}.installing-{}", entry.id, std::process::id()));
    let _ = fs::remove_dir_all(&staging);
    let extracted = extract_package(package_zip, &staging);
    let manifest = extracted.and_then(|()| {
        let manifest_path = staging.join("sovera.toml");
        let text = fs::read_to_string(&manifest_path).map_err(|error| {
            ExtError::InvalidManifest(format!("package has no readable sovera.toml: {error}"))
        })?;
        let manifest =
            parse_manifest(&text).map_err(|error| ExtError::InvalidManifest(error.to_string()))?;
        if manifest_matches_entry(&manifest, entry) {
            Ok(manifest)
        } else {
            Err(ExtError::InvalidManifest(format!(
                "package manifest for '{}' {} does not match its registry entry",
                manifest.id, manifest.version
            )))
        }
    });
    let manifest = match manifest {
        Ok(manifest) => manifest,
        Err(error) => {
            let _ = fs::remove_dir_all(&staging);
            return Err(error);
        }
    };

    let dest = ext_root.join(&entry.id);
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
    fs::rename(&staging, &dest).map_err(|error| {
        let _ = fs::remove_dir_all(&staging);
        io_error(error)
    })?;
    Ok(manifest)
}

/// Extracts `package_zip` into `dest` with traversal/symlink/size guards.
fn extract_package(package_zip: &Path, dest: &Path) -> Result<(), ExtError> {
    let file = fs::File::open(package_zip).map_err(io_error)?;
    let mut archive = zip::ZipArchive::new(file)
        .map_err(|error| ExtError::InvalidManifest(format!("cannot open package zip: {error}")))?;
    fs::create_dir_all(dest).map_err(io_error)?;

    let mut total: u64 = 0;
    for index in 0..archive.len() {
        let mut entry = archive.by_index(index).map_err(|error| {
            ExtError::InvalidManifest(format!("cannot read zip entry: {error}"))
        })?;
        // zip 9.x: name() is a fallible decode; only used for diagnostics.
        let display_name = entry
            .name()
            .map(|name| name.into_owned())
            .unwrap_or_default();
        if entry.is_symlink() {
            return Err(ExtError::InvalidManifest(format!(
                "symlink entry in package: {display_name}"
            )));
        }
        let Some(rel) = entry.enclosed_name() else {
            return Err(ExtError::InvalidManifest(format!(
                "unsafe zip entry path: {display_name}"
            )));
        };
        let out_path = dest.join(rel);
        if entry.is_dir() {
            fs::create_dir_all(&out_path).map_err(io_error)?;
            continue;
        }
        total = total.saturating_add(entry.size());
        if total > MAX_UNPACKED_BYTES {
            return Err(ExtError::InvalidManifest(
                "unpacked package exceeds the size limit".to_owned(),
            ));
        }
        if let Some(parent) = out_path.parent() {
            fs::create_dir_all(parent).map_err(io_error)?;
        }
        let mut out = fs::File::create(&out_path).map_err(io_error)?;
        std::io::copy(&mut entry, &mut out).map_err(io_error)?;
        out.flush().map_err(io_error)?;
    }
    Ok(())
}

/// Exact id/version/api/tier match plus capability-set equality.
fn manifest_matches_entry(manifest: &ExtensionManifest, entry: &RegistryEntry) -> bool {
    manifest.id == entry.id
        && manifest.version == entry.version
        && manifest.api == entry.api
        && manifest.tier == entry.tier
        && capability_sets_equal(&manifest.capabilities, &entry.capabilities)
}

fn capability_sets_equal(a: &[Capability], b: &[Capability]) -> bool {
    a.len() == b.len() && a.iter().all(|cap| b.contains(cap)) && b.iter().all(|cap| a.contains(cap))
}

/// Lowercase hex SHA-256 of `bytes` (test helper; production hashes stream).
#[cfg(test)]
fn sha256_hex(bytes: &[u8]) -> String {
    hex_lower(Sha256::digest(bytes).as_slice())
}

/// Streaming lowercase hex SHA-256 of the file at `path`.
fn sha256_file_hex(path: &Path) -> Result<String, ExtError> {
    let mut file = fs::File::open(path).map_err(io_error)?;
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let read = file.read(&mut buffer).map_err(io_error)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(hex_lower(hasher.finalize().as_slice()))
}

fn hex_lower(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        out.push(HEX[usize::from(byte >> 4)] as char);
        out.push(HEX[usize::from(byte & 0x0f)] as char);
    }
    out
}

#[cfg(test)]
mod tests {
    use std::io::{Cursor, Write};
    use std::path::Path;

    use ed25519_dalek::{Signer, SigningKey};

    use super::{
        PRODUCTION_REGISTRY_PUBKEY, RegistryEntry, RegistryIndex, install_from_index, sha256_hex,
        verify_index, verify_index_pinned,
    };
    use crate::manager::ExtError;
    use crate::{Capability, ExtensionTier};

    const MANIFEST: &str = r#"
id = "dev.example.regged"
name = "Regged"
version = "2.0.0"
api = "0"
tier = "script"
entry = "main.lua"

[[capabilities]]
kind = "fs-read"
value = "/data/**"
"#;

    fn test_key() -> SigningKey {
        SigningKey::from_bytes(&[7u8; 32])
    }

    fn signed_index(index: &RegistryIndex) -> Vec<u8> {
        let payload = serde_json::to_vec(index).expect("encode index");
        let signature = test_key().sign(&payload);
        let mut bytes = signature.to_bytes().to_vec();
        bytes.extend_from_slice(&payload);
        bytes
    }

    fn sample_entry(sha256: String, size: u64) -> RegistryEntry {
        RegistryEntry {
            id: "dev.example.regged".to_owned(),
            name: "Regged".to_owned(),
            version: "2.0.0".to_owned(),
            api: "0".to_owned(),
            tier: ExtensionTier::Script,
            capabilities: vec![Capability::FsRead("/data/**".to_owned())],
            sha256,
            size,
            url: "https://registry.invalid/pkg.zip".to_owned(),
            publisher: "dev.example".to_owned(),
        }
    }

    fn package_bytes() -> Vec<u8> {
        let mut cursor = Cursor::new(Vec::new());
        {
            let options = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Stored);
            let mut writer = zip::ZipWriter::new(&mut cursor);
            writer
                .start_file("sovera.toml", options)
                .expect("manifest entry");
            writer
                .write_all(MANIFEST.as_bytes())
                .expect("write manifest");
            writer.start_file("main.lua", options).expect("entry file");
            writer.write_all(b"-- regged").expect("write entry");
            writer.finish().expect("finish zip");
        }
        cursor.into_inner()
    }

    fn write_package(dir: &Path) -> (std::path::PathBuf, Vec<u8>) {
        let bytes = package_bytes();
        let path = dir.join("package.zip");
        std::fs::write(&path, &bytes).expect("write package");
        (path, bytes)
    }

    #[test]
    fn valid_signature_verifies_and_parses() {
        let index = RegistryIndex {
            schema: 1,
            entries: vec![sample_entry("00".repeat(32), 1)],
        };
        let signed = signed_index(&index);
        let verified =
            verify_index(&signed, test_key().verifying_key().to_bytes()).expect("verify index");
        assert_eq!(verified, index);
    }

    #[test]
    fn tampered_index_bytes_are_refused() {
        let index = RegistryIndex {
            schema: 1,
            entries: vec![sample_entry("00".repeat(32), 1)],
        };
        let mut signed = signed_index(&index);
        let last = signed.len() - 1;
        signed[last] ^= 0xff;
        let result = verify_index(&signed, test_key().verifying_key().to_bytes());
        assert!(matches!(result, Err(ExtError::InvalidSignature(_))));
    }

    #[test]
    fn zero_pubkey_is_unconfigured_fail_closed() {
        // The zero key is never a real signature target: verify_index
        // refuses it outright before looking at the bytes.
        let index = RegistryIndex {
            schema: 1,
            entries: vec![],
        };
        let signed = signed_index(&index);
        assert!(matches!(
            verify_index(&signed, [0u8; 32]),
            Err(ExtError::RegistryUnconfigured)
        ));
    }

    #[test]
    fn production_pubkey_is_pinned_and_active() {
        // The generated production key (hex 79f657a2…354500e6), pinned in
        // this build; rotation changes these bytes in a new release.
        assert_eq!(
            PRODUCTION_REGISTRY_PUBKEY,
            [
                121, 246, 87, 162, 165, 249, 120, 107, 71, 174, 130, 56, 181, 189, 23, 39, 90, 135,
                144, 14, 75, 151, 151, 70, 64, 135, 62, 11, 53, 69, 0, 230,
            ]
        );
        assert_ne!(PRODUCTION_REGISTRY_PUBKEY, [0u8; 32]);

        // The pinned path is live (not the old zero-key short-circuit):
        // a fixture signed with the test seed fails signature
        // verification against the production key instead of being
        // refused as unconfigured. (Tests cannot sign with the
        // production private key — it lives outside the repo.)
        let index = RegistryIndex {
            schema: 1,
            entries: vec![],
        };
        let signed = signed_index(&index);
        assert!(matches!(
            verify_index_pinned(&signed),
            Err(ExtError::InvalidSignature(_))
        ));
    }

    #[test]
    fn install_happy_path_extracts_the_manifest() {
        let dir = tempfile::tempdir().expect("temp dir");
        let (package, bytes) = write_package(dir.path());
        let entry = sample_entry(sha256_hex(&bytes), bytes.len() as u64);
        let root = dir.path().join("ext-root");

        let manifest = install_from_index(&package, &entry, &root).expect("install");
        assert_eq!(manifest.id, "dev.example.regged");
        assert_eq!(manifest.version, "2.0.0");
        assert!(root.join("dev.example.regged").join("sovera.toml").exists());
        assert!(root.join("dev.example.regged").join("main.lua").exists());
    }

    #[test]
    fn hash_mismatch_is_refused_and_installs_nothing() {
        let dir = tempfile::tempdir().expect("temp dir");
        let (package, bytes) = write_package(dir.path());
        let entry = sample_entry("00".repeat(32), bytes.len() as u64);
        let root = dir.path().join("ext-root");

        let result = install_from_index(&package, &entry, &root);
        assert!(matches!(result, Err(ExtError::HashMismatch(_))));
        assert!(!root.join("dev.example.regged").exists());
    }

    #[test]
    fn manifest_mismatch_is_refused_and_cleaned_up() {
        let dir = tempfile::tempdir().expect("temp dir");
        let (package, bytes) = write_package(dir.path());
        let mut entry = sample_entry(sha256_hex(&bytes), bytes.len() as u64);
        entry.version = "9.9.9".to_owned();
        let root = dir.path().join("ext-root");

        let result = install_from_index(&package, &entry, &root);
        assert!(matches!(result, Err(ExtError::InvalidManifest(_))));
        assert!(!root.join("dev.example.regged").exists());
        // Staging tree must be gone too (only the empty root remains).
        let leftovers: Vec<_> = std::fs::read_dir(&root)
            .expect("root")
            .filter_map(|entry| entry.ok())
            .collect();
        assert!(leftovers.is_empty(), "staging leaked: {leftovers:?}");
    }
}
