// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

//! Thin mobile adapter over the *unmodified* desktop state API.
//!
//! `sovera_gui::{GuiApp, GuiSnapshot, apply_snapshot, create_ui}` keep their
//! signatures; this module adds the parallel `create_mobile_ui` /
//! `apply_mobile_snapshot` pair for the `MobileWindow` face of the same shared
//! `.slint` tree. No GUI logic is forked: every mutation still goes through
//! `GuiApp::handle_action`.

use std::sync::{Arc, Mutex, RwLock};

use slint::{ComponentHandle, Global as _, Model as _, ModelRc, SharedString, VecModel};
use sovera_core::{Entry, EntryKind};
use sovera_gui::{GuiAction, GuiApp, GuiError, GuiSnapshot, theme_tokens};
use sovera_vfs::VfsBackend;

use crate::{FileRow, MobileWindow, SoveraTheme};

/// SAF backend installed by the JNI bridge for `content://` roots.
///
/// Replaceable: when a grant is revoked we rebuild the backend with a smaller
/// root allow-list, so a stale `Arc` can never keep a revoked root usable.
static SAF_BACKEND: RwLock<Option<Arc<dyn VfsBackend>>> = RwLock::new(None);

/// Installs (or replaces) the SAF backend used for preview/listing of SAF roots.
pub(crate) fn install_saf_backend(backend: Arc<dyn VfsBackend>) {
    if let Ok(mut slot) = SAF_BACKEND.write() {
        *slot = Some(backend);
    }
}

/// Creates the ADR-0016 mobile face. Desktop `create_ui()` is untouched.
pub fn create_mobile_ui() -> Result<MobileWindow, slint::PlatformError> {
    MobileWindow::new()
}

/// Mirrors a snapshot into `MobileWindow`.
///
/// This mirrors `sovera_gui::apply_snapshot` field for field, then rebinds the
/// same theme globals. It does not replace that function or change its type.
pub fn apply_mobile_snapshot(ui: &MobileWindow, snap: &GuiSnapshot) -> Result<(), GuiError> {
    ui.set_theme(SharedString::from(snap.theme.as_str()));
    ui.set_pro(snap.pro);
    ui.set_rtl(snap.rtl);
    ui.set_root_path(SharedString::from(snap.root.as_str()));
    ui.set_selected(as_i32(snap.selected));
    ui.set_status(SharedString::from(snap.status.as_str()));
    ui.set_breadcrumb_text(SharedString::from(snap.root.as_str()));

    let fallback = sovera_gui::theme_tokens("sovera.light")
        .expect("the bundled light theme must always be available");
    let tokens = theme_tokens(&snap.theme).unwrap_or(fallback);
    let globals = SoveraTheme::get(ui);
    globals.set_theme_id(SharedString::from(snap.theme.as_str()));
    globals.set_bg_primary(parse_colour(&tokens.bg_primary));
    globals.set_fg_primary(parse_colour(&tokens.fg_primary));
    globals.set_accent(parse_colour(&tokens.accent_primary));
    Ok(())
}

/// Builds state, mirrors the first snapshot and runs the Slint event loop.
pub fn run_mobile() -> Result<(), GuiError> {
    let ui = create_mobile_ui()?;
    let controller = Arc::new(Mutex::new(GuiApp::new()?));

    // M4-JNI: AccessKit root view hook + SAF host bridge are wired here, before
    // the Java helper is attached, by the canonical bridge installation.
    // The receiver stays on this UI thread; JNI callbacks only enqueue commands.
    #[cfg(target_os = "android")]
    let (bridge, commands) = crate::bridge::install(Arc::clone(&controller))
        .map_err(|message| GuiError::Io(std::io::Error::other(message)))?;
    #[cfg(target_os = "android")]
    let _command_pump = start_command_pump(&ui, Arc::clone(&controller), bridge, commands);

    {
        let guard = controller
            .lock()
            .map_err(|_| GuiError::Io(std::io::Error::other("GUI state lock poisoned")))?;
        refresh(&ui, &guard)?;
    }
    wire_callbacks(&ui, Arc::clone(&controller));

    ui.run()?;
    Ok(())
}

