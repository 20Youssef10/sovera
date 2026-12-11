---
date: 2026-12-11
category: episodes
status: draft
tags: [audit, rust]
---

# SOVERA Rust core crates — principal code review (workstream 2)

## Verdict

**REQUEST CHANGES.** The portable core is unusually disciplined about typed
errors (no production `unwrap`/`expect`/`panic!` outside test modules —
verified by sweep, §3), but it is not merge-ready for security-sensitive
paths: one soundness hole in a safe API, a grant-scope traversal bypass, and
a cluster of archive/SAF correctness defects that silently return wrong
locations, wrong bytes, or lose writes. Severity counts:

| Severity | Count |
|---|---|
| Critical | 1 |
| High | 12 |
| Medium | 29 |
| Low | 23 |
| Info | 7 |
| **Total** | **72** |

## 1. Scope

All `.rs` sources, tests and `Cargo.toml`s in the nine portable crates
(~17,371 lines by `wc -l`), read in full:

| Crate | Files read (highlights) |
|---|---|
| `sovera-core` | `lib.rs`, `config.rs`, `mount.rs`, `hooks.rs`, `ops.rs`, `transfer.rs`, `store.rs`, `grants.rs`; `tests/budget_{copy,search,listing}.rs` |
| `sovera-vfs` | `lib.rs`, `path.rs`, `entry.rs`, `error.rs`, `local.rs`, `saf.rs` (complete, incl. test fake); `tests/budget_listing.rs` |
| `sovera-search` | `src/lib.rs` (complete) |
| `sovera-archive` | `lib.rs`, `guard.rs`, `index.rs`, `mount.rs`, `backend.rs`, `write.rs`, `zip_backend.rs`, `tar_backend.rs`, `sevenz_backend.rs`, `rar_backend.rs`, `iso_backend.rs` |
| `sovera-hash` | `src/lib.rs` |
| `sovera-preview` | `lib.rs`, `detect.rs`, `render.rs`, `model.rs`; `tests/budget_preview.rs` |
| `sovera-theme` | `src/lib.rs`; `tests/contrast_lint.rs` |
| `sovera-a11y` | `src/lib.rs` (complete) |
| `sovera-testkit` | `lib.rs`, `memory.rs`, `scripted.rs`, `conformance.rs`, `write_conformance.rs`, `iso.rs`; both integration tests |

Workspace root `Cargo.toml` read for feature/resolver context. GUI crates,
`sovera-ext{,wasm}`, `sovera-term`, `sovera-tui`, `secrets/` — out of scope
and not read (the `saf` JNI adapter lives in `gui/native`, out of scope;
see §7).

## 2. Method

Static review only: full reads, targeted `grep` sweeps for
`unsafe`/`unwrap`/`expect`/`panic!`/`clone`/`snapshot()`/suppressions, and
cross-checks of callers inside the reviewed crates. No `cargo build`, test,
clippy or fuzz run was performed (per plan constraints), so every finding
below is evidence from the cited lines, not from execution. Library facts I
was not certain about were verified against upstream documentation via
Context7 / docs.rs / doc.rust-lang.org and are cited inline (§8).

Headline sweeps (reproducible): production code before the first
`#[cfg(test)]` module in every in-scope `src/*.rs` contains **zero**
`.expect(`, `.unwrap()` and `panic!` calls; the only production panic-family
macro is one `unreachable!` in the Windows-only rename-retry path
(`crates/sovera-archive/src/write.rs:174`), which is genuinely unreachable
because every loop iteration returns. `unsafe` in scope exists only in
`sovera-vfs/src/saf.rs` (§4).

## 3. Findings

### Critical

#### C-1. `owned_fd_from_jint` is a safe function whose soundness depends on caller promises — safe-callers can cause double-close UB

`crates/sovera-vfs/src/saf.rs:270-291` exposes
`pub fn owned_fd_from_jint(fd: i32) -> OwnedFd` (not `unsafe fn`) that runs
`fcntl(F_SETFD)` and `OwnedFd::from_raw_fd(fd)`. The doc comment
(`saf.rs:262-269`) lists preconditions — valid, non-negative, exclusively
owned, detached by Java, never closed/reused elsewhere — but none of these
is enforceable by the type system, and the crate's own test even asserts the
wrapper *"is safe to call"* (`saf.rs:1538-1540`). Any safe caller can pass
an fd it still owns (or 0/1/2, or a just-closed-and-reused number) and
create a second `OwnedFd` owner: double-close and use-after-close are
reachable from entirely safe code, which is a soundness violation by Rust's
contract regardless of caller intent. Two compounding defects: negative fds
and `fcntl` failure `assert!`-panic (`saf.rs:273-284`) instead of returning
`Result`, and on the `fcntl`-failure panic path the fd is never wrapped, so
it leaks. Fix: make the function `unsafe fn` (or accept `OwnedFd`/a
newtype), return `Result<OwnedFd, VfsError>`, and close the fd on the error
path. See §4 for the per-block verdicts.

### High

#### H-1. Grant scope matching is a textual prefix check — `/home/sam/**` authorises `/home/sam/../etc/passwd`

`scope_matches` (`crates/sovera-core/src/grants.rs:463-484`) matches `/**`
by string prefix: any path starting with the prefix and continuing with `/`
matches, including `..` components. `GrantStore::check_subject` requires
callers to pass "a normalised path (as produced by `VfsPath`)"
(`grants.rs:340-342`), but `VfsPath::normalise` explicitly performs
**no `.`/`..` resolution** (`crates/sovera-vfs/src/path.rs:442-444`), so
even a correctly-parsed `VfsPath` retains `..`. Demonstrated by the code:
`scope_matches("/home/sam/**", "/home/sam/../etc/passwd")` is `true`
(remainder after prefix is `/../etc/passwd`); `/home/sam/*` also matches
`/home/sam/..`. The existing test only covers the exact-scope case
(`grants.rs:537`, `/home/sam` vs `/home/sam/../etc/passwd` → false), which
gives false confidence. Symlinked components (`/home/sam/link → /etc`)
bypass identically because matching never canonicalises. This is an
authorisation bypass for every capability checked through this store. Fix:
canonicalise (resolve `.`/`..` textually at minimum, reject `..`
components in `check*` inputs) and document that symlink-traversal requires
filesystem-aware resolution; add traversal tests for `/**` and `/*`.

#### H-2. SAF recursive `create_dir` searches the wrong directory after an existing level, creating duplicates in the wrong subtree

In `crates/sovera-vfs/src/saf.rs:589-611`, when a level already exists as a
directory the loop sets `parent = existing.uri` and `continue`s
(`saf.rs:593-600`) **without refreshing `children`**; the initial cursor is
the root's listing (`saf.rs:590`). The next component is therefore searched
in the root listing, not the current directory's: if a same-named directory
exists at root level, subsequent levels are created under the wrong subtree;
otherwise a duplicate is created under the (correct) parent on every
idempotent re-run. The existing test (`saf.rs:1290-1315`) only exercises
all-new levels plus one idempotent re-run, which passes by accident because
duplicates are indistinguishable from the originals in that fixture. Fix:
refresh `children = list_children(&parent)` on the existing-dir branch
(the create branch already does, `saf.rs:608`), and add a regression test
where root and the nested directory contain same-named subdirectories.

#### H-3. SAF `rename` cannot move across parents, yet reports success at the requested location

`SafBackend::rename` (`crates/sovera-vfs/src/saf.rs:624-643`) resolves the
target parent only to validate it, discards it as `_parent` (`saf.rs:637`),
then calls `SafJni::rename(source_uri, name)` — i.e.
`DocumentsContract.renameDocument`, which per the crate's own bridge table
(`saf.rs:44`) only changes the display name **within the source parent**.
Renaming `root/a.txt` to `root/sub/b.txt` therefore leaves the document at
`root/b.txt` while returning `Ok(())`; the caller believes it is at the
target. Destination collisions are also never checked, and the returned
(possibly auto-renamed) URI is discarded (`saf.rs:639-641`). Fix: reject
cross-parent renames with `Unsupported` (or implement copy+delete), check
the target name against the parent listing first, and verify the returned
URI's final name.

#### H-4. Tar, 7z and RAR readers return the *first* duplicate entry; the index keeps the *last*

