// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

package com.exapps.sovera;

import android.app.Activity;
import android.os.Environment;
import android.os.storage.StorageManager;
import android.os.storage.StorageVolume;
import android.util.Log;

import java.io.File;
import java.util.List;
import java.util.Locale;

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
        // MediaBridge registers its permission launcher on SafBridge's
        // registry, so it must init after SafBridge (and dispose before it —
        // see dispose()). MediaStore queries themselves need no Activity
        // beyond the resolver, via MediaBridge.host().
        MediaBridge.init(host);
        attached = true;
    }

    /** Releases Java-side helpers and clears every cached Rust JNI ref. */
    public static synchronized void dispose() {
        A11yBridge.reset();
        MediaBridge.dispose();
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

    /**
     * JSON snapshot of the storage volumes currently available to this user.
     *
     * <p>Shape (fixed contract with {@code sovera_core::roots}): a JSON array
     * of objects {@code {"uuid":String|null,"label":String,"path":String|null,
     * "state":String}}, in {@link StorageManager#getStorageVolumes()} order.
     * Verified against the official references (developer.android.com):
     * {@code getStorageVolumes()} returns the shared/external volumes
     * currently available to the calling user, primary plus attached
     * SD/USB volumes, in any mount state; {@link StorageVolume#getUuid()}
     * returns the volume UUID string or {@code null};
     * {@link StorageVolume#getDirectory()} returns the mount directory or
     * {@code null} when the volume is not mounted;
     * {@link StorageVolume#getState()} returns one of the
     * {@link Environment} {@code MEDIA_*} string constants. All of these are
     * API 24+, above this app's minSdk 26, so no version guard is needed and
     * no permission is required or declared for enumeration.
     *
     * <p>The label is the public {@link StorageVolume#getDescription}
     * (user-visible description; the {@code getUserLabel()} accessor is
     * hidden/SystemApi in AOSP and absent from the SDK stubs, so it must not
     * be called), sanitised like the SAF display names, falling back to the
     * UUID and then the path when blank. The state is mapped from the
     * {@code Environment.MEDIA_*} constants to their documented string
     * values ({@code "mounted"}, {@code "mounted_ro"}, {@code "unmounted"},
     * and so on); an unrecognised future state passes through verbatim and
     * Rust treats every non-{@code mounted*} state as not mounted.
     *
     * <p>Never throws across JNI: a missing host Activity, a missing
     * {@link StorageManager}, or any runtime failure yields {@code "[]"}
     * (logged data-free — no paths or labels are ever logged here). This is
     * a Rust&nbsp;&rarr;&nbsp;Java call:
     * {@code sovera_gui_native::android::volumes_json} invokes it through
     * {@code call_static_method}, following the {@link #defaultRootPath()}
     * pattern, so it needs no native entry point of its own. Enumeration
     * alone grants no access to a volume's files under scoped storage;
     * browsing still goes through SAF/MediaStore in later slices.
     */
    public static synchronized String volumesJson() {
        Activity host = activity;
        if (host == null) {
            Log.w("SoveraBridge",
                    "volumesJson: no host activity attached; returning empty snapshot");
            return "[]";
        }
        try {
            StorageManager manager = host.getSystemService(StorageManager.class);
            if (manager == null) {
                return "[]";
            }
            List<StorageVolume> volumes = manager.getStorageVolumes();
            if (volumes == null) {
                return "[]";
            }
            StringBuilder out = new StringBuilder();
            out.append('[');
            boolean first = true;
            for (StorageVolume volume : volumes) {
                if (volume == null) {
                    continue;
                }
                String uuid = volume.getUuid();
                File directory = volume.getDirectory();
                String path = directory == null ? null : directory.getAbsolutePath();
                String label = safeLabel(volume.getDescription(host));
                if (label.isEmpty()) {
                    label = uuid == null ? "" : safeLabel(uuid);
                }
                if (label.isEmpty()) {
                    label = path == null ? "" : path;
                }
                String state = volumeState(volume.getState());
                if (!first) {
                    out.append(',');
                }
                first = false;
                out.append('{');
                appendJsonKey(out, "uuid");
                appendJsonValue(out, uuid);
                out.append(',');
                appendJsonKey(out, "label");
                appendJsonValue(out, label);
                out.append(',');
                appendJsonKey(out, "path");
                appendJsonValue(out, path);
                out.append(',');
                appendJsonKey(out, "state");
                appendJsonValue(out, state);
                out.append('}');
            }
            out.append(']');
            return out.toString();
        } catch (RuntimeException failure) {
            // Never throw across JNI and never log snapshot content: the
            // exception class name carries no paths or labels.
            Log.w("SoveraBridge", "volumesJson failed ("
                    + failure.getClass().getSimpleName()
                    + "); returning empty snapshot");
            return "[]";
        }
    }

    private static void appendJsonKey(StringBuilder out, String key) {
        appendJsonValue(out, key);
        out.append(':');
    }

    /** Appends {@code value} as a JSON string, or {@code null} when null. */
    private static void appendJsonValue(StringBuilder out, String value) {
        if (value == null) {
            out.append("null");
            return;
        }
        out.append('"');
        for (int i = 0; i < value.length(); i++) {
            char c = value.charAt(i);
            switch (c) {
                case '"':
                    out.append("\\\"");
                    break;
                case '\\':
                    out.append("\\\\");
                    break;
                case '\b':
                    out.append("\\b");
                    break;
                case '\f':
                    out.append("\\f");
                    break;
                case '\n':
                    out.append("\\n");
                    break;
                case '\r':
                    out.append("\\r");
                    break;
                case '\t':
                    out.append("\\t");
                    break;
                default:
                    if (c < 0x20) {
                        out.append(String.format(Locale.US, "\\u%04x", (int) c));
                    } else {
                        out.append(c);
                    }
                    break;
            }
        }
        out.append('"');
    }

    /** SAF-3 mirror: strip control and directional characters from labels. */
    private static String safeLabel(String raw) {
        if (raw == null) {
            return "";
        }
        StringBuilder clean = new StringBuilder(raw.length());
        for (int i = 0; i < raw.length(); i++) {
            char c = raw.charAt(i);
            if (c < 0x20 || c == 0x7F || c == 0x202A || c == 0x202B || c == 0x202C
                    || c == 0x202D || c == 0x202E || c == 0x2066 || c == 0x2067
                    || c == 0x2068 || c == 0x2069) {
                clean.append('_');
            } else {
                clean.append(c);
            }
        }
        return clean.toString();
    }

    /**
     * Maps a {@link StorageVolume#getState()} value (an {@link Environment}
     * {@code MEDIA_*} constant) to its documented string value. Unknown
     * future states pass through verbatim so Rust can treat them as not
     * mounted rather than guessing.
     */
    private static String volumeState(String raw) {
        if (raw == null) {
            return "";
        }
        if (Environment.MEDIA_MOUNTED.equals(raw)) {
            return "mounted";
        }
        if (Environment.MEDIA_MOUNTED_READ_ONLY.equals(raw)) {
            return "mounted_ro";
        }
        if (Environment.MEDIA_UNMOUNTED.equals(raw)) {
            return "unmounted";
        }
        if (Environment.MEDIA_REMOVED.equals(raw)) {
            return "removed";
        }
        if (Environment.MEDIA_UNKNOWN.equals(raw)) {
            return "unknown";
        }
        if (Environment.MEDIA_CHECKING.equals(raw)) {
            return "checking";
        }
        if (Environment.MEDIA_NOFS.equals(raw)) {
            return "nofs";
        }
        if (Environment.MEDIA_SHARED.equals(raw)) {
            return "shared";
        }
        if (Environment.MEDIA_BAD_REMOVAL.equals(raw)) {
            return "bad_removal";
        }
        if (Environment.MEDIA_UNMOUNTABLE.equals(raw)) {
            return "unmountable";
        }
        if (Environment.MEDIA_EJECTING.equals(raw)) {
            return "ejecting";
        }
        return raw;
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