/// Drains UI commands on the Slint event-loop thread.
///
/// The timer callback is created and consumed on this thread, so it may hold
/// the non-Send window weak handle. The `Receiver` is not shared with JNI code.
#[cfg(target_os = "android")]
fn start_command_pump(
    ui: &MobileWindow,
    controller: Arc<Mutex<GuiApp>>,
    bridge: Arc<crate::bridge::FacadeState>,
    commands: std::sync::mpsc::Receiver<crate::bridge::UiCommand>,
) -> slint::Timer {
    use slint::{Timer, TimerMode};
    use std::time::Duration;

    let weak = ui.as_weak();
    let timer = Timer::default();
    timer.start(TimerMode::Repeated, Duration::from_millis(16), move || {
        let Some(ui) = weak.upgrade() else {
            return;
        };
        let mut changed = false;
        while let Ok(command) = commands.try_recv() {
            let Ok(mut app) = controller.lock() else {
                break;
            };
            crate::bridge::apply_command(&bridge, &mut app, command);
            changed = true;
        }
        if changed {
            if let Ok(app) = controller.lock() {
                let _ = refresh(&ui, &app);
            }
        }
    });
    // The caller keeps this Timer alive until the event loop returns.
    timer
}

pub(crate) fn refresh(ui: &MobileWindow, app: &GuiApp) -> Result<(), GuiError> {
    let snap = app.snapshot_state();
    apply_mobile_snapshot(ui, &snap)?;

    let rows = rows_for(&snap.root);
    ui.set_rows(ModelRc::new(VecModel::from(rows)));
    ui.set_tabs(ModelRc::new(VecModel::from(vec![SharedString::from(
        snap.root.as_str(),
    )])));
    ui.set_item_count(SharedString::from(format!(
        "{} items",
        ui.get_rows().row_count()
    )));
    Ok(())
}

fn wire_callbacks(ui: &MobileWindow, controller: Arc<Mutex<GuiApp>>) {
    let weak = ui.as_weak();

    ui.on_request_action({
        let weak = weak.clone();
        let controller = Arc::clone(&controller);
        move |command| {
            let Some(ui) = weak.upgrade() else {
                return;
            };
            let Ok(mut app) = controller.lock() else {
                return;
            };
            dispatch(&mut app, &command);
            let _ = refresh(&ui, &app);
        }
    });

    ui.on_request_open({
        let weak = weak.clone();
        let controller = Arc::clone(&controller);
        move |path| {
            let Some(ui) = weak.upgrade() else {
                return;
            };
            let Ok(mut app) = controller.lock() else {
                return;
            };
            app.handle_action(GuiAction::Open(path.to_string()));
            let _ = refresh(&ui, &app);
        }
    });

    ui.on_request_select({
        let weak = weak.clone();
        let controller = Arc::clone(&controller);
        move |index| {
            let Some(ui) = weak.upgrade() else {
                return;
            };
            let Ok(mut app) = controller.lock() else {
                return;
            };
            app.handle_action(GuiAction::Select(index.max(0) as usize));
            let _ = refresh(&ui, &app);
        }
    });

    ui.on_request_tab({
        let weak = weak.clone();
        let controller = Arc::clone(&controller);
        move |index| {
            let Some(ui) = weak.upgrade() else {
                return;
            };
            ui.set_active_tab(index);
            let tab = ui
                .get_tabs()
                .row_data(index.max(0) as usize)
                .map(|value| value.to_string());
            let Ok(mut app) = controller.lock() else {
                return;
            };
            if let Some(tab) = tab {
                app.handle_action(GuiAction::Open(tab));
            }
            let _ = apply_mobile_snapshot(&ui, &app.snapshot_state());
        }
    });
}