`ArchiveIndex::insert` is last-wins with a warning
(`crates/sovera-archive/src/index.rs:78-88`), but three of four name-based
readers ignore the recorded `offset` and return the first match: tar
rescans and returns the first normalised-name match
(`crates/sovera-archive/src/tar_backend.rs:151-162`), 7z captures the first
matching entry (`crates/sovera-archive/src/sevenz_backend.rs:100-118`), RAR
the same (`crates/sovera-archive/src/rar_backend.rs:101-112`). Where
duplicates have equal size but different content, the backend's size
re-check (`crates/sovera-archive/src/backend.rs:100-105`) passes and
**wrong bytes are returned silently**; where sizes differ, reads fail with
a misleading size-mismatch. ZIP is correct (reads by central-directory
index, `zip_backend.rs:106`). Malicious/corrupt archives with duplicate
names are a realistic input class here. Fix: read by recorded position
(tar: use `raw_header_position` with a seekable plain-tar fast path, or
count occurrences and take the last match), and add duplicate-entry tests
per driver.

#### H-5. Concurrent archive repacks lose updates and can install an index describing the wrong archive

Nothing serialises repack+index-install: `apply_repack` drops the blocking
task and only then calls `replace_index`
(`crates/sovera-archive/src/backend.rs:72-86`), while `repack` snapshots the
index (`write.rs:225`), copies entries from the *current* source file,
swaps the new archive over the source (`write.rs:278`), and re-indexes
whatever is at the source path afterwards (`write.rs:283-284`). Two
concurrent writers (two `PendingWrite` commits on different executor
threads, or a writer racing a remove/rename) each build from the same
snapshot; the later swap silently discards the earlier write, and pairwise
interleavings exist where writer A's re-indexed result is installed after
writer B's swap, leaving the mounted index describing archive A while the
source file is archive B (entry offsets/names then point at wrong entries).
Fix: hold a per-mount write mutex across snapshot→swap→re-index→install
(and make `PendingWrite::commit` take the same lock).

#### H-6. Archive indexing is O(n²) and every backend operation after cloning the whole index pays O(n) again

`ArchiveIndex::insert` linear-scans all entries per insert
(`index.rs:79`), and every driver inserts per entry, so mounting the
permitted maximum of 200,000 entries (`guard.rs:31`) is quadratic in string
comparisons — a crafted archive with long common prefixes makes mount hang
(CPU DoS from an untrusted file). Independently, `ArchiveMount::snapshot`
clones the entire `Vec<ArchiveEntry>` (strings included) on **every**
backend operation (`mount.rs:81-86`; call sites `backend.rs:128,147,189,234,257,305,363,394`),
`lookup` is another linear scan (`index.rs:91-93`), and `children` clones
again into a `BTreeMap` (`index.rs:119-152`). Metadata/open on a large mount
is thus multiple full-index copies per call. Fix: add a
`HashMap<String, usize>` side-index maintained by `insert`, and have the
backend hold the `RwLock` read guard (or `Arc<ArchiveIndex>`) instead of
cloning a snapshot per operation.

#### H-7. Repack loads the entire uncompressed archive into memory (twice over for renames)

`repack` materialises every untouched entry's full bytes into a
`Vec<WriteEntry>` before writing anything (`write.rs:224-254`), and
`PendingWrite::commit` additionally reads the whole journal file into a
`Vec` first (`write.rs:342-352`). Peak memory is therefore ≈ total
uncompressed size (plus the on-disk temp), with no streaming path; a
legitimately large archive (or one just under the bomb floor, see M-8)
OOMs the process on any single-entry edit. Backend `rename` compounds this
by buffering the whole moved subtree before repacking
(`backend.rs:272-291`). Fix: stream copy entry-by-entry through the driver
writer (requires a streaming write API per driver; zip/tar support this
naturally), and stream the journal temp into the upsert instead of
`fs::read`.

#### H-8. `PendingWrite::poll_shutdown` performs a full synchronous repack on the async executor thread

`poll_shutdown` calls `commit()` inline (`write.rs:384-404`), which syncs,
reads the journal, repacks the entire archive, fsyncs twice and re-indexes
— all inside one `poll`, on whatever Tokio worker thread the caller
happens to be on. The module docs acknowledge the "bounded-poll tradeoff"
(`write.rs:289-303`), but the bound is the whole archive: seconds-to-minutes
of blocking on a multi-threaded runtime starves that worker, delays every
other task pinned to it, and cannot be cancelled once started (dropping the
future mid-commit leaves the state machine half-applied, see M-6). This is
the async-misuse pattern the rest of the crate correctly avoids via
`spawn_blocking` (`backend.rs:80`). Fix: move commit to `spawn_blocking`
like `apply_repack`, with `poll_shutdown` driving the join handle.

#### H-9. Orphan cleanup deletes *any* file whose name contains `.sovera-tmp-` beside the archive — including user files and live repack temps

`clean_orphan_temps` (`crates/sovera-archive/src/mount.rs:331-345`) deletes
every directory entry whose name merely *contains* `.sovera-tmp-`
(`mount.rs:341`), ignoring all errors, with no check that the file belongs
to this archive (the journal naming scheme is
`<source>.sovera-tmp-<oid>-<pid>-<n>`, `write.rs:51-58`). A user file such
as `notes.sovera-tmp-backup.txt` next to a mounted archive is deleted on
mount. Worse, a concurrent repack in another process (its temp matches the
pattern) can have its in-flight journal deleted mid-write, turning a
healthy write into a spurious failure. Fix: match the full journal pattern
for this source's stem (and ideally a live pid), and skip files younger
than a grace period / open by another process. Entry errors from
`flatten()` are also silently dropped (`mount.rs:339`).

#### H-10. Nested archive mounts materialise entries to a predictable `/tmp` path with symlink-following write

`mount_nested` writes entry bytes with `std::fs::write` to
`temp_dir()/sovera-archive-nested/<oid>/<filename>` (`mount.rs:215-225`),
where `oid = sha256(parent_oid ‖ inner)[:32]` is computable by anyone who
knows the outer archive's canonical path and a guessable inner name.
`create_dir_all` + `fs::write` follow symlinks: a local attacker who
pre-plants a symlink at that path gets archive bytes written through it to
an arbitrary file owned by the victim. Mitigating factors (same-user temp
namespace on some systems, attacker needs local access first) keep this
below Critical, but the pattern — predictable temp path + following write —
is the classic local temp-file vulnerability. The materialised files are
also never reclaimed (no unmount API exists on `ArchiveRegistry` at all),
leaking disk per nested mount. Fix: `create_new(true)` in a
`0600`-permission private directory (e.g. `tempfile` with `persist`), and
add registry unmount/cleanup.

#### H-11. `sovera-search` builds child paths with `VfsPath::local`, mangling every non-local backend

`walk_entries` reconstructs children as
`VfsPath::local(Path::new(directory.as_str()).join(&entry.name))`
(`crates/sovera-search/src/lib.rs:297`). For an archive root the joined
string `sovera://archive/<oid>/name` is then *normalised* by `local()`,
collapsing `//` to `/` (`path.rs:444-462`), so the result is no longer an
archive path (`scheme()` falls back to `"local"`,
`path.rs:240-248`); for SAF the `!` descendant separator is replaced with
`/`. Consequences: with `max_depth = 0` results carry bogus local paths;
with depth ≥ 1 the next `read_dir` on the mangled path fails in the real
backend and aborts the whole search. `find_names`/`grep_content` therefore
only work on local (and memory-style `/…`) backends despite taking
`&dyn VfsBackend`. Fix: extend the child via the backend-agnostic
`VfsPath::join` (which already implements per-scheme separators,
`path.rs:268-298`) and reject/skip entry names containing `/` or `..` from
untrusted backends.

#### H-12. Undoing a no-op copy deletes the pre-existing destination file

`OpsEngine::apply` for `Op::Copy` ignores the backend's byte count
(`Ok(_)`, `ops.rs:454-462`) and always records the copy as performed
(`ops.rs:395-397`); `Op::inverse` for any copy is `Remove(Permanent)` of the
destination (`ops.rs:115-118`). But `ConflictPolicy::Skip` and a no-op
`Compare` copy **zero bytes and leave the destination untouched**
(`vfs/src/local.rs:201-208`). Undoing such a record permanently deletes a
file the operation never created or modified. The module docs disclose the
shallow-inverse limitation for `Overwrite` (`ops.rs:21-24`) but the
no-op-copy case is strictly worse: undo destroys data that predates the
operation. The same shape applies to `CreateDir{recursive:true}` on a
pre-existing directory (`ops.rs:18-20` discloses it). Fix: record no
inverse when the copy/decode reports a skip (backend byte count alone is
ambiguous for empty files — thread an explicit "created/wrote" signal or
probe pre-existence before applying), and never invert `CreateDir` when the
directory already existed.

