// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

use std::fmt;
use std::path::Path;

use crate::error::VfsError;

const URI_PREFIX: &str = "sovera://";
const LOCAL_SCHEME: &str = "local";
const SAF_SCHEME: &str = "saf";
const ARCHIVE_SCHEME: &str = "archive";

/// Prefix for archive locations (ADR-0017 D1/D2).
///
/// The payload is `sovera://archive/<oid>[/<inner>]` where `<oid>` is the
/// 32-character lowercase hex mount id minted by `sovera-archive` and
/// `<inner>` is a `/`-separated path inside that archive (empty for the
/// archive root). The vfs contract crate only names the scheme; all archive
/// codecs stay in the `sovera-archive` crate so portable builds are not
/// polluted with compression/native dependencies.
pub const ARCHIVE_URI_PREFIX: &str = "sovera://archive/";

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
/// user input, [`VfsPath::local`] for trusted OS paths, [`VfsPath::saf`] for
/// opaque Android SAF document/tree URIs and [`VfsPath::archive`] for entries
/// inside a mounted archive.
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
    /// - `sovera://archive/<oid>[/<inner path>]` — an entry inside a mounted
    ///   archive, where `<oid>` is 32 lowercase hex characters (ADR-0017);
    /// - any absolute or relative OS path.
    ///
    /// Local forms (the `local` scheme and plain OS paths) are lexically
    /// canonicalised: `.`/`..` components are resolved and duplicate or
    /// trailing separators dropped, so the stored path never carries a
    /// traversal segment for a backend (or a grant check) to misread.
    /// SAF payloads stay opaque byte-for-byte, and archive inners keep
    /// rejecting `.`/`..` outright.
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
            if scheme == ARCHIVE_SCHEME {
                let tail = tail.ok_or_else(|| {
                    VfsError::InvalidPath(format!("archive URI '{input}' has no archive id"))
                })?;
                let (oid, inner) = match tail.split_once('/') {
                    Some((oid, inner)) => (oid, Some(inner)),
                    None => (tail, None),
                };
                if !valid_archive_oid(oid) {
                    return Err(VfsError::InvalidPath(format!(
                        "archive id '{oid}' in '{input}' is not 32 lowercase hex characters"
                    )));
                }
                if let Some(inner) = inner {
                    validate_archive_inner(inner, input)?;
                }
                // Rebuild via the constructor, which normalises only the
                // inner part: normalise(input) would collapse the `//` in
                // `sovera://` to a single slash. Duplicate separators and a
                // trailing slash in the inner part are normalised away by
                // the constructor, exactly as for local paths; `.`/`..`/
                // backslash inner components were rejected above.
                return Ok(Self::archive(oid, inner.unwrap_or("")));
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
                inner: Self::canonicalise_path_lexically(&absolute),
            });
        }

        if input.starts_with("sovera:") {
            return Err(VfsError::InvalidPath(format!(
                "'{input}' is not a valid sovera URI"
            )));
        }

        if input.contains("://") {
            return Err(VfsError::Unsupported(format!(
                "'{input}' does not use the sovera://local, sovera://saf or sovera://archive scheme"
            )));
        }

        Ok(Self {
            inner: Self::canonicalise_path_lexically(input),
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

    /// Builds an archive path from a mount id and an inner archive path.
    ///
    /// `oid` is the 32-character lowercase hex id minted by
    /// `ArchiveRegistry` (ADR-0017 D2); `inner` is a `/`-separated relative
    /// path inside the archive (leading `/`s are stripped, empty means the
    /// archive root). Like [`VfsPath::saf`] the constructor is infallible: an
    /// `oid` that is not 32 lowercase hex characters, or an `inner` carrying
    /// `.`/`..` components, yields a value that [`VfsPath::parse`] rejects,
    /// so an invalid id can never reach a backend. Callers handling untrusted
    /// input should validate with [`VfsPath::parse`] instead.
    pub fn archive(oid: &str, inner: &str) -> Self {
        // Normalise only the inner part: running the whole URI through
        // normalise() would collapse the `//` in `sovera://` to one slash
        // and break the prefix (and archive_parts()).
        let inner = normalise(inner);
        let inner = inner.trim_start_matches('/');
        let text = if inner.is_empty() {
            format!("{ARCHIVE_URI_PREFIX}{oid}")
        } else {
            format!("{ARCHIVE_URI_PREFIX}{oid}/{inner}")
        };
        Self { inner: text }
    }

    /// Splits an archive path into its mount id and inner path.
    ///
    /// Returns `Some((oid, inner))` for `sovera://archive/<oid>[/<inner>]`
    /// paths, with `inner == ""` for the archive root, and `None` for local
    /// and SAF paths.
    pub fn archive_parts(&self) -> Option<(&str, &str)> {
        let rest = self.inner.strip_prefix(ARCHIVE_URI_PREFIX)?;
        match rest.split_once('/') {
            Some((oid, inner)) => Some((oid, inner)),
            None => Some((rest, "")),
        }
    }

    /// Returns the backend scheme encoded in this path.
    ///
    /// Paths created by [`VfsPath::local`] or parsed from plain OS paths report
    /// `"local"`; paths created by [`VfsPath::saf`] report `"saf"`; paths
    /// created by [`VfsPath::archive`] report `"archive"`.
    pub fn scheme(&self) -> &str {
        if self.inner.starts_with(ARCHIVE_URI_PREFIX) {
            ARCHIVE_SCHEME
        } else if self.inner.starts_with(SAF_URI_PREFIX) {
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
    /// `/` characters; local and archive paths use `/` (archive inners are
    /// `/`-separated by construction, and [`VfsPath::parse`] re-validates the
    /// grown archive path). Component validation rejects empty names, `.`,
    /// `..`, NUL bytes and, for SAF, `!` characters.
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
        } else if self.scheme() == ARCHIVE_SCHEME {
            // Archive inners are `/`-separated; re-parsing validates the oid
            // and rejects `.`/`..`/backslash components in the grown path.
            VfsPath::parse(&format!("{}/{relative}", self.inner.trim_end_matches('/')))
        } else {
            VfsPath::parse(&format!("{}/{relative}", self.inner.trim_end_matches('/')))
        }
    }

    /// Builds a path from an OS path without validation.
    ///
    /// This is infallible because callers already hold a `Path`; non-UTF-8
    /// components are replaced lossily. The text is lexically canonicalised
    /// (see [`VfsPath::canonicalise_path_lexically`]), so `.` and `..`
    /// components from a caller-built OS path are resolved in the stored
    /// form rather than retained for the backend to interpret.
    pub fn local(path: impl AsRef<Path>) -> Self {
        let text = path.as_ref().to_string_lossy();
        Self {
            inner: Self::canonicalise_path_lexically(&text),
        }
    }

    /// Lexically canonicalises a path-like string without touching the
    /// filesystem: duplicate `/` separators collapse, a trailing separator
    /// is dropped (except at the root), `.` components are removed and
    /// `..` components pop the previous component.
    ///
    /// An absolute path clamps at the root, so `/docs/../../etc/passwd`
    /// canonicalises to `/etc/passwd` and can never match a `/docs/**`
    /// scope. A relative path instead keeps leading `..` components it
    /// cannot pop. A `<scheme>://<authority>` prefix (and a Windows drive
    /// prefix such as `C:`) is pinned: dot segments are resolved only in
    /// the part after it, so `https://example.com/a/../b` canonicalises
    /// within its origin and `sovera://local/docs/../etc` keeps `local`.
    ///
    /// This is the canonicalisation applied to local [`VfsPath`] values
    /// and, through `sovera-core`'s grant scopes, to capability scope
    /// matching. It is deliberately *lexical only*: it does not resolve
    /// symbolic links (the VFS abstraction has no filesystem-level
    /// `realpath` operation a scope check could share), it treats `/` as
    /// the only separator inside pinned scheme prefixes, while plain and
    /// drive-prefixed local paths also accept `\` as a separator on
    /// Windows (never on Unix, where it is an ordinary filename byte) and
    /// always output `/`-joined forms; resolving `link/..` lexically can differ
    /// from the kernel's result when `link` is a symbolic link. Callers
    /// that open the canonicalised path (as the extension gateway does)
    /// still check exactly the path they open; residual symlink risk is
    /// documented at those call sites.
    pub fn canonicalise_path_lexically(input: &str) -> String {
        if input.is_empty() {
            return String::new();
        }
        if let Some(pinned) = pinned_scheme_prefix(input) {
            let (scheme, authority, remainder) = pinned;
            if remainder.is_empty() {
                return input.to_owned();
            }
            let segments = resolve_path_segments(remainder.split('/'), true);
            let mut output = String::with_capacity(input.len());
            output.push_str(scheme);
            output.push_str(authority);
            if segments.is_empty() {
                output.push('/');
            } else {
                output.push('/');
                output.push_str(&segments.join("/"));
            }
            return output;
        }
        #[cfg(windows)]
        let input = strip_extended_length_prefix(input).unwrap_or(input);
        let bytes = input.as_bytes();
        if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
            let drive = &input[..2];
            let rest = &input[2..];
            #[cfg(windows)]
            let absolute = rest.starts_with('/') || rest.starts_with('\\');
            #[cfg(not(windows))]
            let absolute = rest.starts_with('/');
            let segments = resolve_path_segments(path_segments(rest), absolute);
            if absolute {
                if segments.is_empty() {
                    return format!("{drive}/");
                }
                return format!("{drive}/{}", segments.join("/"));
            }
            if segments.is_empty() {
                return drive.to_owned();
            }
            return format!("{drive}{}", segments.join("/"));
        }
        #[cfg(windows)]
        let absolute =
            input.starts_with('/') || (input.starts_with('\\') && !input.starts_with("\\\\"));
        #[cfg(not(windows))]
        let absolute = input.starts_with('/');
        // UNC spellings (leading `\\` that survived the extended-length
        // fold above) keep their verbatim form: splitting them would
        // demote the server name to a plain root-relative component.
        let segments = if input.starts_with("\\\\") {
            resolve_path_segments(input.split('/'), absolute)
        } else {
            resolve_path_segments(path_segments(input), absolute)
        };
        if absolute {
            if segments.is_empty() {
                "/".to_owned()
            } else {
                format!("/{}", segments.join("/"))
            }
        } else if segments.is_empty() {
            ".".to_owned()
        } else {
            segments.join("/")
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

/// Checks that a string is a well-formed archive mount id: exactly 32
/// lowercase hex characters (ADR-0017 D2: the first 32 hex chars of a SHA-256).
pub(crate) fn valid_archive_oid(oid: &str) -> bool {
    oid.len() == 32
        && oid
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

/// Validates the inner path of a `sovera://archive/<oid>/<inner>` URI.
///
/// Inner paths are clean relative `/`-separated entry names: `.` and `..`
/// components and backslashes (a traversal smuggling vector on Windows) are
/// rejected. Empty components from duplicate or trailing separators are
/// tolerated here and removed by [`normalise`] on storage.
fn validate_archive_inner(inner: &str, input: &str) -> Result<(), VfsError> {
    if inner.contains('\\') {
        return Err(VfsError::InvalidPath(format!(
            "archive path '{input}' contains a backslash; archive inners use '/'"
        )));
    }
    for component in inner.split('/') {
        if component == "." || component == ".." {
            return Err(VfsError::InvalidPath(format!(
                "archive path '{input}' contains a '{component}' component"
            )));
        }
    }
    Ok(())
}

/// Splits off a pinned `<scheme>://<authority>` prefix, if `input` has one.
///
/// Returns `(prefix-including-://, authority, remainder)` where `remainder`
/// is empty or starts with `/`. A single-letter scheme is not treated as a
/// scheme at all: `C://...` is a drive path, handled by the drive branch of
/// [`VfsPath::canonicalise_path_lexically`]. Anything before `://` that is
/// not a plausible scheme (empty, or containing separators or other
/// punctuation) leaves the whole string to plain resolution.
fn pinned_scheme_prefix(input: &str) -> Option<(&str, &str, &str)> {
    let scheme_end = input.find("://")?;
    let scheme = &input[..scheme_end];
    if scheme.is_empty()
        || scheme.len() == 1
        || !scheme
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'-' | b'.'))
    {
        return None;
    }
    let prefix = &input[..scheme_end + 3];
    let after = &input[scheme_end + 3..];
    let authority_len = after.find('/').unwrap_or(after.len());
    let (authority, remainder) = after.split_at(authority_len);
    Some((prefix, authority, remainder))
}

/// Splits a plain/drive local path into components. On Windows both
/// `/` and `\` are separators (OS-built paths use `\`); elsewhere only
/// `/` separates (a `\` is an ordinary filename byte on Unix).
#[cfg(windows)]
fn path_segments(input: &str) -> impl Iterator<Item = &str> {
    input.split(['/', '\\'])
}

#[cfg(not(windows))]
fn path_segments(input: &str) -> impl Iterator<Item = &str> {
    input.split('/')
}

/// Folds the Windows extended-length prefix on drive paths
/// (`\\?\C:\...` → `C:\...`) so they canonicalise — and therefore
/// compare — equal to the same path spelled without the prefix.
/// UNC verbatim forms (`\\?\UNC\...`) are left as-is.
#[cfg(windows)]
fn strip_extended_length_prefix(input: &str) -> Option<&str> {
    let rest = input.strip_prefix("\\\\?\\")?;
    let bytes = rest.as_bytes();
    (bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':').then_some(rest)
}

/// Resolves `.` and `..` in one pass over `/`-separated components.
///
/// Empty components (duplicate or trailing separators) and `.` are
/// dropped. `..` pops the previous component; when there is nothing to
/// pop it is dropped for absolute paths (clamping at the root or pinned
/// prefix) and kept for relative paths.
fn resolve_path_segments<'a>(parts: impl Iterator<Item = &'a str>, absolute: bool) -> Vec<&'a str> {
    let mut segments: Vec<&str> = Vec::new();
    for part in parts {
        match part {
            "" | "." => {}
            ".." => {
                if matches!(segments.last(), Some(&last) if last != "..") {
                    segments.pop();
                } else if !absolute {
                    segments.push("..");
                }
            }
            other => segments.push(other),
        }
    }
    segments
}

