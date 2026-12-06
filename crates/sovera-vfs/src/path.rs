// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

use std::fmt;
use std::path::Path;

use crate::error::VfsError;

const URI_PREFIX: &str = "sovera://";
const LOCAL_SCHEME: &str = "local";
const SAF_SCHEME: &str = "saf";

/// Prefix for Android Storage Access Framework locations.
///
/// The payload after this prefix is an **opaque** `content://` URI string. It
/// is never a filesystem path and must not be normalised: percent escapes such
/// as `%3A` carry document-id meaning. Descendants are separated by `!` (see
/// [`VfsPath::join`]); the backend strips that trail before calling the JNI
/// facade, so the facade only ever sees real `content://` URIs.
pub const SAF_URI_PREFIX: &str = "sovera://saf/";

/// Quarantined payload used when an infallible [`VfsPath::saf`] call receives
/// an invalid URI. It deliberately fails [`VfsPath::parse`] and backend
/// resolution instead of ever reaching a JNI facade.
const SAF_INVALID_PAYLOAD: &str = "!invalid";

/// A normalised, backend-agnostic path.
///
/// The representation is opaque on purpose: backends and faces should not
/// inspect or construct the inner string directly. Use [`VfsPath::parse`] for
/// user input, [`VfsPath::local`] for trusted OS paths and [`VfsPath::saf`] for
/// opaque Android SAF document/tree URIs.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct VfsPath {
    inner: String,
}

impl VfsPath {
    /// Parses a user-supplied path.
    ///
    /// Accepted forms:
    ///
    /// - `sovera://local/<absolute path>` — the URI form used by mounts;
    /// - `sovera://saf/<opaque content:// URI>[!name...]` — an Android SAF
    ///   document or tree URI, optionally with a `!`-separated display-name
    ///   trail for descendants;
    /// - any absolute or relative OS path.
    ///
    /// Returns [`VfsError::Unsupported`] for unknown schemes and
    /// [`VfsError::InvalidPath`] for empty or malformed input. A raw
    /// `content://` URI without the `sovera://saf/` prefix is *not* a VFS path;
    /// convert it with [`VfsPath::saf`] instead.
    pub fn parse(input: &str) -> Result<Self, VfsError> {
        if input.is_empty() {
            return Err(VfsError::InvalidPath("path is empty".to_owned()));
        }
        if input.contains('\0') {
            return Err(VfsError::InvalidPath("path contains a NUL byte".to_owned()));
        }

        if let Some(rest) = input.strip_prefix(URI_PREFIX) {
            let (scheme, tail) = match rest.split_once('/') {
                Some((scheme, tail)) => (scheme, Some(tail)),
                None => (rest, None),
            };
            if scheme.is_empty() {
                return Err(VfsError::InvalidPath(format!(
                    "missing scheme in '{input}'"
                )));
            }
            if scheme == SAF_SCHEME {
                let tail = tail.ok_or_else(|| {
                    VfsError::InvalidPath(format!("SAF URI '{input}' has no content URI"))
                })?;
                let uri_part = tail.split('!').next().unwrap_or("");
                if !valid_saf_uri(uri_part) {
                    return Err(VfsError::InvalidPath(format!(
                        "'{input}' is not a valid content:// SAF URI"
                    )));
                }
                validate_saf_payload(tail, input)?;
                // SAF payloads are opaque: keep them byte-for-byte, including
                // percent escapes and duplicate separators inside the URI.
                return Ok(Self {
                    inner: input.to_owned(),
                });
            }
            if scheme != LOCAL_SCHEME {
                return Err(VfsError::Unsupported(format!(
                    "VFS scheme '{scheme}' is not supported by this build"
                )));
            }
            let tail = tail.ok_or_else(|| {
                VfsError::InvalidPath(format!("local URI '{input}' has no absolute path"))
            })?;
            let absolute = if tail.is_empty() {
                "/".to_owned()
            } else {
                format!("/{tail}")
            };
            return Ok(Self {
                inner: normalise(&absolute),
            });
        }

        if input.starts_with("sovera:") {
            return Err(VfsError::InvalidPath(format!(
                "'{input}' is not a valid sovera URI"
            )));
        }

        if input.contains("://") {
            return Err(VfsError::Unsupported(format!(
                "'{input}' does not use the sovera://local or sovera://saf scheme"
            )));
        }

        Ok(Self {
            inner: normalise(input),
        })
    }