### Medium

#### M-1. Local `copy_file` conflict policies are check-then-act races, and `Overwrite` writes *through* a destination symlink

`free_copy_target` probes numbered siblings with `metadata` then
`tokio::fs::copy`s to the winner (`local.rs:47-59,210-215`): a candidate
created in between is silently truncated despite `Rename` promising a free
sibling (`vfs/src/lib.rs:105-111`). `Skip`/`Compare` have the same
window. Additionally, `Overwrite` onto an existing symlink opens the
destination `O_WRONLY|O_CREATE|O_TRUNC` and writes into the link *target*
(truncating a file the user never named), instead of replacing the link —
verified semantics: Tokio documents `fs::copy` as the async equivalent of
`std::fs::copy`, which opens `to` with `O_TRUNC` and overwrites its
contents (§8). Fix: open numbered destinations with `create_new(true)` and
retry; decide and document symlink-destination semantics (replace the link
via rename-swap is the safe file-manager behaviour).

#### M-2. Archive rename/copy never clear an existing destination subtree — file and children end up coexisting at one path

Neither `rename` (`backend.rs:242-293`) nor `copy_file` (`backend.rs:321-342`)
checks whether the destination is an existing non-empty directory (copy
only rejects *synthesised* dirs, `backend.rs:318-320`). Renaming a file
onto a directory path, or a directory onto another non-empty directory,
upserts the moved entries while the destination's existing entries remain
(repack only suppresses same-name originals, `write.rs:226`), producing an
index where one path is simultaneously a file and a directory prefix.
The trait contract says an existing destination "is replaced"
(`vfs/src/lib.rs:159-162`). Fix: compute the destination subtree set and
add it to `removals` (or reject file↔dir mismatches with `Io`, matching
M-3's create-dir behaviour).

#### M-3. Archive recursive `create_dir` replaces a file ancestor with a directory

The ancestor walk (`backend.rs:201-215`) stops only at paths where
`is_dir_path` is true; a plain file ancestor is not a dir path, so it is
pushed as a new explicit directory upsert — and repack then drops the
original file entry (`write.rs:226`). Creating `a/b/c` recursively in an
archive containing file `a` destroys `a`. Fix: if any ancestor exists as a
non-directory entry, return `Io` before building upserts (check
`lookup`, not just `is_dir_path`, per level).

#### M-4. Repack temp creation follows symlinks at a predictable path, and the "free-space probe" probes nothing

Temp names are `<name>.sovera-tmp-<oid>-<pid>-<counter>`
(`write.rs:52-58`) with a per-process counter starting at 0 — predictable
to a local attacker with write access to the archive's directory, who can
pre-plant a symlink so `File::create` (`write.rs:214,322`) truncates and
overwrites the link target with archive bytes. Separately the probe only
creates an empty file (`write.rs:212-220`): it cannot fail with `NoSpace`
except on a completely full filesystem metadata-wise, so the documented
"checked before any copying" pre-flight (`write.rs:13-15`) does not
estimate the required bytes (≥ source size) at all — `statvfs`-style
checking is needed for the claim to hold. Fix: `OpenOptions::create_new`,
and probe actual free space against source size.

#### M-5. A repack that fails *after* the swap has already replaced the user's archive and desynchronises the index

After `swap_into_place` succeeds, `repack` re-indexes and propagates any
error (`write.rs:278-285`); the backend then leaves the old index mounted
(`backend.rs:80-84` only replaces on `Ok`). The caller sees failure for a
write that actually committed, and the mounted index now describes the
*old* archive (stale offsets — see M-29) until remount. Fix: on post-swap
index failure, still install a best-effort index or mark the mount broken
loudly; at minimum report the committed-but-unindexed state distinctly.

#### M-6. A failed `PendingWrite` commit is reported as success on the next `shutdown`

`poll_shutdown` sets `committed = true` *before* calling `commit()`
(`write.rs:394-399`); thereafter every `poll_shutdown` returns `Ok(())`
(`write.rs:386-388`). A commit that fails (disk full mid-repack, index
error) thus becomes a silent success if the caller retries shutdown —
the standard `AsyncWriteExt::shutdown` retry pattern — while the data was
never written (journal removed on drop, `write.rs:407-413`). Fix: set
`committed` only after `commit()` returns `Ok`, and make retry re-attempt
or return the cached error.

#### M-7. Tar reads are O(n) rescan-to-target; repack therefore decompresses O(n²) bytes

Documented for single reads (`tar_backend.rs:6-10`), but `repack` calls
`read_entry` for *every* untouched entry (`write.rs:239-250`), and each tar
read re-opens and re-decompresses from the start (compressed codecs cannot
seek). Repacking a 200k-entry `.tar.gz` is quadratic CPU — effectively a
hang the entry-count limit does not prevent. Fix: single-pass repack that
streams the source once, copying entries in order (also fixes H-7's
memory), or extract-once to a seekable plain-tar staging file.

#### M-8. Entry reads buffer the whole entry with no per-entry size cap; the bomb rule still permits ~1 GiB entries (and worse for low-ratio archives)

`read_capped` bounds production at the *indexed* size
(`lib.rs:241-247`), but that size is attacker-controlled and the bomb rule
only fires above **both** 100× **and** 1 GiB (`guard.rs:53-67`): a 900 MiB
entry from a 1 KiB file (ratio ≈ 900,000×) mounts fine, then every read
allocates ~900 MiB on the blocking pool (`backend.rs:89-107`) — and a
low-ratio multi-GiB archive buffers multi-GiB per read. RAR is worst:
`unrar`'s `read()` allocates the full entry before the size check
(`rar_backend.rs:103-110`). Concurrent reads multiply this. Fix: add
`Limits::max_entry_bytes` enforced at index time and a streaming read API
for large entries (the backend's `Cursor<Vec<u8>>` contract, `backend.rs:381`,
is the root constraint).

#### M-9. The 7z reader masks every decode/size failure as `NotFound` and ignores stream-copy errors

In `read_entry`'s walk closure, a failed counted read or `finish()` falls
through to `Ok(true)` (continue) and ultimately `NotFound(entry.inner)`
(`sevenz_backend.rs:108-122`); non-target entries are drained with
`let _ = io::copy(...)` (`sevenz_backend.rs:114-116`), discarding errors
and short copies. Corrupt solid archives therefore surface as "entry not
found" (and desynchronised streams may capture wrong bytes for later
entries), sending users to debug the wrong layer. Fix: propagate the first
error with entry context; verify drained byte counts equal `candidate.size()`.

#### M-10. ISO directory walk allocates attacker-controlled lengths up front

`read_at` does `vec![0u8; len]` (`iso_backend.rs:40-45`) and `walk` passes
the raw directory-extent `size` from the image (a `u32`, up to ~4 GiB)
straight in (`iso_backend.rs:145-150`). A malformed ISO claiming a huge
directory extent forces a multi-GiB zeroing allocation (abort on OOM)
before any short-read error can occur. Fix: stream directory records with
a bounded buffered reader, or clamp `len` to the actual file length
(`metadata().len()`) and reject extents beyond EOF.

#### M-11. SAF `copy_file` reports the source's indexed size as "bytes copied" without verification, and `Overwrite` deletes before copying

`let copied = source_entry.size;` is returned unconditionally after the JNI
copy (`saf.rs:697-705`); the Java side's actual streamed byte count is
never consulted, so a truncated provider copy is reported as full success
with the source size. `Overwrite` deletes the existing document first
(`saf.rs:683-688`), so any failure in the subsequent create/stream leaves
the user with *neither* file. Fix: return provider-reported counts (extend
the bridge contract) or verify via a post-copy `list` size check; for
overwrite, create-then-swap-names where the provider allows it.

#### M-12. SAF `create_file`/`create_dir` (non-recursive) discard the created URI and never verify the name landed

