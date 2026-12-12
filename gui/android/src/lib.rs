// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

//! SOVERA's Android shell: Slint NativeActivity entry point and typed JNI seams.
//!
//! ADR-0016 D1/D2/D5. This is the only workspace member that enables
//! `slint/backend-android-activity-06`; the backend is chosen at compile time,
//! so no `SLINT_BACKEND` environment variable may be set on Android.
//!
//! All state still lives in `sovera_gui::GuiApp`. The mobile face is the
//! `MobileWindow` variant of the same `gui/app/ui/app.slint` tree, and every
//! callback here routes to `GuiApp::handle_action` on the Slint UI thread.

#![deny(unsafe_code)]

#[cfg(target_os = "android")]
mod bridge;
mod library;
mod mobile;
mod seams;

pub use library::MediaLibraryProvider;

pub use mobile::{apply_mobile_snapshot, create_mobile_ui, run_mobile};
pub use seams::{
    A11yActionWire, A11yHostView, A11yInjector, A11yIntentSink, InstalledApp, JavaActivityHandle,
    JavaActivitySupplier, JavaBridgeAttacher, SafHostBridge, SafMode, SafRequest, SafResult,
    SafResultSink, SeamError, SystemEntry, SystemEntryState, attach_java_bridge, inject_a11y,
    install_a11y_injector, install_java_activity_supplier, install_java_bridge_attacher,
    install_saf_host_bridge, map_a11y_intent, register_saf_host, request_saf,
    row_index_from_node_id, set_java_activity, validated_a11y_action,
};

slint::include_modules!();

/// NativeActivity entry point.
///
/// Edition 2024 requires `#[unsafe(no_mangle)]` for the exported symbol; that
/// attribute is the **only** unsafe construct in this crate and is covered by
/// the local `allow` below (ADR-0016 D5).
#[cfg(target_os = "android")]
#[allow(unsafe_code)]
#[unsafe(no_mangle)]
fn android_main(app: slint::android::AndroidApp) {
    use slint::android::android_activity::{MainEvent, PollEvent};

    // First launch: cache the borrowed JavaVM before the Activity is supplied,
    // so the JNI agent can promote the unowned Activity ref with NewGlobalRef.
    if let Err(error) = sovera_gui_native::android::set_java_vm_from_ptr(app.vm_as_ptr() as usize) {
        eprintln!("sovera-gui-android: set Java VM: {error}");
    }

    // `activity_as_ptr()` is already an unowned JNI global reference. Carry it
    // across the typed seam as `usize`: no unsafe, and no second GlobalRef /
    // AutoLocal wrapper that would delete a reference we do not own.
    let activity = seams::JavaActivityHandle::from_ptr(app.activity_as_ptr());

    if let Err(error) = slint::android::init_with_event_listener(app, |event| {
        if let PollEvent::Main(MainEvent::Resume { .. }) = event {
            if let Err(error) = sovera_gui_native::android::reconcile_saf_permissions() {
                eprintln!("sovera-gui-android: reconcile SAF permissions: {error}");
            }
        }
    }) {
        eprintln!("sovera-gui-android: slint::android::init failed: {error}");
        return;
    }

    // Install the supplier before handing over the Activity pointer; otherwise
    // `set_java_activity` would find no taker and the bridge would stay detached.
    bridge::install_activity_supplier();
    if !seams::set_java_activity(activity) {
        eprintln!(
            "sovera-gui-android: Java Activity supplier unavailable; JNI bridge stays detached"
        );
    }

    // M4-JNI: AccessKit root view hook — `bridge::install` configures the
    // canonical tree source from `GuiApp::a11y_snapshot()` and the intent sink
    // from `sovera_gui::a11y_intent_for_gui_action`, on the UI thread only.
    //
    // M4-JNI: SAF host bridge — `bridge::install` installs the JniFacade and
    // registers the SAF backend before `SoveraBridge.init(Activity)` is invoked
    // through `seams::attach_java_bridge()`.
    if let Err(error) = mobile::run_mobile() {
        eprintln!("sovera-gui-android: {error}");
    }

    if let Err(error) = sovera_gui_native::android::dispose_java_bridge() {
        eprintln!("sovera-gui-android: dispose Java bridge: {error}");
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;

    #[test]
    fn public_seam_surface_is_send_sync() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<Arc<dyn JavaBridgeAttacher>>();
        assert_send_sync::<Arc<dyn JavaActivitySupplier>>();
        assert_send_sync::<Arc<dyn A11yInjector>>();
        assert_send_sync::<Arc<dyn SafHostBridge>>();
    }

    #[test]
    fn activity_handle_does_not_take_ownership() {
        let handle = JavaActivityHandle::from_ptr(std::ptr::null_mut());
        assert_eq!(handle.raw(), 0);
        assert_eq!(
            JavaActivityHandle::from_ptr(0x1234 as *mut std::ffi::c_void).raw(),
            0x1234
        );
    }
}
