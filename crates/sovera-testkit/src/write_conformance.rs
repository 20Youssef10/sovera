// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

//! Write-conformance suite for [`VfsBackend`].
//!
//! [`assert_write_contract`] exercises the mutating half of the VFS contract
//! once and returns human-readable failures instead of panicking, so the same
//! suite can run against the local backend, the in-memory fake and (through
//! the SAF fixtures) the SAF backend. It covers
//! directory creation, metadata, content round-trips, renaming (including
//! directory subtrees), all four copy-conflict policies, missing-source
//! copy errors, `open_write` on a directory or under a missing parent, and
//! removal in both modes. It closes with the recycle-bin degradation
//! probes ([`assert_trash_degradation_contract`]); bin-capable backends
//! run the seeded [`assert_trash_contract`] alongside.
//!
//! Every check seeds its own files under the supplied root, which keeps the
//! checks independent of one another and of the read-conformance fixtures.
//!
//! Backends with a documented contract divergence pass
//! [`WriteContractOptions`] to [`assert_write_contract_with_options`]
//! instead of weakening the default suite silently.

use std::time::Duration;

use sovera_vfs::{ConflictPolicy, EntryKind, RemoveMode, TrashId, VfsBackend, VfsError, VfsPath};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// Sub-directory the suite creates under the caller's root.
const WORK_DIRECTORY: &str = "sovera-write-conformance";

/// Documented divergences a backend may declare instead of meeting a check.
///
/// The default suite encodes the trait contract as written. A backend whose
/// platform cannot honour one clause (SAF's `renameDocument` cannot replace
/// an occupied name atomically) declares it here, so the divergence is a
/// visible, reviewed option rather than a silently weakened check.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WriteContractOptions {
    /// Whether `rename` replaces an occupied destination.
    ///
    /// The trait contract says an existing destination is replaced. SAF
    /// refuses the collision instead (see `SafBackend::rename` in
    /// `sovera-vfs`), so the SAF run sets this to `false` and the occupied
    /// half of the rename check is skipped for that backend only.
    pub rename_replaces_occupied: bool,
}

impl Default for WriteContractOptions {
    fn default() -> Self {
        Self {
            rename_replaces_occupied: true,
        }
    }
}

/// Runs the write contract against `backend` at `root`.
///
/// The returned vector is empty when every check passes. `root` must name a
/// directory the backend can write to; the suite creates its own work
/// directory beneath it.
pub async fn assert_write_contract<B>(backend: &B, root: &VfsPath) -> Vec<String>
where
    B: VfsBackend + ?Sized,
{
    assert_write_contract_with_options(backend, root, WriteContractOptions::default()).await
}

/// Runs the write contract with explicit [`WriteContractOptions`].
pub async fn assert_write_contract_with_options<B>(
    backend: &B,
    root: &VfsPath,
    options: WriteContractOptions,
) -> Vec<String>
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
        check_rename(backend, &work, options.rename_replaces_occupied).await,
        check_rename_directory_subtree(backend, &work).await,
        check_copy_overwrite(backend, &work).await,
        check_copy_skip(backend, &work).await,
        check_copy_rename(backend, &work).await,
        check_copy_compare(backend, &work).await,
        check_copy_missing_destination(backend, &work).await,
        check_copy_missing_source(backend, &work).await,
        check_open_write_errors(backend, &work).await,
        check_remove_permanent(backend, &work).await,
        check_remove_trash(backend, &work).await,
    ];
    for result in results {
        if let Err(message) = result {
            failures.push(message);
        }
    }
    failures.extend(assert_trash_degradation_contract(backend).await);
    failures
}