Both drop the `String` returned by `SafJni::create` (`saf.rs:400-405`,
`581-586`). Providers may auto-rename on collision (`name (1)`), so the
operation can succeed while nothing exists at the requested path — the
next `metadata`/`open_write` then fails confusingly or, worse, a later
same-named document is silently used. Fix: verify via `list` that a child
with the requested name and kind now exists (and surface the provider's
chosen name in the error).

#### M-13. SAF operations re-resolve paths repeatedly — O(depth) JNI `list` round-trips per call, several times over

`resolve` lists a directory per trail component (`saf.rs:451-464`);
`open_read`/`open_write` call `ensure_openable` (which itself resolves the
parent and lists it, `saf.rs:491-500` via `child_at:480-484`) and *then*
resolve again (`saf.rs:712-719,727-734`); `copy_file` resolves source,
re-resolves via `entry_at`, resolves target parent, and lists it again
(`saf.rs:659-666`). Each `list` is a binder IPC on a blocking thread. On
deep trees this is 3–4× the necessary provider calls per operation — a
latency/ANR risk on Android. Fix: resolve once, returning `(uri, entry)`.

#### M-14. Dropping a SAF operation future leaks detached fds and lets mutations complete after cancellation

`SafBackend::call` awaits a `spawn_blocking` handle (`saf.rs:434-448`).
Per Tokio docs, dropping that handle *detaches* the task — its result is
lost but it runs to completion (§8). For `open`, the returned fd is
discarded unwrapped: one leaked descriptor per cancelled open, forever.
For `delete`/`create`/`persist`, the mutation completes after the caller
believed the operation cancelled. The same detach applies to archive
repacks/indexing tasks. Fix: on cancellation of an `open`, the blocking
closure should own the fd immediately and close it if the receiver is
gone (e.g. return via a oneshot the closure checks, or wrap in `OwnedFd`
inside the closure and drop-on-send-failure).

#### M-15. `RemoveMode::Trash` is silently permanent deletion in the SAF and archive backends

SAF `remove` ignores the mode (`saf.rs:618-622`, comment admits the
degrade); archive `remove` likewise (`backend.rs:225-226`,
`write.rs:17-18`). The trait permits degradation only when documented
(`vfs/src/lib.rs:86-89`), and neither backend's behaviour is visible in
its `VfsBackend` docs or return value, so a face that honours
`trash_by_default` (config default, `core/src/config.rs:73-76`) destroys
data permanently while the user believes it is recoverable — and
`OpsEngine` undo has no inverse either way (`ops.rs:31-33`). SAF `remove`
additionally permits removing a registered root itself (no
empty-trail guard, unlike rename/copy at `saf.rs:629-633,654-658`). Fix:
surface degradation in docs per-backend (and ideally a caps flag), guard
the SAF root, and consider refusing `Trash` where it cannot be honoured.

#### M-16. Transfer cancellation is cooperative-between-files only, every task is spawned upfront, and dropping the future can leave partial files

`copy_many` spawns one task per pair immediately
(`transfer.rs:207-224`) — the semaphore bounds *running copies*, not task
count, so a million-pair transfer allocates a million futures. The flag is
checked only before a copy starts (`transfer.rs:331-336`); an in-flight
`tokio::fs::copy` runs to completion (unbounded for huge/slow files).
Worse, the module promise "a cancelled transfer leaves no partial file"
(`transfer.rs:11-14`) holds only for the flag path: dropping the
`copy_many` future (timeout, navigation, panic in the progress callback —
invoked unguarded at `transfer.rs:194-201,237-254`) drops the `JoinSet`,
which per Tokio docs aborts all tasks immediately (§8), potentially
mid-`fs::copy`, leaving a truncated destination. Fix: spawn lazily
(workers pull from a queue), document/implement abort-safe temp+rename
copies, and catch callback panics at the emission sites.

#### M-17. Transfer verification false-fails `Skip` copies and verifies against a doubly-resolved target

