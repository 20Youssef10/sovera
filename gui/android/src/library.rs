// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

//! The Android MediaStore library provider (04-android-saf-design §4,
//! 02-backend-architecture §4.2 "MediaStoreProvider", S5).
//!
//! [`MediaLibraryProvider`] implements
//! [`sovera_core::library::LibraryProvider`] over the Java
//! `MediaBridge.query` static: the query runs in the media provider on a
//! Rust worker thread (never the UI thread), and this module maps the
//! JSON page onto [`LibraryPage`] items. Documents deliberately come from
//! `MediaStore.Files` here (the task's S5 slice); under scoped storage
//! that collection is honest-but-limited (own media only without a
//! storage grant — see `MediaBridge.queryDocuments`), and the SAF-walk
//! provider for granted document folders is a separate slice.
//!
//! # Wire contract
//!
//! `MediaBridge.query(collection, limit, sinceSec)` returns either:
//!
//! - a JSON array of `{"uri":String,"path":String|null,"name":String,
//!   "size":number,"modified":number|null}` items — `modified` already in
//!   Unix seconds (the `MediaColumns` convention), `path` the verbatim
//!   `DATA` column (nullable);
//! - `"[]"` for no-host / unknown-collection / other failures; or
//! - `{"error":"security"}` when the provider refused access with a
//!   `SecurityException`, so "denied" is never confused with "empty".
//!
//! This crate has no `serde_json` dependency (check `Cargo.toml`: none,
//! and adding one is outside this slice's ownership), so the payload is
//! parsed by the small strict hand-rolled parser below, following the
//! `sovera-core` volumes-snapshot parser's discipline: every failure is
//! `None`, strings decode the standard escapes including `\uXXXX`
//! surrogate pairs, raw control characters inside strings are malformed,
//! and the envelope is all-or-nothing — a partially parsed page is never
//! guessed at. Malformed (non-empty, non-marker) payloads therefore map
//! to `Err(VfsError::Io)`, reserving `Err` for "no page could be produced"
//! per the core trait contract, while `"[]"`/empty is an honest empty page.
//!
//! # Mapping
//!
//! - `LibraryItem.path` is the `DATA` path when non-null and non-empty,
//!   else the item's content URI string. Unlike desktop items (which
//!   carry the `local` VFS scheme), media items deliberately keep the raw
//!   path/URI: opening them is the frontend's routing problem, and this
//!   slice's contract is exactly "path if we have it, URI otherwise".
//! - `name` falls back to the last `/` segment of the mapped path when
//!   the provider sent an empty name.
//! - `size` is `Some(max(size, 0))` (the Java side emits 0 for a null
//!   column); `modified` passes through (`null` → `None`).
//! - `collection` on every item is the queried collection.
//! - `truncated` is set when the page came back full (`items == limit`):
//!   the Java side caps at the limit, so a full page may be partial — the
//!   honest direction. `skipped_errors` stays 0 on success (per-item
//!   failures are all-or-nothing at the payload layer, above).
//! - `Recent` computes `since` from `recent_window_days` (default
//!   [`sovera_core::config::DEFAULT_LIBRARY_RECENT_WINDOW_DAYS`]) at call
//!   time; other collections pass `since` 0 and Java ignores it.
//! - Partial (selected-photos) access needs no filtering here: the
//!   MediaStore provider already returns only the selected subset under
//!   `READ_MEDIA_VISUAL_USER_SELECTED`.
//!
//! Cancellation is cooperative at the edges only: a pre-set flag returns
//! an empty truncated page without querying, and a flag set during the
//! (uninterruptible) JNI call discards the page the same way.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use sovera_core::config::DEFAULT_LIBRARY_RECENT_WINDOW_DAYS;
use sovera_core::library::{
    DEFAULT_LIBRARY_PAGE_LIMIT, LibraryCollection, LibraryItem, LibraryPage, LibraryProvider,
};
use sovera_vfs::VfsError;

use crate::seams::MobileTrashItem;

/// The Android MediaStore library provider.
///
/// `recent_window_days` mirrors `DesktopLibraryProvider`'s field so both
/// providers take the same `BehaviourConfig::library_recent_window_days`
/// value; a window of 0 passes `since = now` (empty in practice).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MediaLibraryProvider {
    /// Age window, in days, for the `Recent` collection.
    pub recent_window_days: u32,
}

