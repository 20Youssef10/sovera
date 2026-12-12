// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

package com.exapps.sovera;

import android.app.Activity;
import android.app.Fragment;
import android.content.ContentResolver;
import android.content.Intent;
import android.content.UriPermission;
import android.content.pm.PackageManager;
import android.content.res.AssetFileDescriptor;
import android.database.Cursor;
import android.net.Uri;
import android.os.Bundle;
import android.os.Handler;
import android.os.Looper;
import android.os.ParcelFileDescriptor;
import android.os.Process;
import android.os.storage.StorageManager;
import android.os.storage.StorageVolume;
import android.provider.DocumentsContract;
import android.util.Log;

import androidx.activity.result.ActivityResultRegistry;
import androidx.core.app.ActivityOptionsCompat;
import androidx.activity.result.ActivityResultCallback;
import androidx.activity.result.contract.ActivityResultContract;
import androidx.activity.result.ActivityResultLauncher;
import androidx.activity.result.contract.ActivityResultContracts;
import androidx.lifecycle.Lifecycle;
import androidx.lifecycle.LifecycleOwner;
import androidx.lifecycle.LifecycleRegistry;

import java.io.File;
import java.io.FileInputStream;
import java.io.FileOutputStream;
import java.io.IOException;
import java.io.InputStream;
import java.io.OutputStream;
import java.nio.charset.StandardCharsets;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.Comparator;
import java.util.HashMap;
import java.util.List;
import java.util.Map;
import java.util.UUID;

/**
 * Storage Access Framework bridge (ADR-0016 D4, SAF-1..SAF-8).
 *
 * <p>The static methods below are the Java half of
 * {@code sovera_vfs::saf::SafJni}. All URIs are opaque {@code content://}
 * tokens; this class never turns one into a filesystem path and never logs a
 * URI. Pickers use the Activity Result API driven by a headless Fragment, so
 * no Java Activity subclass is needed alongside NativeActivity (ADR-0016 D2).
 *
 * <p>Process death (WS8 HIGH-4): the picker is foreground system UI while
 * this process is backgrounded and may be killed. The framework
 * FragmentManager restores {@link ResultFragment} by class name after
 * process death, but every static field here is lost. Two defences keep a
 * result from being silently dropped in that window: a restored fragment
 * rebinds to the fresh registry in {@code onAttach} (and {@link #init}
 * reuses the restored fragment instead of adding a duplicate), and if no
 * registry exists yet the fragment stashes the result in its saved state
 * for {@link #init} to flush. Without a registry the fragment delivers
 * directly instead of dispatching into the void.
 *
 * <p>Requires {@code androidx.activity:activity} and
 * {@code androidx.lifecycle:lifecycle-runtime} on the Gradle classpath; the
 * Gradle/module wiring belongs to the Android shell workstream and is not
 * part of this bridge file.
 */
public final class SafBridge {

    static {
        System.loadLibrary("sovera_android");
    }

    static final int REQ_OPEN_DOCUMENT = 0x5A01;
    static final int REQ_OPEN_TREE = 0x5A02;
    static final int REQ_CREATE_DOCUMENT = 0x5A03;

    static final String ERR_NOT_FOUND = "NOT_FOUND";
    static final String ERR_PERMISSION_DENIED = "PERMISSION_DENIED";
    static final String ERR_UNSUPPORTED = "UNSUPPORTED";
    static final String ERR_IO = "IO";

    static final String KIND_FILE = "file";
    static final String KIND_DIR = "dir";
    static final String KIND_VIRTUAL = "virtual";

    private static final String KEY_OPEN = "sovera_saf_open";
    private static final String KEY_TREE = "sovera_saf_tree";
    private static final String KEY_CREATE = "sovera_saf_create";
    private static final String FRAGMENT_TAG = "sovera_saf_results";

    private static final String COL_DOCUMENT_ID = DocumentsContract.Document.COLUMN_DOCUMENT_ID;
    private static final String COL_DISPLAY_NAME = DocumentsContract.Document.COLUMN_DISPLAY_NAME;
    private static final String COL_MIME_TYPE = DocumentsContract.Document.COLUMN_MIME_TYPE;
    private static final String COL_SIZE = DocumentsContract.Document.COLUMN_SIZE;
    private static final String COL_LAST_MODIFIED = DocumentsContract.Document.COLUMN_LAST_MODIFIED;
    private static final String COL_FLAGS = DocumentsContract.Document.COLUMN_FLAGS;

    /**
     * ExternalStorageProvider authority, used only to build the tree
     * document URI that seeds the picker ({@link #requestTreeForPath}).
     * The authority plus the {@code <volumeId>:<relative path>} document
     * id are that provider's convention (provider detail — device-verify
     * per the Explorer Android design §8); if a build's provider does not
     * resolve it, DocumentsUI ignores the seed and the user navigates,
     * which is the documented fallback below.
     */
    private static final String EXTERNAL_STORAGE_AUTHORITY =
            "com.android.externalstorage.documents";

    private static final int FLAG_SUPPORTS_WRITE = 1 << 1;
    private static final int FLAG_SUPPORTS_DELETE = 1 << 2;
    private static final int FLAG_VIRTUAL_DOCUMENT = 1 << 9;
    private static final int FLAG_DIR = 1 << 12;

    private static final String[] LIST_COLUMNS = {
            COL_DOCUMENT_ID, COL_DISPLAY_NAME, COL_MIME_TYPE, COL_SIZE, COL_LAST_MODIFIED, COL_FLAGS
    };

    // Volatile: written on the native/init thread and read on the UI
    // thread (posted launchers, restored-fragment rebinds) and vice versa.
    private static volatile Activity activity;
    private static volatile Registry registry;
    private static LifecycleOwner lifecycle;
    private static volatile ActivityResultLauncher<String[]> openLauncher;
    private static volatile ActivityResultLauncher<Uri> treeLauncher;
    private static volatile ActivityResultLauncher<String> createLauncher;
    private static volatile ResultFragment resultFragment;
    private static volatile boolean initialised;

    private SafBridge() {
    }

    // -----------------------------------------------------------------
    // Activity Result setup and picker entry points
    // -----------------------------------------------------------------

    /**
     * Registers the three SAF contracts against the NativeActivity.
     *
     * <p>Re-attaching to a <em>different</em> Activity instance rebinds
     * (dispose-then-init) instead of silently keeping the stale instance
     * (WS8 MEDIUM-6): the one-shot guard is keyed on Activity identity, not
     * on a bare boolean that survives Activity replacement.
     */
    public static synchronized void init(Activity host) {
        if (host == null) {
            return;
        }
        if (initialised && activity == host) {
            return;
        }
        if (initialised) {
            // Stale Activity left over from an undisposed lifetime.
            dispose();
        }
        activity = host;
        lifecycle = new BridgeLifecycleOwner();
        registry = new Registry(host);
        resultFragment = new ResultFragment();
        resultFragment.bind(registry);
        // init() runs on the android-activity native thread while the main
        // thread is blocked in NativeActivity.onResumeNative waiting for
        // the resume handshake. Fragment transactions, LifecycleRegistry
        // state changes and commitNow() must therefore be posted to the UI
        // thread instead of executed synchronously here (deadlock).
        final LifecycleOwner owner = lifecycle;
        final ResultFragment fragment = resultFragment;
        final Registry reg = registry;
        host.runOnUiThread(() -> {
            // Register launchers before STARTED (AndroidX requirement),
            // then advance the lifecycle and attach the result fragment.
            openLauncher = reg.register(KEY_OPEN,
                    new ActivityResultContracts.OpenDocument(),
                    owner, uri -> deliver(REQ_OPEN_DOCUMENT, uri));
            treeLauncher = reg.register(KEY_TREE,
                    new ActivityResultContracts.OpenDocumentTree(),
                    owner, uri -> deliver(REQ_OPEN_TREE, uri));
            createLauncher = reg.register(KEY_CREATE,
                    new ActivityResultContracts.CreateDocument("*/*"),
                    owner, uri -> deliver(REQ_CREATE_DOCUMENT, uri));
            ((BridgeLifecycleOwner) owner).markResumed();
            // After process death the FragmentManager restores the result
            // fragment under FRAGMENT_TAG; reuse and rebind that instance
            // rather than adding a second same-tag fragment (WS8
            // HIGH-4/MEDIUM-7), then flush anything it stashed while this
            // bridge did not exist yet.
            ResultFragment active = fragment;
            android.app.Fragment restored = host.getFragmentManager()
                    .findFragmentByTag(FRAGMENT_TAG);
            if (restored instanceof ResultFragment restoredFragment) {
                active = restoredFragment;
                active.bind(reg);
                reg.bind(active);
                resultFragment = active;
            } else {
                reg.bind(active);
                host.getFragmentManager().beginTransaction()
                        .add(active, FRAGMENT_TAG).commitAllowingStateLoss();
            }
            active.flushPending();
        });
        initialised = true;
        reconcilePermissions();
    }

