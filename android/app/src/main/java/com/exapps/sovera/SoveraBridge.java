// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

package com.exapps.sovera;

import android.app.Activity;

/**
 * Single Java attachment point for the NativeActivity shell (ADR-0016 D2).
 *
 * <p>There is deliberately no Java Activity subclass: Android starts
 * {@code android.app.NativeActivity} and {@code android_main} calls
 * {@link #init(Activity)} through JNI. This class stores the Activity only as
 * a global reference on the Rust side and never keeps GUI state in Java.
 */
public final class SoveraBridge {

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
     */
    public static synchronized void init(Activity host) {
        if (host == null || attached) {
            return;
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

    // ---------------------------------------------------------------------
    // Java -> Rust. Implemented in gui/native/src/android/jni.rs.
    // ---------------------------------------------------------------------

    /** Caches the JavaVM and the global refs in Rust. */
    public static native void nativeAttach(Activity activity);

    /** Clears the cached JavaVM, SafBridge class and Activity refs in Rust. */
    public static native void nativeDetach();
}
