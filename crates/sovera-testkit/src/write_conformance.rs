// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

//! Write-conformance suite for [`VfsBackend`].
//!
//! [`assert_write_contract`] exercises the mutating half of the VFS contract
//! once and returns human-readable failures instead of panicking, so the same
//! suite can run against the local backend and the in-memory fake. It covers
//! directory creation, metadata, content round-trips, renaming, all four
//! copy-conflict policies and permanent removal.
//!
//! Every check seeds its own files under the supplied root, which keeps the
//! checks independent of one another and of the read-conformance fixtures.

use sovera_vfs::{ConflictPolicy, EntryKind, RemoveMode, VfsBackend, VfsError, VfsPath};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// Sub-directory the suite creates under the caller's root.
const WORK_DIRECTORY: &str = "sovera-write-conformance";

/// Runs the write contract against `backend` at `root`.
///
/// The returned vector is empty when every check passes. `root` must name a
/// directory the backend can write to; the suite creates its own work
/// directory beneath it.
pub async fn assert_write_contract<B>(backend: &B, root: &VfsPath) -> Vec<String>
where
    B: VfsBackend + ?Sized,
{
    let mut failures = Vec::new();
    let work = match child(root, WORK_DIRECTORY) {
        Ok(path) => path,
        Err(message) => {
            failures.push(message);
            return failures;
        }
    };
    if let Err(error) = backend.create_dir(&work, true).await {
        failures.push(format!("create_dir({work}, recursive) failed: {error}"));
        return failures;
    }

    let results = [
        check_create_dir(backend, &work).await,
        check_metadata(backend, &work).await,
        check_round_trip(backend, &work).await,
        check_rename(backend, &work).await,
        check_copy_overwrite(backend, &work).await,
        check_copy_skip(backend, &work).await,
        check_copy_rename(backend, &work).await,
        check_copy_compare(backend, &work).await,
        check_copy_missing_destination(backend, &work).await,
        check_remove_permanent(backend, &work).await,
    ];
    for result in results {
        if let Err(message) = result {
            failures.push(message);
        }
    }
    failures
}

/// Directory creation must be observable through metadata and error on a
/// missing parent unless `recursive` is set.
async fn check_create_dir<B>(backend: &B, work: &VfsPath) -> Result<(), String>
where
    B: VfsBackend + ?Sized,
{
    let simple = child(work, "wc-dir")?;
    backend
        .create_dir(&simple, false)
        .await
        .map_err(|error| format!("create_dir({simple}, false): {error}"))?;
    expect_kind(backend, &simple, EntryKind::Dir).await?;

    let nested = child(work, "wc-deep/inner")?;
    backend
        .create_dir(&nested, true)
        .await
        .map_err(|error| format!("create_dir({nested}, true): {error}"))?;
    expect_kind(backend, &nested, EntryKind::Dir).await?;
    backend
        .create_dir(&nested, true)
        .await
        .map_err(|error| format!("create_dir({nested}, true) was not idempotent: {error}"))?;

    let orphan = child(work, "wc-orphan/child")?;
    match backend.create_dir(&orphan, false).await {
        Err(VfsError::NotFound(_)) => Ok(()),
        Err(error) => Err(format!(
            "create_dir({orphan}, false) returned '{error}', expected NotFound"
        )),
        Ok(()) => Err(format!(
            "create_dir({orphan}, false) succeeded with a missing parent"
        )),
    }
}

/// Metadata must mirror a seeded file and report missing paths as not found.
async fn check_metadata<B>(backend: &B, work: &VfsPath) -> Result<(), String>
where
    B: VfsBackend + ?Sized,
{
    let file = child(work, "wc-meta.dat")?;
    seed(backend, &file, b"12345").await?;
    let entry = backend
        .metadata(&file)
        .await
        .map_err(|error| format!("metadata({file}): {error}"))?;
    if entry.kind != EntryKind::File {
        return Err(format!("metadata({file}) is not a file"));
    }
    if entry.size != 5 {
        return Err(format!(
            "metadata({file}) has size {}, expected 5",
            entry.size
        ));
    }
    if entry.name != "wc-meta.dat" {
        return Err(format!("metadata({file}) has name '{}'", entry.name));
    }
    if entry.extension.as_deref() != Some("dat") {
        return Err(format!(
            "metadata({file}) has extension {:?}, expected 'dat'",
            entry.extension
        ));
    }
    if entry.hidden {
        return Err(format!("metadata({file}) is hidden"));
    }

    let missing = child(work, "wc-meta-missing.dat")?;
    match backend.metadata(&missing).await {
        Err(VfsError::NotFound(_)) => Ok(()),
        Err(error) => Err(format!(
            "metadata({missing}) returned '{error}', expected NotFound"
        )),
        Ok(_) => Err(format!("metadata({missing}) unexpectedly succeeded")),
    }
}