impl MediaLibraryProvider {
    /// Builds a provider with the core default recent window
    /// ([`DEFAULT_LIBRARY_RECENT_WINDOW_DAYS`], seven days).
    pub fn new() -> Self {
        Self {
            recent_window_days: DEFAULT_LIBRARY_RECENT_WINDOW_DAYS,
        }
    }

    /// Returns the provider with its recent window replaced.
    pub fn with_recent_window(mut self, days: u32) -> Self {
        self.recent_window_days = days;
        self
    }
}

impl Default for MediaLibraryProvider {
    fn default() -> Self {
        Self::new()
    }
}

impl LibraryProvider for MediaLibraryProvider {
    fn query(
        &self,
        collection: LibraryCollection,
        limit: usize,
        cancel: &AtomicBool,
    ) -> Result<LibraryPage, VfsError> {
        if cancel.load(Ordering::SeqCst) {
            return Ok(LibraryPage {
                items: Vec::new(),
                truncated: true,
                skipped_errors: 0,
            });
        }
        let effective_limit = effective_limit(limit);
        let since_sec = match collection {
            LibraryCollection::Recent => {
                recent_since_secs(self.recent_window_days, now_unix_secs())
            }
            _ => 0,
        };
        let payload = fetch_media(
            collection_wire_name(collection),
            i32::try_from(effective_limit).unwrap_or(i32::MAX),
            since_sec,
        );
        if cancel.load(Ordering::SeqCst) {
            // The JNI call cannot be interrupted; discard its page exactly
            // as a generation-superseded result would be discarded.
            return Ok(LibraryPage {
                items: Vec::new(),
                truncated: true,
                skipped_errors: 0,
            });
        }
        page_from_payload(&payload, collection, effective_limit)
    }
}

/// The page size a `limit` argument means: 0 selects the core default.
/// Mirrors `sovera-core`'s desktop semantics (a private helper there).
fn effective_limit(limit: usize) -> usize {
    if limit == 0 {
        DEFAULT_LIBRARY_PAGE_LIMIT
    } else {
        limit
    }
}

/// The `since` bound (Unix seconds, floored at 0) for the recent window.
fn recent_since_secs(window_days: u32, now_secs: i64) -> i64 {
    let window_secs = i64::from(window_days).saturating_mul(86_400);
    now_secs.saturating_sub(window_secs).max(0)
}

/// The current time in Unix seconds (0 for a pre-epoch clock).
fn now_unix_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or(0)
}

/// The `MediaBridge.query` wire token for a collection. `Videos` maps to
/// the singular `video` (core enum plural, wire singular — see the Java
/// `query` contract).
fn collection_wire_name(collection: LibraryCollection) -> &'static str {
    match collection {
        LibraryCollection::Images => "images",
        LibraryCollection::Audio => "audio",
        LibraryCollection::Videos => "video",
        LibraryCollection::Documents => "documents",
        LibraryCollection::Recent => "recent",
    }
}

/// Runs the JNI query on Android; off-device there is no bridge, so the
/// honest host answer is the empty page `"[]"` (host tests pin the pure
/// payload mapping instead — see `page_from_payload`).
#[cfg(target_os = "android")]
fn fetch_media(collection: &str, limit: i32, since_sec: i64) -> String {
    sovera_gui_native::android::media_query(collection, limit, since_sec)
}

/// See the Android variant: no JNI exists on host targets.
#[cfg(not(target_os = "android"))]
fn fetch_media(_collection: &str, _limit: i32, _since_sec: i64) -> String {
    String::from("[]")
}

/// Runs the JNI trash query on Android; off-device there is no bridge, so
/// the honest host answer is the empty page `"[]"` (host tests pin the
/// pure payload mapping in `trashed_items_from_payload` instead).
#[cfg(target_os = "android")]
pub(crate) fn fetch_media_trashed(limit: i32) -> String {
    sovera_gui_native::android::media_query_trashed(limit)
}

/// See the Android variant: no JNI exists on host targets. Only the
/// Android bridge calls this, so the host stub is test scaffolding.
#[cfg(not(target_os = "android"))]
#[allow(dead_code)]
pub(crate) fn fetch_media_trashed(_limit: i32) -> String {
    String::from("[]")
}

