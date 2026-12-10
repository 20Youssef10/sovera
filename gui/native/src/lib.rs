// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

//! Platform integration layer for the SOVERA GUI.
//!
//! M3 adds two bridges: native file dialogs via [`NativeBridge`] and
//! system-wide keyboard shortcuts via [`register_global_shortcuts`]. Menus,
//! tray, taskbar progress and share sheets remain planned for M4 behind their
//! own per-platform modules (docs/04-architecture.md, ADR-0012).
//!
//! # Platform gating and headless safety
//!
//! The bridges are fully implemented on Linux, macOS and Windows. Every other
//! target compiles no-op fallbacks: dialog calls return `None` and hotkey
//! registration returns [`NativeError::Unavailable`].
//!
//! Even on a supported target there may be no windowing system, for example
//! in headless CI. Dialog calls return `None` instead of panicking, and callers
//! must treat `None` as "the user cancelled or no dialog could be shown"; the
//! two cases are deliberately not distinguished.
//!
//! # Hotkey callback threading
//!
//! Callbacks are delivered on the hotkey manager's dedicated listener thread,
//! **not** on the GUI thread. They must be cheap and must not touch UI state
//! directly: front ends should marshal the [`HotkeyAction`] to their own UI
//! thread or event loop. Registration is best effort — a shortcut already
//! claimed by another application is skipped rather than aborting start-up,
//! and a complete failure is reported as [`NativeError::Unavailable`].
//!
//! `unsafe` is denied by default (ADR-0016 D5). Exactly three localised
//! sites are allowed in the Android bridge: the JNIEnv borrow from the
//! calling thread's frame, the unowned-Activity promotion borrow, and the
//! InjectingAdapter construction on the UI thread.

#![deny(unsafe_code)]

#[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
mod desktop;
#[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
mod fallback;

#[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
use desktop as imp;
#[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
use fallback as imp;

/// Android JNI/AccessKit bridge. The contract module and its fakes are
/// portable; the real JNI and adapter modules are gated on `target_os`.
pub mod android;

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
/// Lists the bridges compiled into this crate: `"file-dialogs"` and
/// `"global-hotkeys"`. On targets without a desktop windowing system these are
/// no-op fallbacks (dialogs return `None`, registration returns an error), and
/// headless CI may do the same even on a desktop target.
pub fn capabilities() -> &'static [&'static str] {
    &["file-dialogs", "global-hotkeys"]
}

/// Entries to the native file-dialog bridge.
///
/// Every call is synchronous and blocks until the dialog closes. All three
/// methods return `None` when the user cancels, when no windowing system is
/// available (headless CI) or when the target has no desktop support. Callers
/// should therefore always provide a keyboard/manual path as an alternative.
pub struct NativeBridge;

impl NativeBridge {
    /// Ask the user for a single file to open.
    pub fn open_file() -> Option<String> {
        imp::open_file()
    }

    /// Ask the user for a directory.
    pub fn pick_folder() -> Option<String> {
        imp::pick_folder()
    }

    /// Ask the user where to save a file, pre-filling `default_name`.
    pub fn save_file(default_name: &str) -> Option<String> {
        imp::save_file(default_name)
    }
}

/// An action triggered by a registered global shortcut.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HotkeyAction {
    /// Command palette (`Ctrl`/`Cmd`+`K`).
    Palette,
    /// Open a new tab (`Ctrl`/`Cmd`+`T`).
    NewTab,
    /// Close the current tab (`Ctrl`/`Cmd`+`W`).
    CloseTab,
    /// Toggle the Pro surface (`F8`).
    TogglePro,
    /// Focus in-app search (`Ctrl`/`Cmd`+`F`).
    Search,
}

/// Failure reported by a native bridge.
#[derive(Debug, thiserror::Error)]
pub enum NativeError {
    /// The bridge is unavailable on this target or host, or every shortcut
    /// was already claimed by another application.
    #[error("native integration unavailable: {0}")]
    Unavailable(String),
}

/// Register the standard SOVERA global shortcuts.
///
/// Shortcuts are `Ctrl`/`Cmd`+`K` (palette), `Ctrl`/`Cmd`+`T` (new tab),
/// `Ctrl`/`Cmd`+`W` (close tab), `F8` (Pro toggle) and `Ctrl`/`Cmd`+`F`
/// (search). Registration is best effort: individual shortcuts that cannot be
/// claimed are skipped, and `NativeError::Unavailable` is returned only when
/// the manager cannot be created, no shortcut could be registered, or the
/// listener thread cannot be started. This error must never abort the GUI.
///
/// `callback` runs on the hotkey manager's listener thread, so it should only
/// enqueue work for the front end's UI thread.
pub fn register_global_shortcuts<F>(callback: F) -> Result<(), NativeError>
where
    F: Fn(HotkeyAction) + Send + 'static,
{
    imp::register(callback)
}

#[cfg(test)]
mod tests {
    use super::{capabilities, platform, HotkeyAction, NativeBridge, NativeError};

    const KNOWN_PLATFORMS: [&str; 6] = ["windows", "macos", "linux", "android", "ios", "unknown"];
    const BRIDGES: [&str; 2] = ["file-dialogs", "global-hotkeys"];

    #[test]
    fn platform_is_one_of_the_known_strings() {
        let reported = platform();
        assert!(
            KNOWN_PLATFORMS.contains(&reported),
            "unexpected platform {reported:?}"
        );
    }

    #[test]
    fn capabilities_list_the_compiled_bridges() {
        for bridge in BRIDGES {
            assert!(
                capabilities().contains(&bridge),
                "missing capability {bridge:?}"
            );
        }
    }

    #[test]
    fn hotkey_actions_are_distinct() {
        let actions = [
            HotkeyAction::Palette,
            HotkeyAction::NewTab,
            HotkeyAction::CloseTab,
            HotkeyAction::TogglePro,
            HotkeyAction::Search,
        ];
        let copied = actions;
        assert_eq!(copied, actions);
        for (index, action) in actions.iter().enumerate() {
            assert!(
                actions
                    .iter()
                    .skip(index + 1)
                    .all(|other| *other != *action),
                "duplicate action {action:?}"
            );
        }
    }

    // Dialog entry points are checked at compile time only: calling them in a
    // test would block (or fail) because CI has no windowing system.
    #[test]
    fn dialog_entry_points_have_the_expected_signatures() {
        let _open: fn() -> Option<String> = NativeBridge::open_file;
        let _folder: fn() -> Option<String> = NativeBridge::pick_folder;
        let _save: fn(&str) -> Option<String> = NativeBridge::save_file;
    }

    #[test]
    fn native_error_reports_the_reason() {
        let error = NativeError::Unavailable("headless host".to_owned());
        assert_eq!(
            error.to_string(),
            "native integration unavailable: headless host"
        );
    }
}