/// Pins the documented recycle-bin degradation of a backend: every trash
/// operation its [`TrashCaps`](sovera_vfs::TrashCaps) do not claim must
/// report [`VfsError::Unsupported`] rather than silently succeeding or
/// inventing a result — a backend with no bin must never make a trashed
/// item look recoverable when no listing can find it. Operations the caps
/// do claim are not probed here; that half is [`assert_trash_contract`].
///
/// The write suite already runs these probes at its end, and the
/// read-only suite runs them for fixed-content backends (archives).
pub async fn assert_trash_degradation_contract<B>(backend: &B) -> Vec<String>
where
    B: VfsBackend + ?Sized,
{
    let mut failures = Vec::new();
    let caps = backend.trash_caps();
    let probe = TrashId::new("sovera-trash-conformance-probe");

    if !caps.list {
        match backend.list_trash().await {
            Err(VfsError::Unsupported(_)) => {}
            Err(error) => failures.push(format!(
                "list_trash with caps.list=false returned '{error}', expected Unsupported"
            )),
            Ok(entries) => failures.push(format!(
                "list_trash returned {} entries while caps.list is false",
                entries.len()
            )),
        }
    }
    if !caps.restore {
        match backend.restore_trash(&probe).await {
            Err(VfsError::Unsupported(_)) => {}
            Err(error) => failures.push(format!(
                "restore_trash with caps.restore=false returned '{error}', expected Unsupported"
            )),
            Ok(()) => {
                failures.push("restore_trash succeeded while caps.restore is false".to_owned())
            }
        }
    }
    if !caps.discard {
        match backend.discard_trash(std::slice::from_ref(&probe)).await {
            Err(VfsError::Unsupported(_)) => {}
            Err(error) => failures.push(format!(
                "discard_trash with caps.discard=false returned '{error}', expected Unsupported"
            )),
            Ok(()) => {
                failures.push("discard_trash succeeded while caps.discard is false".to_owned())
            }
        }
    }
    if !caps.empty {
        match backend.empty_trash().await {
            Err(VfsError::Unsupported(_)) => {}
            Err(error) => failures.push(format!(
                "empty_trash with caps.empty=false returned '{error}', expected Unsupported"
            )),
            Ok(()) => failures.push("empty_trash succeeded while caps.empty is false".to_owned()),
        }
    }

    failures
}

