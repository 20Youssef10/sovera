// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

//! Live registry transport (ADR-0018 D2): fetch the signed index and
//! extension packages over HTTPS, verify *before* parsing, and fall back
//! to a previously verified cached index when the network fails.
//!
//! Flow:
//!
//! 1. [`RegistryClient::fetch_index`] refuses non-`https://` URLs
//!    ([`ExtError::RegistryInsecureUrl`]), GETs the index (≤ 4 MiB),
//!    verifies the Ed25519 signature against the pinned pubkey
//!    ([`crate::registry::verify_index_pinned`]) *before* parsing, then
//!    caches the exact verified bytes at `<cache_dir>/index.bin`.
//! 2. On transport failure it re-reads that cache and re-verifies the
//!    signature over the cached bytes; a valid cache is returned with
//!    `from_cache = true` (callers audit `ext.registry_cache_hit`).
//!    Unverified bytes are never parsed, and a verification failure
//!    surfaces the original transport error.
//! 3. [`RegistryClient::fetch_package`] GETs `entry.url` (https only,
//!    ≤ 64 MiB) and checks the size and lowercase-hex SHA-256 against
//!    the registry entry; the existing signed-index install path then
//!    re-checks both from disk.
//!
//! Transport is a trait ([`IndexTransport`]) so tests inject fakes. The
//! production [`UreqTransport`] (feature `registry-http`) uses `ureq`
//! with rustls, `https_only`, at most 5 redirects (downgrades refused by
//! the https-only agent), a global timeout, and per-response body caps
//! enforced by the client layer on top of ureq's own limit.
//!
//! The client carries the verifying pubkey (production-pinned by
//! default). [`RegistryClient::with_pubkey`] exists for tests and a
//! future rotation path; production faces use
//! [`RegistryClient::new`].

use std::path::PathBuf;
use std::sync::Arc;

use sha2::{Digest, Sha256};

use crate::manager::ExtError;
use crate::registry::{PRODUCTION_REGISTRY_PUBKEY, RegistryEntry, RegistryIndex, verify_index};

/// Maximum registry index size accepted from the transport (4 MiB).
pub const MAX_INDEX_BYTES: usize = 4 * 1024 * 1024;
/// Maximum extension package size accepted from the transport (64 MiB).
pub const MAX_PACKAGE_BYTES: usize = 64 * 1024 * 1024;

/// Byte source for registry fetches. Implementations must return at most
/// `cap` bytes (the production transport enforces this with ureq's body
/// limit; [`RegistryClient`] re-checks defensively).
pub trait IndexTransport: Send + Sync {
    /// GETs `url`, returning at most `cap` bytes.
    ///
    /// # Errors
    ///
    /// Returns [`ExtError::Io`] (or a transport-specific error) on any
    /// network/protocol failure, including bodies over `cap`.
    fn get(&self, url: &str, cap: usize) -> Result<Vec<u8>, ExtError>;
}

/// Production [`IndexTransport`] over `ureq` + rustls (feature
/// `registry-http`, on by default for desktop faces).
#[cfg(feature = "registry-http")]
pub struct UreqTransport {
    agent: ureq::Agent,
}

#[cfg(feature = "registry-http")]
impl UreqTransport {
    /// Creates a transport with an https-only agent: at most 5 redirects
    /// (downgrade to http refused), 30 s global timeout.
    pub fn new() -> Self {
        let config = ureq::Agent::config_builder()
            .https_only(true)
            .max_redirects(5)
            .timeout_global(Some(std::time::Duration::from_secs(30)))
            .build();
        Self {
            agent: ureq::Agent::new_with_config(config),
        }
    }
}

#[cfg(feature = "registry-http")]
impl Default for UreqTransport {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(feature = "registry-http")]
impl IndexTransport for UreqTransport {
    fn get(&self, url: &str, cap: usize) -> Result<Vec<u8>, ExtError> {
        let mut response = self
            .agent
            .get(url)
            .call()
            .map_err(|error| ExtError::Io(format!("registry fetch {url}: {error}")))?;
        // Read one byte past the cap so an over-cap body is reported by
        // the client layer with a precise message instead of a ureq
        // limit error.
        let bytes = response
            .body_mut()
            .with_config()
            .limit((cap + 1) as u64)
            .read_to_vec()
            .map_err(|error| ExtError::Io(format!("registry fetch {url}: {error}")))?;
        if bytes.len() > cap {
            return Err(ExtError::Protocol(format!(
                "registry response from {url} exceeds the {cap} byte cap"
            )));
        }
        Ok(bytes)
    }
}