    /// Builds a SAF path from an opaque `content://` URI string.
    ///
    /// This is the explicit conversion from a raw URI returned by the Android
    /// Activity Result API: `VfsPath::saf(uri).to_string()` is
    /// `sovera://saf/<uri>` and round-trips through [`VfsPath::parse`].
    ///
    /// The signature is infallible for source compatibility with ADR-0016.
    /// Invalid input (missing `content://` scheme, empty authority, control
    /// characters, traversal components) is **quarantined**: the returned path
    /// fails [`VfsPath::parse`] and is rejected by `SafBackend` before any JNI
    /// call. JNI adapters should prefer [`VfsPath::try_saf`], which reports the
    /// rejection directly.
    pub fn saf(uri: &str) -> Self {
        if valid_saf_uri(uri) {
            Self {
                inner: format!("{SAF_URI_PREFIX}{uri}"),
            }
        } else {
            Self {
                inner: format!("{SAF_URI_PREFIX}{SAF_INVALID_PAYLOAD}"),
            }
        }
    }

    /// Fallible form of [`VfsPath::saf`], preferred by JNI callbacks.
    ///
    /// Returns [`VfsError::InvalidPath`] unless `uri` is a well-formed
    /// `content://` URI with a non-empty authority.
    pub fn try_saf(uri: &str) -> Result<Self, VfsError> {
        if !valid_saf_uri(uri) {
            return Err(VfsError::InvalidPath(format!(
                "'{uri}' is not a valid content:// SAF URI"
            )));
        }
        Ok(Self::saf(uri))
    }

    /// Returns the backend scheme encoded in this path.
    ///
    /// Paths created by [`VfsPath::local`] or parsed from plain OS paths report
    /// `"local"`; paths created by [`VfsPath::saf`] report `"saf"`.
    pub fn scheme(&self) -> &str {
        if self.inner.starts_with(SAF_URI_PREFIX) {
            SAF_SCHEME
        } else {
            LOCAL_SCHEME
        }
    }

    /// Returns the opaque `content://` URI of a SAF path, if it has one.
    ///
    /// For a path with a display-name trail (`...!name!child`) this returns
    /// only the URI part before the first `!`. The backend resolves the trail
    /// through the JNI facade, so the facade never receives the `!` notation.
    pub fn saf_uri(&self) -> Option<&str> {
        let payload = self.inner.strip_prefix(SAF_URI_PREFIX)?;
        Some(payload.split('!').next().unwrap_or(payload))
    }

    /// Appends a relative path (one or more `/`-separated components) to this
    /// path, using the separator appropriate for the backend.
    ///
    /// SAF paths use `!` because the opaque `content://` URI itself contains
    /// `/` characters; local paths use `/`. Component validation rejects
    /// empty names, `.`, `..`, NUL bytes and, for SAF, `!` characters.
    pub fn join(&self, relative: &str) -> Result<Self, VfsError> {
        if relative.is_empty() || relative.starts_with('/') || relative.contains('\0') {
            return Err(VfsError::InvalidPath(format!(
                "'{self}' cannot join an empty, absolute or NUL-bearing path"
            )));
        }
        if self.scheme() == SAF_SCHEME {
            let mut inner = self.inner.clone();
            for component in relative.split('/') {
                if component.is_empty() || component == "." || component == ".." {
                    return Err(VfsError::InvalidPath(format!(
                        "'{self}' cannot join component '{component}'"
                    )));
                }
                if component.contains('!') {
                    return Err(VfsError::InvalidPath(format!(
                        "'{component}' contains the reserved SAF separator '!'"
                    )));
                }
                inner.push('!');
                inner.push_str(component);
            }
            Ok(Self { inner })
        } else {
            VfsPath::parse(&format!("{}/{relative}", self.inner.trim_end_matches('/')))
        }
    }

    /// Builds a path from an OS path without validation.
    ///
    /// This is infallible because callers already hold a `Path`; non-UTF-8
    /// components are replaced lossily.
    pub fn local(path: impl AsRef<Path>) -> Self {
        let text = path.as_ref().to_string_lossy();
        Self {
            inner: normalise(&text),
        }
    }

    /// Returns the normalised path string.
    pub fn as_str(&self) -> &str {
        &self.inner
    }
}

impl fmt::Display for VfsPath {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

impl AsRef<str> for VfsPath {
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}

impl AsRef<Path> for VfsPath {
    fn as_ref(&self) -> &Path {
        Path::new(self.as_str())
    }
}

impl AsRef<VfsPath> for VfsPath {
    fn as_ref(&self) -> &VfsPath {
        self
    }
}

impl From<&VfsPath> for VfsPath {
    fn from(value: &VfsPath) -> Self {
        value.clone()
    }
}

impl std::str::FromStr for VfsPath {
    type Err = VfsError;