    /**
     * Releases the Fragment and the registry; safe to call more than once.
     *
     * <p>The fragment is actually removed from the FragmentManager (posted
     * to the UI thread) instead of merely dereferenced while the posted
     * detach raced a re-init that added a second same-tag fragment
     * (WS8 MEDIUM-7). Failures here must never escape: dispose runs on the
     * Rust detach path, where a throw would skip the native detach.
     */
    public static synchronized void dispose() {
        if (lifecycle instanceof BridgeLifecycleOwner owner) {
            owner.destroy();
        }
        final Activity host = activity;
        final ResultFragment fragment = resultFragment;
        openLauncher = null;
        treeLauncher = null;
        createLauncher = null;
        registry = null;
        lifecycle = null;
        resultFragment = null;
        activity = null;
        initialised = false;
        if (host != null && fragment != null) {
            host.runOnUiThread(() -> {
                try {
                    if (fragment.isAdded()) {
                        host.getFragmentManager().beginTransaction()
                                .remove(fragment).commitAllowingStateLoss();
                    }
                } catch (RuntimeException ignored) {
                    // Best-effort detach; a stale fragment is dropped by
                    // the next init's find-by-tag/reuse path.
                }
            });
        }
    }

    /** Current registry for a restored fragment's rebind, or {@code null}. */
    static ActivityResultRegistry currentRegistry() {
        return registry;
    }

    /**
     * Delivers a picker result recovered by a restored fragment.
     *
     * @return {@code false} when no Activity is bound yet, meaning the
     *         caller must stash the result for the next {@link #init} to
     *         flush; {@code true} once a delivery was made (including a
     *         cancellation delivery)
     */
    static boolean deliverRestored(int requestCode, int resultCode, Uri uri) {
        if (activity == null) {
            return false;
        }
        if (resultCode != Activity.RESULT_OK) {
            nativeOnSafResult(requestCode, Activity.RESULT_CANCELED,
                    new String[0], new int[0]);
        } else {
            deliver(requestCode, uri);
        }
        return true;
    }

    /**
     * Posts {@code task} to the Activity's UI thread when called off it,
     * or runs it inline on the main thread (WS8 MEDIUM-1: every picker
     * entry point shares this one helper instead of posting inconsistently
     * or launching on the caller's thread).
     *
     * @return {@code false} when no Activity is bound, so callers can
     *         surface "not initialised yet — retry" instead of silently
     *         doing nothing
     */
    private static boolean postToUi(Runnable task) {
        Activity host = activity;
        if (host == null) {
            return false;
        }
        if (Looper.myLooper() == Looper.getMainLooper()) {
            task.run();
        } else {
            host.runOnUiThread(task);
        }
        return true;
    }

    /**
     * Starts ACTION_OPEN_DOCUMENT.
     *
     * @return {@code true} when the launch was performed or posted to the
     *         UI thread; {@code false} while no Activity/launcher is
     *         registered yet, so the caller can retry instead of believing
     *         a picker is showing (WS8 MEDIUM-1: launches are main-thread
     *         confined and never silently dropped)
     */
    public static boolean requestOpen(String[] mimeTypes) {
        final String[] types = mimeTypes == null ? new String[]{"*/*"} : mimeTypes;
        return postToUi(() -> {
            ActivityResultLauncher<String[]> launcher = openLauncher;
            if (launcher != null) {
                launcher.launch(types);
            }
        });
    }

    /**
     * Starts ACTION_OPEN_DOCUMENT_TREE at an initial location.
     *
     * @return as {@link #requestOpen(String[])}
     */
    public static boolean requestTree(Uri initialUri) {
        return postToUi(() -> {
            ActivityResultLauncher<Uri> launcher = treeLauncher;
            if (launcher != null) {
                launcher.launch(initialUri);
            }
        });
    }

    /**
     * Rust &rarr; Java: starts ACTION_OPEN_DOCUMENT_TREE with no initial
     * location (the system picker default; the stock contract accepts a
     * {@code null} initial URI). Returns {@code true} when the launch was
     * performed or posted; {@code false} while no Activity/launcher is
     * registered yet ({@link #init} posts registration to the UI thread),
     * so the Rust caller can retry instead of believing a picker is
     * showing. The result still arrives through
     * {@link #deliver(int, Uri)} like every other request.
     *
     * <p>Thread confinement: Rust callers run on the slint/android-activity
     * native thread, but launching goes through the result Fragment
     * ({@code fragment.startActivityForResult} in {@code Registry.onLaunch}),
     * whose state is main-thread confined — the same reason {@link #init}
     * posts its registrations via {@code runOnUiThread}. All four picker
     * entry points share the single {@code postToUi} helper (WS8 MEDIUM-1);
     * this overload keeps its pre-existing {@code ()Z} JNI signature
     * because {@code gui/native} calls exactly that. No
     * {@code FLAG_ACTIVITY_NEW_TASK} is needed: the launch uses the host
     * Activity/Fragment context, not an application context.
     */
    public static boolean requestTree() {
        if (treeLauncher == null) {
            return false;
        }
        return postToUi(() -> {
            ActivityResultLauncher<Uri> launcher = treeLauncher;
            if (launcher != null) {
                launcher.launch(null);
            }
        });
    }

    /**
     * Rust &rarr; Java: starts ACTION_OPEN_DOCUMENT_TREE initially showing
     * the filesystem {@code path} (for example a catalogue folder such as
     * {@code /storage/emulated/0/Android/data/<pkg>}).
     *
     * <p>Construction (all Java-side, verified against the official
     * references at developer.android.com): the tree document URI is built
     * with {@link DocumentsContract#buildTreeDocumentUri(String, String)}
     * over the ExternalStorageProvider authority, then handed to
     * {@link #requestTree(Uri)} — the AndroidX {@code OpenDocumentTree}
     * contract forwards a non-null input Uri as
     * {@link DocumentsContract#EXTRA_INITIAL_URI} on API 26+ (the
     * contract's own {@code Build.VERSION_CODES.O} guard; this app's
     * minSdk is 26, so no version branch is needed here), and the
     * reference states that extra "sets the desired initial location"
     * for {@code ACTION_OPEN_DOCUMENT_TREE} and should specify a
     * document or tree URI. The document id is derived from the path by
     * longest-prefix matching against {@link StorageVolume#getDirectory()}
     * (the same volume APIs {@code SoveraBridge.volumesJson} already
     * relies on, API 24+): the volume segment is {@code "primary"} for
     * the primary volume and {@link StorageVolume#getUuid()} otherwise,
     * matching the provider's {@code <volumeId>:<relative path>}
     * convention. The returned location remains authoritative — the
     * user may choose anywhere, and Rust registers what arrives.
     *
     * <p>Fallbacks, never throws across JNI: a null/empty path or a path
     * no mounted volume contains opens the plain picker
     * ({@link #requestTree()}) at its default location (logged
     * data-free — no path or URI is ever logged, SAF-3). No permission
     * is needed or requested: launching the picker is the SAF user
     * gesture itself.
     *
     * @return {@code false} while no launcher is registered yet, so the
     *         Rust caller can retry instead of believing a picker is
     *         showing; {@code true} when launched or posted
     */
    public static boolean requestTreeForPath(String path) {
        if (treeLauncher == null) {
            return false;
        }
        if (path == null || path.isEmpty()) {
            return requestTree();
        }
        if (path.startsWith("content://")) {
            // Callers that already hold a tree/document URI pass it
            // through unchanged (the contract forwards it as
            // EXTRA_INITIAL_URI); filesystem paths take the build below.
            try {
                return requestTree(Uri.parse(path));
            } catch (RuntimeException invalid) {
                Log.w("SoveraSaf", "requestTreeForPath: invalid initial URI; "
                        + "opening the picker at its default location");
                return requestTree();
            }
        }
        Uri initialUri = buildTreeUriForPath(path);
        if (initialUri == null) {
            Log.w("SoveraSaf", "requestTreeForPath: could not build an "
                    + "initial location; opening the picker at its default location");
            return requestTree();
        }
        return requestTree(initialUri);
    }

    /**
     * Builds the ExternalStorageProvider tree document URI for a
     * filesystem path, or {@code null} when no mounted volume contains
     * it. Never logs the path or the URI (SAF-3).
     */
    private static Uri buildTreeUriForPath(String path) {
        Activity host = activity;
        if (host == null) {
            return null;
        }
        try {
            String absolute = new File(path).getAbsolutePath();
            while (absolute.length() > 1 && absolute.endsWith("/")) {
                absolute = absolute.substring(0, absolute.length() - 1);
            }
            StorageManager manager = host.getSystemService(StorageManager.class);
            if (manager == null) {
                return null;
            }
            List<StorageVolume> volumes = manager.getStorageVolumes();
            if (volumes == null) {
                return null;
            }
            StorageVolume best = null;
            String bestDirectory = null;
            for (StorageVolume volume : volumes) {
                if (volume == null) {
                    continue;
                }
                File directory = volume.getDirectory();
                if (directory == null) {
                    continue;
                }
                String mount = directory.getAbsolutePath();
                boolean contains = absolute.equals(mount)
                        || absolute.startsWith(mount + "/");
                if (contains && (bestDirectory == null
                        || mount.length() > bestDirectory.length())) {
                    best = volume;
                    bestDirectory = mount;
                }
            }
            if (best == null) {
                return null;
            }
            String volumeId = best.isPrimary() ? "primary" : best.getUuid();
            if (volumeId == null || volumeId.isEmpty()) {
                return null;
            }
            String relative = absolute.substring(bestDirectory.length());
            while (relative.startsWith("/")) {
                relative = relative.substring(1);
            }
            String documentId = relative.isEmpty()
                    ? volumeId : volumeId + ":" + relative;
            return DocumentsContract.buildTreeDocumentUri(
                    EXTERNAL_STORAGE_AUTHORITY, documentId);
        } catch (RuntimeException failure) {
            Log.w("SoveraSaf", "requestTreeForPath initial-location build failed ("
                    + failure.getClass().getSimpleName() + ")");
            return null;
        }
    }