/// Fetches and verifies registry indexes/packages through an injected
/// [`IndexTransport`], with a verified-bytes cache on disk.
pub struct RegistryClient {
    transport: Arc<dyn IndexTransport>,
    index_url: String,
    cache_dir: PathBuf,
    pubkey: [u8; 32],
}

impl RegistryClient {
    /// Creates a client verifying against the pinned production pubkey
    /// ([`PRODUCTION_REGISTRY_PUBKEY`]).
    pub fn new(
        transport: Arc<dyn IndexTransport>,
        index_url: impl Into<String>,
        cache_dir: PathBuf,
    ) -> Self {
        Self::with_pubkey(transport, index_url, cache_dir, PRODUCTION_REGISTRY_PUBKEY)
    }

    /// Creates a client verifying against an explicit `pubkey`. For
    /// tests (seed-signed fixtures) and future key rotation; production
    /// faces use [`RegistryClient::new`] so the pinned key path stays
    /// the only route to trust.
    pub fn with_pubkey(
        transport: Arc<dyn IndexTransport>,
        index_url: impl Into<String>,
        cache_dir: PathBuf,
        pubkey: [u8; 32],
    ) -> Self {
        Self {
            transport,
            index_url: index_url.into(),
            cache_dir,
            pubkey,
        }
    }

    /// The index URL this client fetches.
    pub fn index_url(&self) -> &str {
        &self.index_url
    }

    /// Directory holding the verified index cache (`index.bin`).
    pub fn cache_dir(&self) -> &std::path::Path {
        &self.cache_dir
    }

    /// Path of the cached verified index bytes.
    pub fn index_cache_path(&self) -> PathBuf {
        self.cache_dir.join("index.bin")
    }

    /// Fetches, verifies (signature before parse, always) and caches the
    /// registry index, returning `(index, from_cache)`.
    ///
    /// On transport failure, falls back to the cached bytes when they
    /// re-verify against the pubkey (`from_cache = true`); otherwise the
    /// original transport error propagates.
    ///
    /// # Errors
    ///
    /// Returns [`ExtError::RegistryInsecureUrl`] for non-https index
    /// URLs, [`ExtError::InvalidSignature`] /
    /// [`ExtError::RegistryUnconfigured`] from verification, and the
    /// transport error when there is no usable cache.
    pub fn fetch_index(&self) -> Result<(RegistryIndex, bool), ExtError> {
        ensure_https(&self.index_url)?;
        match self.transport.get(&self.index_url, MAX_INDEX_BYTES) {
            Ok(bytes) => {
                if bytes.len() > MAX_INDEX_BYTES {
                    return Err(ExtError::Protocol(format!(
                        "registry index of {} bytes exceeds the {MAX_INDEX_BYTES} byte cap",
                        bytes.len()
                    )));
                }
                let index = verify_index(&bytes, self.pubkey)?;
                // Cache the exact verified bytes, best-effort: a failed
                // cache write must not fail an otherwise good fetch.
                let _ = std::fs::create_dir_all(&self.cache_dir);
                let _ = std::fs::write(self.index_cache_path(), &bytes);
                Ok((index, false))
            }
            Err(transport_error) => match std::fs::read(self.index_cache_path()) {
                Ok(cached) => match verify_index(&cached, self.pubkey) {
                    Ok(index) => Ok((index, true)),
                    Err(_) => Err(transport_error),
                },
                Err(_) => Err(transport_error),
            },
        }
    }

    /// Fetches the package for `entry`, checking https, the byte cap,
    /// the exact size, and the SHA-256 against the entry.
    ///
    /// # Errors
    ///
    /// Returns [`ExtError::RegistryInsecureUrl`] for non-https package
    /// URLs, [`ExtError::HashMismatch`] for size/hash mismatches, and
    /// the transport error on fetch failure.
    pub fn fetch_package(&self, entry: &RegistryEntry) -> Result<Vec<u8>, ExtError> {
        ensure_https(&entry.url)?;
        let bytes = self.transport.get(&entry.url, MAX_PACKAGE_BYTES)?;
        if bytes.len() > MAX_PACKAGE_BYTES {
            return Err(ExtError::Protocol(format!(
                "registry package of {} bytes exceeds the {MAX_PACKAGE_BYTES} byte cap",
                bytes.len()
            )));
        }
        if bytes.len() as u64 != entry.size {
            return Err(ExtError::HashMismatch(format!(
                "package size {} != registry size {} for {}",
                bytes.len(),
                entry.size,
                entry.id
            )));
        }
        let digest = hex_lower(Sha256::digest(&bytes).as_slice());
        if !digest.eq_ignore_ascii_case(entry.sha256.trim()) {
            return Err(ExtError::HashMismatch(format!(
                "package sha256 {digest} != registry sha256 {} for {}",
                entry.sha256, entry.id
            )));
        }
        Ok(bytes)
    }
}