    fn from_str(input: &str) -> Result<Self, Self::Err> {
        Self::parse(input)
    }
}

/// Checks that a string is a well-formed Android `content://` URI.
///
/// Requires the literal `content://` scheme, an authority made only of
/// `[A-Za-z0-9._-]` (Java package style), and a non-empty document path with no
/// empty, `.` or `..` components. Reserved separators (`!`), control characters
/// and backslashes are rejected so an untrusted token can never be confused
/// with a path expression or a local filesystem path.
pub(crate) fn valid_saf_uri(uri: &str) -> bool {
    let Some(rest) = uri.strip_prefix("content://") else {
        return false;
    };
    let (authority, path) = match rest.split_once('/') {
        Some((authority, path)) => (authority, path),
        None => (rest, ""),
    };
    if authority.is_empty()
        || !authority
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
        || path.is_empty()
    {
        return false;
    }
    if uri
        .chars()
        .any(|c| c.is_control() || c == '!' || c == '\\' || c == '?' || c == '#')
    {
        return false;
    }
    !path
        .split('/')
        .any(|part| part.is_empty() || part == "." || part == "..")
}

/// Validates the opaque payload of a `sovera://saf/` URI.
///
/// The URI itself is left untouched; only the `!`-separated descendant trail
/// is checked so a malformed trail cannot silently address the wrong document.
fn validate_saf_payload(payload: &str, input: &str) -> Result<(), VfsError> {
    let mut segments = payload.split('!');
    let uri = segments.next().unwrap_or("");
    if uri.is_empty() {
        return Err(VfsError::InvalidPath(format!(
            "SAF URI '{input}' has an empty content URI"
        )));
    }
    for name in segments {
        if name.is_empty() || name.contains('\0') {
            return Err(VfsError::InvalidPath(format!(
                "SAF URI '{input}' has an empty or malformed name component"
            )));
        }
    }
    Ok(())
}

/// Collapses duplicate separators and removes a trailing separator (except for
/// the filesystem root). No filesystem access and no `.`/`..` resolution.
fn normalise(input: &str) -> String {
    let mut output = String::with_capacity(input.len());
    let mut previous_separator = false;
    for character in input.chars() {
        if character == '/' {
            if previous_separator {
                continue;
            }
            previous_separator = true;
        } else {
            previous_separator = false;
        }
        output.push(character);
    }
    while output.len() > 1 && output.ends_with('/') {
        output.pop();
    }
    output
}

#[cfg(test)]
mod tests {
    use super::{SAF_URI_PREFIX, VfsPath};
    use crate::VfsError;

    const SAF_ROOT: &str =
        "content://com.android.externalstorage.documents/tree/primary%3ADownload";

    #[test]
    fn parses_local_uri() {
        let path = VfsPath::parse("sovera://local/tmp/example").expect("valid URI");
        assert_eq!(path.as_str(), "/tmp/example");
        assert_eq!(path.to_string(), "/tmp/example");
    }

    #[test]
    fn parses_local_uri_root_and_trailing_slash() {
        assert_eq!(
            VfsPath::parse("sovera://local/").expect("root").as_str(),
            "/"
        );
        assert_eq!(
            VfsPath::parse("sovera://local/tmp/example/")
                .expect("trailing slash")
                .as_str(),
            "/tmp/example"
        );
        assert_eq!(
            VfsPath::parse("sovera://local//tmp///example")
                .expect("duplicate separators")
                .as_str(),
            "/tmp/example"
        );
    }

    #[test]
    fn parses_plain_paths() {
        assert_eq!(
            VfsPath::parse("/tmp/example").expect("absolute").as_str(),
            "/tmp/example"
        );
        assert_eq!(
            VfsPath::parse("relative/example")
                .expect("relative")
                .as_str(),
            "relative/example"
        );
    }

    #[test]
    fn rejects_non_local_schemes() {
        assert!(matches!(
            VfsPath::parse("sovera://sftp/bastion/var/log"),
            Err(VfsError::Unsupported(_))
        ));
        assert!(matches!(
            VfsPath::parse("https://example.com/file"),
            Err(VfsError::Unsupported(_))
        ));
    }

    #[test]
    fn rejects_invalid_paths() {
        assert!(matches!(VfsPath::parse(""), Err(VfsError::InvalidPath(_))));
        assert!(matches!(
            VfsPath::parse("sovera://local"),
            Err(VfsError::InvalidPath(_))
        ));
        assert!(matches!(
            VfsPath::parse("sovera:local/tmp"),
            Err(VfsError::InvalidPath(_))
        ));
        assert!(matches!(
            VfsPath::parse("/tmp/with\0nul"),
            Err(VfsError::InvalidPath(_))
        ));
    }

