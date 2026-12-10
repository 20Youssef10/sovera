# Third-party notices

SOVERA is licensed under GPL-3.0-or-later (see [../LICENSE](../LICENSE)). This file collects attribution for bundled third-party code whose licences require notice retention in redistribution. Versions below are the versions locked in `Cargo.lock` at the time of writing (2026-12-11); when a lockfile bump changes a bundled component, update its row here in the same change.

| Component (locked) | Where it enters SOVERA | Licence / notice basis |
|---|---|---|
| `unrar` / `unrar_sys` 0.5.8 (wrapper crates) | `sovera-archive` behind the opt-in `rar` feature only | Wrapper metadata expression `MIT OR Apache-2.0` (crates.io / crate `Cargo.toml`). **The bundled UnRAR C++ sources are governed by the UnRAR licence below, which is stricter than the wrapper expression** — see the required paragraph. |
| UnRAR (vendored in `unrar_sys` 0.5.8, `vendor/unrar/`) | Native RAR decompression, `archives-rar` CI job only; **not in shipped builds** | Freeware licence by Alexander Roshal; full required notice paragraph reproduced below. |
| `bzip2` 0.6.1 / `libbz2-rs-sys` 0.2.7 | zip/tar bzip2 codecs in `sovera-archive` | Rust port of bzip2; the historical bzip2 1.0.6 C sources carry the bzip2 licence (notice retention; not an SPDX id — carried as `bzip2-1.0.6` in `deny.toml`). |
| `xz2` 0.1.7 / `lzma-sys` 0.1.20 | xz/lzma codecs (tar, zip) in `sovera-archive` | xz/liblzma bundled C sources under their upstream licences (public-domain-derived with notices retained in `lzma-sys`'s bundled `COPYING` files); wrapper crates are `MIT OR Apache-2.0`. |
| `zstd-sys` 2.2.0+zstd.1.6.0 / `zstd` 0.14 | zstd codecs (zip/tar) in `sovera-archive` | BSD-3-Clause AND BSD-2-Clause (crates.io metadata for `zstd-sys` 2.2.0+zstd.1.6.0); retain the zstd copyright/licence texts shipped in the crate. |
| `libsqlite3-sys` 0.40.0 via `rusqlite` 0.43.0 (`bundled` feature, root `Cargo.toml`) | SQLite state/grant/audit stores in `sovera-core` | SQLite is public domain (upstream `sqlite3.c` header); retain that notice in redistribution. |
| `sevenz-rust2` 0.27.0, `zip` 9.9.0, `tar` 0.4, `flate2` | Archive formats in `sovera-archive` / `sovera-ext` | Per-crate licences as declared on crates.io; covered by the `cargo-deny` allow-list in `deny.toml` and the SBOM-less release `MANIFEST.json` checksum manifest (no SBOM is generated today — see [../README.md](../README.md#distribution)). |

## UnRAR — required notice paragraph

Source: `vendor/unrar/license.txt` inside the `unrar_sys` 0.5.8 crate file downloaded from crates.io (2026-12-11, `https://crates.io/api/v1/crates/unrar_sys/0.5.8/download`); the same text ships in every `unrar_sys` 0.5.x release. Item 2 of that licence requires that the full paragraph, starting from the words "UnRAR source code", be included in the licence or documentation and in source comments of the resulting package. Reproduced verbatim:

> UnRAR source code may be used in any software to handle RAR archives without limitations free of charge, but cannot be used to develop RAR (WinRAR) compatible archiver and to re-create RAR compression algorithm, which is proprietary. Distribution of modified UnRAR source code in separate form or as a part of other software is permitted, provided that full text of this paragraph, starting from "UnRAR source code" words, is included in license, or in documentation if license is not available, and in source code comments of resulting package.

All copyrights to RAR and the utility UnRAR are exclusively owned by the author — Alexander Roshal. The UnRAR utility is distributed "AS IS" with no warranty of any kind; see the bundled `license.txt` in the `unrar_sys` crate for the complete terms.

## Status note

`rar` reading is **opt-in and not in shipped builds**: no shipped face enables `sovera-archive`'s `rar` feature (only the dedicated `archives-rar` CI job does), and `crates/sovera-term/Cargo.toml` uses `sovera-archive`'s default features. This notice therefore discharges the documentation obligation for the vendored code as present in the tree; enabling `rar` in a shipped build additionally requires the commercial-use reassessment recorded in [../docs/m6-security.md](../docs/m6-security.md) §3. `deny.toml`'s `LicenseRef-Unrar` placeholder exceptions are owned by the DevOps/release workstream and are not edited here; note that the crates.io metadata expression for both wrapper crates is `MIT OR Apache-2.0`, already allow-listed — the bundled UnRAR terms above are the real gate.
