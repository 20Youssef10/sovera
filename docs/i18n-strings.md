# GUI i18n string inventory (M6-C)

Source of truth for GUI localisation (ADR-0018 D1C): gettext `.po` catalogues under
`gui/app/locales/<lang>/LC_MESSAGES/sovera-gui.po`. Every msgid below appears in
`gui/app/ui/app.slint` as `@tr("…")` (context-free: the build disables Slint's default
component-name translation context, so catalogues key on msgid alone). English
catalogue msgid == msgstr == source, so English rendering and existing a11y-tree
label values are unchanged.

## FREEZE log

- **2026-12-09 — inventory frozen (M6-C initial).** 72 msgids inventoried from
  `gui/app/ui/app.slint` before conversion (table below), plus frozen Rust-face
  literal counts (appendix). No new user-visible literal may be added to the GUI
  Slint tree or the Rust faces without a break-glass entry.
- **2026-12-09 — Rust-face baseline counts recorded** (appendix), taken after the
  M6-C Rust edits (`src/i18n.rs` included in the `gui/app/src` count) using
  `check_string_freeze.py --print-counts`.
- **2026-12-09 — break-glass: `crates/sovera-term/src` 813 → 868.** The
  post-M5 registry transport work (workstream B) and its CLI wiring added
  the `ext registry install` command surface (index/package fetch errors,
  prompts, JSON fields) after the initial freeze was recorded. Counted
  with `check_string_freeze.py --print-counts`; appendix updated to match.
  No GUI Slint strings were added by this change.
- **2026-12-10 — break-glass: `This folder is empty` (msgid 73).** File(s):
  `gui/app/ui/app.slint` (desktop FilePane + mobile file-list empty states),
  `gui/app/locales/{en,de,fr,es,zh-CN}/LC_MESSAGES/sovera-gui.po` (pseudo
  regenerated). String(s): `This folder is empty` added — en msgid == msgstr;
  de "Dieser Ordner ist leer", fr "Ce dossier est vide", es "Esta carpeta
  está vacía", zh-CN "此文件夹为空". Justification: an empty folder rendered
  as a featureless void on Android (and the desktop pane); no inventoried
  msgid expresses this ("No extensions installed" is extensions-only).
  Follow-up: none — externalised in all catalogues; Rust-face literal
  counts unchanged (no Rust edits).
- **2026-12-10 — break-glass: `gui/app/src` 279 → 285 (pre-existing tree
  change, recorded by the Slint defect pass).** `GuiApp::set_status`
  (host-side status text for Android listing failures) added string
  literals in `gui/app/src/state.rs`, all inside its `#[cfg(test)]` tests
  ("Cannot list /missing: not found" ×3, "Ready" ×3); no new production
  user-visible literal. Counted with `check_string_freeze.py`; appendix
  updated to match. No GUI Slint strings were added by this change.
- **2026-12-11 — break-glass: `Choose a folder` (msgid 74).** File(s):
  `gui/app/ui/app.slint` (mobile empty-state picker button only),
  `gui/app/locales/{en,de,fr,es,zh-CN}/LC_MESSAGES/sovera-gui.po` (pseudo
  regenerated). String(s): `Choose a folder` added — en msgid == msgstr;
  de "Ordner auswählen", fr "Choisir un dossier", es "Elegir una carpeta",
  zh-CN "选择文件夹". Justification: the Android empty folder showed only
  "This folder is empty" with nothing tappable; the button fires the
  existing `saf-pick-tree` action. No inventoried msgid names this action.
  Follow-up: none — externalised in all catalogues; no Rust edits.
- **2026-12-11 — break-glass: Rust-face literal ceilings raised —
  `crates/sovera-term/src` 868 → 1187, `crates/sovera-tui/src` 222 → 272,
  `gui/app/src` 285 → 341 (CI run 48715470812).**
  - File(s): the 2026-12-11 audit fix waves across `crates/sovera-term/src`,
    `crates/sovera-tui/src` and `gui/app/src` — CLI honesty / extension
    invoke surfaces, facade and mount wiring, TUI identity marks and
    worker caches, GUI preview and features.
  - String(s): the new hardcoded literals those slices added (production
    code and in-file `#[cfg(test)]` tests alike — see counting note below).
    **No `@tr("…")` msgid was added or changed**: the inventory stays at
    74 msgids and all six catalogues still cover them (checks (a)/(b) pass).
  - Justification: check (c) is a tripwire, not a translation inventory.
    `check_string_freeze.py` counts every `"…"` token the regex finds in
    every `.rs` file under the three `src/` trees — production literals,
    test-module literals, and quoted strings inside comments/doc-comments
    all count identically, so the frozen ceilings measure *hardcoded-literal
    growth in the Rust faces*, not untranslated user-visible UI strings.
    The audit fix waves unavoidably added such literals (error/JSON-field
    strings, test fixtures and assertions) while fixing safety/correctness
    defects; refusing the ceiling raise would either block those fixes or
    force gaming the counter. The GUI Slint strings themselves are unchanged
    and remain fully externalised in all catalogues.
  - Follow-up: ceilings above are the new frozen maxima (appendix updated
    to match, counted with `check_string_freeze.py --print-counts`); any
    further increase still needs a break-glass entry here first. Full
    externalisation of the Rust faces remains M7 work (ADR-0018 D1C) — until
    then `cargo`-side user-visible strings stay English-only by design and
    must not be described as translated.