`copy_one` pre-resolves the `Rename` target (`transfer.rs:347-353`), then
calls `copy_file(src, dst, policy)` which re-resolves internally
(`local.rs:210`); verification then stats the *engine's* target
(`transfer.rs:356-371`). Any intervening creation makes verification check
the wrong file (spurious failure, or a pass against a stranger's file).
Independently, size-only verification (`transfer.rs:357`) false-fails
legitimate `Skip` no-ops: backend returns `Ok(0)`, destination size
differs from source, and the file is reported `Failed` although skipping
was the requested outcome. `OpsEngine::apply` has the identical
double-resolve pattern (`ops.rs:449-454`). Fix: have `copy_file` return
the actual destination path + outcome enum (written/skipped), and verify
that path; treat verified-skip as success.

#### M-18. `Move` conflict policies are enforced by a pre-check that `rename` then ignores (TOCTOU overwrite)

`move_precheck` honours `Skip`/`Compare` by stat'ing the destination
(`ops.rs:508-534`), but the subsequent `backend.rename(src, &target)`
(`ops.rs:474`) unconditionally replaces whatever is there by then — a
destination created between check and rename is overwritten even under
`Skip`. Copy delegates policy to the backend (racy but single-point,
M-1); move splits the decision across two syscalls. Fix: implement move
policies inside the backend (compare-and-rename via link/`renameat2`
no-replace where available) or accept and document that `Move` policies
are advisory only.

#### M-19. Search aborts the entire operation on the first unreadable directory/file, after loading the whole walk into memory

`walk_entries` propagates any `read_dir` error with `?`
(`search/src/lib.rs:289`) and materialises every visited entry before any
matching (`search/src/lib.rs:280-309`); `grep_content` likewise aborts on
the first file-open/read error (`search/src/lib.rs:237,318-328`). One
permission-denied subdirectory (routine on real trees) yields zero results
instead of partial results, and multi-million-entry trees cost unbounded
memory before filtering. Fix: record per-directory/file errors and
continue (surface them in the result or a diagnostics field), and stream
matches during the walk.

#### M-20. Timed-out hooks keep running on the blocking pool indefinitely — late side effects and pool exhaustion

`run_hook` times out the *await*, but a `spawn_blocking` task cannot be
killed (documented at `hooks.rs:112-114`); its late decision is discarded
yet any side effects still happen — an `after_op` hook that mutates state
runs after the operation it guarded completed. Repeatedly-timed-out hooks
accumulate on Tokio's bounded blocking pool (512 threads): each new hook
queues behind hung tasks and itself times out, so one wedged hook
fail-closes every subsequent operation until it finishes (never, if
deadlocked). Fix: admission control (one outstanding invocation per hook),
document that hooks must be interruption-safe, and consider a dedicated
bounded executor.

#### M-21. The audit chain forks under any second writer — including a second `Store` in the same process — and SQLite is left at busy-timeout 0

Documented for processes (`store.rs:25-27`), but the hazard is broader:
two `Store::open` handles on one file in one process have separate
mutexes, and `append_audit`'s read-tail-then-insert (`store.rs:267-280`)
is not a transaction, so concurrent appends fork the chain and
verification then fails — with no `busy_timeout`/WAL configured, the loser
often gets an immediate `SQLITE_BUSY` string error instead. `GrantStore`'s
schema migration (`grants.rs:389-445`) has the same multi-opener race
(two processes can interleave version read, table creation and rebuild).
Fix: `BEGIN IMMEDIATE` around tail-read+insert (or a unique
`prev_hash` constraint + retry), set `busy_timeout` and WAL at open, and
take the migration under `BEGIN IMMEDIATE`.

#### M-22. `preview_for` is synchronous, unbounded in time, and hangs forever on a FIFO

`preview_for`/`read_head` use blocking `std::fs` on the caller's thread
(`preview/src/lib.rs:53-80`, `preview/src/render.rs:20-29`): reading up to
64 MiB (archives) plus ZIP central-directory parsing blocks the GUI thread
the inspector runs on. Opening a FIFO with no writer blocks indefinitely
in `File::open`; a trickling FIFO blocks until 1 MiB/EOF. The crate
contract "never panic" holds, but "never hang" is the property a preview
pane actually needs. Fix: reject non-regular files via `metadata`
(file_type check before open), and document/guard the blocking contract
(callers must offload) or offer an async entry point.

#### M-23. Repack silently rewrites history: all timestamps, tar modes, symlink/hardlink kinds and codecs are lost

Tar writes `mtime = 0` for every entry (`tar_backend.rs:96`) and never
carries modes; ZIP writes use default options (`zip_backend.rs:116-118`);
untouched entries are recompressed in the driver's default codec
(`write.rs:195-197`, self-documented). Symlink entries are copied as
regular files with their recorded bytes (`write.rs:235-251`, disclosed at
`write.rs:19-21`), tar hardlinks are classified as symlinks at index time
(`tar_backend.rs:128`) and likewise become empty/tiny regular files. A
single one-byte edit thus strips execute bits, timestamps and link
structure from the whole archive. Fix: carry per-entry mtime/mode through
`ArchiveEntry`→`WriteEntry`; preserve symlink entries as symlink records
on writable formats or refuse to repack archives containing them.

#### M-24. `MountTable` fallback is fail-open for archive paths, and `mount_archive` accepts non-canonical oids

`backend_for` returns the fallback backend when an archive oid has no mount
(`core/src/mount.rs:134-136`) — the doc warning (`mount.rs:37-41`) is
heard only by readers; a production misconfiguration silently dispatches
`sovera://archive/…` paths to e.g. a local/memory backend. Separately,
`mount_archive(oid, …)` inserts any string (`mount.rs:104-106`, tests even
use `"abc123"` at `mount.rs:191`), while parsed paths require 32 lowercase
hex (`path.rs:413-418`) — only constructor-built paths can ever match such
mounts, an invariant split across two crates. Fix: no fallback for the
archive scheme (hard `Unsupported`), and validate the oid in
`mount_archive` (return `Result`).

#### M-25. `sovera-core` uses `tokio::time` without declaring the `time` feature — masked by workspace feature unification

`hooks.rs:120` calls `tokio::time::timeout`. Tokio requires the `time`
feature for `tokio::time` (§8). The workspace declaration omits it
(`Cargo.toml:71`: `fs, io-util, macros, rt-multi-thread, sync`) and
`sovera-core/Cargo.toml:18` adds nothing; the build only works because
`sovera-testkit` enables `time` (`crates/sovera-testkit/Cargo.toml`,
tokio features `["io-util", "time"]`) and default-members builds unify
features. An isolated `cargo build -p sovera-core` (or a downstream
consumer without a time-enabling sibling) should fail to compile — this
is exactly how feature unification hides broken crates. Needs an isolated
build to confirm (see §7). Fix: add `"time"` to sovera-core's tokio
features regardless.

#### M-26. Tar driver mangles non-UTF-8 names (lossy) and truncates multi-member gzip files

Entry names go through `String::from_utf8_lossy(&entry.path_bytes())`
(`tar_backend.rs:124`): two distinct non-UTF-8 names can collapse to the
same string and then to the same index entry (last-wins), and validation
runs on the mangled name. Separately, gzip decoding uses single-member
`GzDecoder` (`tar_backend.rs:82`); per flate2 docs a `GzDecoder` reads
only the first member and may silently yield partial results on
multi-member files (§8), so concatenated-member `.tar.gz` archives index
truncated without error. Fix: reject non-UTF-8 names with `UnsafeEntry`
(or lossy-flag them in warnings) and use `MultiGzDecoder`.

#### M-27. Non-UTF-8 local filenames become phantom entries that address the wrong (or no) file

`VfsPath::local` lossily converts OS paths (`path.rs:304-309`), and
`LocalBackend` lossily converts entry names, metadata names and symlink
targets (`local.rs:276,123-126,295-299`). On Unix, filenames with invalid
UTF-8 (legacy encodings are common) list as U+FFFD names that do not
exist on disk: open/copy/delete by that path fails `NotFound`, or — when
the replacement-collided name happens to exist — acts on a *different*
file. Two distinct directory entries can also map to one `VfsPath`.
This is a documented tradeoff of the `String` path representation
(`path.rs:302-303`), but for a file manager it is a correctness hazard,
not a cosmetic one. Fix (larger): carry `OsString`-faithful names through
`Entry`/`VfsPath` on Unix, or at minimum flag lossy entries
(`Entry` could surface `name_lossy: bool`) and refuse destructive ops on
them.

#### M-28. Test-conformance suites would pass the wrong backends and fail the right ones

`write_conformance::seed` writes then `flush()`es but never `shutdown()`s
(`write_conformance.rs:421-439`). That is exactly `MemoryVfs`'s
flush-commits semantics; the archive backend commits only on shutdown and
*discards* on drop (`write.rs:407-413`), so the suite — if ever run
against `ArchiveBackend` — fails a correct backend. It never is run
against archive or SAF backends at all: the only callers are
Local/Memory/Scripted (`crates/sovera-testkit/tests/write_conformance.rs:11-45`),
despite a `SafFixtureWriter` existing for the purpose
(`testkit/src/lib.rs:44-94`). Both suites are also non-idempotent (they
seed into the caller's root and `check_copy_rename` assumes
`wc-numbered (2).txt` is free, `write_conformance.rs:273-292`), so a
second run against the same backend fails spuriously. Fix: `seed` must
`shutdown()`; run both suites against SAF (fake) and archive backends in
CI; make suites clean up or tolerate pre-existing fixtures.

#### M-29. A mounted archive whose file changes on disk is served from a stale index — wrong-entry reads

The index is built once at mount (`mount.rs:168`) and drivers re-open the
source per read by *offset/index* (zip `zip_backend.rs:106`, ISO
`iso_backend.rs:233-237`). External modification (another tool repacking
the same file, sync clients) makes offsets point at different entries:
same-size substitutions return wrong bytes undetected (no content hash is
stored), different sizes surface as baffling size-mismatch errors.
Fix: record `(len, mtime)` at mount (or a cheap content hash of the
central directory) and revalidate on read/repack, failing mount-stale
loudly.

### Low

#### L-1. Grant mutations are not written to the audit chain

`grants.rs:18-20` documents that grant/revoke are unaudited and callers
*may* append via `GrantStore::store()`. Capability changes — especially
`ext.load.native` and `secrets.use` — are precisely the events an audit
chain exists for; making them opt-in per caller guarantees gaps. Fix:
append audit rows inside `grant_subject`/`revoke_subject` under the same
lock acquisition.

#### L-2. ISO files using multi-extent records are silently truncated to the first extent

The subset limitation is documented (`iso_backend.rs:7-11`) but the
failure mode is silent data truncation: `size` is the first record's
extent size (`iso_backend.rs:184`) and reads `take(entry.size)`
(`iso_backend.rs:237`). A >4 GiB multi-extent file previews/copies as a
short file with no warning. Fix: detect the multi-extent flag
(`record[25] & 0x80`) and either concatenate extents or refuse the entry
with `Unsupported`.

#### L-3. A 64-hex Blake3 checksum parses as SHA-256

`parse_checksum_file` infers algorithm from length only; 64 chars maps to
`Sha256` unconditionally (`hash/src/lib.rs:216-222`), although `Blake3`
has the same digest length (`hash/src/lib.rs:67`). A blake3 checksum file
verifies against the wrong algorithm and fails (or worse, a crafted
SHA-256-looking line is accepted where Blake3 was intended). Fix: accept
an explicit algorithm hint/allgorithm-preference parameter, or document
the ambiguity in the parser contract.

#### L-4. Theme tokens are unvalidated strings — deserialised themes can inject any "colour"

`ThemeTokens` fields are plain `String`s (`theme/src/lib.rs:16-23`) with
serde derive and no validation; the hex-shape test covers only the three
bundled themes (`theme/src/lib.rs:90-106`, contrast lint likewise). A
user-supplied theme with garbage values fails downstream in GUI colour
parsing (or renders invisibly) instead of at load. Fix: validate
`#rrggbb` shape in a `Theme::validate()` called at load boundaries.

#### L-5. `AsRef<Path> for VfsPath` fabricates a local filesystem path for SAF/archive paths

`path.rs:329-333` returns `Path::new(self.as_str())` for every scheme, so
`Path::new(&vfs_path)` on a SAF/archive path yields a plausible-looking
but meaningless local path. Any caller that (mis)uses it gets silent
wrong-backend behaviour instead of a type error. Fix: restrict the impl
to local paths behind a fallible accessor (`local_path() -> Option<&Path>`).

#### L-6. Parsed SAF paths accept `!..` and `/`-bearing trail names that `join` rejects

`validate_saf_payload` checks only emptiness/NUL for trail components
(`path.rs:393-409`), and `location_of` likewise (`saf.rs:830-835`),
whereas `VfsPath::join` rejects `.`/`..`/`!` (`path.rs:277-286`). A parsed
`…!..` or `…!a/b` reaches the backend; containment then rests entirely on
provider name-matching plus the root-authorisation re-check
(`saf.rs:460`) rather than on path validation. Defence-in-depth gap, not
an escape: reject `.`/`..` in trail components at parse time for symmetry.

#### L-7. SAF root metadata is always synthesised as a directory, and `roots()` silently reports empty on a poisoned lock

`entry_at` returns `EntryKind::Dir` for any names-empty path
(`saf.rs:506-518`) even when the registered root is a single document
(`ACTION_OPEN_DOCUMENT`), so `metadata`/`read_dir` misdescribe document
roots. `roots()` maps a poisoned lock to `unwrap_or_default()` — an empty
list indistinguishable from "no roots registered" (`saf.rs:343-348`),
whereas `authorised` correctly fails closed (`saf.rs:358-361`). Fix:
return `Result` from `roots()`; synthesise root kind from the caps/grant
type or a listing probe.

#### L-8. Local entry sizes for directories/symlinks contradict the `Entry` contract; pre-epoch times vanish silently

`Entry::size` documents "Zero for entries whose size is meaningless"
(`entry.rs:46-47`), but the local backend reports `metadata.len()` for
directories (≈4096) and symlinks (target-path length)
(`local.rs:327`). Pre-epoch mtimes become `None` via double `ok()`
(`local.rs:313-317`), indistinguishable from "backend doesn't report
times". Consumers summing sizes (preview folder totals, transfer
progress) inherit the noise. Fix: zero sizes for non-files (as SAF/archive
do) and document the epoch clamp.