    /**
     * Starts ACTION_CREATE_DOCUMENT.
     *
     * @return as {@link #requestOpen(String[])}
     */
    public static boolean requestCreate(String defaultName) {
        final String name = defaultName == null ? "document" : defaultName;
        return postToUi(() -> {
            ActivityResultLauncher<String> launcher = createLauncher;
            if (launcher != null) {
                launcher.launch(name);
            }
        });
    }

    /**
     * SAF-8: reports currently persisted grants to Rust so revoked roots can
     * be dropped. Call on resume from the Android shell.
     *
     * <p>Two-argument contract (WS8 MEDIUM-2, landed together with the Rust
     * half): {@code nativeOnSafPermissions(String[], int[])} carries, in
     * parallel arrays, each retained URI and the grant bits actually held
     * for it. Bits come from the same {@link #grantedFlags(Uri)} live probe
     * every other operation uses — {@code FLAG_GRANT_READ_URI_PERMISSION}
     * (1) and/or {@code FLAG_GRANT_WRITE_URI_PERMISSION} (2) — which the
     * Rust {@code SAF_GRANT_READ}/{@code SAF_GRANT_WRITE} constants mirror,
     * so a restored read+write tree keeps its write capability instead of
     * coming back read-only. A URI whose live probe finds no grant (for
     * example revoked between listing and probing) reports {@code 0};
     * Rust treats missing/short bits conservatively as no capability.
     */
    public static void reconcilePermissions() {
        if (activity == null) {
            return;
        }
        List<UriPermission> permissions = activity.getContentResolver().getPersistedUriPermissions();
        String[] uris = new String[permissions.size()];
        int[] grantedFlags = new int[permissions.size()];
        for (int i = 0; i < permissions.size(); i++) {
            Uri uri = permissions.get(i).getUri();
            uris[i] = uri.toString();
            grantedFlags[i] = grantedFlags(uri);
        }
        nativeOnSafPermissions(uris, grantedFlags);
    }

    /**
     * Picker result entry point.
     *
     * <p>The stock AndroidX contracts already persist the Intent grant; here
     * we additionally re-check the *live* permission and persist only those
     * flags, then hand the URI and the exact bits to Rust. Their
     * {@code parseResult} methods are final in androidx.activity 1.9.3, so the
     * work belongs in this callback rather than in a contract subclass.
     */
    private static void deliver(int requestCode, Uri uri) {
        if (uri == null || activity == null) {
            nativeOnSafResult(requestCode, Activity.RESULT_CANCELED, new String[0], new int[0]);
            return;
        }
        int flags = grantedFlags(uri);
        if (flags == 0) {
            nativeOnSafFailure(requestCode, "no live URI permission to persist");
            nativeOnSafResult(requestCode, Activity.RESULT_CANCELED, new String[0], new int[0]);
            return;
        }
        try {
            activity.getContentResolver().takePersistableUriPermission(uri, flags);
        } catch (SecurityException denied) {
            // WS8 MEDIUM-4: never mask a refused persist as RESULT_OK. The
            // live grant would die with this Activity while Rust believed
            // it held a persisted root; report the failure and cancel so
            // the caller retries or falls back honestly. (Whether every
            // contract's grant is persistable on every provider is a
            // device-verification item; the masking was wrong regardless.)
            nativeOnSafFailure(requestCode, "persistable grant refused");
            nativeOnSafResult(requestCode, Activity.RESULT_CANCELED,
                    new String[0], new int[0]);
            return;
        }
        nativeOnSafResult(requestCode, Activity.RESULT_OK,
                new String[]{uri.toString()}, new int[]{flags});
    }

    /**
     * Headless result sink: NativeActivity has no overridable
     * onActivityResult.
     *
     * <p>Process-death contract (WS8 HIGH-4): the FragmentManager restores
     * this fragment by class name after the process was killed behind the
     * system picker. A restored instance starts with {@code owner == null}
     * (statics do not survive), which previously dropped the result
     * silently. Now it rebinds in {@link #onAttach} when a fresh registry
     * exists, and otherwise hands the result to
     * {@link SafBridge#deliverRestored} — stashing it in saved state when
     * even the Activity bridge is not back yet, for {@link #init} to flush
     * via {@link #flushPending()}.
     */
    public static final class ResultFragment extends Fragment {
        private static final String STATE_PENDING_REQUEST = "sovera_saf_pending_request";
        private static final String STATE_PENDING_RESULT = "sovera_saf_pending_result";
        private static final String STATE_PENDING_URI = "sovera_saf_pending_uri";

        private ActivityResultRegistry owner;
        private int pendingRequest = -1;
        private int pendingResult = Activity.RESULT_CANCELED;
        private String pendingUri;

        void bind(ActivityResultRegistry registry) {
            this.owner = registry;
        }

        @Override
        public void onAttach(Activity activity) {
            super.onAttach(activity);
            if (owner == null) {
                ActivityResultRegistry current = SafBridge.currentRegistry();
                if (current != null) {
                    bind(current);
                }
            }
        }

        @Override
        public void onCreate(Bundle savedInstanceState) {
            super.onCreate(savedInstanceState);
            if (savedInstanceState != null) {
                pendingRequest = savedInstanceState.getInt(STATE_PENDING_REQUEST, -1);
                pendingResult = savedInstanceState.getInt(
                        STATE_PENDING_RESULT, Activity.RESULT_CANCELED);
                pendingUri = savedInstanceState.getString(STATE_PENDING_URI);
            }
        }

        @Override
        public void onSaveInstanceState(Bundle outState) {
            super.onSaveInstanceState(outState);
            if (pendingRequest != -1) {
                outState.putInt(STATE_PENDING_REQUEST, pendingRequest);
                outState.putInt(STATE_PENDING_RESULT, pendingResult);
                outState.putString(STATE_PENDING_URI, pendingUri);
            }
        }

        /**
         * Delivers a result stashed before {@link SafBridge#init} ran.
         *
         * @return {@code true} when nothing remains stashed afterwards
         */
        boolean flushPending() {
            if (pendingRequest == -1) {
                return true;
            }
            Uri uri = pendingUri == null ? null : Uri.parse(pendingUri);
            if (!SafBridge.deliverRestored(pendingRequest, pendingResult, uri)) {
                return false;
            }
            pendingRequest = -1;
            pendingUri = null;
            pendingResult = Activity.RESULT_CANCELED;
            return true;
        }

        @Override
        public void onActivityResult(int requestCode, int resultCode, Intent data) {
            if (owner != null) {
                owner.dispatchResult(requestCode, resultCode, data);
                return;
            }
            // Restored after process death with no bound registry: deliver
            // (or stash) directly instead of dropping the user's pick.
            Uri uri = data == null ? null : data.getData();
            if (!SafBridge.deliverRestored(requestCode, resultCode, uri)) {
                pendingRequest = requestCode;
                pendingResult = resultCode;
                pendingUri = uri == null ? null : uri.toString();
                Log.w("SoveraSaf", "picker result stashed until bridge init");
            }
        }
    }

    /** Minimal LifecycleOwner for the registry; no Activity subclass required. */
    static final class BridgeLifecycleOwner implements LifecycleOwner {
        private final LifecycleRegistry registry = new LifecycleRegistry(this);

        BridgeLifecycleOwner() {
            // State is advanced from markResumed() on the UI thread:
            // LifecycleRegistry enforces main-thread access, and init()
            // runs on the native thread during activity resume.
        }

        void markResumed() {
            if (registry.getCurrentState() != Lifecycle.State.RESUMED) {
                registry.setCurrentState(Lifecycle.State.RESUMED);
            }
        }

        /**
         * Destroys the lifecycle on the main thread, from any caller
         * thread (WS8 MEDIUM-7): {@code dispose()} reaches here from the
         * native thread via {@code SoveraBridge.dispose()}, and
         * {@code LifecycleRegistry} enforces main-thread access — the old
         * {@code activity == null} branch called {@code setCurrentState}
         * directly and was a crash path, not a fallback.
         */
        void destroy() {
            Runnable destroy = () -> {
                if (registry.getCurrentState() != Lifecycle.State.DESTROYED) {
                    registry.setCurrentState(Lifecycle.State.DESTROYED);
                }
            };
            if (Looper.myLooper() == Looper.getMainLooper()) {
                destroy.run();
            } else {
                new Handler(Looper.getMainLooper()).post(destroy);
            }
        }

        @Override
        public Lifecycle getLifecycle() {
            return registry;
        }
    }

    static final class Registry extends ActivityResultRegistry {
        private final Activity host;
        private ResultFragment fragment;

        Registry(Activity host) {
            this.host = host;
        }

        void bind(ResultFragment value) {
            this.fragment = value;
        }

        @Override
        public <I, O> void onLaunch(int requestCode, ActivityResultContract<I, O> contract,
                                    I input, ActivityOptionsCompat options) {
            // WS8 LOW-9: a launch racing dispose/re-init must surface the
            // typed bridge failure, not a NullPointerException.
            if (fragment == null) {
                throw failure(ERR_IO, "SAF result fragment is not bound");
            }
            Intent intent = contract.createIntent(host, input);
            Bundle extras = options == null ? null : options.toBundle();
            fragment.startActivityForResult(intent, requestCode, extras);
        }