/// Collapses duplicate separators and removes a trailing separator (except for
/// the filesystem root). No filesystem access and no `.`/`..` resolution.
///
/// This separator-only form is now used solely for archive inner paths,
/// whose `.`/`..` components are rejected before construction (so the
/// infallible archive constructor keeps quarantining them). Local paths
/// use [`VfsPath::canonicalise_path_lexically`] instead.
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
        assert_eq!(VfsPath::parse(path.as_ref()).expect("round trip"), path);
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
        assert_eq!(VfsPath::parse(path.as_ref()).expect("round trip"), path);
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
            assert!(VfsPath::parse(quarantined.as_ref()).is_err());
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

    const ARCHIVE_OID: &str = "0123456789abcdef0123456789abcdef";

    #[test]
    fn archive_constructor_round_trips_through_parse() {
        let path = VfsPath::archive(ARCHIVE_OID, "a/b.txt");
        assert!(
            path.as_str().starts_with("sovera://archive/"),
            "archive URI must keep the double slash: {}",
            path.as_str()
        );
        assert_eq!(path.scheme(), "archive");
        assert_eq!(
            path.as_str(),
            format!("sovera://archive/{ARCHIVE_OID}/a/b.txt")
        );
        assert_eq!(path.archive_parts(), Some((ARCHIVE_OID, "a/b.txt")));
        assert_eq!(VfsPath::parse(path.as_ref()).expect("round trip"), path);
        // Non-archive paths have no archive parts.
        assert_eq!(
            VfsPath::parse("/tmp/example")
                .expect("local")
                .archive_parts(),
            None
        );
        assert_eq!(VfsPath::saf(SAF_ROOT).archive_parts(), None);
    }

    #[test]
    fn archive_root_has_an_empty_inner_path() {
        let path = VfsPath::archive(ARCHIVE_OID, "");
        assert_eq!(path.as_str(), format!("sovera://archive/{ARCHIVE_OID}"));
        assert_eq!(path.archive_parts(), Some((ARCHIVE_OID, "")));
        assert_eq!(VfsPath::parse(path.as_ref()).expect("root"), path);
        // A leading slash on the inner path is stripped by the constructor.
        assert_eq!(
            VfsPath::archive(ARCHIVE_OID, "/a.txt"),
            VfsPath::archive(ARCHIVE_OID, "a.txt")
        );
    }

    #[test]
    fn archive_join_uses_slash_and_validates() {
        let root = VfsPath::archive(ARCHIVE_OID, "");
        let joined = root.join("nested/file.txt").expect("archive join");
        assert_eq!(
            joined.archive_parts(),
            Some((ARCHIVE_OID, "nested/file.txt"))
        );
        assert_eq!(joined, VfsPath::archive(ARCHIVE_OID, "nested/file.txt"));
        assert!(root.join("../escape").is_err());
        assert!(root.join("a/../b").is_err());
        assert!(root.join("/absolute").is_err());
    }

    #[test]
    fn rejects_malformed_archive_uris() {
        let short = &ARCHIVE_OID[..31];
        let long = format!("{ARCHIVE_OID}0");
        let upper = ARCHIVE_OID.to_uppercase();
        for input in [
            "sovera://archive".to_owned(),
            "sovera://archive/".to_owned(),
            format!("sovera://archive/{short}/a.txt"),
            format!("sovera://archive/{long}/a.txt"),
            format!("sovera://archive/{upper}/a.txt"),
            format!("sovera://archive/{}/a.txt", "g".repeat(32)),
            format!("sovera://archive/{ARCHIVE_OID}/../evil"),
            format!("sovera://archive/{ARCHIVE_OID}/a/../b"),
            format!("sovera://archive/{ARCHIVE_OID}/a/./b"),
            format!("sovera://archive/{ARCHIVE_OID}/a\\b.txt"),
        ] {
            assert!(
                matches!(VfsPath::parse(&input), Err(VfsError::InvalidPath(_))),
                "{input} should be rejected"
            );
        }
        // The infallible constructor quarantines a malformed oid or inner
        // path: the result must not parse back.
        assert!(VfsPath::parse(VfsPath::archive("not-hex", "a.txt").as_ref()).is_err());
        assert!(VfsPath::parse(VfsPath::archive(ARCHIVE_OID, "../evil").as_ref()).is_err());
    }

    #[test]
    fn local_paths_resolve_dot_segments_lexically() {
        // Traversal out of a granted-looking prefix resolves to the real
        // lexical target instead of surviving into the stored path.
        assert_eq!(
            VfsPath::parse("/docs/../../.ssh/id_rsa")
                .expect("traversal path")
                .as_str(),
            "/.ssh/id_rsa"
        );
        assert_eq!(
            VfsPath::parse("/docs/../etc/passwd")
                .expect("parent path")
                .as_str(),
            "/etc/passwd"
        );
        assert_eq!(
            VfsPath::parse("/a/b/../../c")
                .expect("climbing path")
                .as_str(),
            "/c"
        );
        // `..` at the root clamps instead of escaping above it.
        assert_eq!(
            VfsPath::parse("/../../etc/passwd")
                .expect("root path")
                .as_str(),
            "/etc/passwd"
        );
        // Dot segments, duplicate separators and trailing slashes.
        assert_eq!(
            VfsPath::parse("/docs/./sub//a.txt/")
                .expect("dotted path")
                .as_str(),
            "/docs/sub/a.txt"
        );
        assert_eq!(
            VfsPath::parse("/docs/sub/../a.txt")
                .expect("inner parent")
                .as_str(),
            "/docs/a.txt"
        );
        assert_eq!(
            VfsPath::parse("/a/..").expect("rooted parent").as_str(),
            "/"
        );
        // The URI form resolves the same way.
        assert_eq!(
            VfsPath::parse("sovera://local/tmp/../etc")
                .expect("local URI")
                .as_str(),
            "/etc"
        );
        // Sibling-prefix names are ordinary components, never collapsed.
        assert_eq!(
            VfsPath::parse("/docs-evil/secret")
                .expect("sibling path")
                .as_str(),
            "/docs-evil/secret"
        );
        // Relative paths keep leading `..` they cannot pop.
        assert_eq!(
            VfsPath::parse("a/b/../c")
                .expect("relative parent")
                .as_str(),
            "a/c"
        );
        assert_eq!(VfsPath::parse("./a").expect("relative dot").as_str(), "a");
        assert_eq!(
            VfsPath::parse("../a").expect("relative escape").as_str(),
            "../a"
        );
        assert_eq!(
            VfsPath::parse("a/../../b")
                .expect("relative climbing")
                .as_str(),
            "../b"
        );
        // The trusted constructor canonicalises identically.
        assert_eq!(
            VfsPath::local(std::path::Path::new("/a/./b/../c")).as_str(),
            "/a/c"
        );
    }

    #[test]
    fn canonicalise_path_lexically_pins_scheme_and_drive_prefixes() {
        let cases = [
            // (input, expected)
            ("/docs/../../.ssh/id_rsa", "/.ssh/id_rsa"),
            ("/docs//a.txt/", "/docs/a.txt"),
            ("", ""),
            ("/", "/"),
            (".", "."),
            ("a/..", "."),
            // A scheme authority is pinned: `..` cannot pop the host,
            // and resolution stays inside the origin.
            ("https://example.com/a/../b", "https://example.com/b"),
            ("https://example.com/../evil", "https://example.com/evil"),
            ("https://example.com", "https://example.com"),
            ("https://example.com/", "https://example.com/"),
            ("sovera://local/docs/../etc", "sovera://local/etc"),
            // Drive prefixes are pinned the same way.
            ("C:/docs/../etc", "C:/etc"),
            ("C:/../etc", "C:/etc"),
            ("C:a/../b", "C:b"),
        ];
        for (input, expected) in cases {
            assert_eq!(
                VfsPath::canonicalise_path_lexically(input),
                expected,
                "{input}"
            );
        }
    }

    #[cfg(windows)]
    #[test]
    fn canonicalise_treats_backslash_as_separator_on_windows() {
        let cases = [
            (r"C:\docs\..\etc", "C:/etc"),
            (r"C:\Users\test\file.txt", "C:/Users/test/file.txt"),
            (r"\\?\C:\Users\test\file.txt", "C:/Users/test/file.txt"),
            (r"\\?\C:\docs\..\etc", "C:/etc"),
            (r"a\b\c.txt", "a/b/c.txt"),
            (r"\\server\share\file.txt", r"\\server\share\file.txt"),
        ];
        for (input, expected) in cases {
            assert_eq!(
                VfsPath::canonicalise_path_lexically(input),
                expected,
                "{input}"
            );
        }
    }

    #[test]
    fn local_join_resolves_dot_segments_in_the_joined_part() {
        let base = VfsPath::parse("/tmp/base").expect("base");
        assert_eq!(
            base.join("sub/../file.txt").expect("local join").as_str(),
            "/tmp/base/file.txt"
        );
        assert_eq!(
            base.join("./file.txt").expect("local dot join").as_str(),
            "/tmp/base/file.txt"
        );
    }
}
