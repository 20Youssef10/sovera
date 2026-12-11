// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

package com.exapps.sovera;

import android.app.Activity;
import android.os.Build;
import android.util.Log;
import android.view.View;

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
    // Identity of the Activity the one-shot guard belongs to (WS8
    // MEDIUM-6): a bare boolean would keep blocking injection after the
    // Activity is replaced without reset() running first.
    private static Activity injectedActivity;

    private A11yBridge() {
    }

    /**
     * Finds the root content view and posts injection to the UI thread.
     *
     * <p>Skips injection when the view already has an accessibility delegate
     * (A11-5) so a hostile or pre-existing delegate is never replaced — but
     * that skip is now logged (data-free) instead of silent (WS8 MEDIUM-8):
     * a TalkBack user whose delegate pre-exists must leave a diagnostic a
     * maintainer can find in logcat rather than an empty surface with no
     * trace anywhere. Injection also re-runs when the Activity instance
     * changed since the last successful injection.
     *
     * <p>API-level note: {@code View.getAccessibilityDelegate()} requires
     * API 29 (Q), above {@code minSdk} 26, so the delegate check is guarded
     * by {@code SDK_INT >= Q}. On API 26–28 the check cannot be performed
     * and the code follows the no-delegate path below (proceeding to
     * injection, exactly as a {@code null} delegate does on API 29+);
     * API 29+ behaviour is unchanged.
     */
    public static void attach(Activity activity) {
        if (activity == null) {
            return;
        }
        activity.runOnUiThread(() -> {
            View root = activity.findViewById(android.R.id.content);
            if (root == null) {
                return;
            }
            if (injected && injectedActivity == activity) {
                return;
            }
            // getAccessibilityDelegate() is API 29+ (see method docs): on
            // API 26-28 the short-circuit skips the call entirely and
            // execution falls through to the no-delegate path, identical
            // to a null delegate on API 29+.
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q
                    && root.getAccessibilityDelegate() != null) {
                Log.w("SoveraA11y",
                        "root view already has an accessibility delegate; "
                                + "skipping AccessKit injection");
                return;
            }
            if (injected && injectedActivity != activity) {
                // Previous Activity is gone; drop its adapter before
                // injecting against the new root view.
                nativeReleaseA11y();
                injected = false;
                injectedActivity = null;
            }
            // The one-shot guard is set only after Rust confirms the adapter
            // was constructed; a failed injection stays retryable.
            if (nativeInjectA11y(root)) {
                injected = true;
                injectedActivity = activity;
            } else {
                Log.w("SoveraA11y", "native accessibility injection declined");
            }
        });
    }

    /**
     * Installs the injected adapter on the current (UI) thread.
     *
     * @return {@code true} only when injection succeeded, so Java can set its
     *         one-shot guard after the result rather than before the call.
     */
    // Package-private (WS8 LOW-10): injection/release are bridge-internal;
    // JNI resolution by mangled name is unaffected by Java visibility.
    static native boolean nativeInjectA11y(View root);

    /** Drops the adapter so its accessibility delegate can be removed. */
    static native void nativeReleaseA11y();

    // WS8 LOW-10: the former markLiveRegion helper was dead code (zero
    // callers) that invited exactly the announcement misuse the class
    // contract forbids. Announcements stay exclusively in the AccessKit
    // adapter's live-region handling; do not reintroduce a Java helper.

    /** Clears the one-shot guard and releases the native adapter. */
    public static synchronized void reset() {
        injected = false;
        injectedActivity = null;
        nativeReleaseA11y();
    }
}