/// Refuses every non-`https://` registry URL (cleartext downgrade).
fn ensure_https(url: &str) -> Result<(), ExtError> {
    if url.to_ascii_lowercase().starts_with("https://") {
        Ok(())
    } else {
        Err(ExtError::RegistryInsecureUrl(url.to_owned()))
    }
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
    use std::collections::HashMap;
    use std::io::{Cursor, Write};
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};

    use ed25519_dalek::{Signer, SigningKey};

    use super::{IndexTransport, RegistryClient};
    use crate::manager::ExtError;
    use crate::registry::{RegistryEntry, RegistryIndex};
    use crate::{Capability, ExtensionTier};

    const INDEX_URL: &str = "https://registry.invalid/index.signed";
    const PACKAGE_URL: &str = "https://registry.invalid/pkg.zip";

    /// In-memory transport: URL → canned result, `Io` for unknown URLs.
    struct FakeTransport {
        routes: Mutex<HashMap<String, Result<Vec<u8>, ExtError>>>,
    }

    impl FakeTransport {
        fn new() -> Self {
            Self {
                routes: Mutex::new(HashMap::new()),
            }
        }
        fn insert(&self, url: &str, bytes: Vec<u8>) {
            self.routes
                .lock()
                .expect("routes")
                .insert(url.to_owned(), Ok(bytes));
        }
    }

    impl IndexTransport for FakeTransport {
        fn get(&self, url: &str, _cap: usize) -> Result<Vec<u8>, ExtError> {
            match self.routes.lock().expect("routes").get(url) {
                Some(Ok(bytes)) => Ok(bytes.clone()),
                Some(Err(error)) => Err(error.clone()),
                None => Err(ExtError::Io(format!("no fake route for {url}"))),
            }
        }
    }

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

    fn sha256_hex(bytes: &[u8]) -> String {
        use sha2::{Digest, Sha256};
        let digest = Sha256::digest(bytes);
        let mut out = String::with_capacity(64);
        for &byte in digest.as_slice() {
            out.push_str(&format!("{byte:02x}"));
        }
        out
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
            url: PACKAGE_URL.to_owned(),
            publisher: "dev.example".to_owned(),
        }
    }

    fn client(
        transport: Arc<FakeTransport>,
        index_url: &str,
        cache_dir: PathBuf,
    ) -> RegistryClient {
        RegistryClient::with_pubkey(
            transport,
            index_url.to_owned(),
            cache_dir,
            test_key().verifying_key().to_bytes(),
        )
    }

    #[test]
    fn fetch_index_success_verifies_and_caches_exact_bytes() {
        let dir = tempfile::tempdir().expect("temp dir");
        let index = RegistryIndex {
            schema: 1,
            entries: vec![sample_entry("00".repeat(32), 1)],
        };
        let signed = signed_index(&index);
        let transport = Arc::new(FakeTransport::new());
        transport.insert(INDEX_URL, signed.clone());
        let client = client(transport, INDEX_URL, dir.path().join("cache"));

        let (fetched, from_cache) = client.fetch_index().expect("fetch index");
        assert!(!from_cache);
        assert_eq!(fetched, index);
        assert_eq!(
            std::fs::read(client.index_cache_path()).expect("cache file"),
            signed,
            "exact verified bytes must be cached"
        );
    }

    #[test]
    fn tampered_signature_is_refused() {
        let dir = tempfile::tempdir().expect("temp dir");
        let index = RegistryIndex {
            schema: 1,
            entries: vec![sample_entry("00".repeat(32), 1)],
        };
        let mut tampered = signed_index(&index);
        let last = tampered.len() - 1;
        tampered[last] ^= 0xff;
        let transport = Arc::new(FakeTransport::new());
        transport.insert(INDEX_URL, tampered);
        let client = client(transport, INDEX_URL, dir.path().join("cache"));

        let result = client.fetch_index();
        assert!(matches!(result, Err(ExtError::InvalidSignature(_))));
        assert!(
            !client.index_cache_path().exists(),
            "unverified bytes must never be cached"
        );
    }

    #[test]
    fn cleartext_urls_are_refused_before_any_transport_call() {
        let dir = tempfile::tempdir().expect("temp dir");
        let transport = Arc::new(FakeTransport::new());
        let http_index = "http://registry.invalid/index.signed";
        let client = client(transport.clone(), http_index, dir.path().join("cache"));
        assert!(matches!(
            client.fetch_index(),
            Err(ExtError::RegistryInsecureUrl(_))
        ));

        let mut entry = sample_entry("00".repeat(32), 1);
        entry.url = "http://registry.invalid/pkg.zip".to_owned();
        transport.insert(&entry.url, b"bytes".to_vec());
        assert!(matches!(
            client.fetch_package(&entry),
            Err(ExtError::RegistryInsecureUrl(_))
        ));
    }

    #[test]
    fn transport_failure_falls_back_to_verified_cache() {
        let dir = tempfile::tempdir().expect("temp dir");
        let cache_dir = dir.path().join("cache");
        let index = RegistryIndex {
            schema: 1,
            entries: vec![sample_entry("00".repeat(32), 1)],
        };
        let transport = Arc::new(FakeTransport::new());
        transport.insert(INDEX_URL, signed_index(&index));
        client(transport, INDEX_URL, cache_dir.clone())
            .fetch_index()
            .expect("seed the cache");

        // Fresh client, dead transport (no routes): verified cache wins.
        let dead = Arc::new(FakeTransport::new());
        let (fetched, from_cache) = client(dead.clone(), INDEX_URL, cache_dir.clone())
            .fetch_index()
            .expect("cache fallback");
        assert!(from_cache);
        assert_eq!(fetched, index);

        // No cache at all: the original transport error propagates.
        let uncached = client(dead, INDEX_URL, dir.path().join("empty-cache"));
        assert!(matches!(uncached.fetch_index(), Err(ExtError::Io(_))));

        // A corrupted cache file never parses: original error propagates.
        std::fs::write(cache_dir.join("index.bin"), b"not a signed index").expect("corrupt cache");
        let corrupt = client(Arc::new(FakeTransport::new()), INDEX_URL, cache_dir);
        assert!(matches!(corrupt.fetch_index(), Err(ExtError::Io(_))));
    }

    #[test]
    fn package_hash_mismatch_is_refused() {
        let dir = tempfile::tempdir().expect("temp dir");
        let bytes = package_bytes();
        let transport = Arc::new(FakeTransport::new());
        transport.insert(PACKAGE_URL, bytes.clone());
        let client = client(transport, INDEX_URL, dir.path().join("cache"));

        let entry = sample_entry("00".repeat(32), bytes.len() as u64);
        assert!(matches!(
            client.fetch_package(&entry),
            Err(ExtError::HashMismatch(_))
        ));

        let entry = sample_entry(sha256_hex(&bytes), bytes.len() as u64);
        assert_eq!(client.fetch_package(&entry).expect("hash ok"), bytes);
    }

    #[test]
    fn install_from_registry_end_to_end_without_auto_grant() {
        use sovera_core::{GrantStore, Store};

        let dir = tempfile::tempdir().expect("temp dir");
        let bytes = package_bytes();
        let entry = sample_entry(sha256_hex(&bytes), bytes.len() as u64);
        let index = RegistryIndex {
            schema: 1,
            entries: vec![entry.clone()],
        };
        let transport = Arc::new(FakeTransport::new());
        transport.insert(INDEX_URL, signed_index(&index));
        transport.insert(PACKAGE_URL, bytes);
        let client = client(transport, INDEX_URL, dir.path().join("cache"));

        let grants = Arc::new(GrantStore::open_in_memory().expect("grants"));
        let store = Arc::new(Store::open_in_memory().expect("store"));
        let gateway = Arc::new(crate::CapabilityGateway::new(
            Arc::clone(&grants),
            Arc::clone(&store),
        ));
        let root = dir.path().join("extensions");
        let manager = crate::ExtensionManager::new(root.clone(), gateway.clone(), store.clone());

        let manifest = manager
            .install_from_registry(&client, "dev.example.regged")
            .expect("registry install");
        assert_eq!(manifest.id, "dev.example.regged");
        assert!(root.join("dev.example.regged").join("sovera.toml").exists());
        assert!(gateway.manifest("dev.example.regged").is_some());
        assert!(
            grants
                .list_subject("dev.example.regged")
                .expect("grants after install")
                .is_empty(),
            "install_from_registry must not auto-grant"
        );

        let unknown = manager.install_from_registry(&client, "dev.example.absent");
        assert!(matches!(unknown, Err(ExtError::UnknownExtension(_))));
        assert!(store.verify_audit_chain());
    }
}