        /**
         * Typed convenience overload with the requested call-site order.
         * AndroidX declares the lifecycle overload as
         * {@code register(key, LifecycleOwner, contract, callback)}; this
         * wrapper keeps the bridge call sites stable and delegates to it.
         */
        <I, O> ActivityResultLauncher<I> register(
                String key, ActivityResultContract<I, O> contract,
                LifecycleOwner owner, ActivityResultCallback<O> callback) {
            return super.register(key, owner, contract, callback);
        }
    }

    // -----------------------------------------------------------------
    // Java -> Rust callbacks
    // -----------------------------------------------------------------

    // Package-private (WS8 LOW-10): JNI resolution is by mangled name in
    // the native library, so visibility changes nothing for the Rust
    // exports, but arbitrary in-process Java should not be able to forge
    // picker results or permission reports.
    static native void nativeOnSafResult(int requestCode, int resultCode,
                                         String[] uris, int[] grantedFlags);

    static native void nativeOnSafPermissions(String[] uris, int[] grantedFlags);

    static native void nativeOnSafFailure(int requestCode, String message);

    // -----------------------------------------------------------------
    // Rust -> Java: exact SafJni surface
    // -----------------------------------------------------------------

    /**
     * Opens a document and returns a detached fd, or throws on failure.
     * {@code mode} is exactly {@code "r"} or {@code "w"}.
     */
    public static int open(String uriString, String mode) {
        Uri uri = parse(uriString);
        if (!"r".equals(mode) && !"w".equals(mode)) {
            throw failure(ERR_UNSUPPORTED, "unsupported SAF open mode");
        }
        requirePermission(uri, "w".equals(mode)
                ? Intent.FLAG_GRANT_WRITE_URI_PERMISSION
                : Intent.FLAG_GRANT_READ_URI_PERMISSION);
        try {
            ContentResolver resolver = activity.getContentResolver();
            if ((flags(uri) & FLAG_VIRTUAL_DOCUMENT) != 0) {
                // Virtual documents have no stable backing file; use the typed
                // stream instead of openFileDescriptor (SAF-7). Note the Rust
                // backend rejects virtual documents before calling open, so
                // this path is a belt-and-braces fallback for direct callers;
                // the layer disagreement is deliberate and documented here
                // rather than silently diverged (WS8 LOW-6).
                AssetFileDescriptor afd =
                        resolver.openTypedAssetFileDescriptor(uri, "*/*", null);
                if (afd == null) {
                    throw failure(ERR_NOT_FOUND, "virtual document is unavailable");
                }
                ParcelFileDescriptor pfd = afd.getParcelFileDescriptor();
                if (pfd == null) {
                    afd.close();
                    throw failure(ERR_NOT_FOUND, "provider returned no descriptor");
                }
                int fd = pfd.detachFd();
                // Close the AFD wrapper (WS8 LOW-6 leak): detachFd()
                // transferred sole ownership of the descriptor itself to
                // Rust, so closing the now-detached wrapper cannot close
                // Rust's fd. Without this the wrapper leaked until GC.
                afd.close();
                if (fd < 0) {
                    throw failure(ERR_IO, "provider returned an invalid descriptor");
                }
                return fd;
            }
            ParcelFileDescriptor pfd = resolver.openFileDescriptor(uri, mode);
            if (pfd == null) {
                throw failure(ERR_NOT_FOUND, "provider returned no descriptor");
            }
            int fd = pfd.detachFd();
            if (fd < 0) {
                throw failure(ERR_IO, "provider returned an invalid descriptor");
            }
            // Java never closes or reuses this fd; Rust owns it from here.
            return fd;
        } catch (SecurityException denied) {
            throw failure(ERR_PERMISSION_DENIED, "grant expired");
        } catch (IOException error) {
            throw failure(ERR_IO, "descriptor could not be opened");
        }
    }

    /**
     * Flattened child cursor:
     * {@code ["ok", name, uri, kind, size, modified, writable, deletable, ...]},
     * or {@code ["err", CODE, message]}.
     */
    public static String[] list(String uriString) {
        Uri uri = parse(uriString);
        requirePermission(uri, Intent.FLAG_GRANT_READ_URI_PERMISSION);
        String documentId;
        try {
            documentId = DocumentsContract.isTreeUri(uri)
                    ? DocumentsContract.getTreeDocumentId(uri)
                    : DocumentsContract.getDocumentId(uri);
        } catch (IllegalArgumentException invalid) {
            return error(ERR_UNSUPPORTED, "URI is not a SAF document or tree");
        }
        Uri children = DocumentsContract.buildChildDocumentsUriUsingTree(uri, documentId);
        List<String> out = new ArrayList<>();
        out.add("ok");
        // Cursor is always closed, including on provider exceptions (SAF-3/SAF-6).
        try (Cursor cursor = activity.getContentResolver()
                .query(children, LIST_COLUMNS, null, null, null)) {
            if (cursor == null) {
                return error(ERR_NOT_FOUND, "provider returned no cursor");
            }
            int nameCol = column(cursor, COL_DISPLAY_NAME);
            int idCol = column(cursor, COL_DOCUMENT_ID);
            int mimeCol = column(cursor, COL_MIME_TYPE);
            int sizeCol = column(cursor, COL_SIZE);
            int modifiedCol = column(cursor, COL_LAST_MODIFIED);
            int flagsCol = column(cursor, COL_FLAGS);
            while (cursor.moveToNext()) {
                int rowFlags = flagsCol >= 0 ? cursor.getInt(flagsCol) : 0;
                String mime = mimeCol >= 0 ? cursor.getString(mimeCol) : "";
                out.add(safeText(nameCol >= 0 ? cursor.getString(nameCol) : ""));
                out.add(DocumentsContract.buildDocumentUriUsingTree(uri,
                        idCol >= 0 ? cursor.getString(idCol) : documentId).toString());
                out.add(kindOf(rowFlags, mime));
                out.add(Long.toString((rowFlags & FLAG_VIRTUAL_DOCUMENT) != 0
                        ? 0L : (sizeCol >= 0 ? cursor.getLong(sizeCol) : 0L)));
                // WS8 MEDIUM-3: COLUMN_LAST_MODIFIED is milliseconds since
                // the epoch, but the Rust wire contract (and
                // `Entry.modified`) is Unix SECONDS. Convert here, at the
                // Java boundary, so the JNI adapter passes values through
                // unchanged and `Compare` policies comparing SAF rows
                // against local-backend rows judge the same epoch unit.
                out.add(modifiedCol >= 0 && !cursor.isNull(modifiedCol)
                        ? Long.toString(cursor.getLong(modifiedCol) / 1000L) : "");
                out.add(((rowFlags & FLAG_SUPPORTS_WRITE) != 0) ? "1" : "0");
                out.add(((rowFlags & FLAG_SUPPORTS_DELETE) != 0) ? "1" : "0");
            }
        } catch (SecurityException denied) {
            return error(ERR_PERMISSION_DENIED, "grant expired during list");
        } catch (RuntimeException provider) {
            return error(ERR_IO, "child query failed");
        }
        return out.toArray(new String[0]);
    }

    /**
     * Persists only the flags actually granted for a URI with a live
     * permission. A foreign or revoked URI is rejected before any grant is
     * taken (docs/m4-security.md SAF-1/SAF-8).
     */
    public static void persist(String uriString) {
        Uri uri = parse(uriString);
        int granted = grantedFlags(uri);
        if (granted == 0) {
            throw failure(ERR_PERMISSION_DENIED, "no live URI permission");
        }
        // `checkUriPermission` in grantedFlags is the authoritative live
        // check; no hidden queryUriPermissionStatus API is needed.
        try {
            activity.getContentResolver().takePersistableUriPermission(uri, granted);
        } catch (SecurityException denied) {
            throw failure(ERR_PERMISSION_DENIED, "grant cannot be persisted");
        }
    }

    /**
     * Hands a persisted grant back to the system (WS8 MEDIUM-4).
     *
     * <p>Persisted grants are a finite per-app budget; revoking a root
     * without releasing its grant leaks budget until the system starts
     * refusing new takes. This is the Java half of
     * {@code SafJni::release}: it exists now so the Rust side
     * ({@code SafBackend::unregister_root}) has a complete path, but the
     * JNI adapter in {@code gui/native} must route calls to it (default
     * trait impl reports Unsupported until then).
     */
    public static void release(String uriString) {
        Uri uri = parse(uriString);
        if (activity == null) {
            throw failure(ERR_PERMISSION_DENIED, "no live URI permission");
        }
        ContentResolver resolver = activity.getContentResolver();
        // ContentResolver.releasePersistableUriPermission(Uri, int) takes
        // the mode flags the grant was persisted with (official reference:
        // READ and/or WRITE). UriPermission exposes those bits only as
        // isReadPermission()/isWritePermission() — there is no getMode()
        // on the class — so derive the mask from the persisted entry.
        // This file persists with the actually-held bits (deliver() and
        // persist() both pass grantedFlags(uri)), so the persisted entry
        // is the source of truth for what to hand back.
        int modeFlags = 0;
        for (UriPermission permission : resolver.getPersistedUriPermissions()) {
            if (permission.getUri().equals(uri)) {
                if (permission.isReadPermission()) {
                    modeFlags |= Intent.FLAG_GRANT_READ_URI_PERMISSION;
                }
                if (permission.isWritePermission()) {
                    modeFlags |= Intent.FLAG_GRANT_WRITE_URI_PERMISSION;
                }
                break;
            }
        }
        if (modeFlags == 0) {
            // No persisted entry for this URI (already released or never
            // taken): the system will refuse the release, which the
            // catch below maps to the typed failure. Attempt with both
            // bits rather than guessing a narrower mode here.
            modeFlags = Intent.FLAG_GRANT_READ_URI_PERMISSION
                    | Intent.FLAG_GRANT_WRITE_URI_PERMISSION;
        }
        try {
            resolver.releasePersistableUriPermission(uri, modeFlags);
        } catch (SecurityException denied) {
            throw failure(ERR_PERMISSION_DENIED, "grant cannot be released");
        }
    }

