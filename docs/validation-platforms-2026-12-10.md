# SOVERA v0.1.0-alpha.1 — published non-Android platform artefacts validation

Status: **read-only follow-up audit, 2026-12-10** | Release
`v0.1.0-alpha.1` (published 2026-12-10T14:06:51Z, prerelease,

> **Superseded in part (banner added 2026-12-11):** this snapshot validates the alpha.1 artefacts only. The workspace is now `0.1.0-alpha.5` with alpha.4 the last published tag, and several alpha.1 observations (version `0.1.0` presentation in `.deb`/`.rpm`, signing-label wording) are now documented explicitly in [../README.md](../README.md#distribution) and [release-signing.md](release-signing.md). Artefact hashes below are alpha.1 facts, not current-release claims.
built from commit `902ae5f931c0e451e37d9d0d2bad5838237f3078`,
run 48559596093, per release body and `MANIFEST.json`) |
Downloads kept outside the repo in `/tmp/opencode/release-validate/`.

## 0. Scope and methodology

- Downloaded selectively with
  `gh release download v0.1.0-alpha.1 --repo 20Youssef10/sovera --pattern <name> --dir /tmp/opencode/release-validate`:
  the three desktop archives, `Sovera-Setup.exe`,
  `sovera_0.1.0_amd64.deb`, `sovera-0.1.0-1.x86_64.rpm`,
  `SHA256SUMS`, `registry-ed25519-pubkey.pem`, `MANIFEST.json`,
  every `.sig`/`.sha256` sidecar for those, plus the small apt
  files `Packages`, `Packages.gz`, `Release` for §7. Total
  downloaded ≈ 59 MB in 26 files. **No downloaded binary was
  executed** (host is ARM Termux; artefacts are x86_64 — `file`,
  `readelf`, archive listings and string inspection only).
- Expected-contents baseline read at the *release commit*
  (`git show 902ae5f…:packaging/release/make_archive.sh`,
  `:packaging/rpm/build_rpm.sh`, `:packaging/windows/sovera.nsi`,
  `:packaging/rpm/sovera.spec`, `:.github/workflows/release.yml`).
  `make_archive.sh` bundles exactly the main binary plus any
  extra binaries passed beside it; the desktop job at that commit
  builds only `-p sovera-term -p sovera-extwasm` (release.yml,
  “Build release binaries (CLI + extension companion)”). The
  Slint GUI crate is never built for desktop archives.
- RPM: `rpm`/`rpm2cpio` unavailable on this host (`which` → none),
  so the RPM lead/signature/main headers and payload were parsed
  with a Python `struct` reader; the zstd payload was decompressed
  with the `zstd` CLI and both ELF payloads sliced out and
  hash-checked against the header FILEDIGESTS (§6). `.deb` was
  inspected with `dpkg-deb` (present) and `ar`+`zstd`+`tar`.
- Repo untouched except this report. Current repo HEAD
  (`e403142`) differs from the release commit; binary version
  strings below confirm the artefacts carry `0.1.0-alpha.1`
  (workspace `version` was bumped in `5026faf`, after the
  `0.0.0` placeholder recorded in
  `docs/validation-2026-12-10.md` §7).

Headline: **every downloaded artefact matches its SHA256SUMS hash
and every Ed25519 sidecar verifies — integrity is PASS. Contents
are CLI/TUI + companion only: the Slint GUI binary is absent from
every desktop artefact, macOS has no `.app` bundle and no code
signature, Windows is unsigned, and the signed RPM copy listed in
MANIFEST.json was lost to a filename collision in the flattened
asset upload (the uploaded `.rpm` is the unsigned copy).**

---

## 1. Integrity (SHA-256 + Ed25519 + MANIFEST cross-check)

`SHA256SUMS` (4,620 B) lists 41 staged paths (`./desktop-x86_64-…/…`
etc.). `sha256sum -c SHA256SUMS` from the flat download dir fails
only on path prefixes (`./MANIFEST.json: OK`, 40 “No such file” —
expected after flattening); per-file digests were compared
against the relevant `SHA256SUMS` entries and against
`gh release view v0.1.0-alpha.1 --json assets` digests:

| File | Size (B) | sha256 (observed = SHA256SUMS entry?) | Ed25519 `.sig` (`openssl pkeyutl -verify -pubin -inkey registry-ed25519-pubkey.pem -sigfile <f>.sig -rawin -in <f>`) |
|---|---|---|---|
| `sovera-0.1.0-alpha.1-x86_64-unknown-linux-gnu.tar.gz` | 11,381,780 | `48bd1745…0877de5c` — **PASS** (also matches its `.sha256` sidecar) | `Signature Verified Successfully` |
| `sovera-0.1.0-alpha.1-x86_64-apple-darwin.tar.gz` | 10,788,467 | `25e37243…752fc4f0d` — **PASS** (+ sidecar) | Verified |
| `sovera-0.1.0-alpha.1-x86_64-pc-windows-msvc.zip` | 10,614,538 | `04be182b…34cdaa327` — **PASS** (+ sidecar, `*` binary marker) | Verified |
| `Sovera-Setup.exe` | 10,663,909 | `486eac37…e2227f02` — **PASS** (+ `.sha256` sidecar) | Verified |
| `sovera_0.1.0_amd64.deb` | 8,881,154 | `cc5ee7a4…bcc5a05` — **PASS** (matches both `linux-packages/` and apt-pool entries; identical copies) | Verified |
| `sovera-0.1.0-1.x86_64.rpm` | 8,877,719 | `4e270318…65b488a0` — **PASS vs `linux-packages/` entry, FAIL vs `rpm-repo/` entry** (`98eb1f4d…a8a5757`, the GPG-signed copy) — see below | Verified (Ed25519 over the *unsigned* RPM) |
| `SHA256SUMS` | 4,620 | `3ba92403…51cfcb11` (matches GitHub asset digest) | `SHA256SUMS.sig` Verified |
| `MANIFEST.json` | 9,785 | `0b7d91f0…452d36` — **PASS** (SHA256SUMS line 1) | Verified |
| `registry-ed25519-pubkey.pem` | 113 | `1b42532b…4bed5` (matches asset digest) | Verified (self-consistent) |
| `Packages` / `Packages.gz` / `Release` (apt, amd64) | 724 / 507 / 1,563 | `f002bb06…` / `6c40aed8…` / `e4de9898…` — **PASS** vs SHA256SUMS apt entries | not downloaded (sidecars exist as assets) |

Pubkey fingerprint from the downloaded PEM (`openssl pkey
-pubin -text`): `79:f6:57:a2:…:45:00:e6` — matches the notes'
`(fingerprint 79f657a2…354500e6)` exactly. All 9 downloaded `.sig`
sidecars are 64 B Ed25519 signatures and all verified.

MANIFEST.json cross-check (44 artefacts, fields
`path`/`sha256`/`ed25519_signed` — **no sizes recorded**):

- `version: 0.1.0-alpha.1`, `prerelease: true`,
  `status: published-prerelease`, `commit: 902ae5f…`,
  `platforms: [windows, macos, linux, android]`,
  `signing.unsigned_pending_accounts: [macOS signing/notarisation, Windows Authenticode]` — consistent with §7.
- Comparing MANIFEST hashes to the flat GitHub asset digests by
  basename exposes the collision bug: duplicates in MANIFEST are
  `Release` ×3, `Packages` ×2, `Packages.gz` ×2,
  `sovera_0.1.0_amd64.deb` ×2 (identical hash, harmless),
  `sovera-0.1.0-1.x86_64.rpm` ×2 (**hashes differ**). Only the
  mismatches printed: `rpm-repo/sovera-0.1.0-1.x86_64.rpm`
  (manifest `98eb1f4d…` vs uploaded asset `4e270318…`), the two
  per-arch apt `Release` files and arm64 `Packages{,.gz}` (only
  the amd64/top-level copies survived as assets), and
  `linux-packages/SHA256SUMS` (not an asset; the staged root
  `SHA256SUMS` is). GitHub asset total is 77, including 37 `.sig`
  sidecars and flattened apt/rpm repo internals (`checksums.db`,
  `version`, `distributions`, hash-named `*.xml.zst`, …) uploaded
  as top-level assets.
- SHA256SUMS (41 entries) = MANIFEST (44) minus the three
  `.sha256` sidecar files it also lists. Counts reconcile.

## 2. Desktop archives — contents (GUI flag)

`tar tvzf` / `unzip -l` full listings (2 files each, nothing else):

```text
linux tar.gz:  -rwxr-xr-x 14067568 sovera
               -rwxr-xr-x 15102784 sovera-extwasm      (total 29,170,352)
macos tar.gz:  -rwxr-xr-x 12625296 sovera
               -rwxr-xr-x 13969344 sovera-extwasm      (total 26,594,640)
windows zip:   12247040 sovera.exe ; 16018432 sovera-extwasm.exe  (total 28,265,472)
```

> **FLAG — no Slint GUI binary exists in any desktop archive.**
> There is no `sovera-gui` (or any GUI) executable in the Linux,
> macOS or Windows archive, nor in the `.deb`/`.rpm`/NSIS payload
> (§§5–6). Every desktop artefact ships only `sovera`
> (sovera-term CLI/TUI multicall binary) + `sovera-extwasm`
> companion, exactly as built by the desktop job
> (`cargo build --release -p sovera-term -p sovera-extwasm`,
> release.yml at 902ae5f) and packed by `make_archive.sh`
> (main binary + extras beside it, no docs, no other files).
> A user downloading a “desktop” artefact expecting the GUI gets
> a CLI/TUI only. This matches the earlier brand finding pattern:
> consistent with Android, no desktop icon assets are bundled
> either (below).

- Executable bits: tar entries are `‑rwxr‑xr‑x` for both binaries
  on Linux and macOS. Zip stores Windows files only (no Unix
  mode shown by `unzip -l`).
- macOS bundle check: **no `.app`** — no `Contents/MacOS`,
  `Info.plist`, `Contents/Resources` or icon anywhere in the tar
  listing; two raw Mach-O binaries at archive root. Code
  signature: **absent** — Mach-O load-command parse shows no
  `LC_CODE_SIGNATURE` (0x1d) in either binary and no
  `_CodeSignature` bytes; `file` reports
  `Mach-O 64-bit x86_64 executable, flags:<NOUNDEFS|DYLDLINK|TWOLEVEL|PIE|HAS_TLV_DESCRIPTORS>`.
  (`LC_SYMTAB` is present, so `file` does not report them as
  stripped in the ELF sense.) Absence is accurately documented
  (§7).
- Icons/branding: no `.ico`, `.icns`, `.png` or `.svg` in any
  archive listing. The brand assets committed in `5026faf`
  (`packaging/brand/…`) are wired into none of the desktop
  bundles — same gap as the Android mipmap issue being fixed
  separately in the working tree.

## 3. ELF / PE / Mach-O headers (`file`, no execution)

```text
ex-linux/sovera:        ELF 64-bit LSB pie executable, x86-64, dynamically linked,
                        interpreter /lib64/ld-linux-x86-64.so.2, for GNU/Linux 3.2.0,
                        BuildID[sha1]=3bf73fd583af61993ba69298c7ce9d729f35c873, stripped
ex-linux/sovera-extwasm: same shape, BuildID[sha1]=58d3bd527dc5a42daef8cb205ee8718d6ec9e83c
ex-macos/sovera{,-extwasm}: Mach-O 64-bit x86_64 executable (magic cffaedfe, CPU 0x01000007)
ex-windows/sovera.exe{,-extwasm.exe}: PE32+ executable for MS Windows 6.00 (console), x86-64, 5 sections
```

- `readelf -h ex-linux/sovera`: `Class ELF64`, `Type DYN`, `Machine Advanced Micro Devices X86-64`, 12 program headers. `readelf -l` INTERP = `/lib64/ld-linux-x86-64.so.2` — standard glibc interpreter path, plausible for Debian-family targets; both Linux binaries are dynamically linked (not fully static) and stripped.
- Windows PE parse (Python `struct` at `e_lfanew`): `MZ`, `PE\0\0`, machine `0x8664` (x86-64), optional-header magic `0x020b` (PE32+) for both `.exe`s — arch claims in filenames are correct. Authenticode certificate table (data directory 4) is offset/size 0 in both — **unsigned**, consistent with §7.
- Embedded version evidence: `strings ex-linux/sovera | grep 0.1.0-alpha.1` finds the literal version in the clap/CLI strings (`…SOVERA file manager: scriptable terminal interface0.1.0-alpha.1…`), confirming the shipped binaries carry 0.1.0-alpha.1, **not** the pre-bump `0.0.0`.

## 4. NSIS installer (`Sovera-Setup.exe`)

```text
$ file Sovera-Setup.exe
PE32 executable for MS Windows 4.00 (GUI), Intel i386, Nullsoft Installer
self-extracting archive, 5 sections        (10,663,909 B; sha256 PASS §1)
$ strings … | head → DOS stub + .text/.rdata/.data/.ndata/.rsrc section names
  Nullsoft Install System v3.13 (assembly manifest, processorArchitecture="*")
```

- Marker: NSIS v3.13 stub (manifest + `NullsoftInstTL`/`NullsoftInst6` strings). 32-bit GUI stub (`machine 0x014c`, PE32 `0x010b`) — normal for NSIS.
- Version info (UTF-16 `strings -e l`, 57 strings total; payload is compressed so installed filenames do not appear in plain strings): `VS_VERSION_INFO` present with `CompanyName=SOVERA contributors`, `FileDescription=SOVERA installer`, `FileVersion=0.1.0.0`, `ProductVersion=0.1.0-alpha.1`, `LegalCopyright=GPL-3.0-or-later`, `ProductName=SOVERA`.
- Uninstall: no `uninstall` string in the stub strings (the uninstaller is generated at install time). The script at the release commit does define it — `WriteUninstaller "$INSTDIR\uninstall.exe"` and `HKCU\...\Uninstall\SOVERA` keys with `DisplayVersion=${VERSION}` (`packaging/windows/sovera.nsi:62-74` at 902ae5f) — so an Apps-&-features entry is *scripted*, but it cannot be verified from the compressed payload without executing/extracting the installer (out of scope).
- Payload per script (`sovera.nsi:59-65`): only `sovera.exe` + `sovera-extwasm.exe`, Start-Menu shortcut targets `sovera.exe` (the CLI). **No GUI binary, no `.ico`** — the script sets no `MUI_ICON` (grep at 902ae5f: MUI pages only), so the installer/shortcut use the default NSIS icon. Authenticode cert table: empty — **unsigned**, as documented.

## 5. Debian package (`sovera_0.1.0_amd64.deb`)

```text
$ file / ar t → debian-binary, control.tar.zst, data.tar.zst
$ dpkg-deb --info
 Package: sovera        Version: 0.1.0        Architecture: amd64
 Maintainer: SOVERA contributors   Installed-Size: 28552
 Section: utils  Priority: optional  Homepage: https://github.com/20Youssef10/sovera
 (no Depends field)
 Description: Accessible, keyboard-first file manager
  SOVERA is a file manager with terminal CLI, TUI and desktop faces, …
  This package ships the `sovera` CLI binary and the `sovera-extwasm` companion…
$ dpkg-deb --contents
 -rwxr-xr-x 14067568 ./usr/bin/sovera
 -rwxr-xr-x 15102784 ./usr/bin/sovera-extwasm
 -rw-r--r--       79 ./usr/share/doc/sovera/changelog.gz   ("sovera 0.1.0\n\nSee the GitHub release notes…")
 -rw-r--r--    35149 ./usr/share/doc/sovera/copyright
```

- Control archive contains **only** `./control` (496 B, listed via `zstd -dc control.tar.zst | tar tvf -`): no `conffiles`, `md5sums`, `postinst`/`prerm` maintainer scripts. Clean, minimal package.
- `/usr/bin` contains **both** `sovera` and `sovera-extwasm`, mode 0755. Their sha256 (`980fbd1b…` / `d506123c…`) are byte-identical to the Linux tar.gz binaries. `file` on both: same ELF x86-64 stripped results as §3.
- Flags: (a) no `Depends:` despite dynamic glibc linkage (interpreter `/lib64/ld-linux-x86-64.so.2`) — installs on Debian/Ubuntu in practice, but the dependency is undeclared; (b) version is `0.1.0`, not `0.1.0-alpha.1` (numeric-version normalisation in the linux-packages job) while the archive beside it says alpha.1 — see §7; (c) description’s “desktop faces” overclaims what is installed (no GUI binary, §2); (d) no icons, `.desktop` file or man pages. Apt `Packages` entry (downloaded) agrees: `Version: 0.1.0`, `Size: 8881154`, `SHA256: cc5ee7a4…`, `Installed-Size: 28552` (= 29,170,352 B binaries + docs in KiB).

## 6. RPM package (`sovera-0.1.0-1.x86_64.rpm`)

No `rpm`/`rpm2cpio` on this host (`which` → none), so: Python
header parse (lead magic `edabeedb`, name `sovera-0.1.0-1`;
signature header 4 tags; main header 65 tags) + `zstd -dc` on
the payload (8,869,091 B → 29,169,996 B cpio-shaped stream whose
two ELF entries are each preceded by a 16-byte `07070X…` prefix
and terminated by a `070701…TRAILER!!!` record).

Header evidence:

```text
NAME=sovera  VERSION=0.1.0  RELEASE=1  ARCH=x86_64   LICENSE=GPL-3.0-or-later
SUMMARY=Accessible, keyboard-first file manager
URL=https://github.com/20Youssef10/sovera
BASENAMES=[sovera, sovera-extwasm]  DIRNAMES=[/usr/bin/]  FILEMODES=[33261, 33261]  (=0100755)
PAYLOADCOMPRESSOR: zstd payload (zstd frame at payload offset; gzip/xz both fail)
signature header tags present: SHA256 (tag 273) only — no RSA/DSA signature tags (267/268 absent)
```

- Payload verification: slicing the two ELF payloads between the
  entry prefixes and hashing gives
  `2149606d…606e43c` (14,067,312 B) and `1d9dc25d…7d27c09ab8`
  (15,102,528 B) — **exactly the header FILEDIGESTS**, in
  BASENAMES order. Both are `ELF 64-bit LSB pie executable,
  x86-64, dynamically linked, …, stripped` with the **same
  BuildIDs** as the tar/deb binaries, each exactly 256 B smaller
  (rpmbuild section-table trim). So `/usr/bin` payload = both
  binaries, exec mode, no other files (no `%license`/`%doc`
  payload files despite the spec macros — cf. deb §5), no
  scriptlets evidenced in header tags.
- **Signing flag (P0/P1): the uploaded RPM is unsigned.** Its
  sha256 `4e270318…` matches MANIFEST’s *linux-packages* entry,
  not the *rpm-repo* entry `98eb1f4d…`; the signature header
  contains no RSA/DSA tag. The GPG-signed copy exists only as a
  hash in MANIFEST/SHA256SUMS/the notes table — it is not among
  the 77 GitHub assets (basename collision, §1). The Ed25519
  sidecar does verify over the unsigned copy.
- Same flags as deb: version `0.1.0-1` (not alpha.1), description
  mentions “desktop faces” with no GUI shipped, no icons/desktop
  files. Limitation: without `rpmbuild`/`rpm` tooling on the
  host, tag evidence relies on the documented RPM header layout
  (cross-validated by the payload digest match above); no
  `rpm -K`/signature verification was possible — and none is
  needed to conclude “unsigned”, given the missing sig tags and
  the hash mismatch with the signed copy.

## 7. Release-notes accuracy

Source: `gh release view v0.1.0-alpha.1 --json body` (quoted
exactly) vs §§1–6. Release metadata: `isPrerelease=true`,
`isDraft=false`, tag `v0.1.0-alpha.1`.

Accurate claims:

- > “Android APKs: signed with the GA keystore certificate CN=SOVERA GA.” — out of scope for this audit (not verified here); MANIFEST agrees (`signing.android_apks: ga-keystore CN=SOVERA GA`).
- > “Artefact checksums: SHA256SUMS plus per-artefact Ed25519 .sig sidecars, signed with the registry Ed25519 key (fingerprint 79f657a2…354500e6) and verified in-workflow before publish.” — **verified true** for every downloaded artefact (§1, 9/9 sidecars).
- > “Unsigned pending accounts: macOS signing/notarisation and Windows Authenticode are not applied in this run (no Apple/Azure account secrets configured); desktop archives and .deb/.rpm package files themselves are covered only by the SHA-256/Ed25519 sidecars above, where present.” — **verified true**: no `LC_CODE_SIGNATURE` (§2), empty PE cert tables (§§3–4), unsigned RPM (§6).
- Benchmark/A11y sections (“P-G2 … OPEN”, “TalkBack acceptance journeys are OPEN”) match MANIFEST (`benchmarks.P-G2.status: OPEN`, `accessibility.talkback_journeys: OPEN`).
- Artefact SHA-256 table rows match the downloaded files for all
  non-Android artefacts checked (archives, Setup.exe, deb) —
  except the RPM row ambiguity below.

Contradicted / misleading claims:

1. > “apt/RPM repository trees: signed with GPG key 1C23EA45…D04F73 (fingerprint pinned and verified in-workflow).”
  `repomd.xml.asc` and apt `Release.gpg`/`InRelease` exist as
   assets (hashes match MANIFEST), so the *trees* may be signed
   — but the downloadable `sovera-0.1.0-1.x86_64.rpm` asset is
   the **unsigned** linux-packages copy (§6), while the notes’
   own table lists two different hashes for the same filename:
   `linux-packages/…rpm = 4e270318…` and
   `rpm-repo/…rpm = 98eb1f4d…`. A user cannot obtain the signed
   RPM from this release. **Claim effectively false for the
   RPM file users download.**
2. > “APKs are unsigned unless all five signing secrets were present in the build job; no key material is stored in this repository.” (Security summary)
   Directly contradicts the Signing section’s “signed with the
   GA keystore” (and MANIFEST). Template boilerplate left in the
   published body.
3. Highlights are still the placeholder:
   > “(Placeholder — highlights to be completed by the release owner.)”
   (Also: notes contain no statement that desktop artefacts are
   CLI/TUI-only — a reader reasonably expects the GUI from
   “platforms: windows/macos/linux” and the deb/rpm description
   “terminal CLI, TUI and desktop faces”, yet no GUI binary is
   in any artefact, §2.)
4. Version naming split: archives/MANIFEST/binaries
   `0.1.0-alpha.1` vs deb `sovera_0.1.0_amd64.deb` (control
   `Version: 0.1.0`) and rpm `sovera-0.1.0-1.x86_64.rpm`
   (`VERSION=0.1.0`, `RELEASE=1`). Internally consistent per
   channel, but the notes never explain the difference.
5. Apt arm64 index is empty while the repo advertises it: the
   downloaded apt `Release` lists `Architectures: amd64 arm64`
   with `main/binary-arm64/Packages` size **0**
   (sha256 `e3b0c442…`, the empty-file hash, also in the notes
   table). The arm64 `Packages`/`Release` files are not even
   present as assets (basename collision, §1) — only the amd64
   index a user can actually fetch is complete.
6. Asset-list hygiene: 77 assets include repo-internal flattened
   files (`checksums.db`, `version`, `distributions`,
   `*-primary.xml.zst`, …) with no explanation in the notes;
   several MANIFEST paths (per-arch apt `Release` files, signed
   RPM, `linux-packages/SHA256SUMS`) have no corresponding asset.

## 8. Verdict per artefact and prioritised fixes

| Artefact | Verdict | Evidence (§) |
|---|---|---|
| Linux tar.gz | **PASS** (integrity/contents), WARN product | Hash+Ed25519 PASS; ELF x86-64 stripped, exec bits set (§§1–3). WARN: CLI/TUI+companion only, no GUI/docs/icons |
| macOS tar.gz | **WARN** | Hash+Ed25519 PASS; Mach-O x86_64 verified. WARN: no `.app` bundle, no `Info.plist`/icon, no code signature (documented), no GUI |
| Windows zip | **PASS / WARN** | Hash+Ed25519 PASS; PE32+ x86-64 both exes. WARN: unsigned (documented), no GUI |
| `Sovera-Setup.exe` (NSIS) | **PASS / WARN** | Hash PASS; NSIS 3.13 stub, full version-info block (FileVersion 0.1.0.0 / ProductVersion 0.1.0-alpha.1). WARN: unsigned, default icon, installs CLI shortcut only, uninstaller scripted but not payload-verifiable |
| `.deb` | **PASS / WARN** | Hash+Ed25519 PASS; `dpkg-deb` clean, both binaries 0755, byte-identical to tar (§5). WARN: no `Depends:`, version `0.1.0` ≠ alpha.1, description overclaims GUI, no desktop integration files |
| `.rpm` | **FAIL (signing/availability)** | Hash matches the *unsigned* copy; signed copy in MANIFEST/notes is not a downloadable asset; sig header has no RSA/DSA tag (§6). Payload itself verified PASS vs header digests |
| `SHA256SUMS` + `.sig`, pubkey, `MANIFEST.json` | **PASS** (with WARN) | All hashes and 9 Ed25519 verifications PASS; fingerprint matches notes. WARN: MANIFEST basename collisions vs flat assets (§1) |
| Release notes | **WARN** | Signing/unsigned claims mostly accurate (§7); contradicted by unsigned-RPM asset, stale “APKs are unsigned unless…” line, placeholder Highlights, unexplained 0.1.0 vs alpha.1 split |

### P0 — user-visible breakage

1. **Ship (or explicitly disclaim) the GUI.** No desktop artefact
   contains `sovera-gui`; `make_archive.sh`/desktop job build
   only sovera-term + sovera-extwasm. Either add the GUI binary
   to the archives/installer/packages (with `.desktop`/`.app`
   integration), or state “CLI/TUI only — GUI not included in
   this prerelease” in the notes and package descriptions.
2. **Fix the asset-collision flattening.** Upload staged paths
   distinctly (or drop repo-internal files from the release
   assets): today the signed RPM (`98eb1f4d…`), per-arch apt
   `Release` files and arm64 `Packages` are silently lost, and
   the notes advertise hashes for files users cannot download.
   The downloadable RPM must be the signed one (or notes must
   say unsigned).

### P1 — naming/metadata

3. Unify version presentation: explain or fix `0.1.0` (.deb/.rpm)
   vs `0.1.0-alpha.1` (archives/binaries/NSIS ProductVersion).
4. Add `Depends: libc6` (or equivalent) to deb control; consider
   the same for rpm `RequireName` (currently only
   `sovera`, `sovera(x86-64)` self-provides evidenced).
5. Correct the notes: remove the “APKs are unsigned unless…”
   boilerplate contradiction, replace placeholder Highlights,
   note the empty arm64 apt index (or populate/drop arm64 from
   `Architectures:`), and record sizes in MANIFEST.json.
6. Wire brand icons into desktop bundles (`.ico` for NSIS/
   shortcut, `.icns` + `Info.plist` for a macOS `.app`, hicolor
   png + `.desktop` for deb/rpm) — the desktop analogue of the
   Android mipmap fix already in progress.

### P2 — polish

7. Include docs (README/LICENSE) in tarballs; add man pages or
   `.desktop` entries to deb/rpm; populate deb `changelog.gz`
   beyond the one-line stub; ship GPL text in rpm (`%license`
   currently produces no files).
8. Note Mach-O binaries carry `LC_SYMTAB` (not reported stripped
   by `file`) — strip for size parity with ELF/PE if desired.

---

*Audit generated read-only from the published assets; downloads
and all extraction stayed under `/tmp/opencode/release-validate/`
(≈59 MB downloaded, no binary executed). The only repo file
written by this workstream is this report. No secrets were read
or printed; release assets are public.*