/// Runs the supported half of the trash contract against `backend` at
/// `root`: seed a file, trash it, find it in the listing, then restore it
/// (or discard it when restore is the unsupported half) and verify the
/// outcome. A backend whose caps report no listable bin degrades to
/// [`assert_trash_degradation_contract`] and seeds nothing, so this is
/// safe to call against any backend — SAF and archive runs exercise the
/// degradation half, desktop and in-memory backends the seeded half.
pub async fn assert_trash_contract<B>(backend: &B, root: &VfsPath) -> Vec<String>
where
    B: VfsBackend + ?Sized,
{
    if !backend.trash_caps().list {
        return assert_trash_degradation_contract(backend).await;
    }

    let mut failures = Vec::new();
    let work = match child(root, "sovera-trash-conformance") {
        Ok(path) => path,
        Err(message) => {
            failures.push(message);
            return failures;
        }
    };
    if let Err(error) = backend.create_dir(&work, true).await {
        failures.push(format!(
            "create_dir({work}, recursive) for the trash contract: {error}"
        ));
        return failures;
    }

    let target = match child(&work, "wc-trash-contract.txt") {
        Ok(path) => path,
        Err(message) => {
            failures.push(message);
            return failures;
        }
    };
    let content: &[u8] = b"recoverable";
    if let Err(message) = seed(backend, &target, content).await {
        failures.push(message);
        return failures;
    }
    if let Err(error) = backend.remove(&target, RemoveMode::Trash).await {
        failures.push(format!("remove({target}, Trash): {error}"));
        return failures;
    }
    match backend.metadata(&target).await {
        Err(VfsError::NotFound(_)) => {}
        Err(error) => {
            failures.push(format!(
                "metadata({target}) after trash returned '{error}', expected NotFound"
            ));
            return failures;
        }
        Ok(_) => {
            failures.push(format!("metadata({target}) succeeded after trash"));
            return failures;
        }
    }

    let entries = match backend.list_trash().await {
        Ok(entries) => entries,
        Err(error) => {
            failures.push(format!("list_trash: {error}"));
            return failures;
        }
    };
    let entry = match entries
        .iter()
        .find(|entry| entry.name == "wc-trash-contract.txt")
        .cloned()
    {
        Some(entry) => entry,
        None => {
            failures.push("list_trash is missing the trashed 'wc-trash-contract.txt'".to_owned());
            return failures;
        }
    };
    if let Some(deleted_at) = entry.deleted_at
        && deleted_at < 0
    {
        failures.push(format!(
            "trash entry has a negative deleted_at ({deleted_at}); unnormalisable \
             times must be reported as None"
        ));
    }
    if let Some(original) = &entry.original_path {
        let leaf = original
            .as_str()
            .rsplit('/')
            .next()
            .unwrap_or(original.as_str());
        if leaf != entry.name {
            failures.push(format!(
                "trash entry original_path '{original}' does not end with its name '{}'",
                entry.name
            ));
        }
    }

    let caps = backend.trash_caps();
    if caps.restore {
        match backend.restore_trash(&entry.id).await {
            Ok(()) => {
                match read_all(backend, &target).await {
                    Ok(bytes) if bytes.as_slice() == content => {}
                    Ok(bytes) => failures.push(format!(
                        "restore_trash brought back {bytes:?} at {target}, expected {content:?}"
                    )),
                    Err(message) => failures.push(message),
                }
                // Best-effort cleanup so seeded runs leave no residue
                // beyond the work directory itself.
                let _ = backend.remove(&target, RemoveMode::Permanent).await;
            }
            Err(error) => failures.push(format!("restore_trash({}): {error}", entry.id)),
        }
    } else if caps.discard {
        match backend.discard_trash(std::slice::from_ref(&entry.id)).await {
            Ok(()) => match backend.list_trash().await {
                Ok(after) if after.iter().any(|candidate| candidate.id == entry.id) => {
                    failures.push(format!(
                        "discarded trash entry {} is still listed",
                        entry.id
                    ));
                }
                Ok(_) => {}
                Err(error) => failures.push(format!("list_trash after discard: {error}")),
            },
            Err(error) => failures.push(format!("discard_trash({}): {error}", entry.id)),
        }
    } else {
        failures.push("backend lists trash but supports neither restore nor discard".to_owned());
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
///
/// The occupied-destination half runs only when the backend declares
/// replacement semantics in [`WriteContractOptions`].
async fn check_rename<B>(
    backend: &B,
    work: &VfsPath,
    rename_replaces_occupied: bool,
) -> Result<(), String>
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

    if !rename_replaces_occupied {
        return Ok(());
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

/// Renaming a directory moves the whole subtree, not just the entry.
async fn check_rename_directory_subtree<B>(backend: &B, work: &VfsPath) -> Result<(), String>
where
    B: VfsBackend + ?Sized,
{
    let source_dir = child(work, "wc-rename-tree")?;
    let nested_dir = child(work, "wc-rename-tree/inner")?;
    backend
        .create_dir(&nested_dir, true)
        .await
        .map_err(|error| format!("create_dir({nested_dir}, true): {error}"))?;
    let leaf = child(work, "wc-rename-tree/inner/leaf.txt")?;
    seed(backend, &leaf, b"leaf content").await?;

    let target_dir = child(work, "wc-rename-tree-moved")?;
    backend
        .rename(&source_dir, &target_dir)
        .await
        .map_err(|error| format!("rename({source_dir}, {target_dir}): {error}"))?;

    match backend.metadata(&source_dir).await {
        Err(VfsError::NotFound(_)) => {}
        Err(error) => {
            return Err(format!(
                "metadata({source_dir}) after subtree rename returned '{error}', expected NotFound"
            ));
        }
        Ok(_) => {
            return Err(format!(
                "metadata({source_dir}) succeeded after subtree rename"
            ));
        }
    }
    expect_kind(backend, &target_dir, EntryKind::Dir).await?;
    let moved_leaf = child(work, "wc-rename-tree-moved/inner/leaf.txt")?;
    if read_all(backend, &moved_leaf).await? != b"leaf content"[..] {
        return Err(format!(
            "subtree rename did not move the nested file to {moved_leaf}"
        ));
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
///
/// Every expectation below is derived from what this check seeded — content
/// lengths, seeding order and content bytes — never from metadata the
/// backend reports about its own files. Deriving the expectation from the
/// backend's `metadata` (as an earlier version did) is tautological: a
/// backend that always reported equal size and mtime would pass while
/// never copying, and a fake with no timestamps at all would encode
/// "always skip" as the contract.
async fn check_copy_compare<B>(backend: &B, work: &VfsPath) -> Result<(), String>
where
    B: VfsBackend + ?Sized,
{
    let source = child(work, "wc-compare-source.txt")?;
    let content: &[u8] = b"compare-me";
    seed(backend, &source, content).await?;

    // Leg 1 — differing size must copy, whatever the timestamps say.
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

    // Leg 2 — same size, different content, source seeded strictly after
    // the destination. The destination's mtime is therefore older on any
    // backend whose clock advances (the wait spans a whole second so even
    // second-resolution timestamps differ), so Compare must copy. A
    // backend that always compared equal would fail here.
    let same_size = child(work, "wc-compare-same-size.bin")?;
    let lookalike = vec![b'X'; content.len()];
    seed(backend, &same_size, &lookalike).await?;
    tokio::time::sleep(Duration::from_millis(1_100)).await;
    seed(backend, &source, content).await?;

    let copied = backend
        .copy_file(&source, &same_size, ConflictPolicy::Compare)
        .await
        .map_err(|error| format!("copy_file(Compare, same size, newer source): {error}"))?;
    if copied != content.len() as u64 {
        return Err(format!(
            "copy_file(Compare, same size, newer source) returned {copied}, expected {}",
            content.len()
        ));
    }
    if read_all(backend, &same_size).await? != content {
        return Err(format!(
            "copy_file(Compare, same size, newer source) should have replaced {same_size}"
        ));
    }

    // Leg 3 — destination holding byte-identical content. Whether Compare
    // skips or copies hinges on exact mtime equality, which the trait
    // gives no way to force from outside (there is no set-modified
    // operation), so the decidable expectation is content-based: either
    // outcome leaves the seeded bytes intact, and the count is one of the
    // two legal results. Legs 1–2 prove the copy dispatch; the
    // equal-metadata skip itself is pinned per backend (MemoryVfs with
    // settable mtimes, SAF against its fake), where it is decidable.
    let identical = child(work, "wc-compare-identical.txt")?;
    backend
        .copy_file(&source, &identical, ConflictPolicy::Overwrite)
        .await
        .map_err(|error| format!("seeding identical destination: {error}"))?;
    let copied = backend
        .copy_file(&source, &identical, ConflictPolicy::Compare)
        .await
        .map_err(|error| format!("copy_file(Compare, identical content): {error}"))?;
    if copied != 0 && copied != content.len() as u64 {
        return Err(format!(
            "copy_file(Compare, identical content) returned {copied}, expected 0 or {}",
            content.len()
        ));
    }
    if read_all(backend, &identical).await? != content {
        return Err(format!(
            "copy_file(Compare, identical content) corrupted {identical}"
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

/// Copying from a source that does not exist reports `NotFound` and
/// creates nothing at the destination.
async fn check_copy_missing_source<B>(backend: &B, work: &VfsPath) -> Result<(), String>
where
    B: VfsBackend + ?Sized,
{
    let missing = child(work, "wc-copy-missing-source.txt")?;
    let target = child(work, "wc-copy-missing-target.txt")?;
    match backend
        .copy_file(&missing, &target, ConflictPolicy::Overwrite)
        .await
    {
        Err(VfsError::NotFound(_)) => {}
        Err(error) => {
            return Err(format!(
                "copy_file({missing}, Overwrite) returned '{error}', expected NotFound"
            ));
        }
        Ok(copied) => {
            return Err(format!(
                "copy_file({missing}, Overwrite) unexpectedly copied {copied} bytes"
            ));
        }
    }
    match backend.metadata(&target).await {
        Err(VfsError::NotFound(_)) => Ok(()),
        Err(error) => Err(format!(
            "metadata({target}) after failed copy returned '{error}', expected NotFound"
        )),
        Ok(_) => Err(format!(
            "metadata({target}) succeeded after a copy from a missing source"
        )),
    }
}

/// `open_write` refuses a directory and a path under a missing parent.
async fn check_open_write_errors<B>(backend: &B, work: &VfsPath) -> Result<(), String>
where
    B: VfsBackend + ?Sized,
{
    let directory = child(work, "wc-open-write-dir")?;
    backend
        .create_dir(&directory, false)
        .await
        .map_err(|error| format!("create_dir({directory}, false): {error}"))?;
    match backend.open_write(&directory).await {
        Ok(_) => Err(format!("open_write({directory}) succeeded on a directory")),
        Err(_) => Ok(()),
    }?;

    let orphan = child(work, "wc-open-write-missing/file.txt")?;
    match backend.open_write(&orphan).await {
        Err(VfsError::NotFound(_)) => Ok(()),
        Err(error) => Err(format!(
            "open_write({orphan}) returned '{error}', expected NotFound"
        )),
        Ok(_) => Err(format!(
            "open_write({orphan}) succeeded under a missing parent"
        )),
    }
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

/// Trash removal hides the entry from the live tree, like permanent removal.
///
/// Backends with a recycle bin (`LocalBackend` on `os_limited` platforms,
/// `MemoryVfs`) keep the bytes recoverable behind `list_trash`; backends
/// without one (SAF, archives) document a degradation to permanent
/// removal. Either way the cross-backend contract every backend can
/// honour is the observable one: after `remove(Trash)` the entry reports
/// `NotFound` and leaves the listing. Recoverability itself is pinned
/// separately by [`assert_trash_contract`] for bin-capable backends and
/// by [`assert_trash_degradation_contract`] for the rest.
async fn check_remove_trash<B>(backend: &B, work: &VfsPath) -> Result<(), String>
where
    B: VfsBackend + ?Sized,
{
    let target = child(work, "wc-trash.txt")?;
    seed(backend, &target, b"bye").await?;
    backend
        .remove(&target, RemoveMode::Trash)
        .await
        .map_err(|error| format!("remove({target}, Trash): {error}"))?;
    match backend.metadata(&target).await {
        Err(VfsError::NotFound(_)) => {}
        Err(error) => {
            return Err(format!(
                "metadata({target}) after trash returned '{error}', expected NotFound"
            ));
        }
        Ok(_) => return Err(format!("metadata({target}) succeeded after trash")),
    }

    let entries = backend
        .read_dir(work)
        .await
        .map_err(|error| format!("read_dir({work}) after trash: {error}"))?;
    if entries.iter().any(|entry| entry.name == "wc-trash.txt") {
        return Err(format!("read_dir({work}) still lists the trashed entry"));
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

#[cfg(test)]
mod tests {
    use super::{assert_trash_contract, assert_trash_degradation_contract};
    use crate::MemoryVfs;
    use sovera_vfs::{
        BackendCaps, ConflictPolicy, Entry, RemoveMode, TrashCaps, VfsBackend, VfsError, VfsPath,
    };
    use tokio::io::{AsyncRead, AsyncWrite};

    /// A delegating wrapper that deliberately does not override the trash
    /// methods, so it inherits the trait defaults over a bin-capable inner
    /// backend: the documented degradation in miniature.
    struct NoTrashVfs(MemoryVfs);

    #[async_trait::async_trait]
    impl VfsBackend for NoTrashVfs {
        fn scheme(&self) -> &'static str {
            self.0.scheme()
        }

        fn capabilities(&self) -> BackendCaps {
            self.0.capabilities()
        }

        async fn read_dir(&self, path: &VfsPath) -> Result<Vec<Entry>, VfsError> {
            self.0.read_dir(path).await
        }

        async fn metadata(&self, path: &VfsPath) -> Result<Entry, VfsError> {
            self.0.metadata(path).await
        }

        async fn create_dir(&self, path: &VfsPath, recursive: bool) -> Result<(), VfsError> {
            self.0.create_dir(path, recursive).await
        }

        async fn remove(&self, path: &VfsPath, mode: RemoveMode) -> Result<(), VfsError> {
            self.0.remove(path, mode).await
        }

        async fn rename(&self, from: &VfsPath, to: &VfsPath) -> Result<(), VfsError> {
            self.0.rename(from, to).await
        }

        async fn copy_file(
            &self,
            from: &VfsPath,
            to: &VfsPath,
            policy: ConflictPolicy,
        ) -> Result<u64, VfsError> {
            self.0.copy_file(from, to, policy).await
        }

        async fn open_read(
            &self,
            path: &VfsPath,
        ) -> Result<Box<dyn AsyncRead + Unpin + Send>, VfsError> {
            self.0.open_read(path).await
        }

        async fn open_write(
            &self,
            path: &VfsPath,
        ) -> Result<Box<dyn AsyncWrite + Unpin + Send>, VfsError> {
            self.0.open_write(path).await
        }
    }

    #[tokio::test]
    async fn trash_contract_passes_for_memory_backend() {
        let backend = MemoryVfs::new();
        let root = VfsPath::parse("/").expect("root path");

        let failures = assert_trash_contract(&backend, &root).await;
        assert!(
            failures.is_empty(),
            "trash contract failures: {failures:#?}"
        );
    }

    #[tokio::test]
    async fn trash_degradation_contract_passes_for_default_backend() {
        let backend = NoTrashVfs(MemoryVfs::new());
        assert_eq!(backend.trash_caps(), TrashCaps::unsupported());

        let failures = assert_trash_degradation_contract(&backend).await;
        assert!(
            failures.is_empty(),
            "trash degradation failures: {failures:#?}"
        );
    }
}