    /** Permanently deletes a document. SAF has no recycle bin (ADR-0016 D4). */
    public static void delete(String uriString) {
        Uri uri = parse(uriString);
        // WS8 MEDIUM-5: mutations require WRITE only — a write-only grant
        // (legitimate for ACTION_CREATE_DOCUMENT results) must not fail
        // every mutation for lacking READ.
        requirePermission(uri, Intent.FLAG_GRANT_WRITE_URI_PERMISSION);
        try {
            if (!DocumentsContract.deleteDocument(activity.getContentResolver(), uri)) {
                throw failure(ERR_IO, "provider refused delete");
            }
        } catch (java.io.FileNotFoundException missing) {
            throw failure(ERR_NOT_FOUND, "document not found during delete");
        } catch (SecurityException denied) {
            throw failure(ERR_PERMISSION_DENIED, "grant expired during delete");
        }
    }

    /** Creates a document or directory; returns the new document URI. */
    public static String create(String parentString, String name, String kind) {
        Uri parent = parse(parentString);
        requirePermission(parent, Intent.FLAG_GRANT_WRITE_URI_PERMISSION);
        String mime = KIND_DIR.equals(kind) ? DocumentsContract.Document.MIME_TYPE_DIR : "*/*";
        if (KIND_VIRTUAL.equals(kind)) {
            throw failure(ERR_UNSUPPORTED, "virtual documents cannot be created");
        }
        try {
            String parentId = DocumentsContract.isTreeUri(parent)
                    ? DocumentsContract.getTreeDocumentId(parent)
                    : DocumentsContract.getDocumentId(parent);
            Uri document = DocumentsContract.buildDocumentUriUsingTree(parent, parentId);
            Uri created = DocumentsContract.createDocument(
                    activity.getContentResolver(), document, mime, name);
            if (created == null) {
                throw failure(ERR_IO, "provider refused create");
            }
            return created.toString();
        } catch (java.io.FileNotFoundException missing) {
            throw failure(ERR_NOT_FOUND, "parent document not found during create");
        } catch (SecurityException denied) {
            throw failure(ERR_PERMISSION_DENIED, "grant expired during create");
        }
    }

    /** Renames a document and returns its (possibly updated) URI. */
    public static String rename(String uriString, String name) {
        Uri uri = parse(uriString);
        requirePermission(uri, Intent.FLAG_GRANT_WRITE_URI_PERMISSION);
        try {
            Uri renamed = DocumentsContract.renameDocument(activity.getContentResolver(), uri, name);
            if (renamed == null) {
                throw failure(ERR_IO, "provider refused rename");
            }
            return renamed.toString();
        } catch (java.io.FileNotFoundException missing) {
            throw failure(ERR_NOT_FOUND, "document not found during rename");
        } catch (SecurityException denied) {
            throw failure(ERR_PERMISSION_DENIED, "grant expired during rename");
        }
    }

    /** Creates a new document under {@code parent} and streams bytes into it. */
    public static String copy(String sourceString, String parentString, String name) {
        Uri source = parse(sourceString);
        Uri parent = parse(parentString);
        // WS8 MEDIUM-5: the source needs READ, the destination parent
        // needs WRITE — never the READ|WRITE bundle on either side.
        requirePermission(source, Intent.FLAG_GRANT_READ_URI_PERMISSION);
        requirePermission(parent, Intent.FLAG_GRANT_WRITE_URI_PERMISSION);
        Uri target = null;
        try {
            String parentId = DocumentsContract.isTreeUri(parent)
                    ? DocumentsContract.getTreeDocumentId(parent)
                    : DocumentsContract.getDocumentId(parent);
            Uri document = DocumentsContract.buildDocumentUriUsingTree(parent, parentId);
            ContentResolver resolver = activity.getContentResolver();
            target = DocumentsContract.createDocument(resolver, document, "*/*", name);
            if (target == null) {
                throw failure(ERR_IO, "provider refused copy target");
            }
            try (InputStream input = resolver.openInputStream(source);
                 OutputStream output = resolver.openOutputStream(target)) {
                if (input == null || output == null) {
                    throw failure(ERR_IO, "copy streams are unavailable");
                }
                byte[] buffer = new byte[16 * 1024];
                int read;
                while ((read = input.read(buffer)) != -1) {
                    output.write(buffer, 0, read);
                }
                output.flush();
            }
            return target.toString();
        } catch (SecurityException denied) {
            deletePartialCopy(target);
            throw failure(ERR_PERMISSION_DENIED, "grant expired during copy");
        } catch (IOException error) {
            // WS8 MEDIUM-9: a stream failure mid-copy must not leave a
            // partial target document behind at the requested name.
            deletePartialCopy(target);
            throw failure(ERR_IO, "copy stream failed");
        }
    }

    // -----------------------------------------------------------------
    // SAF staging recycle bin (Explorer Android slices 7+8, 04 §5 Bin 2)
    //
    // A `.sovera-trash` directory inside our own app-specific files dir
    // (writable with no permission on any supported API), holding one
    // payload file (`<stageId>.bin`) plus one JSON sidecar
    // (`<stageId>.meta`) per staged document. The sidecar carries
    // {originUri, originParentUri, name, deletedAtSec, size, mimeType}:
    // the task shape plus the origin parent and mime, which restore
    // needs (SAF has no move — restore creates a fresh document under
    // the recorded parent with the recorded name/mime, verifies its
    // size, and only then deletes the staged payload). Staging is a
    // pure copy: it never deletes the origin document. `SafBackend`
    // deletes the origin only after a staged copy reports success, so
    // a failed stage always leaves the original intact.
    //
    // Every method below returns ""/false/"[]" on failure and never
    // throws across JNI; logs carry only an exception class name or a
    // fixed phrase (never a URI, name or path — SAF-3).
    // -----------------------------------------------------------------

    private static final String STAGING_DIR_NAME = ".sovera-trash";

    /** The staging directory, or {@code null} when neither app-specific base is writable. */
    private static File stagingDir() {
        Activity host = activity;
        if (host == null) {
            return null;
        }
        File[] bases = {host.getExternalFilesDir(null), host.getFilesDir()};
        for (File base : bases) {
            if (base == null) {
                continue;
            }
            File dir = new File(base, STAGING_DIR_NAME);
            if (dir.isDirectory()) {
                return dir;
            }
            if (dir.mkdirs() && dir.isDirectory()) {
                return dir;
            }
        }
        return null;
    }

    /** Stage ids are ours (`stage-<millis>-<uuid>`); anything else is rejected before touching disk. */
    private static boolean validStageId(String stageId) {
        if (stageId == null || stageId.isEmpty() || stageId.length() > 128) {
            return false;
        }
        if (stageId.contains("..") || stageId.contains("/") || stageId.contains("\\")) {
            return false;
        }
        for (int i = 0; i < stageId.length(); i++) {
            char c = stageId.charAt(i);
            boolean ok = (c >= 'a' && c <= 'z') || (c >= 'A' && c <= 'Z')
                    || (c >= '0' && c <= '9') || c == '-' || c == '_' || c == '.';
            if (!ok) {
                return false;
            }
        }
        return true;
    }