/// Outcome of parsing one `MediaBridge.queryTrashed` payload.
///
/// The three states are kept distinct so the unified listing can mark
/// the media source unavailable honestly: a security refusal or a
/// malformed payload is never presented as an empty bin.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub(crate) enum TrashedPayload {
    /// A well-formed page (possibly empty): the trashed items only.
    Items(Vec<MobileTrashItem>),
    /// The provider refused access (`{"error":"security"}`).
    SecurityRefused,
    /// Anything else (malformed array, unexpected object): no page
    /// could be produced.
    Malformed,
}

/// Maps one `queryTrashed` payload onto media trash items (pure;
/// host-testable), reusing the library payload parser's discipline.
///
/// Only items the parser recorded as trashed (`"trashed":true` — the
/// Java trash page marks every row) are kept, so an ordinary library
/// page can never leak into the Recycle Bin. Field mapping mirrors
/// `page_from_payload`: `path` is the verbatim `DATA` column (empty
/// reads as `None`), `name` falls back to the last segment of the
/// mapped path (`path`, else the URI) when empty, `size` is
/// `max(size, 0)` (the Java side emits 0 for a null column) and
/// `modified` passes through (`null` → `None`).
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub(crate) fn trashed_items_from_payload(payload: &str) -> TrashedPayload {
    let trimmed = payload.trim();
    if trimmed.is_empty() || trimmed == "[]" {
        return TrashedPayload::Items(Vec::new());
    }
    if trimmed.starts_with('{') {
        return match parse_error_object(trimmed) {
            Some(Some(code)) if code == "security" => TrashedPayload::SecurityRefused,
            _ => TrashedPayload::Malformed,
        };
    }
    let Some(raw_items) = parse_media_array(trimmed) else {
        return TrashedPayload::Malformed;
    };
    let items = raw_items
        .into_iter()
        .filter(|raw| raw.trashed)
        .map(|raw| {
            let path = raw.path.filter(|path| !path.is_empty());
            let name = if raw.name.is_empty() {
                path.as_deref()
                    .unwrap_or(&raw.uri)
                    .rsplit('/')
                    .next()
                    .filter(|segment| !segment.is_empty())
                    .unwrap_or(raw.uri.as_str())
                    .to_owned()
            } else {
                raw.name
            };
            MobileTrashItem::Media {
                uri: raw.uri,
                path,
                name,
                size: u64::try_from(raw.size.max(0)).unwrap_or(0),
                modified: raw.modified,
            }
        })
        .collect();
    TrashedPayload::Items(items)
}

/// Maps one Java payload onto a library page (pure; host-testable).
///
/// - `"[]"` / empty / whitespace → empty page;
/// - `{"error":"security"}` → `Err(VfsError::PermissionDenied)`;
/// - any other object → `Err(VfsError::Io)` (unexpected shape);
/// - a malformed array → `Err(VfsError::Io)` (all-or-nothing);
/// - a well-formed array → items per the module mapping docs.
fn page_from_payload(
    payload: &str,
    collection: LibraryCollection,
    effective_limit: usize,
) -> Result<LibraryPage, VfsError> {
    let trimmed = payload.trim();
    if trimmed.is_empty() || trimmed == "[]" {
        return Ok(LibraryPage {
            items: Vec::new(),
            truncated: false,
            skipped_errors: 0,
        });
    }
    if trimmed.starts_with('{') {
        return match parse_error_object(trimmed) {
            Some(Some(code)) if code == "security" => Err(VfsError::PermissionDenied(
                "media permission denied".to_owned(),
            )),
            Some(Some(code)) => Err(VfsError::Io(format!("media provider error: {code}"))),
            // An object payload that is not the error marker (or is
            // malformed): no page can be produced from it.
            _ => Err(VfsError::Io("malformed media payload".to_owned())),
        };
    }
    let raw_items = parse_media_array(trimmed)
        .ok_or_else(|| VfsError::Io("malformed media payload".to_owned()))?;
    let truncated = raw_items.len() >= effective_limit && effective_limit > 0;
    let items = raw_items
        .into_iter()
        .map(|raw| {
            let path = raw
                .path
                .filter(|path| !path.is_empty())
                .unwrap_or_else(|| raw.uri.clone());
            let name = if raw.name.is_empty() {
                path.rsplit('/')
                    .next()
                    .filter(|segment| !segment.is_empty())
                    .unwrap_or(&path)
                    .to_owned()
            } else {
                raw.name
            };
            LibraryItem {
                path,
                name,
                size: Some(u64::try_from(raw.size.max(0)).unwrap_or(0)),
                modified: raw.modified,
                collection,
            }
        })
        .collect();
    Ok(LibraryPage {
        items,
        truncated,
        skipped_errors: 0,
    })
}