/// Maps a mobile callback command onto the shared state machine.
fn dispatch(app: &mut GuiApp, command: &str) {
    if let Some(index) = command.strip_prefix("toggle-mark:") {
        let index = index.parse::<usize>().unwrap_or(0);
        app.handle_action(GuiAction::ToggleMark(index));
        return;
    }

    match command {
        "back" | "Back" => app.handle_action(GuiAction::Back),
        "forward" | "Forward" => app.handle_action(GuiAction::Forward),
        "parent" | "Parent" => app.handle_action(GuiAction::Up),
        "open" | "Open" => {
            let root = app.snapshot_state().root;
            app.handle_action(GuiAction::Open(root));
        }
        "new-tab" | "New tab" => app.handle_action(GuiAction::NewTab),
        "close-tab" | "Close tab" => app.handle_action(GuiAction::CloseTab),
        "toggle-pro" | "Toggle Pro mode" => app.handle_action(GuiAction::TogglePro),
        "next-view" | "Next view" => app.handle_action(GuiAction::NextView),
        "help" | "Help" => app.handle_action(GuiAction::Help),
        _ => {}
    }
}

/// Lists the current root through the shared core VFS facade.
///
/// SAF roots use `Session::with_backend(root, mount.backend())`; local roots
/// keep `Session::open`. Both paths degrade to an empty model on listing errors.
pub(crate) fn entries_for(root: &str) -> Vec<Entry> {
    let Ok(path) = sovera_core::VfsPath::parse(root) else {
        return Vec::new();
    };
    let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    else {
        return Vec::new();
    };
    let session = if path.scheme() == "saf" {
        let backend = SAF_BACKEND
            .read()
            .ok()
            .and_then(|slot| slot.as_ref().cloned());
        match backend {
            Some(backend) => sovera_core::Session::with_backend(path, backend),
            None => return Vec::new(),
        }
    } else {
        sovera_core::Session::open(path)
    };
    let Ok(mut entries) = runtime.block_on(session.list()) else {
        return Vec::new();
    };
    entries.sort_by_key(|entry| {
        (
            !matches!(entry.kind, EntryKind::Dir),
            entry.name.to_lowercase(),
        )
    });
    entries
}

fn rows_for(root: &str) -> Vec<FileRow> {
    entries_for(root)
        .iter()
        .map(|entry| FileRow {
            name: SharedString::from(entry.name.as_str()),
            modified: SharedString::from("—"),
            size: SharedString::from(format_size(entry.size)),
            kind: SharedString::from(kind_label(&entry.kind)),
            marked: false,
        })
        .collect()
}

fn kind_label(kind: &EntryKind) -> &'static str {
    match kind {
        EntryKind::Dir => "Folder",
        EntryKind::Symlink { .. } => "Link",
        EntryKind::Other => "Other",
        EntryKind::File => "File",
    }
}

fn format_size(size: u64) -> String {
    const UNITS: [&str; 4] = ["B", "KB", "MB", "GB"];
    let (mut value, mut unit) = (size as f64, 0);
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{size} B")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

fn as_i32(value: usize) -> i32 {
    i32::try_from(value).unwrap_or(i32::MAX)
}

fn parse_colour(value: &str) -> slint::Color {
    let digits = value.strip_prefix('#').unwrap_or(value);
    if digits.len() != 6 {
        return slint::Color::from_rgb_u8(0, 0, 0);
    }
    let red = u8::from_str_radix(&digits[0..2], 16).unwrap_or(0);
    let green = u8::from_str_radix(&digits[2..4], 16).unwrap_or(0);
    let blue = u8::from_str_radix(&digits[4..6], 16).unwrap_or(0);
    slint::Color::from_rgb_u8(red, green, blue)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mobile_dispatch_uses_only_shared_actions() {
        let mut app = GuiApp::new().unwrap();
        dispatch(&mut app, "back");
        assert!(
            app.snapshot_state()
                .status
                .contains("Nothing to go back to")
        );
        dispatch(&mut app, "toggle-mark:2");
        assert!(app.snapshot_state().status.contains("marked row 2"));
    }

    #[test]
    fn size_labels_are_human_readable() {
        assert_eq!(format_size(0), "0 B");
        assert_eq!(format_size(2048), "2.0 KB");
    }
}