    /**
     * Copies one document's bytes into staging and writes its sidecar
     * (only after the copy verifies against the provider-reported size,
     * when one is known). The origin document is left untouched.
     *
     * @return the new stage id, or {@code ""} on any failure (partial
     *         payloads are removed; directories are refused — staging
     *         is file-only in this slice, so a directory trash degrades
     *         at the Rust layer instead of half-staging a tree)
     */
    public static String stageForTrash(String docUriString) {
        File payload = null;
        File metaFile = null;
        try {
            File dir = stagingDir();
            if (dir == null) {
                Log.w("SoveraSaf", "stageForTrash: staging directory unavailable");
                return "";
            }
            Uri uri = parse(docUriString);
            requirePermission(uri, Intent.FLAG_GRANT_READ_URI_PERMISSION);
            ContentResolver resolver = activity.getContentResolver();

            String name = null;
            String mime = null;
            long knownSize = -1;
            try (Cursor cursor = resolver.query(uri,
                    new String[]{COL_DISPLAY_NAME, COL_MIME_TYPE, COL_SIZE}, null, null, null)) {
                if (cursor != null && cursor.moveToNext()) {
                    int nameCol = column(cursor, COL_DISPLAY_NAME);
                    int mimeCol = column(cursor, COL_MIME_TYPE);
                    int sizeCol = column(cursor, COL_SIZE);
                    if (nameCol >= 0 && !cursor.isNull(nameCol)) {
                        name = safeText(cursor.getString(nameCol));
                    }
                    if (mimeCol >= 0 && !cursor.isNull(mimeCol)) {
                        mime = cursor.getString(mimeCol);
                    }
                    if (sizeCol >= 0 && !cursor.isNull(sizeCol)) {
                        knownSize = cursor.getLong(sizeCol);
                    }
                }
            }
            if (DocumentsContract.Document.MIME_TYPE_DIR.equals(mime)) {
                return "";
            }
            if (name == null || name.isEmpty()) {
                String docId = DocumentsContract.isTreeUri(uri)
                        ? DocumentsContract.getTreeDocumentId(uri)
                        : DocumentsContract.getDocumentId(uri);
                int slash = docId == null ? -1 : docId.lastIndexOf('/');
                name = safeText(slash >= 0 ? docId.substring(slash + 1) : docId);
            }
            // A display name is not a path: keep separators out of the
            // recorded name so restore can never address a subdirectory.
            name = name.replace('/', '_').replace('\\', '_');
            if (name.isEmpty()) {
                return "";
            }

            String stageId = null;
            for (int attempt = 0; attempt < 8 && stageId == null; attempt++) {
                String candidate = "stage-" + System.currentTimeMillis()
                        + "-" + UUID.randomUUID().toString();
                File candidatePayload = new File(dir, candidate + ".bin");
                File candidateMeta = new File(dir, candidate + ".meta");
                if (!candidatePayload.exists() && !candidateMeta.exists()) {
                    stageId = candidate;
                    payload = candidatePayload;
                    metaFile = candidateMeta;
                }
            }
            if (stageId == null) {
                return "";
            }

            long copied;
            try (InputStream input = resolver.openInputStream(uri);
                 OutputStream output = new FileOutputStream(payload)) {
                if (input == null) {
                    deleteQuietly(payload);
                    return "";
                }
                copied = streamCopy(input, output);
                output.flush();
            } catch (IOException copyFailure) {
                deleteQuietly(payload);
                Log.w("SoveraSaf", "stageForTrash: copy failed ("
                        + copyFailure.getClass().getSimpleName() + ")");
                return "";
            }
            if (knownSize >= 0 && copied != knownSize) {
                deleteQuietly(payload);
                Log.w("SoveraSaf", "stageForTrash: staged size mismatch; discarding copy");
                return "";
            }
            Uri parent = parentUriOf(uri);
            if (parent == null) {
                deleteQuietly(payload);
                return "";
            }

            StringBuilder metaJson = new StringBuilder();
            metaJson.append('{');
            appendStagedJsonKey(metaJson, "originUri");
            appendStagedJsonValue(metaJson, uri.toString());
            metaJson.append(',');
            appendStagedJsonKey(metaJson, "originParentUri");
            appendStagedJsonValue(metaJson, parent.toString());
            metaJson.append(',');
            appendStagedJsonKey(metaJson, "name");
            appendStagedJsonValue(metaJson, name);
            metaJson.append(',');
            appendStagedJsonKey(metaJson, "deletedAtSec");
            metaJson.append(System.currentTimeMillis() / 1000L);
            metaJson.append(',');
            appendStagedJsonKey(metaJson, "size");
            metaJson.append(copied);
            metaJson.append(',');
            appendStagedJsonKey(metaJson, "mimeType");
            appendStagedJsonValue(metaJson, mime == null || mime.isEmpty() ? "*/*" : mime);
            metaJson.append('}');
            if (!writeTextFile(metaFile, metaJson.toString())) {
                deleteQuietly(payload);
                return "";
            }
            return stageId;
        } catch (Exception failure) {
            deleteQuietly(payload);
            deleteQuietly(metaFile);
            Log.w("SoveraSaf", "stageForTrash failed ("
                    + failure.getClass().getSimpleName() + ")");
            return "";
        }
    }

    /**
     * Lists staged entries as JSON
     * {@code [{"stageId","name","originUri","deletedAt","size"}, ...]}
     * sorted by stage id. Corrupt sidecars are skipped (logged
     * data-free); a missing staging dir is an honest {@code "[]"}.
     */
    public static String listStaging() {
        try {
            File dir = stagingDir();
            if (dir == null) {
                return "[]";
            }
            File[] metas = dir.listFiles((d, n) -> n.endsWith(".meta"));
            if (metas == null || metas.length == 0) {
                return "[]";
            }
            Arrays.sort(metas, Comparator.comparing(File::getName));
            StringBuilder out = new StringBuilder();
            out.append('[');
            boolean first = true;
            for (File metaFile : metas) {
                Map<String, String> meta;
                try {
                    meta = parseMeta(readTextFile(metaFile));
                } catch (IOException unreadable) {
                    continue;
                }
                if (meta == null || meta.get("name") == null || meta.get("originUri") == null) {
                    continue;
                }
                String fileName = metaFile.getName();
                String stageId = fileName.substring(0, fileName.length() - ".meta".length());
                if (!first) {
                    out.append(',');
                }
                first = false;
                out.append('{');
                appendStagedJsonKey(out, "stageId");
                appendStagedJsonValue(out, stageId);
                out.append(',');
                appendStagedJsonKey(out, "name");
                appendStagedJsonValue(out, meta.get("name"));
                out.append(',');
                appendStagedJsonKey(out, "originUri");
                appendStagedJsonValue(out, meta.get("originUri"));
                out.append(',');
                appendStagedJsonKey(out, "deletedAt");
                out.append(parseMetaLong(meta.get("deletedAtSec"), 0L));
                out.append(',');
                appendStagedJsonKey(out, "size");
                out.append(parseMetaLong(meta.get("size"), 0L));
                out.append('}');
            }
            out.append(']');
            return out.toString();
        } catch (Exception failure) {
            Log.w("SoveraSaf", "listStaging failed ("
                    + failure.getClass().getSimpleName() + "); returning empty list");
            return "[]";
        }
    }

    /**
     * Restores one staged entry: creates a fresh document under the
     * recorded origin parent with the recorded name and MIME type
     * (SAF has no move — this is {@link DocumentsContract#createDocument}
     * plus a stream copy, the same semantics as {@link #copy}), verifies
     * the landed size against the sidecar, and only then deletes the
     * staged payload and sidecar.
     *
     * <p>On a name collision in the origin parent this returns
     * {@code false} and keeps the staged entry untouched (typed failure
     * at the Rust layer; the caller decides whether to retry after the
     * collision clears). Any other failure likewise keeps staging.
     */
    public static boolean restoreStaging(String stageId) {
        try {
            if (!validStageId(stageId)) {
                return false;
            }
            File dir = stagingDir();
            if (dir == null) {
                return false;
            }
            File payload = new File(dir, stageId + ".bin");
            File metaFile = new File(dir, stageId + ".meta");
            if (!payload.isFile() || !metaFile.isFile()) {
                return false;
            }
            Map<String, String> meta = parseMeta(readTextFile(metaFile));
            if (meta == null) {
                return false;
            }
            String parentString = meta.get("originParentUri");
            String name = meta.get("name");
            String mime = meta.get("mimeType");
            long expectedSize = parseMetaLong(meta.get("size"), -1L);
            if (parentString == null || name == null || name.isEmpty()) {
                return false;
            }
            if (mime == null || mime.isEmpty()) {
                mime = "*/*";
            }
            Uri parent = parse(parentString);
            requirePermission(parent, Intent.FLAG_GRANT_WRITE_URI_PERMISSION);
            if (nameExists(parent, name)) {
                Log.w("SoveraSaf", "restoreStaging: name collision; staged entry kept");
                return false;
            }
            ContentResolver resolver = activity.getContentResolver();
            Uri parentDoc = DocumentsContract.isTreeUri(parent)
                    ? DocumentsContract.buildDocumentUriUsingTree(
                            parent, DocumentsContract.getTreeDocumentId(parent))
                    : parent;
            Uri created = null;
            try {
                // createDocument: parent must be a directory document
                // (DocumentsContract reference); returns null on refusal.
                created = DocumentsContract.createDocument(resolver, parentDoc, mime, name);
                if (created == null) {
                    return false;
                }
                try (InputStream input = new FileInputStream(payload);
                     OutputStream output = resolver.openOutputStream(created)) {
                    if (output == null) {
                        deletePartialCopy(created);
                        return false;
                    }
                    streamCopy(input, output);
                    output.flush();
                }
            } catch (IOException | RuntimeException restoreFailure) {
                deletePartialCopy(created);
                Log.w("SoveraSaf", "restoreStaging: copy back failed ("
                        + restoreFailure.getClass().getSimpleName()
                        + "); staged entry kept");
                return false;
            }
            if (expectedSize >= 0) {
                long landed = sizeOf(created);
                if (landed >= 0 && landed != expectedSize) {
                    deletePartialCopy(created);
                    Log.w("SoveraSaf", "restoreStaging: landed size mismatch; staged entry kept");
                    return false;
                }
            }
            if (!payload.delete() || !metaFile.delete()) {
                Log.w("SoveraSaf", "restoreStaging: restored but staging cleanup failed");
                return false;
            }
            return true;
        } catch (Exception failure) {
            Log.w("SoveraSaf", "restoreStaging failed ("
                    + failure.getClass().getSimpleName() + ")");
            return false;
        }
    }

    /**
     * Permanently deletes one staged payload + sidecar. Idempotent: an
     * already-absent entry reports {@code true} (the purge goal state),
     * so a retry after a partial cleanup still succeeds.
     */
    public static boolean discardStaging(String stageId) {
        try {
            if (!validStageId(stageId)) {
                return false;
            }
            File dir = stagingDir();
            if (dir == null) {
                return false;
            }
            boolean ok = true;
            File payload = new File(dir, stageId + ".bin");
            File metaFile = new File(dir, stageId + ".meta");
            if (payload.exists()) {
                ok = payload.delete() && ok;
            }
            if (metaFile.exists()) {
                ok = metaFile.delete() && ok;
            }
            return ok;
        } catch (RuntimeException failure) {
            Log.w("SoveraSaf", "discardStaging failed ("
                    + failure.getClass().getSimpleName() + ")");
            return false;
        }
    }

