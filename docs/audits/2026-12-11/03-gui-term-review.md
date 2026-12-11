---
date: 2026-12-11
category: episodes
tags: [audit, gui, tui]
status: draft
---

# Workstream 3 — GUI / TUI / CLI / WASM-host faces review

Reviewer: rust-reviewer (subagent, workstream 3). Tree at review:
`main` @ `6cf8f14`, v0.1.0-alpha.5, clean apart from the orchestrator log.
Constraints honoured: static review only (no cargo build/test/clippy, no
app launches), British English, `secrets/` never read, no source edits.

## Scope

Inspected in full (read, not merely grepped):

| Area | Files |
|---|---|
| `gui/app` | `ui/app.slint` (1580 lines), `src/lib.rs`, `src/state.rs`, `src/preview.rs`, `src/i18n.rs`, `src/main.rs`, `build.rs`, `tests/{keys,a11y,a11y_contract,extensions,budgets,snapshot,list_spike}.rs` (skimmed for contract claims) |
| `gui/native` | `src/lib.rs`, `src/desktop.rs`, `src/fallback.rs`, `src/android/{mod,contract,a11y,jni}.rs` |
| `gui/android` (Rust cdylib side only) | `src/lib.rs`, `src/bridge.rs`, `src/mobile.rs`, `src/seams.rs`, `build.rs`; all six `.po` catalogues |
| `crates/sovera-term` | `src/main.rs`, `src/lib.rs`, `src/ext.rs`, `src/archive.rs` incl. test modules |
| `crates/sovera-tui` | `src/{lib,state,keymap,render,engine,error}.rs`, test-file names/claims skimmed |
| `crates/sovera-extwasm` | `src/main.rs`, `src/guest.rs`, `tests/{budgets,companion}.rs` (structure) |

Cross-crate reads limited to consumer contracts: `sovera-a11y` node-id
bands and `tree_for_snapshot`, `sovera-vfs` `VfsPath::parse` and SAF caps,
`sovera-core` `Session::list`, `sovera-ext` protocol frame helpers
(flush/caps/seq). Workstreams 2, 4 and 8 own those crates' internals; where
a finding depends on them it is cross-referenced, not re-litigated.

## Method

- Line-by-line static read of every in-scope production file; targeted
  greps for `unsafe`, `panic!`/`unwrap`/`expect`, locks, channels, blocking
  calls, and dead wiring (e.g. who calls `drain_ext_actions`,
  `apply_locale`, `GuiAction::Search`).
- i18n inventory cross-checked mechanically over the text: all `@tr(...)`
  msgids in `app.slint` vs `docs/i18n-strings.md` vs each `.po` catalogue,
  placeholder (`{}`) parity per locale, and Rust-face literal counts
  recomputed with the freeze script's counting rule. This is text
  inspection, not a build or test run.
- Library facts verified against versioned official docs and cited inline:
  Slint 1.19.1 `select_bundled_translation` (docs.rs), ratatui 0.30 `List`
  statefulness (docs.rs), jni 0.21.1 `JObject` drop/`from_raw` contract
  (docs.rs, pinned version), wasmtime 51.0.0 `Error::downcast_ref`
  (docs.rs). One web search failed (HTTP 402); the wasmtime cache trust
  question is therefore recorded as not verified rather than guessed.

## Severity summary

| Severity | Count |
|---|---|
| Critical | 2 |
| High | 17 |
| Medium | 32 |
| Low / Info | 11 |

Verdict: **Block.** The Criticals are in the TUI (blind destructive dialogs
in picker mode; marks that silently re-point at different files). The Highs
cluster on three themes: work performed synchronously on UI/event threads,
controls that are wired to state nobody renders (or never wired at all),
and consent/exit-code contracts that say one thing and do another.

---

## Findings

### Critical

#### C-1. Picker mode runs invisible destructive dialogs — blind permanent deletion is reachable

`sovera pick` renders only a list and a static hint (`render.rs:26-29`
returns before any dialog/input rendering; `render_picker` 176-214 draws
neither dialogs nor the status line). But the picker runs the full normal
keymap with almost no gating: only the extensions panel is refused
(`lib.rs:1322-1329`). In picker mode the user can still press `x`
(permanent-delete confirm, `lib.rs:294,1391-1427`), `r` (batch-rename
dialog, `291,1124-1157`), `a` (create-directory input, `292,697-703`) or
`?` (help) — every one of these opens state that is never drawn, while
`y`/`Enter` in the hidden confirm dialog executes `RemoveMode::Permanent`
(`1405-1422`). The status line that would explain anything is also not
rendered in picker mode. A scripted picker that can be driven into
permanent deletion by keys the user cannot see is a data-loss hazard, not
a cosmetic gap.

#### C-2. TUI marks are bare view indices and survive re-sorting/re-filtering — destructive ops can hit the wrong files

Marks are `BTreeSet<usize>` indices into the *visible* list
(`state.rs:126-127`). `apply_view` retains marks by index after the view
changes (`state.rs:234-239`: clamp + `retain(index < len)`), with no
remapping to entry identity. Three ordinary operations change the view
without clearing marks: sorting (`lib.rs:920-941`), toggling hidden files
(`296-304`), and live filtering (every keystroke, `705-715`). After any of
them, the same index denotes a different file, and `selected_paths`
(`224-236`) — the feed for paste, trash, permanent delete and batch
rename — acts on the wrong paths with no warning. Example: mark entry 2,
press `.` to show dotfiles, press `x`, confirm: a file that shifted to
index 2 is permanently deleted instead of the marked one. Marks must be
rebased on view changes or cleared; retaining by position is unsafe.

### High

#### H-1. `sovera ext install` grants every capability unconditionally; `--yes-grant-all` is ignored