- **2026-12-11 — break-glass addendum (gate-fix slices): Rust-face ceilings
  raised again — `crates/sovera-term/src` 1187 → 1211,
  `crates/sovera-tui/src` 272 → 283, `gui/app/src` 341 unchanged
  (CI run 48764930591).**
  - File(s): security-gate fix slices committed after the recount above —
    SG-L2 (`crates/sovera-term/src`: ext update consent strings and output),
    SG-L1(a) (`crates/sovera-tui/src`: Windows absoluteness helper and its
    tests; the companion gateway half of SG-L1(a) lives in `sovera-ext`,
    which check (c) does not count).
  - String(s): the new hardcoded literals in those slices (production
    strings, help/output text and test literals counted alike — see the
    counting note in the previous entry). **No `@tr("…")` msgid was added
    or changed**: the inventory stays at 74 msgids, all six catalogues
    still cover them, and `gui/app/src` needed no raise (checks (a)/(b)
    and gui (c) pass unchanged).
  - Justification: as before, check (c) is a literal tripwire over whole
    `.rs` files (tests and comments included), not a translation
    inventory. The SG-L1(a)/SG-L2 gate fixes added safety-critical strings
    (consent prompts, absoluteness checks and their tests) that cannot be
    externalised in place without blocking the fixes; the honest remedy
    is this recorded ceiling raise (+24 term, +11 tui), counted with
    `check_string_freeze.py --print-counts`.
  - Follow-up: ceilings above are the new frozen maxima (appendix updated
    to match); full Rust-face externalisation remains M7 work (ADR-0018 D1C).
- **2026-12-11 — break-glass: Explorer desktop slice 1 (Home + data-driven
  sidebar) — 12 new msgids (catalogues 74 → 86) and `gui/app/src`
  341 → 444.**
  - File(s): `gui/app/ui/app.slint` (Sidebar/HomeView/Home sections),
    `gui/app/src/state.rs`, `gui/app/src/lib.rs` (catalogue resolution,
    status sentences, root keys/glyphs, capacity formatting, in-file
    tests), `gui/app/locales/{en,de,fr,es,zh-CN}/LC_MESSAGES/sovera-gui.po`
    (pseudo regenerated with `packaging/i18n/pseudo_localize.py`).
  - String(s): new msgids `Home`, `Home view`, `Pictures`, `Music`,
    `Videos`, `PARTITIONS`, `PRIMARY FOLDERS`, `NETWORK`, `Network`,
    `TRASH`, `Recycle Bin`, `Open {}` — en msgid == msgstr; de/fr/es/zh-CN
    authored for all twelve. The same slice removed the eleven decorative
    sidebar strings (`Recent`, `BOOKMARKS`, `Projects`, `Archive`,
    `MOUNTS`, `Local disk · connected`, `TAGS`, `work`, `important`,
    `DEVICES`, `Camera · connected`) from the Slint tree (they opened
    root-joined literals — no dead entry points, FR-GEN-01); they remain
    in the catalogues unused, so the Slint tree now carries 75 distinct
    `@tr` msgids against 86 catalogue entries. Rust-face literals added:
    root-resolution status sentences ("… needs access granted",
    "…: not found", "Recycle Bin is not available yet", … — the existing
    host-literal status pattern, counted separately per 03 §8.4), root
    glyphs/keys, capacity formatting, and state-machine test fixtures,
    all counted alike (see counting note above).
  - Justification: Explorer slice 1 (01 slice 1 + 03 desktop + 02 S1)
    replaces bare-label sidebar joins with catalogue `RootId` dispatch
    and adds the Home landing; its labels, section headings and
    qualified accessible names are new user-visible strings that must be
    `@tr` msgids in all catalogues, and its status explanations ride the
    existing host-status channel. Counted with
    `check_string_freeze.py --print-counts`; appendix updated to match.
  - Follow-up: host status sentences stay English-only until the M7
    Rust-face externalisation (ADR-0018 D1C); the Trash/Network
    placeholder sentences are replaced by real surfaces in their slices.