    #[test]
    fn local_constructor_matches_plain_parse() {
        let from_path = VfsPath::local(std::path::Path::new("/tmp/example/"));
        let from_parse = VfsPath::parse("/tmp/example").expect("plain path");
        assert_eq!(from_path, from_parse);
    }

    #[test]
    fn saf_constructor_round_trips_through_parse() {
        let path = VfsPath::saf(SAF_ROOT);
        assert_eq!(path.scheme(), "saf");
        assert_eq!(path.saf_uri(), Some(SAF_ROOT));
        assert_eq!(path.as_str(), format!("{SAF_URI_PREFIX}{SAF_ROOT}"));
        assert_eq!(VfsPath::parse(&path.to_string()).expect("round trip"), path);
    }

    #[test]
    fn saf_paths_keep_opaque_percent_escapes_and_name_trail() {
        let path = VfsPath::parse(&format!("{SAF_URI_PREFIX}{SAF_ROOT}!notes!report.pdf"))
            .expect("SAF path with descendant trail");
        assert_eq!(path.scheme(), "saf");
        assert_eq!(path.saf_uri(), Some(SAF_ROOT));
        assert_eq!(
            path.as_str(),
            format!("{SAF_URI_PREFIX}{SAF_ROOT}!notes!report.pdf")
        );
        assert_eq!(VfsPath::parse(&path.to_string()).expect("round trip"), path);
    }

    #[test]
    fn rejects_malformed_saf_tokens() {
        for input in [
            "sovera://saf/",
            "sovera://saf",
            &format!("{SAF_URI_PREFIX}{SAF_ROOT}!"),
            &format!("{SAF_URI_PREFIX}{SAF_ROOT}!!child"),
            &format!("{SAF_URI_PREFIX}{SAF_ROOT}!child\0suffix"),
        ] {
            assert!(
                matches!(VfsPath::parse(input), Err(VfsError::InvalidPath(_))),
                "{input} should be rejected"
            );
        }
        assert!(matches!(
            VfsPath::parse(SAF_ROOT),
            Err(VfsError::Unsupported(_))
        ));
    }

    #[test]
    fn rejects_saf_uris_without_a_content_scheme_or_authority() {
        for bad in [
            "file:///etc/passwd",
            "content:///tree/root",
            "content://",
            "content://fake",
            "content://fake/",
            "content://fake/tree/../root",
            "content://bad authority/tree/root",
        ] {
            assert!(
                matches!(VfsPath::try_saf(bad), Err(VfsError::InvalidPath(_))),
                "{bad} must be rejected by try_saf"
            );
            assert!(
                matches!(
                    VfsPath::parse(&format!("{SAF_URI_PREFIX}{bad}")),
                    Err(VfsError::InvalidPath(_))
                ),
                "{bad} must be rejected by parse"
            );
            // The infallible constructor quarantines rather than representing
            // an unusable token as a valid path.
            let quarantined = VfsPath::saf(bad);
            assert!(VfsPath::parse(&quarantined.to_string()).is_err());
        }
        // A `!` trail is valid in a parsed VFS path but not inside a raw URI.
        assert!(matches!(
            VfsPath::try_saf("content://fake/tree/root!bad"),
            Err(VfsError::InvalidPath(_))
        ));
        assert!(VfsPath::parse(&format!("{SAF_URI_PREFIX}content://fake/tree/root!bad")).is_ok());
        assert!(VfsPath::try_saf(SAF_ROOT).is_ok());
        // Local parsing must remain untouched.
        assert_eq!(
            VfsPath::parse("/tmp/example").expect("local").as_str(),
            "/tmp/example"
        );
    }

    #[test]
    fn join_uses_the_backend_separator() {
        let local = VfsPath::parse("/tmp/base").expect("local");
        assert_eq!(
            local.join("nested/file.txt").expect("local join"),
            VfsPath::parse("/tmp/base/nested/file.txt").expect("local result")
        );
        let saf = VfsPath::saf(SAF_ROOT);
        assert_eq!(
            saf.join("nested/file.txt").expect("saf join").as_str(),
            format!("{SAF_URI_PREFIX}{SAF_ROOT}!nested!file.txt")
        );
        assert_eq!(
            saf.join("nested/file.txt").expect("saf join").saf_uri(),
            Some(SAF_ROOT)
        );
        assert!(saf.join("../escape").is_err());
        assert!(saf.join("bad!name").is_err());
    }
}