`install_with` discards the consent flag (`ext.rs:424`: `let _ = grant_all;`
with the comment "grants always follow the printed list") and then always
grants the full manifest (`444`). Contrast both registry paths, which
install nothing without the flag (`813`, `929`), and `ext update`, which
honours it (`600`). The clap help presents `--yes-grant-all` as "the
scripted consent flag for that grant step" (`main.rs:336-338`), so a user
reasonably expects install without the flag to grant nothing. Instead,
installing an untrusted local extension silently persists `fs.write` /
`net.fetch` grants in `state.db` and enables the extension. Printing a
list to a non-interactive stdout is not consent. (Sandbox depth is
workstream 4's remit; the consent contract of this face is broken here.)

#### H-2. Directory listing and preview I/O run synchronously on the UI thread (desktop and Android)

Desktop: every `refresh_ui` call builds a fresh current-thread Tokio
runtime and `block_on`s a full listing (`preview.rs:80-91`, called from
`lib.rs:658-662`), then synchronously reads a preview head for the
selection (`lib.rs:684-692`). `refresh_ui` runs after *every* callback,
including selection changes and palette toggles (`439-509`). Android is
the same pattern with a new runtime per listing (`mobile.rs:411-431`),
reached from every tap/select/long-press via `refresh` (`195-237`,
`274-288`) and from the command pump while holding the `GuiApp` lock
(`mobile.rs:157-172`). A slow filesystem (FUSE, NFS, SAF provider over
Binder) freezes the event loop for the duration, with no timeout,
cancellation or stale-result discarding. The desktop extension manager is
also opened (two SQLite connections) on the UI thread at startup
(`lib.rs:298,341-371`) and drained synchronously under the state lock
(`406-430`).

#### H-3. Desktop palette "Open file…", "Pick folder…" and "Save preview…" do not do what they claim

Picking a file only writes the path into the (invisible, see H-9) status
line — nothing is opened (`lib.rs:618-621`). "Save preview…" obtains a
path from the native save dialog and reports `Preview saved: {path}`
without writing any bytes; there is no file write anywhere in the GUI
faces (grep-verified). A success message for an action that never
happened is a correctness defect users will trust.

#### H-4. JNI entry points in `gui/native/src/android/jni.rs` do not `catch_unwind` — a Rust panic crosses into the JVM

The a11y module states the house rule correctly: "No Rust unwind may cross
the `extern "system"` boundary (that is UB)" and wraps its entry in
`catch_unwind` (`a11y.rs:12-15,247`). The four SAF/attach entries do not:
`nativeAttach` (917-934), `nativeOnSafResult` (965-1013),
`nativeOnSafPermissions` (1015-1034), `nativeOnSafFailure` (1036-1057)
call fallible conversion and facade code (string conversions, `Vec`
allocation sized by a Java array length at `269`, the Android facade's
enqueue path) with no unwind guard. One panic there is process-fatal UB
rather than a logged failure. The guard exists in this codebase; it is
simply not applied uniformly.

#### H-5. TUI transfers and mutations freeze the UI; transfer cancellation is unreachable while a transfer runs

`start_transfer` joins a worker thread synchronously
(`engine.rs:148-166` via `thread::scope`), so the event loop (`lib.rs:
1523-1533`) cannot process keys — including the transfer dialog's own
`c` cancel (`1253-1257`) — until the whole copy finishes. Progress
snapshots are collected (`engine.rs:154-158`) but only rendered
afterwards, defeating their purpose. Paste/delete/rename have the same
join-in-`handle_key` shape (`engine.rs:105-121`). In raw mode Ctrl-C is a
key event, not a signal, so a wedged copy (hung FUSE/provider) leaves a
frozen UI whose only exits are killing the process — which also skips
terminal restore (see M-21). The dialog advertises "c: cancel" for a
state in which cancel cannot be delivered.

#### H-6. TUI lists never scroll: cursor can leave the viewport invisibly

All lists render stateless `List::new(items)` / `Table` with no
`ListState` anywhere in the crate (grep-verified): pane list
(`render.rs:172`), picker (`209`), palette (`395`), extensions (`471`),
rename/transfer tables (`280,354`). Per ratatui 0.30 docs, scrolling to a
selection is precisely what the stateful `ListState` path provides;
stateless rendering always starts at item 0. Move the cursor past one
screenful (or `G` in a large directory) and the selected row is simply not
drawn —navigation continues blind. The reversed-style cursor exists only
within the first page.

#### H-7. The TUI extensions panel is disconnected in the shipped binary

`TuiApp` queues `ExtAction`s for "the embedding face" to drain
(`lib.rs:60-75,219-221`) and expects the face to seed the snapshot via
`set_extensions` (`209-211`). No face does either: grep finds no caller of
`drain_ext_actions` or of TUI `set_extensions` outside definitions and
tests, and `run_app` — the loop the binary actually runs — neither seeds
nor drains (`1502-1541`), while `launch_tui` in `sovera-term` just calls
`sovera_tui::run` (`main.rs:647-653`). Result: the panel always opens
empty ("no extensions installed") in the product, and even for a
hypothetical embedder that seeded it, toggles/removals would queue
forever and evaporate at quit while the status line reported success.

#### H-8. Desktop search and palette filtering are dead; fixing the wiring exposes a latent index bug

The desktop search `LineEdit` has no `edited`/`accepted` handler
(`app.slint:338-341`; likewise the palette field, `746-750`), and the only
producer of `GuiAction::Search` passes the state's own stale query back
to itself (`lib.rs:610-613`). `app.search` therefore never changes in
production, so palette results are permanently unfiltered
(`lib.rs:701-706`) and the search box does nothing at all. Compounding:
results are shipped to Slint as bare strings, losing their original
indices, and a click sends the *filtered* position back as
`palette:{index}`, which Rust maps into the unfiltered
`PALETTE_COMMANDS` table (`554-560`) — the moment filtering is wired up,
clicking a filtered result runs the wrong command. Keyboard support is
also absent despite the hint text: the overlay handles only Escape
(`app.slint:770-776`) while advertising "↑↓ navigate ↵ run" (`763-767`).

#### H-9. The desktop face never displays the status text

`AppWindow.status` is set from Rust on every snapshot (`lib.rs:265`) but
bound to no element: the only `.slint` uses are the declarations (`991`)
and the mobile concatenation (`1572`); the desktop `StatusBar` shows
item-count/selection-size/free-space only (`618-647`). Every
`Cannot open…`, `Extension enabled:…`, listing warning and dialog
confirmation the Rust state machine produces is invisible on desktop
(it reaches the canonical a11y snapshot, but sighted desktop users see
nothing). Several findings below (H-3) are made worse by this.

#### H-10. Android never applies a locale — the mobile face is always English

`run_gui` selects the bundled catalogue after creating the first
component (`lib.rs:285-293`), which matches Slint 1.19.1's documented
requirement (docs.rs `slint::select_bundled_translation`). `run_mobile`
creates `MobileWindow` and goes straight to wiring and `ui.run()` with no
`apply_locale`/`resolve_locale` call anywhere in `gui/android` (grep-
verified). The five shipped catalogues are dead code on Android.

#### H-11. All Rust-produced user-visible strings bypass localisation (systemic i18n gap)

The frozen inventory covers `.slint` `@tr` strings only (verified complete,
see Positive controls). Everything Rust feeds into properties is hardcoded
English: status sentences (`state.rs:145-149,161-175,218-337`), the 14
palette command names (`lib.rs:234-249`), view labels
(`state.rs:32-38`), kind/preview labels (`preview.rs:59-71,110-130`),
`"{n} items"`, `"Pane {n}"`, `"Selected: …"`, `"Modified:/Size:"`
(`lib.rs:674-692`), canonical a11y dialog labels (`lib.rs:130-136`), and
on Android `NO_FOLDER_HINT` (`bridge.rs:56`) and listing statuses
(`mobile.rs:458-465`). A `de`/`fr`/`es`/`zh-CN` desktop user gets a
mixed-language UI: chrome translated, all dynamic text English. The
freeze counts (868/222/285, verified exact) freeze this state in place;
they do not make it translated.

#### H-12. Mobile preview tap, mobile search-accept and desktop sidebar sections open bare names as new roots

Tapping the mobile preview calls `request-open(root.preview-name)` — a
bare entry name (`app.slint:1515`); accepting the mobile search field
sends the typed query as a path to open (`1537-1540`); sidebar buttons
send section identifiers like `"Desktop"`/`"Downloads"`/`"Camera"`
(`240-277` via `1051`). `GuiApp` applies `Open` verbatim after
`VfsPath::parse`, which accepts relative paths (`state.rs:212-216`;
`sovera-vfs/path.rs:156-158`), so each of these replaces the browsing
root with a relative name resolved against the process CWD — on Android,
a path that then fails to list and strands the user. The bridge's a11y
path shows the correct pattern (join root + label, `bridge.rs:394-396`);
the Slint callers do not. (The GUI test enshrines relative-Open semantics,
`tests/keys.rs` `open_and_select_update_the_snapshot`, which is precisely
why callers must join.)

#### H-13. Mobile list is non-virtualised and unbounded

Rows render in a `ScrollView` + `VerticalLayout` (`app.slint:1410-1422`),
which instantiates every row component (plus a `Timer` per row,
`1191-1203`), and the listing feeding it has no cap: `listing_for`
returns the full `read_dir` (`mobile.rs:409-439`), `Session::list` is a
pass-through (`sovera-core/src/lib.rs:166-172`), and no list limit exists
in the SAF backend either (grep-verified). A five-figure directory means
five figures of live components, rebuilt on each refresh — and refresh
runs on every tap (H-2). Desktop correctly uses `ListView` (`app.slint:
507-514`).

#### H-14. Archive extraction loads each entry fully into memory with no size bound

`run_archive_extract` `read_to_end`s every file into a `Vec` before
writing (`archive.rs:208-225`). A small compressed archive can therefore
demand gigabytes of RAM (classic zip-bomb shape) and abort the process
long before any progress is reported; `entry.size` is available but never
checked against a limit. Extraction should stream to disk (and ideally
enforce a total-bytes budget) instead of buffering per file.

#### H-15. CLI reports failure in-band but exits 0: mutations, hash-verify and `verify`; `doctor` also succeeds when the companion is absent

`perform_plan` returns `Ok` even when the journal contains failures
(`sovera-term/lib.rs:824-858`): `cp`/`mv`/`rm`/`mkdir`/`rename` exit 0
with `FAIL` lines in the output. `run_hash --verify` mismatch and
`run_verify` FAIL/MISSING likewise return `Ok` (`1059-1079`, `1143-1165`).
Scripts and `set -e` pipelines cannot detect these failures from the
status, contradicting the exit-code table's purpose (`78-87`). Similarly
`sovera doctor` exits 0 with `wasm_host: absent` (`ext.rs:1036-1050`),
so it cannot be used as a gate.

#### H-16. Android a11y tree construction performs a full synchronous listing on the UI thread, under locks

`build_tree` locks the `GuiApp` controller, then calls
`mobile::entries_for`, which performs the entire runtime-`block_on`
listing (`bridge.rs:369-379`; `mobile.rs:409-454`). This runs inside
AccessKit's `update_if_active` factory while `AndroidA11yHost::update`
holds the adapter mutex (`a11y.rs:162-174`), i.e. TalkBack traversal
triggers a directory listing on the UI thread, serialised against every
UI callback waiting on the same controller lock. The doc comment claiming
`entries_for` "runs off the UI thread" (`mobile.rs:441-444`) is directly
contradicted by its only call site (`bridge.rs:368`: "Called by AccessKit
on the UI thread only"). The visible face and the a11y tree maintain two
independent listings of the same directory per refresh cycle.

#### H-17. WASM companion resource limits are thinner than the protocol implies

Three gaps in `sovera-extwasm`: (a) no `Store` memory/resource limiter is
installed — only the epoch deadline (`guest.rs:229-230`) — so a guest may
grow memory to wasm limits per invoke; the module cache is an unbounded
`HashMap` that retains every distinct compilation for the life of the
process (`139,299-308`), and `load_module` `fs::read`s the guest file
with no size pre-check (`288`). (b) While awaiting a host-call reply the
companion blocks in `read_host_call_result_frame_std` with no timer of
its own (`main.rs:228-236`); the 5 s budget is only re-checked at round
boundaries (`172-176`), so the documented backstop is entirely "the host
kills us" — true, but a wedged host wedges the companion with it.
(c) Capture pipes are correctly bounded (16 MiB/1 MiB, `guest.rs:56-58`),
which combined with (a) means the epoch deadline is the only thing
stopping a guest that writes forever into a full pipe (acknowledged at
`guest.rs:34-36`). For a sandbox host these are the load-bearing limits;
they should not rest on a single mechanism.

### Medium

#### M-1. F7 "next-pane" does not switch the browsing root; Pro mode's second pane is a hardcoded mirror

`dispatch("next-pane")` advances `active_tab` but leaves `root` pointing
at the previous tab's directory (`lib.rs:592-596`), unlike the tab-click
path which syncs root (`490-509`). In the Slint tree the second Pro pane
is pinned to `active-tab: 0; selected: 0` in both orientations
(`app.slint:676-677,693-694`), so F7 visibly does nothing to either pane.
Both panes also duplicate the entire file list in the accessibility tree
with identical labels.

#### M-2. Selection index is never clamped in the GUI state machine

`GuiAction::Select` stores any `usize` (`state.rs:269-272`); keyboard
`j` increments without bound (`lib.rs:597`). The snapshot can therefore
report `selected = 9999` for a 3-row directory, no row renders selected,
status announces a phantom row, and Enter falls back to re-opening the
root (`lib.rs:643-650`). Clamp at dispatch against the known row count
(the face knows it; `GuiApp` alone does not).

#### M-3. Mobile tabs are a stub: single-entry tab model, unclamped Slint-side active tab, stale rows after tab change

`refresh` always installs a one-element tabs model (`mobile.rs:229-231`,
acknowledged in `app.slint:1362-1364`), so the tab strip can never
appear. Swipe sends `request-tab(active-tab + 1)` unbounded
(`app.slint:1400-1406`); the handler copies it unchecked into the Slint
property (`mobile.rs:298`) while `GuiApp` state is untouched, diverging
the two. The tab handler also skips `refresh` entirely (snapshot only,
`309`), so a successful tab open leaves the previous directory's rows on
screen.

#### M-4. GUI marks and (on mobile) modified times are never rendered

Both row builders hardcode `marked: false` (`preview.rs:102`,
`mobile.rs:475`), so long-press marks (`app.slint:1419` →
`mobile.rs:317-321`) have no visual existence on either face; mobile rows
additionally hardcode `modified: "—"` (`mobile.rs:472`), discarding data
the platform layer fetched. The state machine supports marks faithfully;
the faces throw them away.

#### M-5. Dead buttons: mobile palette/help/extensions and desktop palette keyboard operation

The mobile palette button fires `"palette"` (`app.slint:1334`) but mobile
`dispatch` has no such arm — it falls into the silent catch-all
(`mobile.rs:340-367`) — and `MobileWindow` has no palette/help overlays
at all. Desktop help/extensions work, but the palette's advertised
keyboard operation does not exist (H-8). Controls that silently do
nothing are worse than absent controls.

#### M-6. Android a11y validation drops every non-row intent (Tab dismiss, Dialog dismiss, List activate)

`validated_a11y_action` requires a row index before delegating
(`seams.rs:122-137`), so canonical intents the desktop mapping supports
(`lib.rs:206-224`: Dismiss on Tab → close tab, Dismiss on Dialog, Activate
on List) all become `None` on Android. TalkBack users cannot close a tab
or dismiss a dialog. The two platforms implement different subsets of the
same canonical contract.

#### M-7. SAF capability envelope only ever grows, including across revocation

`restored_caps` merges into the current envelope (`seams.rs:217-221`) and
the permissions handler rebuilds with that merged result
(`bridge.rs:504-505`); `merge_saf_caps` is monotonic by design (`189-195`).
After a write-capable root is revoked while a read-only root remains,
`caps.write` stays true session-wide, so the backend claims write for
roots never granted it. The provider still enforces the real grant per
operation (the comment at `seams.rs:213-215` leans on this), but the
envelope the VFS layer trusts is wrong, and every future consumer of
`SafCaps` inherits the overclaim.

#### M-8. `read_grant_flags` can return with a JNI exception still pending

On both error paths the function returns an empty `Vec` without clearing
the exception that `get_array_length` / `get_int_array_region` just
raised (`jni.rs:945-959`). Every other helper in this file clears before
returning precisely because a pending exception on return-to-Java or
thread-detach aborts in ART (see `load_app_class`, `pending_exception`).
This one path missed the discipline.

#### M-9. Unknown SAF failure codes are silently coerced to `OpenDocument`

`nativeOnSafFailure` maps any unrecognised request code to
`OpenDocument` (`jni.rs:1044-1045`), contradicting SAF-2 as stated in the
contract ("Unknown codes are rejected rather than guessed",
`contract.rs:85-86`) — and the success path in the same file does reject
(`975-977`). Failures get misattributed to the wrong request kind and the
auto-pick consumption logic keys off the kind (`bridge.rs:590-594`).

#### M-10. The "exactly two unsafe sites" accounting is stale in four places

`android/mod.rs:6-12`, `gui/native/src/lib.rs:31-33`, `a11y.rs:17-18` and
`gui/android/src/seams.rs:6-8` all assert two (or three, counting the VFS
site) sanctioned unsafe sites. The promotion path added a third block in
this crate (`jni.rs:688`, self-labelled "site 1b"). The block itself is
well justified; the invariant documents that future auditors and
`#![deny(unsafe_code)]` exceptions rely on are now wrong. Safety
accounting should be mechanically checkable (e.g. a test that greps for
`unsafe {` blocks) or the claims softened.

#### M-11. Raw Activity pointer can go stale across recreation (promotion window)

`RAW_ACTIVITY` is cleared only after a successful promotion
(`jni.rs:712`); between Activity destruction and the next
`set_java_activity_from_ptr`, `attach_java_bridge`/`request_open_tree`
will `NewGlobalRef` through a pointer whose owning global ref may already
have been deleted by `android_activity` (`646-657,768-776,841-849`).
The ordering in `android_main` (supply before attach, `lib.rs:66-73`)
mostly closes this, but the stale-pointer window exists on the
detach/recreate path and `RAW_VM` is never cleared at all (`667`).
Separately, the `JObject::from_raw` use passes an android-activity-owned
*global* ref where jni 0.21.1's safety contract speaks of local
references with no other representing wrapper (docs.rs jni 0.21.1,
`JObject::from_raw`). Verified mitigating fact: `JObject` has no `Drop`
impl in 0.21.1, so no double-delete is possible — hence Medium, not High.
The contract wording should be corrected to state the actual invariant
(non-owning view + `NewGlobalRef`), as the comment at `679-687` attempts.

#### M-12. CLI panics on broken pipe

Output goes through `print!`/`println!` (`main.rs:674,687`), which panic
on EPIPE. `sovera ls /big | head -1` or a JSON consumer closing early
produces a panic message and non-contract exit behaviour instead of a
quiet `Io` mapping. CLI faces should write to a locked stdout with
`write!` and map errors through the exit table.

#### M-13. Bare `sovera` launches the TUI when stdout is redirected

The no-subcommand dispatch checks only `stdin().is_terminal()`
(`main.rs:510-516`). In a terminal with stdout redirected to a file or
pipe it enters the alternate-screen UI writing escape codes into the
redirected stream and reading keys from the terminal. The check should
require both ends to be terminals (the explicit `tui` subcommand
similarly never checks, relying on raw-mode setup to fail).

#### M-14. CLI commands buffer entire outputs in memory and abort on the first unreadable subtree

Every `run_*` builds one `String` (`sovera-term/lib.rs:632,691` and
throughout) — no streaming for `find`/`grep`/`tree`/`du` over large
trees, and on error all collected output is discarded. `tree`/`du`
propagate the first subdir error (`361`, `520`), so one permission-denied
directory fails the whole command with no partial results (documented,
but hostile operationally). Together with H-12 this makes the long-tail
behaviour of the CLI the "all or nothing, in RAM" shape.

#### M-15. JSON output shapes are inconsistent across commands

Most commands use the `{schema_version, command, dry_run, result}`
envelope (`sovera-term/lib.rs:230-254`). `ls` emits a bare
`{schema_version, root, entries}` (`164-205`) and `doctor` a bare flat
report (`ext.rs:966-977,1041-1042`). Each is documented in its own
rustdoc, so this is not a hidden bug — but consumers must special-case
two of the oldest commands, and `schema_version` sits at a different
depth. Pick one envelope before the schema ossifies.

#### M-16. Archive extraction: lexical-only containment, partial results on late errors, silent overwrites

`safe_join` is purely lexical (`archive.rs:83-103`, good as far as it
goes), but writes then follow symlinks: if the destination tree already
contains a planted symlink to `/`, `create_dir_all`/`fs::write` happily
write through it outside the destination (entries from the archive
itself cannot be symlinks — those are skipped at `226` — so the hole
needs a pre-seeded dest, hence Medium). Conversely a late `safe_join`
failure mid-loop (`202`) aborts with a partially extracted tree and no
summary. Existing destination files are truncated without any conflict
policy (`221`), unlike the `cp`/`mv` policy machinery one module over.

#### M-17. Extwasm classifies guest exits by substring-matching error text

Exit status is recovered by searching the formatted anyhow chain for
`"Exited with i32 exit status "` (`guest.rs:421-432`), and timeouts by
looking for `"epoch"`/`"wasm trap: interrupt"` substrings (`410-413`).
The crate pins wasmtime 51, which bounds the blast radius, but any
wasmtime rewording silently breaks protocol v2 (exit 99 misread as trap)
or the exact-`"timeout"` wire contract. wasmtime 51's `Error` exposes
typed `downcast_ref` (docs.rs wasmtime 51.0.0 `Error`), so a typed
extraction — or at minimum a version-pinned regression test constructing
each shape — should replace string matching.

#### M-18. Three of four TUI keymap presets have no Quit binding

Only vi binds `q` to `Verb::Quit` (`keymap.rs:353`); emacs-lite, windows
and macos presets omit it, and Escape maps to `Verb::Cancel`, which in
Normal mode merely clears state (`lib.rs:176-178,1429-1445`). Raw mode
means Ctrl-C arrives as a key, not a signal — there is no guaranteed exit
key in those presets short of knowing `:q`. A TUI must always have a
documented way out.

#### M-19. Picker selection semantics are indirect and partly invisible

In picker mode, marks are not rendered (no mark glyph in
`render_picker`, `render.rs:191-209`) even though `selected_paths`
returns marks preferentially (`lib.rs:224-236`). Pressing Enter on a
directory navigates and clears marks (`447-448`; `load_dir` clears at
`507`) rather than selecting the directory, so `--multi` users must infer
that Enter-on-a-file is the commit gesture. With `--dir`, Enter on a file
exits the picker immediately and the directory filter then discards the
result, yielding an empty selection indistinguishable from cancellation
at the CLI (`lib.rs:444-446,1491-1499`; `main.rs:671-678`).

#### M-20. Frecency ranking is dead: the counters are never incremented

`AppState::frecency` is read in `open_palette` (`lib.rs:950-955`) but no
code anywhere inserts into it (grep-verified). The `z` verb and
`:frecency` therefore sort by a constant zero and then by name — a
permanent placebo feature visible in the help text.

#### M-21. TUI event loop: terminal restore is skipped on panic; resize/mouse/paste events are dropped silently

`run_app` restores raw mode/alternate screen only on the non-panic path
(`lib.rs:1518-1540`); a panic in draw/handle unwinds past restoration,
leaving the user's terminal in raw mode. There is no panic hook. Non-key
events (resize *is* handled implicitly by redraw, but mouse and bracketed
paste are ignored) fall through the loop unremarked — paste into the
command bar does nothing, which users will read as a hang.

#### M-22. TUI one-line editors have no caret and no editing keys

`render_state` never calls `frame.set_cursor`, so Input/Command/palette
typing is blind; `Paragraph` truncates at the right edge, so once the
text exceeds the width the *end* (where typing happens) is off-screen
(`render.rs:372-375,490-511`). `handle_input`/`handle_command` support
only append and Backspace-at-end (`lib.rs:357-395`): no cursor movement,
Home/End, word deletion, or Ctrl-U/W/U-line conventions.

#### M-23. TUI help overlay documents the wrong keymap and a nonexistent command

The help text is hardcoded vi bindings regardless of the active preset
(`render.rs:400-409`), so emacs/windows/macos users are taught keys that
do nothing in their preset. It also instructs `:ext` for extensions
(`407`), but `commit_command` accepts only `"extensions"` (`lib.rs:894`);
`:ext` falls through to fuzzy filename jumping. Help that misdirects is
worse than no help.

#### M-24. Transfer per-row failure attribution is substring guessing

Row states are derived by checking whether any failure message
*contains* the row's source path (`lib.rs:1286-1294`). A failure for
`/data/b` also taints `/data/b2`, and failures whose messages omit the
full path mark rows `Done`. The aggregate counts from the report are
right; the per-row display can be wrong in both directions.

#### M-25. Rename validation checks a trimmed name but executes the untrimmed one; `..` and backslash pass

Batch rename validates `row.new_name.trim()` but builds paths from the
raw `new_name` (`lib.rs:1164-1190`): `" foo "` validates and is created
with spaces, while conflict flags were computed pre-trim. Neither the
batch dialog (`1166`) nor single rename (`778`) rejects `".."` or
backslash separators (the CLI checksum verifier rejects `ParentDir`
properly at `sovera-term/lib.rs:1119-1123` — the TUI should reuse that
discipline). The engine may catch some of these downstream, but the
face's own validation is not the guard it appears to be.

#### M-26. Global-hotkey listener: 50 ms poll loop, leaked manager, silent callback panics, unfocused key theft

The listener thread polls `try_recv` + `sleep(50ms)` forever
(`desktop.rs:129-146`): one event per 50 ms maximum, constant wakeups,
and if the channel disconnects it loops uselessly at 20 Hz for the life
of the process. The manager is `Box::leak`ed (`126`, documented). Callback
panics are swallowed by `catch_unwind` with no log (`142`). And the
registered set includes system-wide Ctrl+K and a bare F8 (`89-104`):
while SOVERA runs, F8 toggles its theme even when another application has
focus. Global by design per ADR-0012 notes, but bare-function-key capture
deserves an explicit product decision, not a default.

#### M-27. Android command pump busy-loops at 16 ms and re-resolves the default root over JNI per permissions command

The pump timer fires every 16 ms forever (`mobile.rs:152`), each tick
cloning the roots set (`bridge.rs:195`) and probing atomics — a permanent
60 Hz wakeup on a battery device just to watch an empty queue. Worse,
`apply_command(SafPermissions)` calls `resolve_default_root()` (a
synchronous JNI round-trip to `defaultRootPath`) inline, twice on some
paths (`bridge.rs:518-519`), on the UI thread. Prefer an event-driven
wake (self-pipe/`invoke_from_event_loop` from the facade) and cache the
default root at install time.

#### M-28. Lock-poison handling is inconsistent and mostly silent

GUI callbacks drop the user's action with no log when the controller
mutex is poisoned (`lib.rs:447,467,482,497,537`; `mobile.rs:249,266,282,
303`), while startup maps poison to a fatal error (`lib.rs:300-302`).
Android side, a poisoned `saf` RwLock makes `backend()` return `None`
and `rebuild_saf_backend` silently skip installation (`bridge.rs:119-124,
144-146`), and `mobile::install_saf_backend` silently drops the install
on a poisoned slot (`mobile.rs:71-75`) — leaving the *previous* backend
(potentially with revoked roots) in place. Poison requires a prior panic,
so reachability is low; but when it happens the failure mode is silent
wrong behaviour in exactly the component (revocation) where silence is
worst. Contrast the native crate, which consistently recovers via
`into_inner()` and continues.

#### M-29. Failed navigations still replace pane content (TUI) / desktop listing errors masquerade as empty folders

`load_dir` installs the new root, clears selection/marks/filter and
empties the listing even when `list_dir` failed (`lib.rs:486-514`);
`refresh` likewise wipes `all_entries` on transient errors (`522-531`). A
NFS hiccup during refresh presents as an empty directory and loses the
user's place. Desktop `rows_for` compounds this by mapping every error
to an empty model with no status (`preview.rs:76-91`) — "This folder is
empty" on a missing mount — while Android deliberately surfaces
`Cannot list …` (`mobile.rs:195-219`). Desktop should adopt the Android
behaviour.

#### M-30. GUI extension mirror flips optimistically and stays flipped when no manager exists

With no manager (store unavailable), drained commands are logged to
stderr and dropped, but the mirror keeps the optimistic state forever
(`lib.rs:406-430`); on Android the same mirror-only behaviour is by
design (ADR-0017 D5) but the panel is not even drawn on mobile, while the
snapshot still reports the flipped state to a11y. Users (and screen
readers) are told an extension is enabled that will never load.

#### M-31. Non-UTF-8 filenames are mangled at the TUI engine boundary, corrupting later operations

`engine::list_dir` converts names with `to_string_lossy` (`engine.rs:33`)
and that mangled string becomes the entry's identity: `join_path` then
constructs paths containing U+FFFD, so rename/delete/copy target a
nonexistent (or worse, coincidentally existing) path. The GUI faces
inherit `Entry.name: String` from the backend layer (workstream 2's
domain), but the TUI owns this conversion and its consequences for
mutation planning. At minimum, entries whose names were lossy should be
marked non-operable rather than silently retargeted.

#### M-32. Clipboard is discarded after partially-failed paste

`paste` clears the clipboard and cut flag unconditionally after execution,
including when operations failed (`lib.rs:655-664`): cut items that
failed to move vanish from the clipboard (sources remain in place, but
the user's pending operation is lost without distinction). Retain failed
sources, or report which items were dropped.

### Low / Info

#### L-1. `parse_colour` slices strings at fixed byte offsets (unreachable today)

`digits[0..2]` etc. (`lib.rs:748-756`, duplicated `mobile.rs:507-516`)
would panic on a 6-byte multibyte string straddling an offset. Inputs are
internal hex constants only (`theme_tokens`), so this is latent; use
`get(..)` ranges or parse bytes when next touched.

#### L-2. Build script watches an env var it never reads, and a directory for rerun purposes

`build.rs:20` declares `rerun-if-env-changed=SOVERA_GUI_LANG` while the
module doc states no build-time env is read — spurious rebuilds.
`rerun-if-changed=locales` (19) tracks the directory entry, not
recursively the `.po` file contents; catalogue edits may not reliably
trigger recompilation in incremental builds.

#### L-3. Extwasm: `std::env::args()` panics on non-UTF-8 argv; `ext_id` is logged unsanitised

`entry()` iterates `std::env::args()` which panics on invalid Unicode
arguments (`main.rs:65`) — the host launches it, so reachability is
theoretical, but exit behaviour would be a panic rather than the stable
exit 7. The invoke log line embeds `ext_id` verbatim (`162-165`); a
newline in an id forges log lines. Both are trusted-caller issues; note
and move on.

#### L-4. Human-readable CLI output is not safe for exotic filenames

Names containing `\n` or `\t` are emitted raw by `ls` and `find`
(`sovera-term/lib.rs:208-224,645-650`), breaking line-based parsing and
terminal display. JSON modes are safe. Consider quoting control
characters in human mode or documenting the limitation.

#### L-5. `hash --verify` matches expectations by bare basename only

Comparison keys on `file_name` alone (`sovera-term/lib.rs:1040-1057`):
two same-named files in different directories match the same entry, and
an entry with no name match yields *no* status (field absent) rather
than a mismatch — consumers cannot distinguish "not checked" from "ok"
by status alone in human mode.

#### L-6. Manifest `entry` path is trusted by the CLI installer face

`require_entry_file` joins `manifest.entry` unchecked (`ext.rs:291-300`)
— an absolute entry escapes `src_dir` via `Path::join` semantics — and
`entry_of`'s disk fallback rejects `/`/`\`/NUL in the id but not `".."`,
so `root.join("..").join("sovera.toml")` is reachable (`267-271`).
Manifest validation lives in `sovera-ext` (workstream 2/4); this face
should not assume it. Impact limited to local info disclosure of the
entry *name*.

#### L-7. Per-keystroke full-listing clones in the TUI filter path

`apply_view` clones every visible `Entry` (owned strings included) on
each call (`state.rs:218-239`), and live filtering calls it per typed
character. Harmless at hundreds of entries; at the 100k-entry budget
scale it is a needless allocation storm on the input path. (The budgets
test measures construction, not filtering — `tests/budgets.rs`.)

#### L-8. Dead seam surface in `gui/android`

`install_a11y_injector`/`inject_a11y`/`register_saf_host`/`request_saf`
(`seams.rs:282-369`) are `OnceLock` seams nothing installs; the real
wiring goes through `configure_a11y` directly. Likewise `bridge::install`
registers the SAF backend into a temporary registry that is immediately
dropped (`bridge.rs:308-311`). Dead flexibility invites future misuse;
delete or wire.

#### L-9. Command-bar fallbacks lie: `:w` claims "Written", unknown commands fuzzy-jump, bad sort keys claim success

`:w`/`:write` sets status `"Written"` without doing anything
(`lib.rs:881`); an unrecognised command head fuzzy-matches a *filename*
and jumps to it instead of reporting an unknown command (`900-914`), so
`:writ` does not even reach the fake "Written"; `sort` with an
unrecognised key silently sorts by name while announcing
`Sorted by {key}` (`920-941`). Vim-shaped muscle memory is actively
betrayed three different ways.

#### L-10. Unknown GUI command strings are silently ignored at both dispatch sites

Desktop `dispatch` ends in `_ => {}` (`lib.rs:637`) and mobile likewise
(`mobile.rs:366`); a malformed `palette:N` also defaults to command 0
(Open) on parse failure (`lib.rs:555`). A debug log line would make
Slint/Rust contract drift visible in development instead of presenting
as "clicked, nothing happened".

#### L-11. `doctor` companion probe is always-true on non-Unix and sibling-only in effect

`is_executable_file` returns `true` for any regular file off Unix
(`ext.rs:1009-1012`), so on Windows a stray non-executable
`sovera-extwasm.exe` sibling reports "available". The `$SOVERA_EXTWASM`
override path exists and is honoured (`1038`) — good — but the sibling
fallback covers the common install-error case (companion not copied)
only by absence detection.

## Positive controls (keep these)

- **i18n freeze discipline is real and was verified exact.** All 91
  `@tr(...)` occurrences map to the 74 inventoried msgids in
  `docs/i18n-strings.md`; all six catalogues (`en`, `de`, `fr`, `es`,
  `zh-CN`, `pseudo`) cover the identical msgid set with no stale extras,
  no empty msgstrs besides the header, and `{}` placeholder counts
  preserved per locale (including German's reordered `{} deaktivieren`).
  Rust-face literal counts recomputed under the freeze rule match the
  appendix exactly: 868 / 222 / 285. The break-glass log is append-only
  and honest. The gap is scope (H-11), not discipline.
- **Locale selection mechanics are correct where wired.** Applying the
  bundled translation *after* first component creation matches Slint
  1.19.1's documented requirement exactly (docs.rs
  `slint::select_bundled_translation`); `parse_locale_env` normalisation
  (`zh_Hans_CN`, `@euro`, `C`/`POSIX`, unknown-tag pass-through) is
  thorough and well tested (`gui/app/src/i18n.rs:94-161`).
- **Unsafe discipline.** `#![deny(unsafe_code)]`/`forbid` across the GUI
  and terminal crates, with the only exceptions localised, `allow`-scoped
  and carrying real `// SAFETY:` arguments (`jni.rs:53-61,679-687`;
  `a11y.rs:190-225`). The `JObject` non-owning claim underlying the
  promotion path was verified against pinned jni 0.21.1 docs (no `Drop`
  impl; deletion is `AutoLocal`'s job). Negative-fd guard before
  `owned_fd_from_jint` (`jni.rs:356-359`); pending-exception clearing is
  systematic (one leak, M-8).
- **Bounded cross-thread handoff on Android.** The JNI→UI queue is a
  256-deep `sync_channel` with drop-and-log on overflow, never unbounded
  (`bridge.rs:100-110,307`) — the pattern the hotkey listener (M-26)
  should follow. Facade replacement on Activity recreation drops the old
  facade outside the lock (`contract.rs:171-178,596-610` test-verified).
- **Extwasm protocol hygiene.** Frame length cap enforced on read
  (16 MiB, `sovera-ext/protocol.rs:263`), `write_frame_std` flushes every
  frame (`271-279` — no pipe-buffer deadlock), reply-id checking
  (`main.rs:237-245`), fail-closed `resume_state` sizing
  (`unwrap_or(usize::MAX)`, `203-205`), strict seq monotonicity enforced
  host-side (`wasm_client.rs:249`), stderr tail bounded to 1 KiB,
  per-request errors keep the loop alive (`main.rs:152-160`), and the
  deliberate refusal to hand-roll a `.cwasm` cache is correctly reasoned
  (`guest.rs:27-30`).
- **CLI contract scaffolding.** Central exit-code table mapped in one
  place (`sovera-term/lib.rs:72-88,90-119`), common JSON envelope with
  `dry_run` honesty, checksum name traversal rejection including
  `ParentDir` components (`1119-1127`), digest well-formedness checked
  before use (`999-1003`), conflict-policy parsing as a usage error
  (`264-274`), archive `safe_join` as defence in depth over the mount
  guard with a genuine traversal-fixture test (`archive.rs:279-294,341-351`).
- **TUI engine threading.** Mutations run on a scoped worker with a fresh
  runtime, which keeps `handle_key` safe under Tokio tests and converts
  worker panics into a typed error without unwinding (`engine.rs:100-179`).
  `apply_view` clamps cursor and marks to the view bounds (`state.rs:
  234-239`) — the bounds are right; the *identity* semantics (C-2) are not.
- **A11y canonical plumbing.** Node-id bands are compile-time asserted
  disjoint (`sovera-a11y/src/lib.rs:98-104`, reviewed as consumer);
  Android seam validation round-trips row ids and rejects chrome/stale
  ids (`seams.rs:101-115`); TalkBack intent allow-listing is genuinely
  four verbs (`intent_from_action`) and re-validated before dispatch.
- **Mobile listing errors are surfaced**, sanitised of SAF URIs, and
  written through the same status field the a11y tree reads
  (`mobile.rs:195-219,456-465`) — desktop should copy this (M-29).

## Not verified

Static review only; none of the following were executed, and several
findings' *severity in practice* depends on them:

- Compilation of any target (`cargo check` not run, per engagement
  constraints) — including the Slint tree, the Android-gated modules
  (`jni.rs`, `a11y.rs`, `bridge.rs` are `cfg(target_os = "android")` and
  may not be compiled by portable CI), and whether `#[unsafe(no_mangle)]`
  exports survive linking into the cdylib beyond the `jni_entry_points`
  retention hack (`gui/native/src/android/mod.rs:51-67`).
- Runtime focus behaviour in Slint: whether the root `FocusScope` steals
  `h/j/k/l` from focused `LineEdit`s, whether the palette field receives
  focus on open, and whether mobile taps fire after scroll gestures in
  the `ScrollView` (H-8/M-5 touch this; the code-side defects stand
  regardless).
- On-device Android behaviour: Activity-recreation pointer lifetimes
  (M-11), `InjectingAdapter` drop thread-safety on release (`a11y.rs:
  76-85`), TalkBack traversal performance against H-16, and SAF provider
  URI string forms assumed by the revocation suffix test
  (`bridge.rs:510-513`) — the Java side is workstream 8's scope.
- wasmtime sandbox limits in practice: whether wasmtime 51's default
  store resources bound guest memory absent a limiter well enough for
  H-17(a) to be downgraded; the Cache directory's trust properties when
  it falls back to shared `temp_dir()` (`guest.rs:315-323`) — the
  lookup for authoritative cache-safety documentation failed (HTTP 402),
  so no claim is made either way.
- Whether Slint's `ListView` truly virtualises delegate instantiation at
  100k rows (the budgets test at `gui/app/tests/budgets.rs:86` applies a
  100k snapshot; the mobile `ScrollView` finding H-13 does not depend on
  the answer).
- Rendering of hostile filenames in ratatui (control characters, ANSI
  escapes) and in Slint `Text` — the code paths are plain spans/strings;
  terminal-level effects were not exercised.
- Any performance claim (startup DB opens, 16 ms pump cost, listing
  latency over SAF/FUSE) beyond the structural evidence cited.

## Top-10 remediation list (priority order)

1. **TUI picker safety (C-1).** Gate all mutation verbs and dialogs out
   of picker mode (extension-panel precedent at `lib.rs:1322-1329`), or
   render dialogs/input in `render_picker`. Small, contained; eliminates
   blind permanent deletion. *Effort: S.*
2. **TUI marks by identity (C-2).** Store marks as entry identities
   (path or name+kind) remapped in `apply_view`, or clear marks on any
   view-changing operation (sort, filter edit, hidden toggle). *Effort: S–M.*
3. **Extension install consent (H-1).** Make `--yes-grant-all` actually
   gate `ext install` like the registry paths (print-and-stop without
   it), and align the module doc and clap help. *Effort: S.*
4. **Move GUI listing/preview off the UI thread (H-2, M-29).** Single-flight async listing with cancellation/stale-drop, error status on
   desktop (copy `mobile::listing_status`), preview reads debounced and
   off-thread. This is the largest quality-of-life fix available.
   *Effort: M–L.*
5. **TUI scrolling lists (H-6, M-22).** Stateful `ListState` (and
   `TableState`) driven from `pane.selected`/`palette.selected`, plus
   `frame.set_cursor` in input modes. Unblocks every large-directory
   workflow. *Effort: M.*
6. **Wire the TUI extensions panel (H-7).** Seed from the manager at
   startup in `run_app` (needs a manager handle threaded through
   `sovera_tui::run`) and drain/persist `ExtAction`s each loop iteration,
   surfacing failures in status. *Effort: M.*
7. **Desktop search/palette end-to-end (H-8, H-9, M-1, M-15).** Add
   `edited` handlers feeding `GuiAction::Search`, carry stable command
   ids (not filtered positions) through the palette model, implement
   palette ↑↓/Enter, render `status` in the desktop `StatusBar`, and
   sync root in `next-pane`. *Effort: M.*
8. **CLI exit-code honesty + streaming output (H-15, M-12, M-14).**
   Nonzero exits on journal failures / verify mismatch / absent
   companion; write via locked stdout with error mapping (EPIPE-safe);
   stream `find`/`grep`/`tree` instead of buffering. *Effort: M.*
9. **JNI hardening pass (H-4, M-8, M-9, M-10, M-11).** `catch_unwind` on
   every `extern "system"` entry; clear exceptions in
   `read_grant_flags`; reject unknown failure codes; fix the
   unsafe-site accounting (ideally a CI grep test); document the
   promotion invariant correctly and clear `RAW_ACTIVITY` on detach.
   *Effort: S–M.*
10. **Mobile completeness (H-10, H-11, H-13, M-3, M-4, M-27).** Call
    `apply_locale` in `run_mobile`; replace `ScrollView`+`VerticalLayout`
    with `ListView` (desktop parity) and cap/paginate listings; join
    root+name for preview-tap opens; render marks and modified times;
    replace the 16 ms polling pump with facade-driven wakeups.
    *Effort: L.*

Runner-ups worth scheduling alongside: extwasm store limiter + cache
bound + typed exit extraction (H-17, M-17); archive streaming extraction
with a total-bytes budget (H-14, M-16); JNI pump's per-command JNI
default-root resolution (M-27); hotkey listener blocking-recv rewrite
(M-26); Rust-face string externalisation to gettext (H-11, structurally
the largest i18n item).

---

*End of workstream 3 report.*