#### L-9. `LocalBackend` advertises `WatchLevel::Native` but the trait has no watch operation

`local.rs:70` claims OS-pushed change notification; `VfsBackend` defines
no subscription method at all (`vfs/src/lib.rs:128-197`), so faces cannot
honour the capability — a UI that trusts it shows live updates that never
arrive. Fix: downgrade to `Poll` until a watch API exists, or add the API.

#### L-10. Archive name validation accepts names that normalise to empty

`validate_entry_name` accepts `"."`, `"./"`, `"a/."` (only `..`, absolute
and drive forms are rejected, `guard.rs:76-104`); `normalize_entry_name`
then yields `""` (`guard.rs:110-115`), and drivers index an entry with
empty `inner` (`zip_backend.rs:89-98`). Such phantom entries count toward
limits and totals but are unreachable (root handling shadows them). Fix:
reject names whose normalised form is empty (except legitimate directory
markers, which normalise non-empty).

#### L-11. Encrypted-archive detection depends on error-message substrings in three drivers

ZIP (`zip_backend.rs:27-37`), 7z (`sevenz_backend.rs:33-43`) and RAR
(`rar_backend.rs:26-34`) classify errors by lower-cased substring search
for `password|encrypt` (7z adds `bzip2`). Library message wording changes
(or a path coincidentally containing "encrypt") silently reclassifies
`Encrypted` ↔ `Io`/`Unsupported`, breaking the crate's error contract
(`lib.rs:76-79`). Fix: use the libraries' typed error enums where
available; keep substring matching only as a last-resort fallback with a
warning.

#### L-12. Preview folder summaries swallow every error into plausible-looking zeroes

`folder_preview` maps `read_dir` failure to `(0, 0)`
(`render.rs:246-256`) — a permission-denied folder previews as an empty
folder — per-entry errors decrement nothing and don't count the entry
(`render.rs:248-254`). The never-panic contract justifies degradation,
but `Unknown` exists for exactly this (`lib.rs:50-62` uses it for
unreadable files). Fix: distinguish "not a directory / unreadable" →
`Unknown` from "readable, some entries vanished".

#### L-13. Archive preview collects unbounded entry-name lists and always shows tar-family archives as empty

With the `archives` feature, `archive_entries` collects *every* member
name (`render.rs:222-237`) — a.zip with a million entries in its 64 MiB
head allocates unboundedly in the inspector — while tar/gz/7z/rar
extensions route to the same ZIP-only parser and report "no entries
listed" (`lib.rs:110-113`). Fix: cap collected names (e.g. first 1,000 +
truncated flag) and label non-ZIP archives honestly.

#### L-14. Syntax-highlight errors are swallowed per line, silently desynchronising styles

`parse_line(...).unwrap_or_default()` (`render.rs:87`) and
`let _ = stack.apply(...)` (`render.rs:101`) discard syntect failures;
after a failed line the `ParseState`/`ScopeStack` continue from a wrong
state, so subsequent lines get wrong (or no) styles with no signal.
Acceptable for a preview, but worth a `debug_assert`/counter. Fix:
fall back to plain-text highlighting for the remainder once a parse fails,
rather than continuing with corrupt state.

#### L-15. The audit hash concatenates fields without delimiters or lengths

`audit_hash` hashes `prev_hash ‖ action ‖ detail ‖ created_at` as one
string (`store.rs:335-345`). Field boundaries are ambiguous
(`action="ab", detail="c…"` collides with `action="a", detail="bc…"` at
equal total suffix), weakening the chain's tamper-evidence for crafted
rows — relevant even though the chain is honestly documented as unkeyed
(`store.rs:22-23`). Fix: hash length-prefixed fields or hash each field
into the hasher separately with a domain separator.

#### L-16. Poisoned-lock recovery via `into_inner()` everywhere trades a loud failure for silent continuation on possibly-inconsistent state

`Store::lock` recovers poison (`store.rs:146-150`); archive mounts do the
same for index/registry locks (`mount.rs:82-93,116-118,144-148`). For the
registry/index the guarded states are single assignments, so risk is low;
for `Store`, a panic mid-statement can leave the connection
mid-transaction, and recovery proceeds without validation or logging.
SAF's root lock instead fails closed (`saf.rs:334-337`) — the better
pattern. Fix: keep recovery only where the guarded invariant is
trivially re-established, log/return errors elsewhere, and add
`PRAGMA integrity_check` on recovery for the store.

#### L-17. Config save is non-atomic (documented) — a crash mid-save permanently breaks startup reads

`Config::save` truncates in place (`config.rs:12-15,103-113`, honestly
documented) and `load_or_default` then hard-errors on the torn document
(`config.rs:126-132`) instead of recovering defaults or a backup. For a
user-settings file this is a poor failure mode. Fix: write temp +
fsync + rename (the archive crate already implements this pattern,
`write.rs:102-144`), keep one `.bak`, and fall back to it on parse error.

#### L-18. `MemoryVfs` writer reports success when its commit silently fails, and commits on drop unlike real backends

`MemoryFileWriter::commit` only marks `committed` when all three locks
acquire (`memory.rs:461-474`); `poll_flush`/`poll_shutdown` return `Ok`
regardless (`memory.rs:489-497`), so a poisoned lock loses data silently.
Drop-commit (`memory.rs:500-506`) also diverges from both real backends
(local: data sits in the OS file but tokio close is async; archive:
dropped journal is deleted), giving conformance tests false confidence
(see M-28). Fix: propagate lock errors as `io::Error`, pick one
documented commit point, and align the fake with it.

#### L-19. Testkit edge-case brittleness: symlink-to-dir false failures and a panicking ISO builder

`check_directory_kinds` fails any backend whose `read_dir` succeeds on a
symlink-to-directory entry (`conformance.rs:207-236`) — correct local
behaviour — because it only knows `Dir` vs non-`Dir`. The ISO builder
writes records into a fixed 512-byte scratch (`iso.rs:184,259-279`), so a
component name ≳470 bytes panics the fixture builder; its arena also
mis-handles a node first created as a leaf and later used as an
intermediate (`iso.rs:63-79`). Test-only, but fixtures are the root of
trust for every other suite. Fix: special-case `Symlink` in the check;
size the scratch from the computed record length; upgrade `is_dir` when a
leaf node gains children.

#### L-20. Accessibility intents are mapped blindly from raw actions