- **2026-12-12 — break-glass: Explorer slice 2 (GUI Recycle Bin view) —
  19 new msgids (catalogues 86 → 105), `gui/app/src` 444 → 508, and
  `crates/sovera-term/src` 1211 → 1212 (parallel core slice).**
  - File(s): `gui/app/ui/app.slint` (TrashView/TrashRowView/
    TrashConfirmDialog, WorkArea/AppWindow trash state, bin keys),
    `gui/app/src/state.rs`, `gui/app/src/lib.rs`, `gui/app/src/preview.rs`
    (trash mirror, queued commands, confirmation flow, worker listing
    and operations, status sentences, in-file tests),
    `gui/app/tests/trash.rs` (not counted: outside `src/`),
    `gui/app/locales/{en,de,fr,es,zh-CN}/LC_MESSAGES/sovera-gui.po`
    (pseudo regenerated with `packaging/i18n/pseudo_localize.py`).
  - String(s): new msgids `Recycle Bin view`, `Loading Recycle Bin…`,
    `Recycle Bin is empty`, `The recycle bin is not available on this
    platform`, `Cannot list the Recycle Bin`, `Original path`,
    `Deleted`, `Restore`, `Restore {}`, `Discard`, `Discard {}`,
    `Empty trash`, `Permanently delete {}?`, `Empty the Recycle Bin?`,
    `This cannot be undone.`, `Every item in the Recycle Bin will be
    permanently deleted.`, `Delete permanently`, `Cancel`,
    `Deleted item {}` — en msgid == msgstr; de/fr/es/zh-CN authored for
    all nineteen. The Slint tree now carries 94 distinct `@tr` msgids
    against 105 catalogue entries. Rust-face literals added: trash
    status sentences ("Recycle Bin is not available on this platform",
    "Cannot restore …", … — the existing host-literal status pattern),
    dispatch protocol strings, date/size fallbacks and state-machine
    test fixtures, all counted alike (see counting note above). The
    `crates/sovera-term/src` +1 is the parallel core recycle slice's
    `Op::RestoreTrash` describe arm (commit `cd3a518`), recorded here
    so the freeze gate passes on the combined tree.
  - Justification: Explorer slice 2 (02 §S2 frontend half + 03 §4.4
    trash states) replaces the "Recycle Bin is not available yet"
    placeholder with a real bin view — loading, error, unsupported and
    empty states, per-entry restore/discard and empty-all behind a
    confirmation dialog. Its headings, state sentences, button labels
    and qualified accessible names are new user-visible strings that
    must be `@tr` msgids in all catalogues. Counted with
    `check_string_freeze.py --print-counts`; appendix updated to match.
  - Follow-up: host status sentences stay English-only until the M7
    Rust-face externalisation (ADR-0018 D1C); remove flows switch to
    the core remove-mode policy in the parallel core slice.
- **2026-12-12 — break-glass: Explorer mobile slice (phone 3-tab UI) —
  7 new msgids (catalogues 105 → 112), Rust-face counts unchanged.**
  - File(s): `gui/app/ui/app.slint` (MobileTabBar/MobileTabButton/
    MobileEntryRow + MobileWindow landing/rail/tab-bar regions),
    `gui/android/src/mobile.rs` (tab navigation, catalogue landing
    rows, dispatch — outside the counted `gui/app/src` tree, so check
    (c) is unaffected), `gui/app/locales/{en,de,fr,es,zh-CN}/LC_MESSAGES/sovera-gui.po`
    (pseudo regenerated with `packaging/i18n/pseudo_localize.py`).
  - String(s): new msgids `Local`, `Library`, `Local tab`,
    `Library tab`, `Network tab`, `Destinations`, `Places` — en
    msgid == msgstr; de/fr/es/zh-CN authored for all seven. The
    Slint tree now carries 101 distinct `@tr` msgids against 112
    catalogue entries. Entry-row labels and availability sublines
    ride the host catalogue projection (English host strings, the
    desktop `RootRow` precedent); placeholder status sentences
    ("Library is not available yet", "System is not available yet",
    …) follow the existing host-literal status pattern and are
    counted separately per 03 §8.4 — they live in `gui/android/src`,
    which the freeze script does not count.
  - Justification: the Explorer mobile slice (01 FR-MOB/AC-MOB,
    03 §2.3 phone sections) adds the Local/Library/Network
    destinations; their captions, qualified accessible names
    ("… tab" in full, 03 F9) and landing container labels are new
    user-visible strings that must be `@tr` msgids in all catalogues.
    Counted with `check_string_freeze.py`: checks (a)/(b) PASS at
    101/112, (c) unchanged (term 1212, tui 283, gui 508).
  - Follow-up: host status sentences stay English-only until the M7
    Rust-face externalisation (ADR-0018 D1C); Library/Network
    placeholder sentences are replaced by real surfaces in their
    slices (MediaStore provider, network catalogue completion).