/// One raw item as parsed from the wire (pre-mapping).
struct RawItem {
    uri: String,
    path: Option<String>,
    name: String,
    size: i64,
    modified: Option<i64>,
    /// Set only on `MediaBridge.queryTrashed` pages (`"trashed":true`);
    /// ordinary library pages parse it as `false`. Consumed by
    /// `trashed_items_from_payload` (the Recycle Bin listing), which
    /// keeps only trashed rows instead of re-deriving the flag from the
    /// collection name.
    // Read by `trashed_items_from_payload` on Android builds; the host
    // build reaches it only from tests, hence the allow stays.
    #[allow(dead_code)]
    trashed: bool,
}

/// Depth cap for skipping unknown wire keys (payloads come from our own
/// Java emitter, but the parser still never panics or recurses freely).
const MAX_SKIP_DEPTH: usize = 16;

/// Parses the full item array, or `None` on any malformation.
fn parse_media_array(payload: &str) -> Option<Vec<RawItem>> {
    let mut parser = MediaParser::new(payload);
    parser.skip_whitespace();
    parser.expect(b'[')?;
    parser.skip_whitespace();
    let mut items = Vec::new();
    if parser.expect(b']').is_some() {
        parser.skip_whitespace();
        return parser.at_end().then_some(items);
    }
    loop {
        items.push(parser.parse_item()?);
        parser.skip_whitespace();
        if parser.expect(b',').is_some() {
            continue;
        }
        parser.expect(b']')?;
        break;
    }
    parser.skip_whitespace();
    parser.at_end().then_some(items)
}

/// Parses a single-object payload for its `"error"` string value.
/// Outer `None` = malformed; inner `None` = no error key present.
fn parse_error_object(payload: &str) -> Option<Option<String>> {
    let mut parser = MediaParser::new(payload);
    parser.skip_whitespace();
    parser.expect(b'{')?;
    let mut code: Option<String> = None;
    parser.skip_whitespace();
    if parser.expect(b'}').is_none() {
        loop {
            parser.skip_whitespace();
            let key = parser.parse_string()?;
            parser.skip_whitespace();
            parser.expect(b':')?;
            if key == "error" {
                code = parser.parse_string_or_null()?;
            } else {
                parser.skip_value(0)?;
            }
            parser.skip_whitespace();
            if parser.expect(b',').is_some() {
                continue;
            }
            parser.expect(b'}')?;
            break;
        }
    }
    parser.skip_whitespace();
    parser.at_end().then_some(code)
}