`intent_from_action` maps `Blur → Dismiss` and `Click → Activate` for
*every* node (`a11y/src/lib.rs:583-591`): blurring the window dismisses,
clicking a status live-region activates — the Android bridge must
re-validate node roles before acting on intents. Additionally, row labels
announce only the entry name (`a11y/src/lib.rs:519-525`): kind
(file/directory/symlink), read-only state and hidden state are computed
in `Entry` but never spoken, so a screen-reader user cannot distinguish a
folder from a file in the primary list. Fix: gate `Dismiss` on dialog
nodes (pass role/root-id context), and compose row labels with kind/state
suffixes.

#### L-21. TransferManager traps: sticky cancellation shared across clones, and progress totals silently omit unreadable sources

`TransferManager` derives `Clone` over an `Arc<AtomicBool>`
(`transfer.rs:69-75`), so cancelling one clone cancels all clones ever
made, with reset requiring a new manager (`transfer.rs:119-125`) — an
easy footgun for faces that clone managers per pane. The progress
pre-scan adds sizes only for sources whose `metadata` succeeds
(`transfer.rs:187-192`), so totals silently undercount (and directory
sources contribute `metadata.len()`), making progress percentages lie.
Fix: document clone-isolation loudly or drop `Clone`; surface
pre-scan failures as failed entries up front.

#### L-22. A hook-aborted plan returns `Err` and discards the journal of already-applied work

On `before_op` denial, `execute` returns `Unsupported` immediately
(`ops.rs:386-393`); actions applied earlier stay applied and undoable,
but the caller never learns which ones (no partial journal in the error).
Fix: return the journal-so-far alongside/instead of the bare error, or
record hook aborts as a journal terminal state.

#### L-23. Synchronous filesystem IO inside async archive-mount paths

`mount()` runs orphan cleanup (directory scan + deletes) and format
detection (open + reads + seek) inline (`mount.rs:166-167`), and
`mount_nested` does `create_dir_all` + full `fs::write` inline
(`mount.rs:218-225`), while indexing correctly uses `spawn_blocking`.
On a huge directory or slow disk these stall a runtime worker. Fix: move
the whole mount preparation into the blocking closure.

### Info

#### I-1. Fuzzy folding is intentionally not full Unicode case folding

`fold` takes the first char of `to_lowercase()` (`search/src/lib.rs:92-95`),
documented at `search/src/lib.rs:41-42`. Characters whose lowercase is
multi-char (e.g. `İ`) fold lossily. Documented limitation; noted for
completeness.

#### I-2. Duplicated join branches in `VfsPath::join`

The archive and local branches are byte-identical
(`path.rs:291-297`); only the comment differs. Collapse into one branch
with a comment, or keep deliberately (harmless).

#### I-3. `civil_to_unix` performs no field-range validation

Out-of-range DOS/ISO date fields silently produce wrong-but-in-range
timestamps (`archive/src/lib.rs:252-274`); never panics (inputs are
bounded-width fields) — cosmetic on metadata only.

#### I-4. Dead public surface in preview: `PreviewError::Decode` is never constructed

`model.rs:86-99` defines `Decode`, but no code path produces it (all
failures degrade to `Unknown`/hex), and the optional `pdf` feature pulls
in `pdfium-render` (`crates/sovera-preview/Cargo.toml:20-25`) with zero
references in `src/` — honestly documented at `lib.rs:20-22`, but the
feature is dead weight in the build graph. Remove both or wire them up.

#### I-5. `OpsEngine` journal ids saturate at `u64::MAX` and then repeat

`next_id.saturating_add(1)` (`ops.rs:375-376`) reuses the same id forever
after 2⁶⁴ plans. Unreachable in practice; noted for contract honesty.

#### I-6. `accesskit` is exact-pinned, blocking patch-level security fixes

`accesskit = "=0.25.2"` (`crates/sovera-a11y/Cargo.toml:14`) is justified
by Slint version-coupling in its comment, but exact pins accumulate stale
transitives. Track upstream and re-pin deliberately per release.

#### I-7. Hardcoded `fcntl` constants assume Linux/Android/macOS values

`F_SETFD = 2`, `FD_CLOEXEC = 1`, `F_GETFD = 1` (`saf.rs:93-99`) are
correct on the targeted Unixes (comment acknowledges), and the `saf`
module is `cfg(unix)`-gated (`vfs/src/lib.rs:67-68`), so this is a
portability note only. A `libc` dependency would remove the assumption.

## 4. Unsafe-block audit (complete for scope)

Search scope: all `.rs` in the nine crates. Eight crates carry
`#![forbid(unsafe_code)]` (`sovera-core/src/lib.rs:40`,
`sovera-search/src/lib.rs:16`, `sovera-archive/src/lib.rs:36`,
`sovera-hash/src/lib.rs:10`, `sovera-preview/src/lib.rs:30`,
`sovera-theme/src/lib.rs:10`, `sovera-a11y/src/lib.rs:59`,
`sovera-testkit/src/lib.rs:25`); `sovera-vfs` carries
`#![deny(unsafe_code)]` (`vfs/src/lib.rs:4`) with three `#[allow]`
sites, all in `saf.rs`. Every unsafe construct in scope:

| # | Location | Construct | Invariant required | Verdict |
|---|---|---|---|---|
| U-1 | `crates/sovera-vfs/src/saf.rs:102-105` | `unsafe extern "C" { fn fcntl(fd: i32, cmd: i32, ...) -> i32; }` | Declaration only; callers must pass C-correct variadic arguments per command | **Sound** as a declaration (signature matches POSIX `fcntl`); obligations land on U-2/U-3 |
| U-2 | `crates/sovera-vfs/src/saf.rs:112` | `unsafe { fcntl(fd, F_GETFD, 0) }` in test-only `fd_flags` | `fd` is a valid, open, caller-owned descriptor; read-only flag query | **Sound in context** — `#[cfg(all(test, unix))]`, sole caller passes a live `OwnedFd`'s raw fd (`saf.rs:1641-1644`). The extra variadic `0` is ignored by C for `F_GETFD`. Fragile contract (safe fn over raw fd) but test-confined |
| U-3 | `crates/sovera-vfs/src/saf.rs:280` | `unsafe { fcntl(fd, F_SETFD, FD_CLOEXEC) }` in `owned_fd_from_jint` | As U-1, plus `fd` valid & exclusively owned | **Execution sound, API unsound** — argument types/constants are correct for Linux/Android/macOS (`saf.rs:94-95`); but the enclosing *safe* fn cannot enforce the ownership precondition (see C-1) |
| U-4 | `crates/sovera-vfs/src/saf.rs:290` | `unsafe { OwnedFd::from_raw_fd(fd) }` in `owned_fd_from_jint` | `fd` is a valid, non-negative, *solely-owned* descriptor that no other code will close or use; not a std fd | **Execution sound, API unsound** — correct under the documented Java `detachFd()` transfer contract (`saf.rs:71-76,285-289`), but reachable with arbitrary fds from safe code (see C-1). Also note the brief pre-`FD_CLOEXEC` window between Java detach and the Rust `fcntl`: a concurrent `exec` in that window inherits the fd (inherent to the split ownership; unavoidable without doing the `fcntl` in Java) |

Tally: **2 sound** (U-1 declaration, U-2 test-only), **2 conditionally
sound executions exposed through one unsound safe API** (U-3/U-4, finding
C-1). No other `unsafe` exists in scope; the `unrar` FFI boundary lives in
the `unrar`/`unrar_sys` dependencies behind the opt-in `rar` feature
(`crates/sovera-archive/Cargo.toml:16-18`) and is out of scope for this
line-level audit (see §7).

## 5. Positive controls (keep doing these)

- **Error discipline**: zero production `unwrap`/`expect`/`panic!` in scope
  (§2 sweep); typed error enums end-to-end (`VfsError`, `ArchiveError`,
  `StoreError`, `GrantError`, `HashError`) with `#[from]` conversions and
  operation/path context strings (`write.rs:65-87` is exemplary).
- **Fail-closed layering**: hooks deny/timeout/panic abort *before* work
  and degrade to warnings after (`hooks.rs:12-22`); grant checks deny by
  default with strict subject isolation, well tested
  (`grants.rs:689-785`); `verify_audit_chain` fails closed on any query
  error (`store.rs:284-289`); SAF authorisation fails closed on poisoned
  locks and validates *every* cursor row before use
  (`saf.rs:466-472,483,562`) — the pattern other lock owners should copy.