/// Bytes written through `open_write` must be readable through `open_read`.
async fn check_round_trip<B>(backend: &B, work: &VfsPath) -> Result<(), String>
where
    B: VfsBackend + ?Sized,
{
    let file = child(work, "wc-round-trip.bin")?;
    let content: &[u8] = b"\0binary\xffpayload";
    seed(backend, &file, content).await?;

    let observed = read_all(backend, &file).await?;
    if observed != content {
        return Err(format!(
            "round-trip through {file} returned {observed:?}, expected {content:?}"
        ));
    }
    let entry = backend
        .metadata(&file)
        .await
        .map_err(|error| format!("metadata({file}) after round-trip: {error}"))?;
    if entry.size != content.len() as u64 {
        return Err(format!(
            "metadata({file}) has size {}, expected {}",
            entry.size,
            content.len()
        ));
    }
    Ok(())
}

/// A rename moves the content and leaves no entry at the source path.
async fn check_rename<B>(backend: &B, work: &VfsPath) -> Result<(), String>
where
    B: VfsBackend + ?Sized,
{
    let source = child(work, "wc-rename-source.txt")?;
    let target = child(work, "wc-rename-target.txt")?;
    seed(backend, &source, b"moved").await?;
    backend
        .rename(&source, &target)
        .await
        .map_err(|error| format!("rename({source}, {target}): {error}"))?;
    match backend.metadata(&source).await {
        Err(VfsError::NotFound(_)) => {}
        Err(error) => {
            return Err(format!(
                "metadata({source}) after rename returned '{error}', expected NotFound"
            ));
        }
        Ok(_) => return Err(format!("metadata({source}) succeeded after rename")),
    }
    if read_all(backend, &target).await? != b"moved"[..] {
        return Err(format!("rename({source}, {target}) lost the file content"));
    }

    let second_source = child(work, "wc-rename-again.txt")?;
    let occupied = child(work, "wc-rename-occupied.txt")?;
    seed(backend, &second_source, b"replacement").await?;
    seed(backend, &occupied, b"old").await?;
    backend
        .rename(&second_source, &occupied)
        .await
        .map_err(|error| format!("rename({second_source}, {occupied}): {error}"))?;
    if read_all(backend, &occupied).await? != b"replacement"[..] {
        return Err("rename did not replace the occupied destination".to_string());
    }
    Ok(())
}

/// Overwrite replaces the destination and reports the bytes copied.
async fn check_copy_overwrite<B>(backend: &B, work: &VfsPath) -> Result<(), String>
where
    B: VfsBackend + ?Sized,
{
    let source = child(work, "wc-overwrite-source.txt")?;
    let target = child(work, "wc-overwrite-target.txt")?;
    let content: &[u8] = b"overwritten";
    seed(backend, &source, content).await?;
    seed(backend, &target, b"old").await?;

    let copied = backend
        .copy_file(&source, &target, ConflictPolicy::Overwrite)
        .await
        .map_err(|error| format!("copy_file(Overwrite): {error}"))?;
    if copied != content.len() as u64 {
        return Err(format!(
            "copy_file(Overwrite) returned {copied}, expected {}",
            content.len()
        ));
    }
    if read_all(backend, &target).await? != content {
        return Err(format!(
            "copy_file(Overwrite) left stale content in {target}"
        ));
    }
    Ok(())
}