/// Minimal strict JSON cursor for the fixed media payload shape,
/// mirroring the volumes snapshot parser in `sovera-core::roots`.
struct MediaParser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> MediaParser<'a> {
    fn new(input: &'a str) -> Self {
        Self {
            bytes: input.as_bytes(),
            pos: 0,
        }
    }

    fn at_end(&self) -> bool {
        self.pos >= self.bytes.len()
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn skip_whitespace(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\n' | b'\r' | b'\t')) {
            self.pos += 1;
        }
    }

    fn expect(&mut self, byte: u8) -> Option<()> {
        if self.peek() == Some(byte) {
            self.pos += 1;
            Some(())
        } else {
            None
        }
    }

    fn consume_literal(&mut self, literal: &[u8]) -> Option<()> {
        let rest = self.bytes.get(self.pos..)?;
        if rest.starts_with(literal) {
            self.pos += literal.len();
            Some(())
        } else {
            None
        }
    }

    fn parse_item(&mut self) -> Option<RawItem> {
        self.skip_whitespace();
        self.expect(b'{')?;
        let mut uri: Option<String> = None;
        let mut path: Option<String> = None;
        let mut name = String::new();
        let mut size: i64 = 0;
        let mut modified: Option<i64> = None;
        let mut trashed = false;
        self.skip_whitespace();
        if self.expect(b'}').is_none() {
            loop {
                self.skip_whitespace();
                let key = self.parse_string()?;
                self.skip_whitespace();
                self.expect(b':')?;
                self.skip_whitespace();
                match key.as_str() {
                    // The item URI is required: without it the row cannot
                    // be opened, so the whole payload is malformed.
                    "uri" => uri = Some(self.parse_string()?),
                    "path" => path = self.parse_string_or_null()?,
                    "name" => name = self.parse_string_or_null()?.unwrap_or_default(),
                    "size" => size = self.parse_number_or_null()?.unwrap_or(0),
                    "modified" => modified = self.parse_number_or_null()?,
                    // The Recycle Bin page marker. Any non-`true` value
                    // (the key is ours and always emits a boolean) reads
                    // as not trashed after skipping the value.
                    "trashed" => {
                        trashed = self.consume_literal(b"true").is_some();
                        if !trashed {
                            // Rewind attempt failed above consumed nothing
                            // on mismatch, so skip whatever value follows.
                            self.skip_value(0)?;
                        }
                    }
                    _ => self.skip_value(0)?,
                }
                self.skip_whitespace();
                if self.expect(b',').is_some() {
                    continue;
                }
                self.expect(b'}')?;
                break;
            }
        }
        Some(RawItem {
            uri: uri?,
            path,
            name,
            size,
            modified,
            trashed,
        })
    }

    /// Parses a JSON string or `null`. Outer `None` = malformed; inner
    /// `None` = explicit JSON `null`.
    fn parse_string_or_null(&mut self) -> Option<Option<String>> {
        self.skip_whitespace();
        if self.peek() == Some(b'"') {
            self.parse_string().map(Some)
        } else {
            self.consume_literal(b"null")?;
            Some(None)
        }
    }

    /// Parses a JSON integer or `null`. The Java emitter writes integers
    /// (`size`, `modified`); fractions/exponents are malformed here.
    fn parse_number_or_null(&mut self) -> Option<Option<i64>> {
        self.skip_whitespace();
        if self.peek() == Some(b'n') {
            self.consume_literal(b"null")?;
            return Some(None);
        }
        let start = self.pos;
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        let digits_start = self.pos;
        while matches!(self.peek(), Some(b'0'..=b'9')) {
            self.pos += 1;
        }
        if self.pos == digits_start {
            return None;
        }
        std::str::from_utf8(self.bytes.get(start..self.pos)?)
            .ok()?
            .parse::<i64>()
            .ok()
            .map(Some)
    }

    fn parse_string(&mut self) -> Option<String> {
        self.expect(b'"')?;
        let mut decoded: Vec<u8> = Vec::new();
        loop {
            let byte = self.peek()?;
            self.pos += 1;
            match byte {
                b'"' => return String::from_utf8(decoded).ok(),
                b'\\' => {
                    let escape = self.peek()?;
                    self.pos += 1;
                    match escape {
                        b'"' => decoded.push(b'"'),
                        b'\\' => decoded.push(b'\\'),
                        b'/' => decoded.push(b'/'),
                        b'b' => decoded.push(0x08),
                        b'f' => decoded.push(0x0C),
                        b'n' => decoded.push(b'\n'),
                        b'r' => decoded.push(b'\r'),
                        b't' => decoded.push(b'\t'),
                        b'u' => {
                            let character = self.parse_unicode_escape()?;
                            let mut buffer = [0u8; 4];
                            decoded
                                .extend_from_slice(character.encode_utf8(&mut buffer).as_bytes());
                        }
                        _ => return None,
                    }
                }
                0x00..=0x1F => return None,
                _ => decoded.push(byte),
            }
        }
    }

    fn parse_unicode_escape(&mut self) -> Option<char> {
        let first = self.parse_hex4()?;
        if (0xD800..=0xDBFF).contains(&first) {
            // A high surrogate must be followed by a low escape.
            self.expect(b'\\')?;
            self.expect(b'u')?;
            let second = self.parse_hex4()?;
            if !(0xDC00..=0xDFFF).contains(&second) {
                return None;
            }
            let code_point = 0x1_0000 + ((first - 0xD800) << 10) + (second - 0xDC00);
            char::from_u32(code_point)
        } else if (0xDC00..=0xDFFF).contains(&first) {
            None
        } else {
            char::from_u32(first)
        }
    }

    fn parse_hex4(&mut self) -> Option<u32> {
        let mut value = 0u32;
        for _ in 0..4 {
            let byte = self.peek()?;
            self.pos += 1;
            value = value * 16 + (byte as char).to_digit(16)?;
        }
        Some(value)
    }

    /// Skips any JSON value (for unknown item keys).
    fn skip_value(&mut self, depth: usize) -> Option<()> {
        if depth > MAX_SKIP_DEPTH {
            return None;
        }
        self.skip_whitespace();
        match self.peek()? {
            b'"' => {
                self.parse_string()?;
                Some(())
            }
            b'{' => {
                self.pos += 1;
                self.skip_whitespace();
                if self.expect(b'}').is_some() {
                    return Some(());
                }
                loop {
                    self.skip_whitespace();
                    self.parse_string()?;
                    self.skip_whitespace();
                    self.expect(b':')?;
                    self.skip_value(depth + 1)?;
                    self.skip_whitespace();
                    if self.expect(b',').is_some() {
                        continue;
                    }
                    self.expect(b'}')?;
                    return Some(());
                }
            }
            b'[' => {
                self.pos += 1;
                self.skip_whitespace();
                if self.expect(b']').is_some() {
                    return Some(());
                }
                loop {
                    self.skip_value(depth + 1)?;
                    self.skip_whitespace();
                    if self.expect(b',').is_some() {
                        continue;
                    }
                    self.expect(b']')?;
                    return Some(());
                }
            }
            b't' => self.consume_literal(b"true"),
            b'f' => self.consume_literal(b"false"),
            b'n' => self.consume_literal(b"null"),
            _ => self.skip_number(),
        }
    }

    fn skip_number(&mut self) -> Option<()> {
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        let mut saw_digit = false;
        while matches!(self.peek(), Some(b'0'..=b'9')) {
            saw_digit = true;
            self.pos += 1;
        }
        if self.peek() == Some(b'.') {
            self.pos += 1;
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            self.pos += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
        }
        saw_digit.then_some(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    fn page(payload: &str, collection: LibraryCollection, limit: usize) -> LibraryPage {
        page_from_payload(payload, collection, limit).expect("well-formed payload")
    }

    #[test]
    fn array_items_map_with_path_and_name_fallbacks() {
        let payload = r#"[
            {"uri":"content://media/external/images/media/42","path":"/storage/emulated/0/DCIM/pic.jpg","name":"pic.jpg","size":1234,"modified":1700000000},
            {"uri":"content://media/external/audio/media/7","path":null,"name":"song.mp3","size":0,"modified":null},
            {"uri":"content://media/external/file/9","path":"/storage/emulated/0/Download/report.pdf","name":"","size":99,"modified":1700000100}
        ]"#;
        let page = page(payload, LibraryCollection::Recent, 512);
        assert_eq!(page.items.len(), 3);
        assert!(!page.truncated);
        assert_eq!(page.skipped_errors, 0);

        let first = &page.items[0];
        assert_eq!(first.path, "/storage/emulated/0/DCIM/pic.jpg");
        assert_eq!(first.name, "pic.jpg");
        assert_eq!(first.size, Some(1234));
        assert_eq!(first.modified, Some(1700000000));
        assert_eq!(first.collection, LibraryCollection::Recent);

        // Null DATA falls back to the content URI as the path.
        let second = &page.items[1];
        assert_eq!(second.path, "content://media/external/audio/media/7");
        assert_eq!(second.name, "song.mp3");
        assert_eq!(second.size, Some(0));
        assert_eq!(second.modified, None);

        // Empty name falls back to the path's last segment.
        let third = &page.items[2];
        assert_eq!(third.path, "/storage/emulated/0/Download/report.pdf");
        assert_eq!(third.name, "report.pdf");
        assert_eq!(third.modified, Some(1700000100));
    }

    #[test]
    fn security_marker_maps_to_permission_denied() {
        let error = page_from_payload("{\"error\":\"security\"}", LibraryCollection::Images, 512)
            .expect_err("the marker must not become an empty page");
        assert!(
            matches!(error, VfsError::PermissionDenied(_)),
            "expected PermissionDenied, got {error:?}"
        );
        // Whitespace around the marker object is tolerated.
        let error = page_from_payload(
            "  { \"error\" : \"security\" }  ",
            LibraryCollection::Audio,
            512,
        )
        .expect_err("marker with whitespace");
        assert!(matches!(error, VfsError::PermissionDenied(_)));
    }

    #[test]
    fn malformed_payloads_are_io_errors_not_guessed_pages() {
        for payload in [
            "not json",
            "[{\"uri\":]",
            "[{\"uri\":\"content://x/1\"}", // truncated array
            "{\"error\":}",                 // malformed object
            "{}",                           // object without the marker
            "[{\"path\":\"/x.jpg\"}]",      // item without its required uri
        ] {
            let error = page_from_payload(payload, LibraryCollection::Images, 512)
                .expect_err("malformed payload must error");
            assert!(
                matches!(error, VfsError::Io(_)),
                "payload {payload:?}: expected Io, got {error:?}"
            );
        }
    }

    #[test]
    fn empty_payloads_are_empty_pages() {
        for payload in ["", "[]", "  [ ]  ", " \n "] {
            let page = page(payload, LibraryCollection::Documents, 512);
            assert!(page.items.is_empty(), "payload {payload:?}");
            assert!(!page.truncated);
            assert_eq!(page.skipped_errors, 0);
        }
    }

    #[test]
    fn unknown_keys_and_escapes_are_tolerated() {
        let payload = r#"[{"uri":"content://m/1","path":"/a/b.jpg","name":"a\"b\nA.jpg","size":5,"modified":7,"mime":"image/jpeg","flags":[1,true,null]}]"#;
        let page = page(payload, LibraryCollection::Images, 512);
        assert_eq!(page.items.len(), 1);
        assert_eq!(page.items[0].name, "a\"b\nA.jpg");
        assert_eq!(page.items[0].size, Some(5));
        assert_eq!(page.items[0].modified, Some(7));
    }

    #[test]
    fn trashed_marker_is_recorded_and_unknown_keys_still_tolerated() {
        // The Recycle Bin page shape: the usual fields plus
        // `"trashed":true`. The pre-existing parser skipped unknown keys
        // via `skip_value`; the marker is now recorded on the raw item.
        let payload = r#"[{"uri":"content://m/1","path":"/a/b.jpg","name":"b.jpg","size":5,"modified":7,"trashed":true},{"uri":"content://m/2","path":null,"name":"c.jpg","size":1,"modified":2}]"#;
        let items = parse_media_array(payload).expect("trashed page parses");
        assert_eq!(items.len(), 2);
        assert!(items[0].trashed);
        assert!(!items[1].trashed, "ordinary rows default to not trashed");
        // And the mapped library page is unaffected by the extra field.
        let page = page(payload, LibraryCollection::Images, 512);
        assert_eq!(page.items.len(), 2);
    }

    #[test]
    fn trashed_payload_keeps_only_trashed_items_with_library_mapping() {
        // The queryTrashed page shape: every row carries
        // `"trashed":true`. A row without the marker (an ordinary
        // library page leaking in) must never reach the Recycle Bin.
        let payload = r#"[{"uri":"content://media/external/images/media/42","path":"/storage/emulated/0/DCIM/pic.jpg","name":"pic.jpg","size":1234,"modified":1700000000,"trashed":true},{"uri":"content://media/external/file/9","path":null,"name":"","size":0,"modified":null,"trashed":true},{"uri":"content://media/external/audio/media/7","path":null,"name":"song.mp3","size":5,"modified":7}]"#;
        let items = match trashed_items_from_payload(payload) {
            TrashedPayload::Items(items) => items,
            other => panic!("expected Items, got {other:?}"),
        };
        assert_eq!(items.len(), 2, "the untrashed row is filtered out");
        assert_eq!(
            items[0],
            MobileTrashItem::Media {
                uri: "content://media/external/images/media/42".to_owned(),
                path: Some("/storage/emulated/0/DCIM/pic.jpg".to_owned()),
                name: "pic.jpg".to_owned(),
                size: 1234,
                modified: Some(1_700_000_000),
            }
        );
        // Null DATA keeps path None; the empty name falls back to the
        // mapped path's last segment (here the URI's id segment).
        assert_eq!(
            items[1],
            MobileTrashItem::Media {
                uri: "content://media/external/file/9".to_owned(),
                path: None,
                name: "9".to_owned(),
                size: 0,
                modified: None,
            }
        );
    }

    #[test]
    fn trashed_payload_distinguishes_empty_security_and_malformed() {
        // Empty pages are an available, empty media bin.
        for payload in ["", "[]", "  [ ]  "] {
            assert_eq!(
                trashed_items_from_payload(payload),
                TrashedPayload::Items(Vec::new()),
                "payload {payload:?}"
            );
        }
        // The security marker is unavailable, never an empty bin (the
        // library provider's PermissionDenied discipline, reduced to
        // the listing's per-source availability flag).
        assert_eq!(
            trashed_items_from_payload("{\"error\":\"security\"}"),
            TrashedPayload::SecurityRefused
        );
        // Malformed payloads produce no page at all.
        for payload in [
            "not json",
            "[{\"uri\":]",
            "[{\"uri\":\"content://m/1\",\"trashed\":true}", // truncated array
            "{\"error\":}",                                  // malformed object
            "{}",                                            // object without the marker
            "[{\"path\":\"/x.jpg\",\"trashed\":true}]",      // item without its required uri
        ] {
            assert_eq!(
                trashed_items_from_payload(payload),
                TrashedPayload::Malformed,
                "payload {payload:?}"
            );
        }
    }

    #[test]
    fn a_full_page_is_marked_truncated() {
        let payload = r#"[{"uri":"content://m/1","path":null,"name":"a","size":1,"modified":1},{"uri":"content://m/2","path":null,"name":"b","size":2,"modified":2}]"#;
        let full = page(payload, LibraryCollection::Images, 2);
        assert!(full.truncated, "items == limit may be a partial page");
        let partial = page(payload, LibraryCollection::Images, 512);
        assert!(!partial.truncated);
    }

    #[test]
    fn recent_since_saturates_at_the_epoch() {
        assert_eq!(recent_since_secs(7, 1_700_000_000), 1_700_000_000 - 604_800);
        assert_eq!(recent_since_secs(0, 123), 123);
        assert_eq!(recent_since_secs(365_000, 1_000), 0);
    }

    #[test]
    fn wire_names_match_the_java_contract() {
        assert_eq!(collection_wire_name(LibraryCollection::Images), "images");
        assert_eq!(collection_wire_name(LibraryCollection::Audio), "audio");
        assert_eq!(collection_wire_name(LibraryCollection::Videos), "video");
        assert_eq!(
            collection_wire_name(LibraryCollection::Documents),
            "documents"
        );
        assert_eq!(collection_wire_name(LibraryCollection::Recent), "recent");
    }

    #[test]
    fn query_without_a_bridge_is_an_empty_page_and_cancel_short_circuits() {
        // Host targets have no JNI bridge (`fetch_media` stub); Android CI
        // reaches the same empty page through the unattached wrapper.
        let provider = MediaLibraryProvider::new();
        assert_eq!(
            provider.recent_window_days,
            DEFAULT_LIBRARY_RECENT_WINDOW_DAYS
        );
        let cancel = AtomicBool::new(false);
        let page = provider
            .query(LibraryCollection::Images, 0, &cancel)
            .expect("unattached query is an empty page, not an error");
        assert!(page.items.is_empty());
        assert!(!page.truncated);

        let cancel = AtomicBool::new(true);
        let page = provider
            .query(LibraryCollection::Recent, 10, &cancel)
            .expect("cancelled query still returns its (empty) page");
        assert!(page.items.is_empty());
        assert!(page.truncated);
    }

    #[test]
    fn provider_is_object_safe_and_the_window_is_configurable() {
        let provider: Arc<dyn LibraryProvider> =
            Arc::new(MediaLibraryProvider::new().with_recent_window(3));
        let cancel = AtomicBool::new(false);
        let page = provider
            .query(LibraryCollection::Documents, 0, &cancel)
            .expect("query through a trait object");
        assert!(page.items.is_empty());
        assert_eq!(MediaLibraryProvider::default().recent_window_days, 7);
        assert_eq!(
            MediaLibraryProvider::new()
                .with_recent_window(3)
                .recent_window_days,
            3
        );
    }
}