- **Archive mount guards**: entry-name validation (absolute, `..` on both
  separators, drive letters, NUL) applied by every driver before indexing
  (`guard.rs:76-104`); entry-count and bomb limits enforced at mount and
  counted through `CountingReader` on reads (`lib.rs:26-30,241-247`);
  nesting depth capped at 3 with a dedicated error (`mount.rs:186-188`);
  encrypted entries refuse the whole mount.
- **SAF root scoping**: roots enter the allow-list only via explicit
  `register_root` from the picker path (`saf.rs:321-340`); authority +
  document-id-prefix checks with `/`/`%2F` boundary handling
  (`saf.rs:796-810`); virtual documents rejected *before* any JNI open,
  asserted by call-count in tests (`saf.rs:487-500,1649-1662`).
- **Blocking-pool hygiene (mostly)**: JNI calls, archive indexing/reads/
  repacks and trash IPC run via `spawn_blocking`; `trash` explicitly kept
  off async workers (`local.rs:146-157`).
- **Local backend symlink probity**: `metadata`/`remove` selection use
  `symlink_metadata`, so broken links stay visible and a link-to-dir is
  unlinked, not traversed (`local.rs:100-127,35-45`); vanishing entries
  during `read_dir` are skipped rather than failing the listing
  (`local.rs:90-95`) — the right race tolerance. (`remove_dir_all` itself
  does not follow symlinks and guards TOCTOU on Unix — §8.)
- **Bounded streaming where it exists**: hash reader is fixed 64 KiB
  (`hash/src/lib.rs:167-188`); grep caps reads at `max_file_bytes + 1`
  regardless of reported size (`search/src/lib.rs:321-331`); preview
  bounds are real (1 MiB / 1,000 lines / 64 MiB, `preview/src/lib.rs:14-16`)
  and its never-panic contract is tested.
- **SQL safety**: all rusqlite statements are parameterised; the single
  formatted statement interpolates a compile-time `i32` constant
  (`grants.rs:440-442`); audit tail-read + insert share one lock
  acquisition (`store.rs:269-279`); the pre-M6 migration is transactional
  and idempotent with a real legacy-schema test (`grants.rs:789-874`).
- **Accessibility id discipline**: band invariants are compile-time
  asserted (`a11y/src/lib.rs:98-104`), clamps preserve them by
  construction (`a11y/src/lib.rs:519,528`), and diff semantics (full-tree
  fallback on id-set change) are correct and well tested
  (`a11y/src/lib.rs:284-321,951-1024`).
- **Honest documentation**: the codebase repeatedly documents its own
  limitations accurately (undo shallowness, M4 local-only engines, SAF
  trash degradation in code comments, PDF page-count fiction refused at
  `preview/src/lib.rs:20-22`). Several findings above are "documented in
  prose, still wrong in behaviour" — the prose habit is worth keeping;
  the behaviours need catching up to it.

## 6. Top-10 remediation list (priority order)

| # | Action | Addresses | Effort |
|---|---|---|---|
| 1 | Make `owned_fd_from_jint` an `unsafe fn` returning `Result`, closing on error; audit its one production caller | C-1, U-3/U-4 | S |
| 2 | Fix `scope_matches` traversal: reject/normalise `..` and `.` in grant checks (textual resolution + tests), decide symlink policy | H-1 | S–M |
| 3 | Serialise archive repack+index-install per mount (write mutex); stream repack single-pass per driver | H-5, H-7, M-7 | L |
| 4 | Add `HashMap` side-index to `ArchiveIndex`; stop cloning snapshots per backend op | H-6 | M |
| 5 | Read tar/7z/rar entries by recorded identity (last duplicate), not first name match; add duplicate-name driver tests | H-4 | M |
| 6 | Fix SAF recursive `create_dir` cursor refresh; make `rename` reject cross-parent moves (or copy+delete) and check collisions | H-2, H-3 | S |
| 7 | Replace predictable temp files with `create_new` in private dirs (repack temps + nested mounts); tighten orphan-cleanup pattern to this archive's journals | H-9, H-10, M-4 | M |
| 8 | Route `PendingWrite` commits through `spawn_blocking`; fix the committed-before-success shutdown bug | H-8, M-6 | M |
| 9 | Rebuild child paths in search via `VfsPath::join`; make walk/grep skip-and-report per-entry errors instead of aborting | H-11, M-19 | S–M |
| 10 | Conformance honesty: `seed` must `shutdown()`; run suites against archive + SAF fakes in CI; make suites re-runnable | M-28 | S |

Next tier (start after the above): undo no-op-copy inverses (H-12),
transfer move/copy policy atomicity (M-1, M-17, M-18), SAF JNI call-count
and cancellation-fd ownership (M-13, M-14), tokio `time` feature explicit
in sovera-core (M-25), per-entry read caps (M-8).

## 7. Not verified (needs runtime, device, or out-of-scope reading)

- **No builds or tests were run** (plan constraint). This includes the
  M-25 feature-unification hypothesis (needs isolated
  `cargo build -p sovera-core`), all Windows-only paths
  (`write.rs:116-190` rename retries, `fsync_dir` no-op) and the `rar`
  feature's native `unrar` build. Timing budgets in
  `crates/sovera-*/tests/budget_*.rs` are published-not-gated by design
  and were assessed as code, not as measurements.
- **Android reality**: the JNI adapter in `gui/native` and
  `SafBridge.java` (workstreams 3/8) were not read. Provider behaviours
  assumed from the bridge contract — `renameDocument` same-parent-only
  semantics, create-time auto-renaming on collision, `list` cursor
  completeness — need on-device confirmation; the Rust-side defects
  (discarded returned URI, discarded target parent) stand regardless.
- **Archive codec libraries** (`zip` 9.x, `tar`, `sevenz-rust2`, `xz2`,
  `bzip2`, `zstd`, `flate2`, `unrar_sys`): panic/overflow behaviour on
  malformed inputs was not fuzzed; there are **no fuzz targets anywhere
  in scope** (grep-verified). H-4/M-9/M-10 are reachable with
  hand-craftable inputs, but library-internal robustness is unverified.
- **Race windows** (M-1, M-5, M-17, M-18, H-5's index flip): established
  by interleaving analysis of the cited lines; reproduction needs a
  targeted stress test, particularly to confirm the stale-index
  installation interleaving in H-5.
- **Tokio runtime configuration in the faces** (whether timers are
  enabled for `hooks.rs` timeouts, blocking-pool sizes, `JoinSet` drop
  behaviour under the GUI's runtime flavours) — verified against Tokio
  docs for the primitives (§8), not against the shipping binaries.
- **AccessKit adapter behaviour** for the empty-diff update
  (`a11y/src/lib.rs:296-306` → root info with no nodes): whether
  `accesskit_android` tolerates a nodeless update needs a device/adapter
  check.
- **Performance claims** are algorithmic (complexity, copy counts,
  allocation sites cited per finding); absolute timings need the
  reference-hardware budget runs the test suite already publishes.

## 8. Sources consulted for library facts

- Tokio documentation (via Context7, `/websites/rs_tokio`, docs.rs):
  `tokio::time` requires the `time` feature flag; dropping a
  `spawn_blocking` `JoinHandle` detaches the task and loses its result;
  dropping a `JoinSet` immediately aborts all its tasks.
  <https://docs.rs/tokio/latest/tokio/time/> ·
  <https://docs.rs/tokio/latest/tokio/task/struct.JoinHandle.html> ·
  <https://docs.rs/tokio/latest/tokio/task/struct.JoinSet.html>
- flate2 documentation (via Context7, `/websites/rs_flate2_flate2`):
  `GzDecoder` reads only the first gzip member and "may unexpectedly
  provide partial results" on multi-member files; `MultiGzDecoder` decodes
  all members. <https://docs.rs/flate2/latest/flate2/>
- Rust standard library: `std::fs::remove_dir_all` does not follow
  symbolic links and protects against symlink TOCTOU on Unix;
  `std::fs::copy` opens the destination `O_WRONLY|O_CREAT|O_TRUNC`.
  <https://doc.rust-lang.org/std/fs/fn.remove_dir_all.html> ·
  <https://doc.rust-lang.org/std/fs/fn.copy.html>
- Tokio `fs::copy` documentation: "the async equivalent of
  `std::fs::copy`… will overwrite the contents of to".
  <https://docs.rs/tokio/latest/tokio/fs/fn.copy.html>