    /** Purges every staged entry. {@code true} when nothing remains staged. */
    public static boolean emptyStaging() {
        try {
            File dir = stagingDir();
            if (dir == null) {
                return true;
            }
            File[] metas = dir.listFiles((d, n) -> n.endsWith(".meta"));
            if (metas == null || metas.length == 0) {
                return true;
            }
            Arrays.sort(metas, Comparator.comparing(File::getName));
            boolean all = true;
            for (File metaFile : metas) {
                String fileName = metaFile.getName();
                String stageId = fileName.substring(0, fileName.length() - ".meta".length());
                if (!discardStaging(stageId)) {
                    all = false;
                }
            }
            return all;
        } catch (RuntimeException failure) {
            Log.w("SoveraSaf", "emptyStaging failed ("
                    + failure.getClass().getSimpleName() + ")");
            return false;
        }
    }

    /**
     * The parent document URI of {@code uri}: the document id minus its
     * last {@code /} segment, rebuilt as a document URI (or a
     * using-tree document URI for tree inputs). {@code null} when the
     * document has no parent segment to restore into.
     */
    private static Uri parentUriOf(Uri uri) {
        try {
            boolean tree = DocumentsContract.isTreeUri(uri);
            String docId = tree
                    ? DocumentsContract.getTreeDocumentId(uri)
                    : DocumentsContract.getDocumentId(uri);
            if (docId == null) {
                return null;
            }
            int slash = docId.lastIndexOf('/');
            if (slash <= 0) {
                return null;
            }
            String parentId = docId.substring(0, slash);
            if (parentId.isEmpty()) {
                return null;
            }
            return tree
                    ? DocumentsContract.buildDocumentUriUsingTree(uri, parentId)
                    : DocumentsContract.buildDocumentUri(uri.getAuthority(), parentId);
        } catch (RuntimeException invalid) {
            return null;
        }
    }

    /** Whether {@code parent} already lists a child named {@code name} (any duplicate counts). */
    private static boolean nameExists(Uri parent, String name) {
        try {
            String parentId = DocumentsContract.isTreeUri(parent)
                    ? DocumentsContract.getTreeDocumentId(parent)
                    : DocumentsContract.getDocumentId(parent);
            Uri children = DocumentsContract.buildChildDocumentsUriUsingTree(parent, parentId);
            try (Cursor cursor = activity.getContentResolver()
                    .query(children, new String[]{COL_DISPLAY_NAME}, null, null, null)) {
                if (cursor == null) {
                    return true;
                }
                int nameCol = column(cursor, COL_DISPLAY_NAME);
                if (nameCol < 0) {
                    return true;
                }
                while (cursor.moveToNext()) {
                    if (name.equals(cursor.getString(nameCol))) {
                        return true;
                    }
                }
                return false;
            }
        } catch (RuntimeException failure) {
            // Unknown collision state is a collision: never overwrite.
            return true;
        }
    }

    /** Provider-reported size of one document, or -1 when unknown/unreadable. */
    private static long sizeOf(Uri uri) {
        try (Cursor cursor = activity.getContentResolver()
                .query(uri, new String[]{COL_SIZE}, null, null, null)) {
            if (cursor != null && cursor.moveToNext()) {
                int sizeCol = column(cursor, COL_SIZE);
                if (sizeCol >= 0 && !cursor.isNull(sizeCol)) {
                    return cursor.getLong(sizeCol);
                }
            }
        } catch (RuntimeException ignored) {
            // Unknown size: the caller treats -1 as "not verifiable".
        }
        return -1;
    }

    private static long streamCopy(InputStream input, OutputStream output) throws IOException {
        byte[] buffer = new byte[16 * 1024];
        long total = 0;
        int read;
        while ((read = input.read(buffer)) != -1) {
            output.write(buffer, 0, read);
            total += read;
        }
        return total;
    }

    private static void deleteQuietly(File file) {
        if (file != null) {
            try {
                file.delete();
            } catch (RuntimeException ignored) {
                // Best-effort cleanup of a partial stage.
            }
        }
    }

    private static String readTextFile(File file) throws IOException {
        try (InputStream input = new FileInputStream(file)) {
            java.io.ByteArrayOutputStream buffer = new java.io.ByteArrayOutputStream();
            byte[] chunk = new byte[8192];
            int read;
            while ((read = input.read(chunk)) != -1) {
                buffer.write(chunk, 0, read);
            }
            return new String(buffer.toByteArray(), StandardCharsets.UTF_8);
        }
    }

    private static boolean writeTextFile(File file, String text) {
        try (OutputStream output = new FileOutputStream(file)) {
            output.write(text.getBytes(StandardCharsets.UTF_8));
            output.flush();
            return true;
        } catch (IOException | RuntimeException failure) {
            Log.w("SoveraSaf", "staging sidecar write failed ("
                    + failure.getClass().getSimpleName() + ")");
            return false;
        }
    }

    private static void appendStagedJsonKey(StringBuilder out, String key) {
        appendStagedJsonValue(out, key);
        out.append(':');
    }