/// Skip leaves an existing destination untouched and copies zero bytes.
async fn check_copy_skip<B>(backend: &B, work: &VfsPath) -> Result<(), String>
where
    B: VfsBackend + ?Sized,
{
    let source = child(work, "wc-skip-source.txt")?;
    let target = child(work, "wc-skip-target.txt")?;
    seed(backend, &source, b"new").await?;
    seed(backend, &target, b"keep").await?;

    let copied = backend
        .copy_file(&source, &target, ConflictPolicy::Skip)
        .await
        .map_err(|error| format!("copy_file(Skip): {error}"))?;
    if copied != 0 {
        return Err(format!("copy_file(Skip) returned {copied}, expected 0"));
    }
    if read_all(backend, &target).await? != b"keep"[..] {
        return Err(format!("copy_file(Skip) modified {target}"));
    }
    Ok(())
}

/// Rename keeps the destination and writes to a numbered sibling.
async fn check_copy_rename<B>(backend: &B, work: &VfsPath) -> Result<(), String>
where
    B: VfsBackend + ?Sized,
{
    let source = child(work, "wc-numbered-source.txt")?;
    let target = child(work, "wc-numbered.txt")?;
    let content: &[u8] = b"numbered";
    seed(backend, &source, content).await?;
    seed(backend, &target, b"original").await?;

    for number in [2u32, 3u32] {
        let copied = backend
            .copy_file(&source, &target, ConflictPolicy::Rename)
            .await
            .map_err(|error| format!("copy_file(Rename) for ({number}): {error}"))?;
        if copied != content.len() as u64 {
            return Err(format!(
                "copy_file(Rename) for ({number}) returned {copied}, expected {}",
                content.len()
            ));
        }
        if read_all(backend, &target).await? != b"original"[..] {
            return Err(format!("copy_file(Rename) modified {target}"));
        }
        let numbered = child(work, &format!("wc-numbered ({number}).txt"))?;
        if read_all(backend, &numbered).await? != content {
            return Err(format!("copy_file(Rename) did not write {numbered}"));
        }
    }
    Ok(())
}

/// Compare copies only when size or modification time differs.
async fn check_copy_compare<B>(backend: &B, work: &VfsPath) -> Result<(), String>
where
    B: VfsBackend + ?Sized,
{
    let source = child(work, "wc-compare-source.txt")?;
    let content: &[u8] = b"compare-me";
    seed(backend, &source, content).await?;
    let source_meta = backend
        .metadata(&source)
        .await
        .map_err(|error| format!("metadata({source}): {error}"))?;

    let different = child(work, "wc-compare-different.txt")?;
    seed(backend, &different, b"a-much-longer-payload").await?;
    let copied = backend
        .copy_file(&source, &different, ConflictPolicy::Compare)
        .await
        .map_err(|error| format!("copy_file(Compare, differing size): {error}"))?;
    if copied != content.len() as u64 {
        return Err(format!(
            "copy_file(Compare, differing size) returned {copied}, expected {}",
            content.len()
        ));
    }
    if read_all(backend, &different).await? != content {
        return Err(format!(
            "copy_file(Compare, differing size) left stale content in {different}"
        ));
    }

    let same_size = child(work, "wc-compare-same-size.bin")?;
    let lookalike = vec![b'X'; content.len()];
    seed(backend, &same_size, &lookalike).await?;
    let existing = backend
        .metadata(&same_size)
        .await
        .map_err(|error| format!("metadata({same_size}): {error}"))?;
    let should_copy =
        existing.size != source_meta.size || existing.modified != source_meta.modified;
    let expected = if should_copy { content.len() as u64 } else { 0 };

    let copied = backend
        .copy_file(&source, &same_size, ConflictPolicy::Compare)
        .await
        .map_err(|error| format!("copy_file(Compare, same size): {error}"))?;
    if copied != expected {
        return Err(format!(
            "copy_file(Compare, same size) returned {copied}, expected {expected} \
             (source modified {:?}, destination modified {:?})",
            source_meta.modified, existing.modified
        ));
    }
    let observed = read_all(backend, &same_size).await?;
    if should_copy && observed != content {
        return Err(format!(
            "copy_file(Compare, same size) should have replaced {same_size}"
        ));
    }
    if !should_copy && observed != lookalike {
        return Err(format!(
            "copy_file(Compare, same size) modified {same_size} but should have skipped"
        ));
    }
    Ok(())
}

