// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

//! Full native bridges for Linux, macOS and Windows.
//!
//! [`open_file`], [`pick_folder`] and [`save_file`] wrap `rfd::FileDialog`;
//! [`register`] wraps `global-hotkey`. No third-party type escapes this
//! module: callers only see `String`, `Option` and [`HotkeyAction`].

use std::{panic::AssertUnwindSafe, path::Path};

use global_hotkey::{
    hotkey::{Code, HotKey, CMD_OR_CTRL},
    GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState,
};

use crate::{HotkeyAction, NativeError};

/// Convert a selected path into an owned display string.
///
/// Non-UTF-8 bytes are replaced with U+FFFD by `to_string_lossy`, so this can
/// never fail and callers never have to handle an invalid path.
fn path_to_string(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

/// Whether a desktop session is reachable from this process.
///
/// On Linux `rfd` needs X11 or Wayland (or a working desktop portal). CI
/// containers usually have neither, so return early instead of invoking a
/// backend that cannot show a dialog.
#[cfg(target_os = "linux")]
fn windowing_available() -> bool {
    std::env::var_os("DISPLAY").is_some() || std::env::var_os("WAYLAND_DISPLAY").is_some()
}

/// macOS and Windows always provide native dialog APIs.
#[cfg(not(target_os = "linux"))]
fn windowing_available() -> bool {
    true
}

/// Ask the user for a single file to open.
pub(crate) fn open_file() -> Option<String> {
    if !windowing_available() {
        return None;
    }
    rfd::FileDialog::new()
        .pick_file()
        .as_deref()
        .map(path_to_string)
}

/// Ask the user for a directory.
pub(crate) fn pick_folder() -> Option<String> {
    if !windowing_available() {
        return None;
    }
    rfd::FileDialog::new()
        .pick_folder()
        .as_deref()
        .map(path_to_string)
}

/// Ask the user where to save a file, pre-filling `default_name`.
pub(crate) fn save_file(default_name: &str) -> Option<String> {
    if !windowing_available() {
        return None;
    }
    rfd::FileDialog::new()
        .set_file_name(default_name.to_owned())
        .save_file()
        .as_deref()
        .map(path_to_string)
}

/// Register the standard shortcuts and start the event listener.
pub(crate) fn register<F>(callback: F) -> Result<(), NativeError>
where
    F: Fn(HotkeyAction) + Send + 'static,
{
    let manager = GlobalHotKeyManager::new().map_err(|error| {
        NativeError::Unavailable(format!("hotkey manager unavailable: {error}"))
    })?;

    // `CMD_OR_CTRL` resolves to Control on Linux/Windows and Command on macOS.
    let definitions = [
        (
            HotKey::new(Some(CMD_OR_CTRL), Code::KeyK),
            HotkeyAction::Palette,
        ),
        (
            HotKey::new(Some(CMD_OR_CTRL), Code::KeyT),
            HotkeyAction::NewTab,
        ),
        (
            HotKey::new(Some(CMD_OR_CTRL), Code::KeyW),
            HotkeyAction::CloseTab,
        ),
        (HotKey::new(None, Code::F8), HotkeyAction::TogglePro),
        (
            HotKey::new(Some(CMD_OR_CTRL), Code::KeyF),
            HotkeyAction::Search,
        ),
    ];

    let mut bindings = Vec::with_capacity(definitions.len());
    let mut failures = Vec::new();
    for (hotkey, action) in definitions {
        match manager.register(hotkey) {
            Ok(()) => bindings.push((hotkey.id(), action)),
            Err(error) => failures.push(format!("{hotkey}: {error}")),
        }
    }

    if bindings.is_empty() {
        return Err(NativeError::Unavailable(format!(
            "no global shortcuts could be registered: {}",
            failures.join("; ")
        )));
    }

    // Registrations are unregistered when the manager is dropped. Keep it
    // alive in this process without moving its non-Send handle to the thread;
    // the event channel is process-global and its receiver can be cloned.
    let _manager = Box::leak(Box::new(manager));
    let receiver = GlobalHotKeyEvent::receiver().clone();

    std::thread::Builder::new()
        .name("sovera-global-hotkeys".to_owned())
        .spawn(move || {
            loop {
                if let Ok(event) = receiver.try_recv() {
                    if event.state() != HotKeyState::Pressed {
                        continue;
                    }
                    let Some((_, action)) = bindings.iter().find(|(id, _)| *id == event.id())
                    else {
                        continue;
                    };
                    // A misbehaving callback must not kill the listener thread.
                    let _ = std::panic::catch_unwind(AssertUnwindSafe(|| callback(*action)));
                }
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
        })
        .map_err(|error| {
            NativeError::Unavailable(format!("hotkey listener thread unavailable: {error}"))
        })?;

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::path_to_string;
    use std::path::{Path, PathBuf};

    #[test]
    fn converts_normal_paths_to_owned_strings() {
        assert_eq!(
            path_to_string(Path::new("/tmp/sovera note.md")),
            "/tmp/sovera note.md"
        );
        assert_eq!(
            path_to_string(PathBuf::from("relative/file.txt").as_path()),
            "relative/file.txt"
        );
    }

    #[cfg(unix)]
    #[test]
    fn converts_non_utf8_paths_lossily() {
        use std::{ffi::OsString, os::unix::ffi::OsStringExt};

        let raw = OsString::from_vec(vec![
            b'/', b't', b'm', b'p', b'/', 0xff, b'.', b't', b'x', b't',
        ]);
        let converted = path_to_string(Path::new(&raw));
        assert!(converted.starts_with("/tmp/"));
        assert!(converted.contains('\u{fffd}'));
        assert!(converted.ends_with(".txt"));
    }
}
