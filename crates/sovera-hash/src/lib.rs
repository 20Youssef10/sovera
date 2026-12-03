// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

//! Streaming hashing and checksum files for SOVERA (FR-T2).
//!
//! All algorithms are incremental: [`hash_reader`] consumes 64 KiB chunks, so
//! a multi-gigabyte file never has to be held in memory. [`hash_bytes`] is the
//! in-memory equivalent and is useful for tests and small buffers.

#![forbid(unsafe_code)]

use std::hash::Hasher as _;

use blake3::Hasher as Blake3Hasher;
use md5::Md5;
use sha1::Sha1;
use sha2::{Digest, Sha256};
use thiserror::Error;
use tokio::io::{AsyncRead, AsyncReadExt};
use xxhash_rust::xxh3::Xxh3;

/// Algorithms available to the checksum tool and the verification pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Algorithm {
    /// xxHash3, 64-bit — the fast default.
    Xxh3,
    /// SHA-256.
    Sha256,
    /// SHA-1 (legacy compatibility only).
    Sha1,
    /// MD5 (legacy compatibility only).
    Md5,
    /// BLAKE3.
    Blake3,
}

impl Algorithm {
    /// Parses the stable lowercase name used by the CLI and checksum files.
    pub fn parse(name: &str) -> Option<Self> {
        match name.to_ascii_lowercase().as_str() {
            "xxh3" => Some(Self::Xxh3),
            "sha256" => Some(Self::Sha256),
            "sha1" => Some(Self::Sha1),
            "md5" => Some(Self::Md5),
            "blake3" => Some(Self::Blake3),
            _ => None,
        }
    }

    /// Stable lowercase name of this algorithm.
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Xxh3 => "xxh3",
            Self::Sha256 => "sha256",
            Self::Sha1 => "sha1",
            Self::Md5 => "md5",
            Self::Blake3 => "blake3",
        }
    }

    /// Expected hexadecimal digest length.
    const fn hex_len(&self) -> usize {
        match self {
            Self::Xxh3 => 16,
            Self::Md5 => 32,
            Self::Sha1 => 40,
            Self::Sha256 | Self::Blake3 => 64,
        }
    }
}

/// A computed digest, optionally associated with a file name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hash {
    /// Algorithm that produced the digest.
    pub algorithm: Algorithm,
    /// Lowercase hexadecimal digest.
    pub hex: String,
    /// File name from a checksum file, when present.
    pub name: Option<String>,
}

/// Errors produced by hashing and checksum parsing.
#[derive(Debug, Error)]
pub enum HashError {
    /// The reader failed.
    #[error("hashing I/O error: {0}")]
    Io(String),
    /// A checksum line could not be parsed.
    #[error("invalid checksum: {0}")]
    InvalidChecksum(String),
}

enum Incremental {
    // Boxed: Xxh3's state is ~576 bytes, far larger than the other variants.
    Xxh3(Box<Xxh3>),
    Sha256(Sha256),
    Sha1(Sha1),
    Md5(Md5),
    Blake3(Box<Blake3Hasher>),
}

impl Incremental {
    fn new(algorithm: Algorithm) -> Self {
        match algorithm {
            Algorithm::Xxh3 => Self::Xxh3(Box::new(Xxh3::new())),
            Algorithm::Sha256 => Self::Sha256(Sha256::new()),
            Algorithm::Sha1 => Self::Sha1(Sha1::new()),
            Algorithm::Md5 => Self::Md5(Md5::new()),
            Algorithm::Blake3 => Self::Blake3(Box::new(Blake3Hasher::new())),
        }
    }

    fn update(&mut self, bytes: &[u8]) {
        match self {
            Self::Xxh3(hasher) => {
                // Xxh3 implements std::hash::Hasher; `write` is infallible and
                // keeps hashing total for an in-memory hasher.
                hasher.write(bytes);
            }
            Self::Sha256(hasher) => hasher.update(bytes),
            Self::Sha1(hasher) => hasher.update(bytes),
            Self::Md5(hasher) => hasher.update(bytes),
            Self::Blake3(hasher) => {
                hasher.update(bytes);
            }
        }
    }

    fn finish(self) -> Vec<u8> {
        match self {
            Self::Xxh3(hasher) => hasher.digest().to_be_bytes().to_vec(),
            Self::Sha256(hasher) => hasher.finalize().to_vec(),
            Self::Sha1(hasher) => hasher.finalize().to_vec(),
            Self::Md5(hasher) => hasher.finalize().to_vec(),
            Self::Blake3(hasher) => hasher.finalize().as_bytes().to_vec(),
        }
    }
}

fn hex_lower(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push(HEX[usize::from(byte >> 4)] as char);
        out.push(HEX[usize::from(byte & 0x0f)] as char);
    }
    out
}

/// Hashes a complete byte buffer with `algorithm`.
pub fn hash_bytes(bytes: &[u8], algorithm: Algorithm) -> Hash {
    let mut hasher = Incremental::new(algorithm);
    hasher.update(bytes);
    Hash {
        algorithm,
        hex: hex_lower(&hasher.finish()),
        name: None,
    }
}

