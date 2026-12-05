// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

//! No-op bridges for targets without a desktop windowing system.
//!
//! Android, iOS and any other non-desktop target compile this module instead
//! of the desktop module. The public API is unchanged so front ends
//! can call the same entry points everywhere; they simply report that nothing
//! is available rather than failing at compile time.

use crate::{HotkeyAction, NativeError};

/// No dialog can be shown on this target.
pub(crate) fn open_file() -> Option<String> {
    None
}

/// No dialog can be shown on this target.
pub(crate) fn pick_folder() -> Option<String> {
    None
}

/// No dialog can be shown on this target.
pub(crate) fn save_file(_default_name: &str) -> Option<String> {
    None
}

/// Global shortcuts are not supported on this target.
pub(crate) fn register<F>(_callback: F) -> Result<(), NativeError>
where
    F: Fn(HotkeyAction) + Send + 'static,
{
    Err(NativeError::Unavailable(
        "global hotkeys are not supported on this target".to_owned(),
    ))
}
