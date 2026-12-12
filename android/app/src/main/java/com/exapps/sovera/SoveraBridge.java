// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

package com.exapps.sovera;

import android.app.Activity;
import android.content.pm.ApplicationInfo;
import android.content.pm.PackageManager;
import android.os.Build;
import android.os.Environment;
import android.os.storage.StorageManager;
import android.os.storage.StorageVolume;
import android.util.Log;
import android.view.ActionMode;
import android.view.KeyEvent;
import android.view.KeyboardShortcutGroup;
import android.view.Menu;
import android.view.MenuItem;
import android.view.MotionEvent;
import android.view.SearchEvent;
import android.view.View;
import android.view.Window;
import android.view.WindowManager;
import android.view.accessibility.AccessibilityEvent;

import androidx.activity.OnBackPressedCallback;
import androidx.activity.OnBackPressedDispatcher;
import androidx.activity.OnBackPressedDispatcherOwner;

import java.io.File;
import java.util.ArrayList;
import java.util.Collections;
import java.util.Comparator;
import java.util.List;
import java.util.Locale;

/**
 * Single Java attachment point for the NativeActivity shell (ADR-0016 D2).
 *
 * <p>There is deliberately no Java Activity subclass: Android starts
 * {@code android.app.NativeActivity} and {@code android_main} calls
 * {@link #init(Activity)} through JNI. This class stores the Activity only as
 * a global reference on the Rust side and never keeps GUI state in Java.
 *
 * <p>System back is the one place that rule needs care: the host is the
 * framework {@code NativeActivity}, not an AndroidX {@code ComponentActivity},
 * so it has no {@code getOnBackPressedDispatcher()} of its own to register on
 * (verified against the official back-navigation guide and the
 * {@code OnBackPressedDispatcher} reference, which describe the dispatcher as
 * handling {@code ComponentActivity.onBackPressed} "via composition").
 * {@link #installBackHandlingOnUiThread(Activity)} therefore builds the
 * AndroidX dispatcher chain itself — the host's own dispatcher when it ever
 * implements {@code OnBackPressedDispatcherOwner}, otherwise a standalone
 * dispatcher whose fallback is the framework default ({@code finish()}) —
 * feeds it from the platform {@code OnBackInvokedDispatcher} on API 33+
 * (predictive back; {@code setOnBackInvokedDispatcher} was added in
 * AndroidX Activity 1.6.0, and this app pins 1.9.3), and feeds the legacy
 * button/key path on every API level through a delegating
 * {@code Window.Callback} wrapper (the interface the platform reserves for
 * intercepting key dispatch, since a plain activity cannot override
 * {@code onBackPressed}). The single callback asks Rust synchronously
 * ({@link #nativeOnBackPressed()}); only an unhandled press reaches the
 * default chain. No manifest change is needed: the AndroidX callback keeps
 * working whether or not predictive back is enabled for the activity, and
 * the key feed covers the predictive-disabled case.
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

    // System-back installation (see the class doc): these are written
    // under the class lock on the UI thread by the posted installer and
    // cleared synchronously by dispose(), mirroring the Activity-identity
    // guard above so a recreated host can never inherit a stale chain.
    private static OnBackPressedDispatcher backDispatcher;
    private static OnBackPressedCallback backCallback;
    private static Activity backHost;
    private static BackWindowCallback backWindowCallback;
    private static Window.Callback backDelegate;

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
        installBackHandling(host);
        attached = true;
    }

    /** Releases Java-side helpers and clears every cached Rust JNI ref. */
    public static synchronized void dispose() {
        uninstallBackHandling();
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

    /**
     * JSON snapshot of every installed application for the Explorer Apps tab.
     *
     * <p>Shape (fixed contract with {@code gui/android}'s
     * {@code InstalledApp} parser): a JSON array of objects
     * {@code {"package":String,"label":String,"data_rel":String}}, sorted by
     * label (case-insensitive) then package name so the order is stable.
     * {@code data_rel} is the <em>relative</em> path
     * {@code "Android/data/<package>"}; Rust prepends the primary volume
     * path when it routes the row, so no absolute path is baked in here.
     * The label comes from {@link ApplicationInfo#loadLabel(PackageManager)}
     * (sanitised like the SAF display names), falling back to the package
     * name when blank.
     *
     * <p>Listing definition: <strong>all</strong> installed applications for
     * the current user — no launchable-only or targetSdk filter. A file
     * manager's Apps tab must not silently hide non-launchable packages
     * (04-android-saf-design §3.4), and {@code QUERY_ALL_PACKAGES} is
     * declared for exactly this enumeration (see AndroidManifest.xml).
     * Flags are {@link PackageManager#MATCH_ALL} — per the official
     * {@code PackageManager} reference, when set "the filtering will not
     * happen" — on both branches below.
     *
     * <p>API branching (verified against the official reference):
     * {@code getInstalledApplications(ApplicationInfoFlags)} and the
     * {@link PackageManager.ApplicationInfoFlags} type
     * ({@code ApplicationInfoFlags.of(long)}) were added in API 33, so on
     * API 33+ this bridge calls the flags-object overload; below API 33 it
     * calls the legacy {@code getInstalledApplications(int)} overload. The
     * branch lives inside {@link #installedApplications(PackageManager)}
     * (never in a ternary at a call site, which would still resolve the
     * API-33-only method on an API 26 device), mirroring MediaBridge's
     * collection-URI helpers. This app's minSdk is 26 and targetSdk 36, so
     * both branches must stay correct for API 26–36.
     *
     * <p>Never throws across JNI: a missing host Activity or any runtime
     * failure yields {@code "[]"} (logged data-free — no package names or
     * labels are ever logged here). This is a Rust&nbsp;&rarr;&nbsp;Java call:
     * {@code sovera_gui_native::android::installed_apps_json} invokes it
     * through {@code call_static_method}, following the
     * {@link #volumesJson()} pattern, so it needs no native entry point.
     */
    public static synchronized String installedAppsJson() {
        Activity host = activity;
        if (host == null) {
            Log.w("SoveraBridge",
                    "installedAppsJson: no host activity attached; returning empty snapshot");
            return "[]";
        }
        try {
            PackageManager manager = host.getPackageManager();
            List<ApplicationInfo> apps = installedApplications(manager);
            if (apps == null || apps.isEmpty()) {
                return "[]";
            }
            List<String[]> rows = new ArrayList<>(apps.size());
            for (ApplicationInfo info : apps) {
                if (info == null || info.packageName == null || info.packageName.isEmpty()) {
                    continue;
                }
                String label = "";
                try {
                    CharSequence loaded = info.loadLabel(manager);
                    label = loaded == null ? "" : safeLabel(loaded.toString());
                } catch (RuntimeException ignored) {
                    // A broken label resource falls back to the package name.
                }
                if (label.isEmpty()) {
                    label = info.packageName;
                }
                rows.add(new String[]{info.packageName, label});
            }
            Collections.sort(rows, Comparator
                    .comparing((String[] row) -> row[1].toLowerCase(Locale.US))
                    .thenComparing(row -> row[0]));
            StringBuilder out = new StringBuilder();
            out.append('[');
            boolean first = true;
            for (String[] row : rows) {
                if (!first) {
                    out.append(',');
                }
                first = false;
                out.append('{');
                appendJsonKey(out, "package");
                appendJsonValue(out, row[0]);
                out.append(',');
                appendJsonKey(out, "label");
                appendJsonValue(out, row[1]);
                out.append(',');
                appendJsonKey(out, "data_rel");
                appendJsonValue(out, "Android/data/" + row[0]);
                out.append('}');
            }
            out.append(']');
            return out.toString();
        } catch (RuntimeException failure) {
            Log.w("SoveraBridge", "installedAppsJson failed ("
                    + failure.getClass().getSimpleName()
                    + "); returning empty snapshot");
            return "[]";
        }
    }

    /**
     * All installed applications with the {@link PackageManager#MATCH_ALL}
     * filtering bypass, branching on API 33 (see {@link #installedAppsJson()}).
     */
    private static List<ApplicationInfo> installedApplications(PackageManager manager) {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
            return manager.getInstalledApplications(
                    PackageManager.ApplicationInfoFlags.of(PackageManager.MATCH_ALL));
        }
        return manager.getInstalledApplications(PackageManager.MATCH_ALL);
    }

    /**
     * Curated read-only System catalogue for the Explorer System destination.
     *
     * <p>Shape (fixed contract with {@code gui/android}'s
     * {@code SystemEntry} parser): a JSON array of objects
     * {@code {"label":String,"path":String,"state":String}} in the fixed
     * order below. The list is honest static data (04-android-saf-design
     * §3.6): no SAF grant exists for these paths and no privileged API is
     * used, so each row's {@code state} is simply probed here:
     * exists&nbsp;+&nbsp;readable → {@code "ready"}; exists but not readable
     * → {@code "denied"}; does not exist → {@code "missing"}. (On stock
     * Android {@code /data} therefore reports {@code denied} and
     * {@code /tmp} usually {@code missing} — both are the truth, not a
     * bug.) {@code "ready"} means only that the directory itself was
     * readable at probe time; it never implies write access, and the
     * frontend keeps every System row read-only regardless.
     *
     * <p>Never throws across JNI (any runtime failure yields {@code "[]"},
     * logged data-free). This is a Rust&nbsp;&rarr;&nbsp;Java call:
     * {@code sovera_gui_native::android::system_entries_json} invokes it
     * through {@code call_static_method}, following the
     * {@link #volumesJson()} pattern.
     */
    public static synchronized String systemEntriesJson() {
        String[][] entries = {
                {"Root", "/"},
                {"System", "/system"},
                {"Vendor", "/vendor"},
                {"Internal data", "/data"},
                {"SD card", "/sdcard"},
                {"Temporary", "/tmp"},
        };
        try {
            StringBuilder out = new StringBuilder();
            out.append('[');
            boolean first = true;
            for (String[] entry : entries) {
                File dir = new File(entry[1]);
                String state;
                if (!dir.exists()) {
                    state = "missing";
                } else if (dir.canRead()) {
                    state = "ready";
                } else {
                    state = "denied";
                }
                if (!first) {
                    out.append(',');
                }
                first = false;
                out.append('{');
                appendJsonKey(out, "label");
                appendJsonValue(out, entry[0]);
                out.append(',');
                appendJsonKey(out, "path");
                appendJsonValue(out, entry[1]);
                out.append(',');
                appendJsonKey(out, "state");
                appendJsonValue(out, state);
                out.append('}');
            }
            out.append(']');
            return out.toString();
        } catch (RuntimeException failure) {
            Log.w("SoveraBridge", "systemEntriesJson failed ("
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
    // System back (Java Activity -> AndroidX dispatcher -> Rust)
    // ---------------------------------------------------------------------

    /**
     * Posts the system-back installation to the UI thread.
     *
     * <p>Posted, not run inline, for the same reason as
     * {@code SafBridge.init}: {@link #init} runs on the android-activity
     * native thread while the main thread is blocked in the resume
     * handshake, and dispatcher/callback/window mutations are main-thread
     * work ({@code addCallback} and {@code remove()} are {@code @MainThread}
     * in the AndroidX reference).
     */
    private static synchronized void installBackHandling(Activity host) {
        host.runOnUiThread(() -> installBackHandlingOnUiThread(host));
    }

    /**
     * UI-thread half of {@link #installBackHandling(Activity)}.
     *
     * <p>Dispatcher choice (official guide, "Provide custom back
     * navigation"): {@code ComponentActivity} hosts an
     * {@code OnBackPressedDispatcher} retrievable via
     * {@code getOnBackPressedDispatcher()}, callbacks taking a
     * {@code LifecycleOwner} are enabled only from {@code STARTED}, and
     * callbacks run last-added-first as a chain of responsibility. This
     * host is a plain framework {@code NativeActivity} (see the class doc),
     * so unless it implements {@code OnBackPressedDispatcherOwner} we
     * compose a standalone dispatcher instead — same callback class, same
     * chain semantics — with {@code fallbackOnBackPressed} set to the
     * framework default for a plain activity, {@code finish()}. The
     * standalone dispatcher exists since AndroidX Activity 1.0.0 and works
     * on every API level this app supports (minSdk 26): it is ordinary
     * library code, not a platform call.
     *
     * <p>Two feeds then drive that one dispatcher, because the platform
     * changed how back arrives in API 33 (predictive back guide):
     * gesture/button back on a predictive-enabled activity is delivered
     * through {@code OnBackInvokedDispatcher} and never as a key event,
     * while pre-33 devices (and the predictive-disabled fallback) deliver
     * {@code KEYCODE_BACK}. {@link #registerPlatformBackDispatcher} covers
     * the first, {@link #installLegacyKeyFeed} the second; they are
     * alternative system deliveries of the same press, not two presses.
     *
     * <p>Guards mirror {@link #init}: a posted install whose host was
     * disposed or replaced before it ran aborts on Activity identity, and
     * a second install for the same host is a no-op. Failure is logged
     * data-free and leaves default back behaviour untouched — back
     * wiring must never break the SAF/a11y bridges attached alongside it.
     */
    private static synchronized void installBackHandlingOnUiThread(Activity host) {
        if (host == null || activity != host) {
            return;
        }
        if (backCallback != null && backHost == host) {
            return;
        }
        try {
            OnBackPressedDispatcher dispatcher = null;
            if (host instanceof OnBackPressedDispatcherOwner owner) {
                dispatcher = owner.getOnBackPressedDispatcher();
            }
            boolean standalone = dispatcher == null;
            if (standalone) {
                dispatcher = new OnBackPressedDispatcher(() -> host.finish());
            }
            final OnBackPressedDispatcher activeDispatcher = dispatcher;
            OnBackPressedCallback callback = new OnBackPressedCallback(true) {
                @Override
                public void handleOnBackPressed() {
                    handleSystemBack(activeDispatcher, this);
                }
            };
            dispatcher.addCallback(callback);
            // Fields land before the feeds so a failure below still leaves
            // a teardown-able installation (dispose removes this callback).
            backDispatcher = dispatcher;
            backCallback = callback;
            backHost = host;
            installLegacyKeyFeed(host, dispatcher);
            if (standalone) {
                // After the fields land, so a platform delivery racing the
                // rest of installation still finds the callback via the
                // dispatcher itself (never via these statics).
                registerPlatformBackDispatcher(host, dispatcher);
            }
        } catch (RuntimeException failure) {
            Log.w("SoveraBridge", "installBackHandling failed ("
                    + failure.getClass().getSimpleName()
                    + "); system back uses default behaviour");
        }
    }

    /**
     * Bridges the platform predictive-back dispatcher (API 33+) into a
     * standalone AndroidX dispatcher: {@code setOnBackInvokedDispatcher}
     * (AndroidX Activity 1.6.0+, {@code @RequiresApi(33)}) registers the
     * platform {@code OnBackInvokedCallback} adapter that forwards
     * started/progressed/cancelled/commit to the AndroidX callback chain.
     *
     * <p>The API-33 branch lives inside this helper — never in a ternary at
     * a call site — mirroring {@link #installedApplications(PackageManager)}:
     * {@code Activity.getOnBackInvokedDispatcher()} does not exist below
     * API 33 (minSdk 26), so the call must sit behind the version check.
     * A {@code null} platform dispatcher (no predictive support wired for
     * this window) simply leaves the legacy key feed as the only path.
     * Only called for a standalone dispatcher: a host that owns its
     * dispatcher already bridges the platform one itself.
     */
    private static void registerPlatformBackDispatcher(Activity host,
            OnBackPressedDispatcher dispatcher) {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
            android.window.OnBackInvokedDispatcher invoker = host.getOnBackInvokedDispatcher();
            if (invoker != null) {
                dispatcher.setOnBackInvokedDispatcher(invoker);
            }
        }
    }

    /**
     * The legacy feed: wraps the window's {@code Window.Callback} so a
     * {@code KEYCODE_BACK} release reaches the dispatcher before the
     * activity's own key handling (which would finish the activity).
     * {@code Window.Callback} is the platform's designated key-dispatch
     * interception point for exactly this situation — a plain activity
     * that cannot override {@code onBackPressed} (the predictive-back
     * guide lists {@code onBackPressed}/{@code KEYCODE_BACK} interception
     * as the unsupported pre-33 APIs this replaces on modern releases).
     *
     * <p>The release (ACTION_UP) is the intercept point, not the press:
     * the framework runs its default back handling from the key-up, so
     * consuming the up is what swallows the press (see
     * {@link BackWindowCallback#dispatchKeyEvent}), while the down still
     * delegates untouched. A cancelled up (a predictive gesture the user
     * abandoned) delegates too, so Rust is never consulted for a press
     * that did not happen. Runs on the UI thread (posted installer).
     */
    private static void installLegacyKeyFeed(Activity host, OnBackPressedDispatcher dispatcher) {
        Window window = host.getWindow();
        if (window == null) {
            Log.w("SoveraBridge",
                    "no window for legacy back feed; predictive back path only");
            return;
        }
        Window.Callback delegate = window.getCallback();
        if (delegate == null) {
            Log.w("SoveraBridge",
                    "no window callback for legacy back feed; predictive back path only");
            return;
        }
        if (delegate instanceof BackWindowCallback) {
            // A stale wrapper from a superseded install: leave it (its
            // uninstall restoration is identity-guarded) rather than
            // wrapping a wrapper.
            Log.w("SoveraBridge",
                    "window callback already wrapped for back feed; keeping existing chain");
            return;
        }
        BackWindowCallback wrapper = new BackWindowCallback(delegate, dispatcher);
        window.setCallback(wrapper);
        backDelegate = delegate;
        backWindowCallback = wrapper;
    }

    /**
     * Synchronous answer for one committed back press: Rust decides.
     *
     * <p>{@code true} from {@link #nativeOnBackPressed()} means the mobile
     * back chain consumed the press (a trail pop, a landing-to-Local
     * switch, or a shared-machine back) and the callback simply returns —
     * the dispatcher treats the press as handled and the activity stays.
     * {@code false} disables this callback and re-dispatches:
     * {@code setEnabled(false)} (the officially recommended temporary
     * toggle, preferred over {@code remove()} which would unregister the
     * Rust handler for every later press) guarantees the inner dispatch
     * cannot re-enter this callback, the rest of the chain then runs
     * (later callbacks, then the dispatcher's fallback — {@code finish()}
     * for the standalone dispatcher, the owner's default chain otherwise),
     * and the callback is re-enabled in {@code finally} so it survives a
     * fallback that does not finish the activity. A native failure reads
     * as {@code false} here just as the Rust side reads its own panics:
     * default behaviour is the only safe answer to a broken query.
     */
    private static void handleSystemBack(OnBackPressedDispatcher dispatcher,
            OnBackPressedCallback callback) {
        boolean handled;
        try {
            handled = nativeOnBackPressed();
        } catch (RuntimeException failure) {
            Log.w("SoveraBridge", "nativeOnBackPressed failed ("
                    + failure.getClass().getSimpleName()
                    + "); treating press as unhandled");
            handled = false;
        }
        if (handled) {
            return;
        }
        callback.setEnabled(false);
        try {
            dispatcher.onBackPressed();
        } finally {
            callback.setEnabled(true);
        }
    }

    /**
     * Tears the installation down (called from {@link #dispose()}).
     *
     * <p>Fields clear synchronously under the class lock (so a stale
     * posted uninstall/reinstall pair resolves by identity, below), while
     * the {@code @MainThread} {@code callback.remove()} and the window
     * callback restoration are posted to the UI thread, mirroring
     * {@code SafBridge.dispose}. Restoration is identity-guarded twice:
     * the window callback is only replaced when it is still our wrapper,
     * and not at all when a newer install for the same host has already
     * superseded this teardown (its fields would otherwise be clobbered).
     * Removing the callback leaves the platform {@code OnBackInvoked}
     * adapter registered on a standalone dispatcher with no enabled
     * callbacks, whose only remaining action is its {@code finish()}
     * fallback — the correct default for a disposing activity.
     */
    private static synchronized void uninstallBackHandling() {
        Activity host = backHost;
        OnBackPressedCallback callback = backCallback;
        BackWindowCallback wrapper = backWindowCallback;
        Window.Callback delegate = backDelegate;
        backDispatcher = null;
        backCallback = null;
        backWindowCallback = null;
        backDelegate = null;
        backHost = null;
        if (host == null) {
            return;
        }
        host.runOnUiThread(() -> {
            try {
                if (callback != null) {
                    callback.remove();
                }
            } catch (RuntimeException ignored) {
                // Best-effort teardown; a stale callback on a dead
                // dispatcher is dropped with the next install.
            }
            try {
                synchronized (SoveraBridge.class) {
                    if (backHost == host) {
                        return; // superseded by a newer install; leave its chain alone
                    }
                }
                Window window = host.getWindow();
                if (window != null && wrapper != null && window.getCallback() == wrapper) {
                    window.setCallback(delegate);
                }
            } catch (RuntimeException ignored) {
                // Best-effort detach, as in SafBridge.dispose.
            }
        });
    }

    /**
     * Delegating {@code Window.Callback} wrapper: every method forwards to
     * the original callback (the host activity) except
     * {@link #dispatchKeyEvent}, which intercepts a non-cancelled
     * {@code KEYCODE_BACK} release (ACTION_UP) into the back dispatcher
     * and consumes that one event. The press (ACTION_DOWN) delegates
     * untouched, matching where the framework runs default back handling;
     * consuming only the up is what makes "swallow" mean the activity is
     * not finished, because the dispatcher chain (including its
     * {@code finish()} fallback when Rust declines) has already run by
     * the time this method returns {@code true}.
     */
    private static final class BackWindowCallback implements Window.Callback {

        private final Window.Callback delegate;
        private final OnBackPressedDispatcher dispatcher;

        BackWindowCallback(Window.Callback delegate, OnBackPressedDispatcher dispatcher) {
            this.delegate = delegate;
            this.dispatcher = dispatcher;
        }

        @Override
        public boolean dispatchKeyEvent(KeyEvent event) {
            if (event != null
                    && event.getKeyCode() == KeyEvent.KEYCODE_BACK
                    && event.getAction() == KeyEvent.ACTION_UP
                    && !event.isCanceled()) {
                dispatcher.onBackPressed();
                return true;
            }
            return delegate.dispatchKeyEvent(event);
        }

        @Override
        public boolean dispatchTouchEvent(MotionEvent event) {
            return delegate.dispatchTouchEvent(event);
        }

        @Override
        public boolean dispatchTrackballEvent(MotionEvent event) {
            return delegate.dispatchTrackballEvent(event);
        }

        @Override
        public boolean dispatchKeyShortcutEvent(KeyEvent event) {
            return delegate.dispatchKeyShortcutEvent(event);
        }

        @Override
        public boolean dispatchGenericMotionEvent(MotionEvent event) {
            return delegate.dispatchGenericMotionEvent(event);
        }

        @Override
        public boolean dispatchPopulateAccessibilityEvent(AccessibilityEvent event) {
            return delegate.dispatchPopulateAccessibilityEvent(event);
        }

        @Override
        public View onCreatePanelView(int featureId) {
            return delegate.onCreatePanelView(featureId);
        }

        @Override
        public boolean onCreatePanelMenu(int featureId, Menu menu) {
            return delegate.onCreatePanelMenu(featureId, menu);
        }

        @Override
        public boolean onPreparePanel(int featureId, View view, Menu menu) {
            return delegate.onPreparePanel(featureId, view, menu);
        }

        @Override
        public boolean onMenuOpened(int featureId, Menu menu) {
            return delegate.onMenuOpened(featureId, menu);
        }

        @Override
        public boolean onMenuItemSelected(int featureId, MenuItem item) {
            return delegate.onMenuItemSelected(featureId, item);
        }

        @Override
        public void onPanelClosed(int featureId, Menu menu) {
            delegate.onPanelClosed(featureId, menu);
        }

        @Override
        public void onWindowAttributesChanged(WindowManager.LayoutParams attrs) {
            delegate.onWindowAttributesChanged(attrs);
        }

        @Override
        public void onContentChanged() {
            delegate.onContentChanged();
        }

        @Override
        public void onWindowFocusChanged(boolean hasFocus) {
            delegate.onWindowFocusChanged(hasFocus);
        }

        @Override
        public void onAttachedToWindow() {
            delegate.onAttachedToWindow();
        }

        @Override
        public void onDetachedFromWindow() {
            delegate.onDetachedFromWindow();
        }

        @Override
        public void onPointerCaptureChanged(boolean hasCapture) {
            delegate.onPointerCaptureChanged(hasCapture);
        }

        @Override
        public boolean onSearchRequested() {
            return delegate.onSearchRequested();
        }

        @Override
        public boolean onSearchRequested(SearchEvent searchEvent) {
            return delegate.onSearchRequested(searchEvent);
        }

        @Override
        public ActionMode onWindowStartingActionMode(ActionMode.Callback callback) {
            return delegate.onWindowStartingActionMode(callback);
        }

        @Override
        public ActionMode onWindowStartingActionMode(ActionMode.Callback callback, int type) {
            return delegate.onWindowStartingActionMode(callback, type);
        }

        @Override
        public void onActionModeStarted(ActionMode mode) {
            delegate.onActionModeStarted(mode);
        }

        @Override
        public void onActionModeFinished(ActionMode mode) {
            delegate.onActionModeFinished(mode);
        }

        @Override
        public void onProvideKeyboardShortcuts(List<KeyboardShortcutGroup> data, Menu menu,
                int deviceId) {
            delegate.onProvideKeyboardShortcuts(data, menu, deviceId);
        }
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

    /**
     * Asks Rust, synchronously, whether it consumed one system back press.
     *
     * <p>Called only from {@link #handleSystemBack} on the UI thread while
     * back dispatch is in flight. {@code true} = the mobile back chain in
     * Rust handled it (swallow); {@code false} = not handled (run the
     * default chain). On the Rust side a missing facade, an unhandled
     * press and a caught panic all read as {@code false} — never a guessed
     * {@code true}, which would strand the user at the landing root.
     * JNI signature: {@code ()Z}, exported as
     * {@code Java_com_exapps_sovera_SoveraBridge_nativeOnBackPressed}.
     */
    static native boolean nativeOnBackPressed();
}
