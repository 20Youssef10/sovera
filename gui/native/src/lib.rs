// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

//! Platform integration layer for the SOVERA GUI.
//!
//! Native menus, tray, file dialogs, global hotkeys, taskbar progress and
//! mobile share sheets land at M4 behind per-platform, feature-gated modules,
//! each with a no-op fallback (docs/04-architecture.md, ADR-0012). At M0 the
//! crate only reports the host platform and an empty capability list, so it
//! stays dependency-free and compiles for every target.
//!
//! `unsafe` is forbidden here until the FFI bridges arrive; the M4 work will
//! narrow this to `deny(unsafe_code)` with documented per-module allowances.

#![forbid(unsafe_code)]

/// Operating system the current binary targets.
///
/// Returns one of `"windows"`, `"macos"`, `"linux"`, `"android"`, `"ios"` or
/// `"unknown"` when the target is not one SOVERA supports.
pub fn platform() -> &'static str {
    if cfg!(target_os = "windows") {
        "windows"
    } else if cfg!(target_os = "macos") {
        "macos"
    } else if cfg!(target_os = "linux") {
        "linux"
    } else if cfg!(target_os = "android") {
        "android"
    } else if cfg!(target_os = "ios") {
        "ios"
    } else {
        "unknown"
    }
}

/// Native capabilities available on this build.
///
/// Empty at M0; native bridges land at M4.
pub fn capabilities() -> &'static [&'static str] {
    &[]
}

#[cfg(test)]
mod tests {
    use super::{capabilities, platform};

    const KNOWN_PLATFORMS: [&str; 6] = ["windows", "macos", "linux", "android", "ios", "unknown"];

    #[test]
    fn platform_is_one_of_the_known_strings() {
        let reported = platform();
        assert!(
            KNOWN_PLATFORMS.contains(&reported),
            "unexpected platform {reported:?}"
        );
    }

    #[test]
    fn capabilities_are_empty_at_m0() {
        assert!(capabilities().is_empty());
    }
}