    /** JSON string emission (same escaping discipline as MediaBridge/SoveraBridge). */
    private static void appendStagedJsonValue(StringBuilder out, String value) {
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
                        out.append(String.format(java.util.Locale.US, "\\u%04x", (int) c));
                    } else {
                        out.append(c);
                    }
                    break;
            }
        }
        out.append('"');
    }

    private static long parseMetaLong(String raw, long fallback) {
        if (raw == null) {
            return fallback;
        }
        try {
            return Long.parseLong(raw.trim());
        } catch (NumberFormatException notANumber) {
            return fallback;
        }
    }

    /**
     * Parses one staging sidecar object into a key → raw-value map
     * (strings decoded, numbers as text). Sequential top-level parsing
     * only — no regular-expression scanning, so a value that happens to
     * contain a quoted key name can never be mistaken for a real key.
     * {@code null} on any malformation.
     */
    private static Map<String, String> parseMeta(String json) {
        if (json == null) {
            return null;
        }
        MetaCursor cursor = new MetaCursor(json);
        Map<String, String> values = new HashMap<>();
        cursor.skipWhitespace();
        if (!cursor.expect('{')) {
            return null;
        }
        cursor.skipWhitespace();
        if (cursor.expect('}')) {
            cursor.skipWhitespace();
            return cursor.atEnd() ? values : null;
        }
        while (true) {
            cursor.skipWhitespace();
            String key = cursor.parseString();
            if (key == null) {
                return null;
            }
            cursor.skipWhitespace();
            if (!cursor.expect(':')) {
                return null;
            }
            cursor.skipWhitespace();
            String value;
            if (cursor.peekIs('"')) {
                value = cursor.parseString();
            } else {
                value = cursor.parseBareValue();
            }
            if (value == null) {
                return null;
            }
            values.put(key, value);
            cursor.skipWhitespace();
            if (cursor.expect(',')) {
                continue;
            }
            if (!cursor.expect('}')) {
                return null;
            }
            break;
        }
        cursor.skipWhitespace();
        return cursor.atEnd() ? values : null;
    }

    /** Minimal cursor for {@link #parseMeta(String)} (our own fixed-shape emitter). */
    private static final class MetaCursor {
        private final String text;
        private int pos;

        MetaCursor(String text) {
            this.text = text;
        }

        boolean atEnd() {
            return pos >= text.length();
        }

        boolean peekIs(char expected) {
            return pos < text.length() && text.charAt(pos) == expected;
        }

        void skipWhitespace() {
            while (pos < text.length()) {
                char c = text.charAt(pos);
                if (c == ' ' || c == '\n' || c == '\r' || c == '\t') {
                    pos++;
                } else {
                    break;
                }
            }
        }

        boolean expect(char expected) {
            if (peekIs(expected)) {
                pos++;
                return true;
            }
            return false;
        }

        /** Reads a bare token (number/true/false/null) up to the next delimiter. */
        String parseBareValue() {
            int start = pos;
            while (pos < text.length()) {
                char c = text.charAt(pos);
                if (c == ',' || c == '}' || c == ' ' || c == '\n' || c == '\r' || c == '\t') {
                    break;
                }
                pos++;
            }
            if (pos == start) {
                return null;
            }
            String token = text.substring(start, pos);
            // Our sidecars hold only strings and integers; anything else
            // is malformed for this shape (null reads back as empty).
            if ("null".equals(token)) {
                return "";
            }
            for (int i = 0; i < token.length(); i++) {
                char c = token.charAt(i);
                boolean ok = (c >= '0' && c <= '9') || (i == 0 && c == '-');
                if (!ok) {
                    return null;
                }
            }
            return token;
        }

        String parseString() {
            if (!expect('"')) {
                return null;
            }
            StringBuilder decoded = new StringBuilder();
            while (pos < text.length()) {
                char c = text.charAt(pos++);
                if (c == '"') {
                    return decoded.toString();
                }
                if (c < 0x20) {
                    return null;
                }
                if (c != '\\') {
                    decoded.append(c);
                    continue;
                }
                if (pos >= text.length()) {
                    return null;
                }
                char escape = text.charAt(pos++);
                switch (escape) {
                    case '"':
                        decoded.append('"');
                        break;
                    case '\\':
                        decoded.append('\\');
                        break;
                    case '/':
                        decoded.append('/');
                        break;
                    case 'b':
                        decoded.append('\b');
                        break;
                    case 'f':
                        decoded.append('\f');
                        break;
                    case 'n':
                        decoded.append('\n');
                        break;
                    case 'r':
                        decoded.append('\r');
                        break;
                    case 't':
                        decoded.append('\t');
                        break;
                    case 'u': {
                        Integer first = parseHex4Value();
                        if (first == null) {
                            return null;
                        }
                        int code = first;
                        if (code >= 0xD800 && code <= 0xDBFF
                                && pos + 1 < text.length()
                                && text.charAt(pos) == '\\' && text.charAt(pos + 1) == 'u') {
                            int saved = pos;
                            pos += 2;
                            Integer second = parseHex4Value();
                            if (second != null && second >= 0xDC00 && second <= 0xDFFF) {
                                code = 0x10000 + ((code - 0xD800) << 10) + (second - 0xDC00);
                            } else {
                                pos = saved;
                            }
                        }
                        if (code > 0x10FFFF) {
                            return null;
                        }
                        decoded.appendCodePoint(code);
                        break;
                    }
                    default:
                        return null;
                }
            }
            return null;
        }

        private Integer parseHex4Value() {
            if (pos + 4 > text.length()) {
                return null;
            }
            int value = 0;
            for (int i = 0; i < 4; i++) {
                int digit = Character.digit(text.charAt(pos++), 16);
                if (digit < 0) {
                    return null;
                }
                value = value * 16 + digit;
            }
            return value;
        }
    }

    // -----------------------------------------------------------------
    // Helpers
    // -----------------------------------------------------------------

    private static Uri parse(String uriString) {
        if (uriString == null || uriString.isEmpty()) {
            throw failure(ERR_UNSUPPORTED, "empty URI");
        }
        Uri uri = Uri.parse(uriString);
        if (!"content".equals(uri.getScheme())) {
            throw failure(ERR_UNSUPPORTED, "only content:// URIs are accepted");
        }
        return uri;
    }

    /** Best-effort removal of a partially copied target (WS8 MEDIUM-9). */
    private static void deletePartialCopy(Uri target) {
        if (target == null || activity == null) {
            return;
        }
        try {
            DocumentsContract.deleteDocument(activity.getContentResolver(), target);
        } catch (Exception ignored) {
            // Cleanup is best-effort (deleteDocument throws IOException);
            // the original copy failure is what matters.
        }
    }

    /**
     * The tree-grant ancestor of a document URI, when one can be built.
     *
     * <p>Persisted grants live on tree URIs while operations address
     * document URIs built from them (WS8 MEDIUM-5 sub-risk). The root
     * document id is the first {@code /}-separated segment of the target
     * document id (providers encode the separator as {@code /} or
     * {@code %2F} in raw URIs, but {@code getDocumentId} returns the
     * decoded form). Returns {@code null} when no ancestor can be derived;
     * callers then rely on the direct check alone.
     */
    private static Uri treeAncestor(Uri uri) {
        try {
            String documentId = DocumentsContract.isTreeUri(uri)
                    ? DocumentsContract.getTreeDocumentId(uri)
                    : DocumentsContract.getDocumentId(uri);
            if (documentId == null || documentId.isEmpty()) {
                return null;
            }
            String rootId = documentId.split("/", 2)[0];
            if (rootId.isEmpty()) {
                return null;
            }
            return DocumentsContract.buildTreeDocumentUri(uri.getAuthority(), rootId);
        } catch (RuntimeException invalid) {
            return null;
        }
    }

    /**
     * SAF-1/SAF-6: re-check the exact grant on every operation. READ and
     * WRITE are derived separately so a read-only grant still works, and
     * the returned mask uses the {@code FLAG_GRANT_*} values Rust mirrors
     * as {@code SAF_GRANT_READ} (1) / {@code SAF_GRANT_WRITE} (2).
     *
     * <p>Mechanism (union of two documented probes; neither alone covers
     * every caller):
     * <ol>
     *   <li>Persisted lookup: bits from the matching
     *       {@link UriPermission} in {@code getPersistedUriPermissions()}
     *       (read/write via {@code isReadPermission()}/
     *       {@code isWritePermission()} — the class has no combined-mode
     *       getter), for the exact URI and for its tree ancestor. This is
     *       the authoritative source for restored grants, e.g.
     *       {@link #reconcilePermissions()}.</li>
     *   <li>Live explicit-grant check:
     *       {@code Context.checkUriPermission(Uri, pid, uid, modeFlags)}
     *       (official reference: checks explicitly granted permissions;
     *       {@code modeFlags} is READ and/or WRITE, probed one mode at a
     *       time here). This covers transient grants that have not been
     *       persisted yet — notably a fresh picker result in
     *       {@link #deliver(int, Uri)}, which probes <em>before</em>
     *       {@code takePersistableUriPermission} runs, where a
     *       persisted-only lookup would always miss.</li>
     * </ol>
     *
     * <p>WS8 LOW-9: a null Activity (pre-init/post-dispose) yields no
     * flags, so {@link #requirePermission} raises the typed
     * PERMISSION_DENIED failure instead of a NullPointerException escaping
     * the bridge's error envelope.
     */
    private static int grantedFlags(Uri uri) {
        Activity host = activity;
        if (host == null) {
            return 0;
        }
        Uri ancestor = treeAncestor(uri);
        int flags = persistedFlags(host, uri);
        if (ancestor != null && !ancestor.equals(uri)) {
            flags |= persistedFlags(host, ancestor);
        }
        int pid = Process.myPid();
        int uid = Process.myUid();
        if (hasPermission(host, pid, uid, uri, ancestor, Intent.FLAG_GRANT_READ_URI_PERMISSION)) {
            flags |= Intent.FLAG_GRANT_READ_URI_PERMISSION;
        }
        if (hasPermission(host, pid, uid, uri, ancestor, Intent.FLAG_GRANT_WRITE_URI_PERMISSION)) {
            flags |= Intent.FLAG_GRANT_WRITE_URI_PERMISSION;
        }
        return flags;
    }

    /** Persisted READ/WRITE bits for exactly {@code uri}, or 0 if none. */
    private static int persistedFlags(Activity host, Uri uri) {
        int flags = 0;
        for (UriPermission permission : host.getContentResolver().getPersistedUriPermissions()) {
            if (permission.getUri().equals(uri)) {
                if (permission.isReadPermission()) {
                    flags |= Intent.FLAG_GRANT_READ_URI_PERMISSION;
                }
                if (permission.isWritePermission()) {
                    flags |= Intent.FLAG_GRANT_WRITE_URI_PERMISSION;
                }
                break;
            }
        }
        return flags;
    }

    private static boolean hasPermission(Activity host, int pid, int uid,
                                         Uri uri, Uri ancestor, int mode) {
        if (host.checkUriPermission(uri, pid, uid, mode) == PackageManager.PERMISSION_GRANTED) {
            return true;
        }
        // The live check honours tree-grant coverage on most providers,
        // but explicitly probing the tree ancestor covers providers that
        // only report the grant at the tree URI.
        return ancestor != null && !ancestor.equals(uri)
                && host.checkUriPermission(ancestor, pid, uid, mode)
                        == PackageManager.PERMISSION_GRANTED;
    }

    private static void requirePermission(Uri uri, int required) {
        int granted = grantedFlags(uri);
        if ((granted & required) != required) {
            throw failure(ERR_PERMISSION_DENIED, "missing URI permission");
        }
    }

    private static int flags(Uri uri) {
        if (activity == null) {
            return 0;
        }
        try (Cursor cursor = activity.getContentResolver()
                .query(uri, new String[]{COL_FLAGS}, null, null, null)) {
            if (cursor != null && cursor.moveToNext()) {
                int index = column(cursor, COL_FLAGS);
                return index >= 0 ? cursor.getInt(index) : 0;
            }
        } catch (RuntimeException ignored) {
            // Unknown flags are treated as no capability rather than guessed.
        }
        return 0;
    }

    private static int column(Cursor cursor, String name) {
        int index = cursor.getColumnIndex(name);
        return index;
    }

    private static String kindOf(int rowFlags, String mime) {
        if ((rowFlags & FLAG_VIRTUAL_DOCUMENT) != 0) {
            return KIND_VIRTUAL;
        }
        if ((rowFlags & FLAG_DIR) != 0
                || DocumentsContract.Document.MIME_TYPE_DIR.equals(mime)) {
            return KIND_DIR;
        }
        return KIND_FILE;
    }

    /** SAF-3: strip control and directional characters from displayed labels. */
    private static String safeText(String raw) {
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

    private static String[] error(String code, String message) {
        return new String[]{"err", code, message == null ? "" : safeText(message)};
    }

    /** Typed NOT_FOUND failure so Rust can map it to VfsError::NotFound. */
    public static final class NotFoundException extends RuntimeException {
        public NotFoundException(String message) {
            super(message);
        }
    }

    /**
     * One factory for all failure envelopes. The exception type carries the
     * SAF code across JNI; Rust inspects the throwable class rather than
     * parsing a message string.
     */
    private static RuntimeException failure(String code, String message) {
        String text = code + ": " + safeText(message);
        if (ERR_PERMISSION_DENIED.equals(code)) {
            return new SecurityException(text);
        }
        if (ERR_NOT_FOUND.equals(code)) {
            return new NotFoundException(text);
        }
        if (ERR_UNSUPPORTED.equals(code)) {
            return new UnsupportedOperationException(text);
        }
        return new IllegalStateException(text);
    }
}
