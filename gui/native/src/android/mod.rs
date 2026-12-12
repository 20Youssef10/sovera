// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

//! Android JNI and accessibility bridge (ADR-0016 D1, D2, D3, D5).
//!
//! The crate root uses `#![deny(unsafe_code)]`. Exactly three unsafe sites
//! exist in this whole crate, all here and all narrowly scoped:
//!
//! 1. [`jni`] — borrowing a `JNIEnv` from the raw pointer of the calling
//!    thread's native method frame, never cached.
//! 2. [`jni`] promotion — borrowing the unowned Activity global ref handed
//!    over by `android_activity`, copied via `NewGlobalRef` into a ref this
//!    crate alone owns.
//! 3. [`a11y`] — constructing `InjectingAdapter` on the Android UI thread with
//!    a live root `View` that has no pre-existing accessibility delegate.
//!
//! (The fourth sanctioned site in the workspace is the single
//! `OwnedFd::from_raw_fd` block in `sovera-vfs`'s SAF backend.)
//!
//! [`contract`] is the portable, JNI-free part. It and its fakes are compiled
//! and tested on every platform; the two real modules are gated on
//! `target_os = "android"` so portable CI jobs stay clean.

#[cfg(target_os = "android")]
#[allow(unsafe_code)]
mod a11y;
#[cfg(target_os = "android")]
#[allow(unsafe_code)]
mod jni;

mod contract;

pub use contract::{
    facade, select_default_root, set_facade, should_auto_pick, A11yAction, A11yHost, AutoPickGuard,
    CountingA11yHost, FakeA11yHost, FakeJni, JniBridgeError, JniEvent, JniFacade, SafRequestKind,
    SafRoot, DOCUMENT_FLAG_DIR, DOCUMENT_FLAG_DIR_SUPPORTS_CREATE, DOCUMENT_FLAG_SUPPORTS_COPY,
    DOCUMENT_FLAG_SUPPORTS_DELETE, DOCUMENT_FLAG_SUPPORTS_RENAME, DOCUMENT_FLAG_SUPPORTS_WRITE,
    DOCUMENT_FLAG_VIRTUAL_DOCUMENT, PERMISSION_DENIED, PERMISSION_GRANTED, SAF_ERR_IO,
    SAF_ERR_NOT_FOUND, SAF_ERR_PERMISSION_DENIED, SAF_ERR_UNSUPPORTED, SAF_GRANT_READ,
    SAF_GRANT_WRITE, SAF_KIND_DIR, SAF_KIND_FILE, SAF_KIND_VIRTUAL, SAF_REQ_CREATE_DOCUMENT,
    SAF_REQ_OPEN_DOCUMENT, SAF_REQ_OPEN_TREE,
};

#[cfg(target_os = "android")]
pub use a11y::{
    a11y_host, configure_a11y, release_a11y_host, AndroidA11yHost, IntentSink, TreeSource,
};
#[cfg(target_os = "android")]
pub use jni::{
    attach_java_bridge, default_root_path, detach_java_vm, dispose_java_bridge, install_java_vm,
    installed_apps_json, media_delete_request, media_permissions_json, media_query,
    media_query_trashed, media_trash_request, reconcile_saf_permissions, register_android_saf,
    request_media_permissions, request_open_tree, request_tree_grant, saf_bridge,
    set_java_activity, set_java_activity_from_ptr, set_java_vm_from_ptr, system_entries_json,
    volumes_json, AndroidSafBridge, AndroidSafMount, JavaActivitySupplier, JavaBridgeAttacher,
    JniBridgeAttacher, JniJavaActivitySupplier,
};

/// Pointers to every Java-called JNI entry point.
///
/// The Android shell references this function at start-up so the linker
/// retains the `#[unsafe(no_mangle)]` exports in the cdylib instead of
/// garbage-collecting them as unreferenced dependency code.
#[cfg(target_os = "android")]
pub fn jni_entry_points() -> [*const (); 10] {
    [
        jni::Java_com_exapps_sovera_SoveraBridge_nativeAttach as *const (),
        jni::Java_com_exapps_sovera_SoveraBridge_nativeDetach as *const (),
        jni::Java_com_exapps_sovera_SoveraBridge_nativeOnBackPressed as *const (),
        jni::Java_com_exapps_sovera_SafBridge_nativeOnSafResult as *const (),
        jni::Java_com_exapps_sovera_SafBridge_nativeOnSafPermissions as *const (),
        jni::Java_com_exapps_sovera_SafBridge_nativeOnSafFailure as *const (),
        jni::Java_com_exapps_sovera_MediaBridge_nativeOnPermissionsResult as *const (),
        jni::Java_com_exapps_sovera_MediaBridge_nativeOnConsentResult as *const (),
        a11y::Java_com_exapps_sovera_A11yBridge_nativeInjectA11y as *const (),
        a11y::Java_com_exapps_sovera_A11yBridge_nativeReleaseA11y as *const (),
    ]
}

/// Which bridge implementation a build contains.
///
/// Exposed so `gui/android` can assert at start-up that it is running against
/// the real bridge rather than the portable fallback.
pub const fn bridge_backend() -> &'static str {
    if cfg!(target_os = "android") {
        "android-jni"
    } else {
        "fallback"
    }
}