/// Hashes an async reader in 64 KiB chunks.
///
/// # Errors
///
/// Returns [`HashError::Io`] if the reader fails.
pub async fn hash_reader<R>(mut reader: R, algorithm: Algorithm) -> Result<Hash, HashError>
where
    R: AsyncRead + Unpin + Send,
{
    let mut hasher = Incremental::new(algorithm);
    let mut buffer = [0_u8; 64 * 1024];
    loop {
        let read = reader
            .read(&mut buffer)
            .await
            .map_err(|error| HashError::Io(error.to_string()))?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(Hash {
        algorithm,
        hex: hex_lower(&hasher.finish()),
        name: None,
    })
}

/// Parses a `sha256sum`/`md5sum` style checksum file.
///
/// Each line is `<hex>  <filename>`; the ` *filename` binary marker is also
/// accepted. The algorithm is inferred from the digest length.
///
/// # Errors
///
/// Returns [`HashError::InvalidChecksum`] for a malformed line or an unknown
/// digest length.
pub fn parse_checksum_file(text: &str) -> Result<Vec<Hash>, HashError> {
    let mut hashes = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut fields = line.splitn(2, char::is_whitespace);
        let hex = fields
            .next()
            .filter(|value| !value.is_empty())
            .ok_or_else(|| HashError::InvalidChecksum(line.to_owned()))?;
        let name = fields
            .next()
            .map(str::trim)
            .map(|value| value.strip_prefix('*').unwrap_or(value).to_owned());

        let algorithm = match hex.len() {
            16 => Algorithm::Xxh3,
            32 => Algorithm::Md5,
            40 => Algorithm::Sha1,
            64 => Algorithm::Sha256,
            _ => return Err(HashError::InvalidChecksum(line.to_owned())),
        };
        if !hex.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err(HashError::InvalidChecksum(line.to_owned()));
        }
        hashes.push(Hash {
            algorithm,
            hex: hex.to_ascii_lowercase(),
            name,
        });
    }
    Ok(hashes)
}

/// Renders one `<hex>  <name>` checksum line.
pub fn render_checksum_line(hash: &Hash) -> String {
    match &hash.name {
        Some(name) => format!("{}  {name}", hash.hex),
        None => hash.hex.clone(),
    }
}

/// Reports whether every digest is structurally well-formed.
///
/// This checks hex length and characters; it does not recompute digests, which
/// requires the file bytes and is the caller's responsibility.
pub fn verify_all(hashes: &[Hash]) -> bool {
    hashes.iter().all(|hash| {
        hash.hex.len() == hash.algorithm.hex_len()
            && hash
                .hex
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
    })
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::{
        Algorithm, Hash, HashError, hash_bytes, hash_reader, parse_checksum_file,
        render_checksum_line, verify_all,
    };

    #[test]
    fn known_sha256_vector() {
        assert_eq!(
            hash_bytes(b"abc", Algorithm::Sha256).hex,
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn known_md5_and_sha1_vectors() {
        assert_eq!(
            hash_bytes(b"abc", Algorithm::Md5).hex,
            "900150983cd24fb0d6963f7d28e17f72"
        );
        assert_eq!(
            hash_bytes(b"abc", Algorithm::Sha1).hex,
            "a9993e364706816aba3e25717850c26c9cd0d89d"
        );
    }

    #[test]
    fn known_blake3_vector_and_stable_xxh3() {
        assert_eq!(
            hash_bytes(b"abc", Algorithm::Blake3).hex,
            "6437b3ac38465133ffb63b75273a8db548c558465d79db03fd359c6cd5bd9d85"
        );
        let xxh3 = hash_bytes(b"abc", Algorithm::Xxh3);
        assert_eq!(xxh3.hex.len(), 16);
        assert_eq!(xxh3, hash_bytes(b"abc", Algorithm::Xxh3));
    }

    #[test]
    fn algorithm_names_round_trip() {
        for algorithm in [
            Algorithm::Xxh3,
            Algorithm::Sha256,
            Algorithm::Sha1,
            Algorithm::Md5,
            Algorithm::Blake3,
        ] {
            assert_eq!(Algorithm::parse(algorithm.as_str()), Some(algorithm));
        }
        assert_eq!(Algorithm::parse("SHA256"), Some(Algorithm::Sha256));
        assert_eq!(Algorithm::parse("unknown"), None);
    }

    #[tokio::test]
    async fn streaming_matches_in_memory() {
        let bytes: Vec<u8> = (0..200_000_u32).map(|index| (index % 251) as u8).collect();
        for algorithm in [
            Algorithm::Xxh3,
            Algorithm::Sha256,
            Algorithm::Sha1,
            Algorithm::Md5,
            Algorithm::Blake3,
        ] {
            let streamed = hash_reader(Cursor::new(bytes.clone()), algorithm)
                .await
                .expect("stream hash");
            assert_eq!(streamed, hash_bytes(&bytes, algorithm));
        }
    }

    #[test]
    fn checksum_file_parse_and_render() {
        let line = format!("{}  alpha.txt", hash_bytes(b"alpha", Algorithm::Sha256).hex);
        let hashes = parse_checksum_file(&line).expect("parse checksum");
        assert_eq!(hashes.len(), 1);
        assert_eq!(hashes[0].algorithm, Algorithm::Sha256);
        assert_eq!(hashes[0].name.as_deref(), Some("alpha.txt"));
        assert_eq!(render_checksum_line(&hashes[0]), line);
        assert!(verify_all(&hashes));
    }

    #[test]
    fn invalid_checksums_are_rejected() {
        assert!(matches!(
            parse_checksum_file("nothex  file.txt"),
            Err(HashError::InvalidChecksum(_))
        ));
        let bad = Hash {
            algorithm: Algorithm::Sha256,
            hex: "abc".to_owned(),
            name: None,
        };
        assert!(!verify_all(&[bad]));
    }

    #[tokio::test]
    async fn sixteen_megabytes_streams_quickly() {
        let bytes = vec![0xA5_u8; 16 * 1024 * 1024];
        let started = std::time::Instant::now();
        let hash = hash_reader(Cursor::new(bytes), Algorithm::Sha256)
            .await
            .expect("hash 16 MiB");
        assert_eq!(hash.hex.len(), 64);
        assert!(
            started.elapsed() < std::time::Duration::from_secs(3),
            "streaming 16 MiB took {:?}",
            started.elapsed()
        );
    }
}