/// A missing destination is copied to under every policy, including Skip.
async fn check_copy_missing_destination<B>(backend: &B, work: &VfsPath) -> Result<(), String>
where
    B: VfsBackend + ?Sized,
{
    let source = child(work, "wc-fresh-source.txt")?;
    let target = child(work, "wc-fresh-target.txt")?;
    let content: &[u8] = b"first copy";
    seed(backend, &source, content).await?;

    let copied = backend
        .copy_file(&source, &target, ConflictPolicy::Skip)
        .await
        .map_err(|error| format!("copy_file(Skip, missing destination): {error}"))?;
    if copied != content.len() as u64 {
        return Err(format!(
            "copy_file(Skip, missing destination) returned {copied}, expected {}",
            content.len()
        ));
    }
    if read_all(backend, &target).await? != content {
        return Err(format!(
            "copy_file(Skip, missing destination) did not write {target}"
        ));
    }
    Ok(())
}

/// Permanent removal deletes the entry and hides it from the parent listing.
async fn check_remove_permanent<B>(backend: &B, work: &VfsPath) -> Result<(), String>
where
    B: VfsBackend + ?Sized,
{
    let target = child(work, "wc-remove.txt")?;
    seed(backend, &target, b"bye").await?;
    backend
        .remove(&target, RemoveMode::Permanent)
        .await
        .map_err(|error| format!("remove({target}, Permanent): {error}"))?;
    match backend.metadata(&target).await {
        Err(VfsError::NotFound(_)) => {}
        Err(error) => {
            return Err(format!(
                "metadata({target}) after remove returned '{error}', expected NotFound"
            ));
        }
        Ok(_) => return Err(format!("metadata({target}) succeeded after remove")),
    }

    let entries = backend
        .read_dir(work)
        .await
        .map_err(|error| format!("read_dir({work}) after remove: {error}"))?;
    if entries.iter().any(|entry| entry.name == "wc-remove.txt") {
        return Err(format!("read_dir({work}) still lists the removed entry"));
    }
    Ok(())
}

/// Writes `content` to `path` through the backend's write handle.
async fn seed<B>(backend: &B, path: &VfsPath, content: &[u8]) -> Result<(), String>
where
    B: VfsBackend + ?Sized,
{
    let mut writer = backend
        .open_write(path)
        .await
        .map_err(|error| format!("open_write({path}): {error}"))?;
    writer
        .write_all(content)
        .await
        .map_err(|error| format!("writing {path}: {error}"))?;
    writer
        .flush()
        .await
        .map_err(|error| format!("flushing {path}: {error}"))?;
    Ok(())
}

/// Reads the whole content of `path` through the backend's read handle.
async fn read_all<B>(backend: &B, path: &VfsPath) -> Result<Vec<u8>, String>
where
    B: VfsBackend + ?Sized,
{
    let mut reader = backend
        .open_read(path)
        .await
        .map_err(|error| format!("open_read({path}): {error}"))?;
    let mut bytes = Vec::new();
    reader
        .read_to_end(&mut bytes)
        .await
        .map_err(|error| format!("reading {path}: {error}"))?;
    Ok(bytes)
}

/// Reads metadata and asserts the entry kind.
async fn expect_kind<B>(backend: &B, path: &VfsPath, expected: EntryKind) -> Result<(), String>
where
    B: VfsBackend + ?Sized,
{
    let entry = backend
        .metadata(path)
        .await
        .map_err(|error| format!("metadata({path}): {error}"))?;
    if entry.kind != expected {
        return Err(format!(
            "metadata({path}) is {:?}, expected {expected:?}",
            entry.kind
        ));
    }
    Ok(())
}

/// Builds a child path without assuming anything about the backend's scheme.
///
/// `VfsPath::join` uses `/` for local paths and `!` for SAF paths, whose
/// opaque `content://` URIs already contain slashes.
fn child(parent: &VfsPath, name: &str) -> Result<VfsPath, String> {
    parent
        .join(name)
        .map_err(|error| format!("could not build {parent}/{name}: {error}"))
}