- **2026-12-12 — break-glass: Explorer mobile Library slice (slice 3 UI
  half) — 2 new msgids (catalogues 112 → 114), Rust-face counts
  unchanged.**
  - File(s): `gui/app/ui/app.slint` (MobileWindow Library drill-in:
    loading/error empty states, tap routing, picker suppression),
    `gui/android/src/mobile.rs` (Library activation/worker/cache —
    outside the counted `gui/app/src` tree, so check (c) is
    unaffected), `gui/app/locales/{en,de,fr,es,zh-CN}/LC_MESSAGES/sovera-gui.po`
    (pseudo regenerated with `packaging/i18n/pseudo_localize.py`).
  - String(s): new msgids `Loading…`, `Cannot load items` — en
    msgid == msgstr; de/fr/es/zh-CN authored for both. The Slint
    tree now carries 103 distinct `@tr` msgids against 114 catalogue
    entries. Library row sublines and status sentences ("Loading
    Images", "Images needs media permission", "Showing first {}
    items", …) ride the existing host-literal status/row projection
    in `gui/android/src/mobile.rs`, counted separately per 03 §8.4 —
    that tree is not counted by the freeze script. The ListView
    empty-folder line reuses `This folder is empty` (msgid 73).
  - Justification: Explorer slice 3 (01 FR-LIB, 03 §4.4/§4.5 phone
    Library states) replaces the Library placeholder rows with real
    MediaStore-backed collection drill-ins; their loading and error
    states are new user-visible strings that must be `@tr` msgids in
    all catalogues, and an error must never render as the existing
    empty-folder line. Counted with `check_string_freeze.py`:
    checks (a)/(b) PASS at 103/114, (c) unchanged (term 1212, tui
    283, gui 508).
  - Follow-up: host status sentences stay English-only until the M7
    Rust-face externalisation (ADR-0018 D1C); opening `content://`
    items via Intent and an in-list permission action are later
    slices (tapping a row re-requests permission today).
- **2026-12-12 — break-glass: Explorer slice 2 follow-up (GUI delete
  recycle-policy wiring) — 1 new msgid (catalogues 114 → 115),
  `gui/app/src` 508 → 586 (parallel network-location slice literals in
  the same tree included; counted on the combined tree).**
  - File(s): `gui/app/ui/app.slint` (TrashConfirmDialog kind 3 body,
    Delete-key and Ctrl+Z bindings), `gui/app/src/state.rs`,
    `gui/app/src/lib.rs` (policy-resolved delete flow, status
    sentences, ops-engine remove/undo workers, in-file references),
    `gui/app/tests/delete.rs` (not counted: outside `src/`),
    `gui/app/locales/{en,de,fr,es,zh-CN}/LC_MESSAGES/sovera-gui.po`
    (pseudo regenerated with `packaging/i18n/pseudo_localize.py`).
  - String(s): new msgid `There is no recycle bin on this backend, so
    this item will be permanently deleted.` — en msgid == msgstr;
    de/fr/es/zh-CN authored. It is the kind-3 body copy of the shared
    confirmation dialog: the delete flow arms that dialog, framed as
    a permanent deletion, exactly when the core recycle policy
    refuses a trash removal on a bin-less backend. The dialog title
    (`Permanently delete {}?`) and confirm button (`Delete
    permanently`) reuse existing msgids. Rust-face literals added:
    delete status sentences ("Moving … to Recycle Bin…",
    "Permanently deleting …", "Moved … — Ctrl+Z to restore", … — the
    existing host-literal status pattern) and dispatch protocol
    strings, all counted alike (see counting note above).
  - Justification: Explorer slice 2 follow-up (02 §S2 frontend
    integration) wires GUI delete actions to core's
    `plan_remove_with_policy`: where no recycle bin exists, a
    trash-by-default deletion must be confirmed as permanent before
    it executes, and that confirmation needs honest body copy naming
    the missing bin — no inventoried msgid expresses it. Counted
    with `check_string_freeze.py --print-counts`; appendix updated to
    match.
  - Follow-up: host status sentences stay English-only until the M7
    Rust-face externalisation (ADR-0018 D1C).
- **2026-12-12 — break-glass: Explorer network slice (desktop saved
  network locations) — 7 new msgids (catalogues 115 → 122),
  `gui/app/src` unchanged at 586 (this slice's literals were already
  included in the parallel slice-2-follow-up recount above; verified
  on the combined tree).**
  - File(s): `gui/app/ui/app.slint` (SidebarNetworkRow/NetworkEntryRow,
    sidebar + Home NETWORK sections, NetworkAddDialog,
    NetworkRemoveConfirmDialog, AppWindow network state/callbacks),
    `gui/app/src/state.rs`, `gui/app/src/lib.rs` (store seeding and
    drain, add/remove actions and confirmation flow, dispatch verbs,
    status sentences), `gui/app/tests/network.rs` (not counted:
    outside `src/`),
    `gui/app/locales/{en,de,fr,es,zh-CN}/LC_MESSAGES/sovera-gui.po`
    (pseudo regenerated with `packaging/i18n/pseudo_localize.py`).
  - String(s): new msgids `Add network location`, `URI`, `Label`,
    `Leave empty to use a name from the URI.`, `Save`, `Remove {}?`,
    `Only the saved location is removed. Nothing is deleted.` — en
    msgid == msgstr; de/fr/es/zh-CN authored for all seven. The Slint
    tree now carries 111 distinct `@tr` msgids against 122 catalogue
    entries. Row remove buttons reuse the existing `Remove` /
    `Remove {}` msgids. Rust-face literals added by this slice (the
    validation and saved/removed status sentences, dispatch protocol
    strings, and store-unavailable diagnostics — the existing
    host-literal status pattern) were counted in the combined-tree
    recount recorded by the entry above, so the frozen ceiling does
    not move again here.
  - Justification: the network slice (02 §4 catalogue + 01 FR-NET
    desktop half) lands the saved-locations surface — sidebar and
    Home NETWORK sections listing store-backed locations, an add
    dialog with URI/label fields, and a two-step remove confirmation
    — whose button captions, field labels, hint and confirmation copy
    are new user-visible strings that must be `@tr` msgids in all
    catalogues. Counted with `check_string_freeze.py`: checks (a)/(b)
    PASS at 111/122 and (c) unchanged (term 1212, tui 283, gui 586).
  - Follow-up: host status sentences stay English-only until the M7
    Rust-face externalisation (ADR-0018 D1C); protocol clients for
    non-`file` schemes remain future backend work (locations for
    them explain themselves via core's unsupported-protocol denial).
- **2026-12-12 — break-glass: Explorer desktop Library slice (slice 4
  frontend half) — 7 new msgids (catalogues 122 → 129), `gui/app/src`
  586 → 665.**
  - File(s): `gui/app/ui/app.slint` (HomeView LIBRARY section,
    LibraryHomeRow, LibraryView/LibraryRowView, WorkArea/AppWindow
    library state), `gui/app/src/state.rs`, `gui/app/src/lib.rs`,
    `gui/app/src/preview.rs` (library mirror, collection actions,
    sentinel stack, worker query and single-flight drive, Home
    activations, status sentences, in-file tests),
    `gui/app/tests/library.rs` (not counted: outside `src/`),
    `gui/app/locales/{en,de,fr,es,zh-CN}/LC_MESSAGES/sovera-gui.po`
    (pseudo regenerated with `packaging/i18n/pseudo_localize.py`).
  - String(s): new msgids `LIBRARY`, `Library view`, `Library item {}`,
    `Open {} library`, `{} is empty`, `Showing first {} items`, `Path`
    — en msgid == msgstr; de/fr/es/zh-CN authored for all seven. The
    Slint tree now carries 118 distinct `@tr` msgids against 129
    catalogue entries. The Loading (`Loading…`) and error
    (`Cannot load items`) sentences reuse the mobile Library slice
    msgids 113/114. Rust-face literals added: library status
    sentences ("… is empty", "Showing first … items", "Cannot load
    …: …", "Library is not open" — the existing host-literal status
    pattern), collection slugs/labels/glyphs, dispatch protocol
    strings, and state-machine test fixtures, all counted alike
    (see counting note above).
  - Justification: Explorer slice 4 (02 §S3 desktop half + 01
    FR-LIB desktop application) replaces the placeholder-free Home
    with a real Library section and a paged collection view —
    loading, error, empty and truncated states are distinct new
    user-visible strings that must be `@tr` msgids in all
    catalogues, and the Home activations necessarily widen the
    counted Rust face. Counted with
    `check_string_freeze.py --print-counts`; appendix updated to
    match.
  - Follow-up: host status sentences stay English-only until the M7
    Rust-face externalisation (ADR-0018 D1C).
- **2026-12-12 — break-glass: Explorer mobile Recycle Bin slice (slice 8
  frontend half) — 4 new msgids (catalogues 129 → 133), Rust-face counts
  unchanged.**
  - File(s): `gui/app/ui/app.slint` (MobileTrashRow/MobileTrashRowView,
    MobileWindow trash drill-in branch + header/state properties),
    `gui/android/src/mobile.rs` (trash activation/worker/decisions —
    outside the counted `gui/app/src` tree, so check (c) is
    unaffected), `gui/android/src/bridge.rs` (one-line consent-result
    re-list hook into `mobile::note_trash_consent`),
    `gui/app/locales/{en,de,fr,es,zh-CN}/LC_MESSAGES/sovera-gui.po`
    (pseudo regenerated with `packaging/i18n/pseudo_localize.py`).
  - String(s): new msgids `Recycle Bin is not available`,
    `Some deleted items could not be listed`, `Tap again to confirm`,
    `Empty staged files` — en msgid == msgstr; de/fr/es/zh-CN authored
    for all four. The Slint tree now carries 122 distinct `@tr` msgids
    against 133 catalogue entries. Loading (`Loading Recycle Bin…`),
    empty (`Recycle Bin is empty`), Restore/Discard/Delete buttons and
    their qualified accessible labels reuse the slice-2 trash msgids.
    Row sublines (origin document names, paths), partial-availability
    source notes and the consent/mutation status sentences ("Waiting
    for confirmation…", "Tap again to confirm" as a status, …) ride the
    existing host-literal status/row projection in
    `gui/android/src/mobile.rs`, counted separately per 03 §8.4 — that
    tree is not counted by the freeze script.
  - Justification: Explorer slice 8 frontend half replaces the mobile
    Recycle Bin placeholder row with a real drill-in over the landed
    unified trash listing — loading, both-sources-unavailable,
    partial-availability and available-but-empty states must stay
    distinct, the staged-only empty action needs its own honest label
    (the existing `Empty trash` would claim the MediaStore items too),
    and the two-step destructive confirmation needs its relabel copy;
    no inventoried msgid expresses any of these. Counted with
    `check_string_freeze.py`: checks (a)/(b) PASS at 122/133, (c)
    unchanged (term 1212, tui 283, gui 665).
  - Follow-up: host status sentences stay English-only until the M7
    Rust-face externalisation (ADR-0018 D1C); the Android system-back
    JNI entry is the parallel slice (the header Back button exercises
    the same `tab_back` chain today).
- **Break-glass format** (append-only, newest last):

  ```text
  ### YYYY-MM-DD — <short title>
  - File(s): <paths>
  - String(s): <literal(s) added/changed>
  - Justification: <why a new hardcoded literal was unavoidable now>
  - Follow-up: <tracking item to externalise it>
  ```

## Msgid inventory (frozen 2026-12-09, pre-conversion locations)

| # | msgid | context | location(s) in app.slint |
|---|---|---|---|
| 1 | `Toggle Pro mode` | accessible-label, Pro toggle button | 142 |
| 2 | `Pro on` | Pro toggle state text (active branch) | 152 |
| 3 | `Pro off` | Pro toggle state text (inactive branch) | 152 |
| 4 | `Palette` | accessible-label, palette button/dialog/mobile | 178, 647, 1218 |
| 5 | `Commands  ⌘K` | palette button text (desktop) | 181 |
| 6 | `Sidebar` | accessible-label, sidebar container | 204 |
| 7 | `SOVERA` | brand heading + window title (proper noun; translations identical) | 211, 876 |
| 8 | `QUICK ACCESS` | sidebar section heading | 217 |
| 9 | `Desktop` | NavButton caption (section id argument stays untranslated) | 221 |
| 10 | `Downloads` | NavButton caption | 222 |
| 11 | `Documents` | NavButton caption | 223 |
| 12 | `Recent` | NavButton caption | 224 |
| 13 | `BOOKMARKS` | sidebar section heading | 227 |
| 14 | `Projects` | NavButton caption | 231 |
| 15 | `Archive` | NavButton caption | 232 |
| 16 | `MOUNTS` | sidebar section heading | 235 |
| 17 | `Local disk · connected` | NavButton caption | 239 |
| 18 | `TAGS` | sidebar section heading | 242 |
| 19 | `work` | tag NavButton caption (tag proper name; translations identical) | 246 |
| 20 | `important` | tag NavButton caption (tag proper name; translations identical) | 247 |
| 21 | `DEVICES` | sidebar section heading | 250 |
| 22 | `Camera · connected` | NavButton caption | 254 |
| 23 | `Back` | IconButton hint + mobile accessible-label | 279, 1196 |
| 24 | `Forward` | IconButton hint | 280 |
| 25 | `Breadcrumb` | accessible-label, breadcrumb bar | 288, 1236 |
| 26 | `Search` | accessible-label + mobile placeholder-text | 302, 1356, 1358 |
| 27 | `Search  ⌘K` | desktop placeholder-text | 304 |
| 28 | `Help` | IconButton hint + help dialog accessible-label | 312, 1015 |
| 29 | `Name` | file-list column header | 322, 331 |
| 30 | `Modified` | file-list column header | 323, 330 |
| 31 | `Size` | file-list column header | 324, 329 |
| 32 | `Kind` | file-list column header | 325, 328 |
| 33 | `File list` | accessible-label, file list | 409, 1280 |
| 34 | `↑ Parent` | inspector mirrored-mode label (English branch; Arabic branch kept, see Excluded) | 437 |
| 35 | `Preview` | inspector a11y-label default + mirrored English branch + mobile accessible-label | 459, 481, 1313 |
| 36 | `Information` | inspector section heading | 509 |
| 37 | `Tags` | inspector section heading | 522 |
| 38 | `Status bar` | accessible-label, status bar | 540, 1369 |
| 39 | `SOVERA — command palette` | palette dialog heading | 653 |
| 40 | `Type a command…` | palette placeholder-text | 659 |
| 41 | `↑↓ navigate  ↵ run  Esc close` | palette key hint line | 676 |
| 42 | `Extensions` | extensions panel accessible-label + heading | 707, 717 |
| 43 | `Close extensions` | accessible-label, close button | 732 |
| 44 | `Close` | extensions close button text | 734 |
| 45 | `No extensions installed` | extensions panel empty state | 749 |
| 46 | `Extension {}` | accessible-label concatenation (was "Extension " + ext.name) | 761 |
| 47 | `Enabled` | extension state text (enabled branch) | 789 |
| 48 | `Disabled` | extension state text (disabled branch) | 789 |
| 49 | `Needs regrant` | extension regrant marker text | 796 |
| 50 | `Disable {}` | accessible-label concatenation (was "Disable " + ext.name) | 811 |
| 51 | `Disable` | extension disable button text | 813 |
| 52 | `Enable {}` | accessible-label concatenation (was "Enable " + ext.name) | 833 |
| 53 | `Enable` | extension enable button text | 835 |
| 54 | `Remove {}` | accessible-label concatenation (was "Remove " + ext.name) | 855 |
| 55 | `Remove` | extension remove button text | 857 |
| 56 | `Ready` | initial status property default (desktop + mobile) | 893, 1137 |
| 57 | `Select a file to preview` | initial preview-detail property default (desktop + mobile) | 899, 1142 |
| 58 | `0 items` | initial item-count property default (desktop + mobile) | 900, 1143 |
| 59 | `Selected: 0 B` | initial selection-size property default (desktop) | 901 |
| 60 | `Free space: —` | initial free-space property default (desktop + mobile) | 902, 1144 |
| 61 | `List` | initial view-name property default (desktop) | 903 |
| 62 | `Inspector RTL` | inspector a11y-label property default | 974 |
| 63 | `SOVERA — keyboard` | help dialog heading | 1019 |
| 64 | `h parent   j next row   k previous row   l / ↵ open` | help dialog shortcut line | 1020 |
| 65 | `F8 Pro mode   F7 cycle pane   ⌘K / Ctrl-P palette   Esc close` | help dialog shortcut line | 1021 |
| 66 | `Click to dismiss` | help dialog hint | 1022 |
| 67 | `File {}` | accessible-label concatenation (was "File " + root.item.name) | 1068 |
| 68 | `Mobile header` | accessible-label, mobile header | 1185 |
| 69 | `Commands` | mobile palette button text | 1220 |
| 70 | `Tabs` | accessible-label, mobile tab bar | 1252 |
| 71 | `Tab {}` | accessible-label concatenation (was "Tab " + tab) | 1257 |
| 72 | `Open inspector` | accessible-label, mobile inspector button | 1343 |
| 73 | `This folder is empty` | file-list empty state, desktop FilePane + mobile (added 2026-12-10 break-glass, current locations) | 521, 1414 |
| 74 | `Choose a folder` | mobile empty-state picker button label + text (added 2026-12-11 break-glass, current locations) | 1454, 1456 |
| 75 | `Home` | sidebar Home-view NavButton caption (added 2026-12-11 break-glass, Explorer desktop slice 1) | 280 |
| 76 | `Home view` | accessible-label, Home landing container | 801 |
| 77 | `Pictures` | sidebar Quick Access NavButton caption | 291 |
| 78 | `Music` | sidebar Quick Access NavButton caption | 292 |
| 79 | `Videos` | sidebar Quick Access NavButton caption | 293 |
| 80 | `PARTITIONS` | sidebar + Home section heading | 302, 820 |
| 81 | `PRIMARY FOLDERS` | Home section heading | 831 |
| 82 | `NETWORK` | sidebar + Home section heading | 315, 842 |
| 83 | `Network` | sidebar Network NavButton caption | 320 |
| 84 | `TRASH` | sidebar + Home section heading | 323, 853 |
| 85 | `Recycle Bin` | sidebar trash NavButton caption | 328 |
| 86 | `Open {}` | accessible-label concatenation, Home entry rows | 722 |
| 87 | `Recycle Bin view` | accessible-label, TrashView container (added 2026-12-12 break-glass, Explorer slice 2) | 1020 |
| 88 | `Loading Recycle Bin…` | trash loading state text | 1090 |
| 89 | `Recycle Bin is empty` | trash empty state text (03 §4.4 copy) | 1115 |
| 90 | `The recycle bin is not available on this platform` | trash unsupported state text (caps.list == false) | 1109 |
| 91 | `Cannot list the Recycle Bin` | trash listing-error heading (status line carries the detail) | 1096 |
| 92 | `Original path` | trash column header | 1127 |
| 93 | `Deleted` | trash column header (deletion date) | 1128 |
| 94 | `Restore` | trash row restore button text | 958 |
| 95 | `Restore {}` | accessible-label, trash row restore button | 956 |
| 96 | `Discard` | trash row discard button text | 982 |
| 97 | `Discard {}` | accessible-label, trash row discard button | 980 |
| 98 | `Empty trash` | trash header button + empty confirmation button text/label | 1047, 1049, 1212, 1214 |
| 99 | `Permanently delete {}?` | discard confirmation title + accessible-label | 1158, 1164 |
| 100 | `Empty the Recycle Bin?` | empty confirmation title + accessible-label | 1158, 1164 |
| 101 | `This cannot be undone.` | discard confirmation body text | 1171 |
| 102 | `Every item in the Recycle Bin will be permanently deleted.` | empty confirmation body text | 1171 |
| 103 | `Delete permanently` | discard confirmation button text/label | 1212, 1214 |
| 104 | `Cancel` | confirmation dialog cancel button text/label | 1188, 1190 |
| 105 | `Deleted item {}` | accessible-label, trash row container | 896 |
| 106 | `Local` | mobile tab-bar + rail caption (added 2026-12-12 break-glass, Explorer mobile slice) | 2116, 2226 |
| 107 | `Library` | mobile tab-bar + rail caption | 2124, 2234 |
| 108 | `Local tab` | accessible-label, mobile Local destination button | 2117, 2227 |
| 109 | `Library tab` | accessible-label, mobile Library destination button | 2125, 2235 |
| 110 | `Network tab` | accessible-label, mobile Network destination button | 2133, 2243 |
| 111 | `Destinations` | accessible-label, mobile tab bar + tablet rail containers | 2109, 2218 |
| 112 | `Places` | accessible-label, mobile landing entry list | 2380 |
| 113 | `Loading…` | mobile Library drill-in loading state text (added 2026-12-12 break-glass, Explorer mobile Library slice) | 2477 |
| 114 | `Cannot load items` | mobile Library drill-in error state text (status line carries the collection-named detail) | 2490 |
| 115 | `There is no recycle bin on this backend, so this item will be permanently deleted.` | delete-confirmation body text, kind 3 (added 2026-12-12 break-glass, Explorer slice 2 follow-up) | TrashConfirmDialog |
| 116 | `Add network location` | sidebar NETWORK add button caption, Home add button, add-dialog heading + accessible-label (added 2026-12-12 break-glass, Explorer network slice) | 430, 1052, 1468 |
| 117 | `URI` | add-dialog URI field label | 1481 |
| 118 | `Label` | add-dialog label field label | 1491 |
| 119 | `Leave empty to use a name from the URI.` | add-dialog label hint text | 1501 |
| 120 | `Save` | add-dialog save button text/label | 1542, 1544 |
| 121 | `Remove {}?` | saved-location removal confirmation title + accessible-label | 1574, 1580 |
| 122 | `Only the saved location is removed. Nothing is deleted.` | saved-location removal confirmation body text | 1587 |
| 123 | `LIBRARY` | Home section heading (added 2026-12-12 break-glass, Explorer desktop Library slice) | HomeView |
| 124 | `Library view` | accessible-label, LibraryView container | LibraryView |
| 125 | `Library item {}` | accessible-label, library row container | LibraryRowView |
| 126 | `Open {} library` | accessible-label, Home library collection rows (qualified name, 03 §5.1 D6) | LibraryHomeRow |
| 127 | `{} is empty` | LibraryView empty state text | LibraryView |
| 128 | `Showing first {} items` | LibraryView truncated-page note | LibraryView |
| 129 | `Path` | LibraryView path column header | LibraryView |
| 130 | `Recycle Bin is not available` | mobile trash both-sources-unavailable state text (added 2026-12-12 break-glass, Explorer mobile Recycle Bin slice) | MobileWindow trash branch |
| 131 | `Some deleted items could not be listed` | mobile trash partial-availability note text | MobileWindow trash branch |
| 132 | `Tap again to confirm` | mobile trash two-step destructive button armed label (row discard/delete + header empty-staged) | MobileTrashRowView, MobileWindow trash header |
| 133 | `Empty staged files` | mobile trash header button text/label (staged-only empty; MediaStore items untouched) | MobileWindow trash header |

## Excluded (not msgids, with reasons)

- Theme identifiers `sovera.light` / `sovera.dark` / `sovera.high-contrast` — data identifiers compared in expressions.
- Font family names `Inter`, `JetBrains Mono`; import path `std-widgets.slint` — resource/proper names.
- Glyph-only icon strings (`⌘`, `▣`, `↓`, `▤`, `◷`, `★`, `◆`, `●`, `#`, `◎`, `←`, `→`, `i`) — symbols, not prose.
- Format-only separators: `"✓ "` marked prefix, `" · "` / `"  ·  "` join separators — punctuation around data values.
- Data defaults: `/` paths, pane `"1"`, empty strings — identifiers, not prose.
- Callback/action identifiers passed to Rust (`ext-enable:`, `toggle-pro`, `palette:`, `toggle-mark:`, key comparisons `k/p/h/j/l`, …) — protocol strings, never translated.
- `section("…")` callback arguments — data identifiers; the matching NavButton `caption:` literals *are* msgids above.
- Arabic mirrored-mode branches `"↑ الأصل"`, `"معاينة"` — pre-existing Arabic renderings kept verbatim; their English branches are the msgids `↑ Parent` / `Preview`. Replace with an `ar` catalogue when that locale lands.

## Appendix: frozen Rust-face literal counts

Baseline for `packaging/i18n/check_string_freeze.py` (count = string-literal occurrences
in `.rs` files under each directory, same counting rule as the script). The script
fails if a count *increases* without a break-glass entry above.

| directory | frozen literal count |
|---|---|
| crates/sovera-term/src | 1212 |
| crates/sovera-tui/src | 283 |
| gui/app/src | 665 |
