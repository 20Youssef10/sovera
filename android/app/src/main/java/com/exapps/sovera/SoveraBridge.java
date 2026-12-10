// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

package com.exapps.sovera;

import android.app.Activity;

import java.io.File;

/**
 * Single Java attachment point for the NativeActivity shell (ADR-0016 D2).
 *
 * <p>There is deliberately no Java Activity subclass: Android starts
 * {@code android.app.NativeActivity} and {@code android_main} calls
 * {@link #init(Activity)} through JNI. This class stores the Activity only as
 * a global reference on the Rust side and never keeps GUI state in Java.
 */
public final class SoveraBridge {

    static {
        // Register libsovera_android with this class loader so ART's JNI
        // symbol lookup finds the native methods below. NativeActivity
        // loads the same library under the boot class loader, which does
        // not associate it with the APK class loader.
        System.loadLibrary("sovera_android");
    }

    private static Activity activity;
    private static boolean attached;

    private SoveraBridge() {
    }

    /**
     * Attaches the JavaVM, installs the root-view accessibility bridge and
     * registers the SAF picker contracts.
     *
     * <p>Must be called after the Rust side has installed its JniFacade and
     * configured the a11y tree/intent seams; the posted injection happens on
     * the next UI-thread message.
     *
     * <p>The guard is keyed on Activity identity (WS8 MEDIUM-6): re-init
     * against a <em>different</em> Activity instance disposes the stale
     * binding first instead of silently ignoring the new host, so bridges
     * never keep targeting a destroyed Activity after an undisposed
     * recreation (process death, a missed exit path, or a configuration
     * change outside {@code configChanges}).
     */
    public static synchronized void init(Activity host) {
        if (host == null) {
            return;
        }
        if (attached && activity == host) {
            return;
        }
        if (attached) {
            dispose();
        }
        activity = host;
        nativeAttach(host);
        A11yBridge.attach(host);
        SafBridge.init(host);
        attached = true;
    }

    /** Releases Java-side helpers and clears every cached Rust JNI ref. */
    public static synchronized void dispose() {
        A11yBridge.reset();
        SafBridge.dispose();
        nativeDetach();
        activity = null;
        attached = false;
    }

    /** The attached NativeActivity, or {@code null} before {@link #init}. */
    public static synchronized Activity activity() {
        return activity;
    }

    /**
     * Absolute path of the app-owned default root for the local backend.
     *
     * <p>Prefers {@code getExternalFilesDir(null)} (app-owned external files:
     * listable through the plain filesystem backend with no permission) and
     * falls back to {@code getFilesDir()} (internal app storage) when the
     * external dir is unavailable. Returns {@code null} only before
     * {@link #init} or if both dirs are unavailable; the Rust side then
     * applies its last-resort fallback. This is a Rust&nbsp;&rarr;&nbsp;Java call:
     * {@code sovera_gui_native::android::default_root_path} invokes it through
     * {@code call_static_method}, following the {@code SafBridge} pattern, so
     * it needs no native entry point of its own.
     */
    public static synchronized String defaultRootPath() {
        Activity host = activity;
        if (host == null) {
            return null;
        }
        File external = host.getExternalFilesDir(null);
        if (external != null) {
            return external.getAbsolutePath();
        }
        File internal = host.getFilesDir();
        return internal == null ? null : internal.getAbsolutePath();
    }

    // ---------------------------------------------------------------------
    // Java -> Rust. Implemented in gui/native/src/android/jni.rs.
    // ---------------------------------------------------------------------

    // Package-private (WS8 LOW-10): JNI resolution is unaffected by Java
    // visibility, and arbitrary in-process Java should not rewire the
    // cached JavaVM/Activity refs behind the bridges' backs.
    /** Caches the JavaVM and the global refs in Rust. */
    static native void nativeAttach(Activity activity);

    /** Clears the cached JavaVM, SafBridge class and Activity refs in Rust. */
    static native void nativeDetach();
}
