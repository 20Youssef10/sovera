// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

package com.exapps.sovera;

import android.app.Activity;
import android.view.View;
import android.view.accessibility.AccessibilityNodeInfo;

/**
 * Root-view helper for the AccessKit injected adapter (ADR-0016 D3, A11-4/A11-5).
 *
 * <p>Java owns the framework objects; Rust owns the tree. This class never
 * calls {@code announceForAccessibility}: announcements come exclusively from
 * {@link AccessibilityNodeInfo#setLiveRegion(int)} as applied by AccessKit to
 * nodes whose {@code accesskit::Live} property is set.
 */
public final class A11yBridge {

    static {
        System.loadLibrary("sovera_android");
    }

    private static boolean injected;

    private A11yBridge() {
    }

    /**
     * Finds the root content view and posts injection to the UI thread.
     *
     * <p>Skips injection when the view already has an accessibility delegate
     * (A11-5) so a hostile or pre-existing delegate is never replaced.
     */
    public static void attach(Activity activity) {
        if (activity == null) {
            return;
        }
        activity.runOnUiThread(() -> {
            View root = activity.findViewById(android.R.id.content);
            if (root == null || injected) {
                return;
            }
            if (root.getAccessibilityDelegate() != null) {
                return;
            }
            // The one-shot guard is set only after Rust confirms the adapter
            // was constructed; a failed injection stays retryable.
            if (nativeInjectA11y(root)) {
                injected = true;
            }
        });
    }

    /**
     * Installs the injected adapter on the current (UI) thread.
     *
     * @return {@code true} only when injection succeeded, so Java can set its
     *         one-shot guard after the result rather than before the call.
     */
    public static native boolean nativeInjectA11y(View root);

    /** Drops the adapter so its accessibility delegate can be removed. */
    public static native void nativeReleaseA11y();

    /**
     * Applies a live-region property to a node info produced by the adapter.
     * Kept as the single, explicit live-region entry point for any Java-owned
     * status view; it is not an announcement mechanism.
     */
    public static void markLiveRegion(AccessibilityNodeInfo info, boolean assertive) {
        if (info == null) {
            return;
        }
        info.setLiveRegion(assertive
                ? View.ACCESSIBILITY_LIVE_REGION_ASSERTIVE
                : View.ACCESSIBILITY_LIVE_REGION_POLITE);
    }

    /** Clears the one-shot guard and releases the native adapter. */
    public static synchronized void reset() {
        injected = false;
        nativeReleaseA11y();
    }
}
