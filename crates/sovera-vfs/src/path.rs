// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

use std::fmt;
use std::path::Path;

use crate::error::VfsError;

const URI_PREFIX: &str = "sovera://";
const LOCAL_SCHEME: &str = "local";

/// A normalised, backend-agnostic path.
///
/// The representation is opaque on purpose: backends and faces should not
/// inspect or construct the inner string directly. Use [`VfsPath::parse`] for
/// user input and [`VfsPath::local`] for trusted OS paths.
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
    /// - any absolute or relative OS path.
    ///
    /// Returns [`VfsError::Unsupported`] for non-local schemes and
    /// [`VfsError::InvalidPath`] for empty or malformed input.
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
                "'{input}' does not use the sovera://local scheme"
            )));
        }

        Ok(Self {
            inner: normalise(input),
        })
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
    use super::VfsPath;
    use crate::VfsError;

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
}
