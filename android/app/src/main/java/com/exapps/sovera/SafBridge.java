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
import android.os.Looper;
import android.os.ParcelFileDescriptor;
import android.os.Process;
import android.provider.DocumentsContract;

import androidx.activity.result.ActivityResultRegistry;
import androidx.core.app.ActivityOptionsCompat;
import androidx.activity.result.ActivityResultCallback;
import androidx.activity.result.contract.ActivityResultContract;
import androidx.activity.result.ActivityResultLauncher;
import androidx.activity.result.contract.ActivityResultContracts;
import androidx.lifecycle.Lifecycle;
import androidx.lifecycle.LifecycleOwner;
import androidx.lifecycle.LifecycleRegistry;

import java.io.IOException;
import java.io.InputStream;
import java.io.OutputStream;
import java.util.ArrayList;
import java.util.List;

/**
 * Storage Access Framework bridge (ADR-0016 D4, SAF-1..SAF-8).
 *
 * <p>The static methods below are the Java half of
 * {@code sovera_vfs::saf::SafJni}. All URIs are opaque {@code content://}
 * tokens; this class never turns one into a filesystem path and never logs a
 * URI. Pickers use the Activity Result API driven by a headless Fragment, so
 * no Java Activity subclass is needed alongside NativeActivity (ADR-0016 D2).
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

    private static final int FLAG_SUPPORTS_WRITE = 1 << 1;
    private static final int FLAG_SUPPORTS_DELETE = 1 << 2;
    private static final int FLAG_VIRTUAL_DOCUMENT = 1 << 9;
    private static final int FLAG_DIR = 1 << 12;

    private static final String[] LIST_COLUMNS = {
            COL_DOCUMENT_ID, COL_DISPLAY_NAME, COL_MIME_TYPE, COL_SIZE, COL_LAST_MODIFIED, COL_FLAGS
    };

    private static Activity activity;
    private static Registry registry;
    private static LifecycleOwner lifecycle;
    private static ActivityResultLauncher<String[]> openLauncher;
    private static ActivityResultLauncher<Uri> treeLauncher;
    private static ActivityResultLauncher<String> createLauncher;
    private static ResultFragment resultFragment;
    private static boolean initialised;

    private SafBridge() {
    }

    // -----------------------------------------------------------------
    // Activity Result setup and picker entry points
    // -----------------------------------------------------------------

    /** Registers the three SAF contracts against the NativeActivity. */
    public static synchronized void init(Activity host) {
        if (host == null || initialised) {
            return;
        }
        activity = host;
        lifecycle = new BridgeLifecycleOwner();
        resultFragment = new ResultFragment();
        registry = new Registry(host);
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
            host.getFragmentManager().beginTransaction()
                    .add(fragment, FRAGMENT_TAG).commitAllowingStateLoss();
        });
        initialised = true;
        reconcilePermissions();
    }

    /** Releases the Fragment and the registry; safe to call more than once. */
    public static synchronized void dispose() {
        if (lifecycle instanceof BridgeLifecycleOwner owner) {
            owner.destroy();
        }
        openLauncher = null;
        treeLauncher = null;
        createLauncher = null;
        registry = null;
        lifecycle = null;
        resultFragment = null;
        activity = null;
        initialised = false;
    }

    /** Starts ACTION_OPEN_DOCUMENT. */
    public static void requestOpen(String[] mimeTypes) {
        if (openLauncher != null) {
            openLauncher.launch(mimeTypes == null ? new String[]{"*/*"} : mimeTypes);
        }
    }

    /** Starts ACTION_OPEN_DOCUMENT_TREE. */
    public static void requestTree(Uri initialUri) {
        if (treeLauncher != null) {
            treeLauncher.launch(initialUri);
        }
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
     * posts its registrations via {@code runOnUiThread}. Off-main calls are
     * therefore posted to the Activity's UI thread. No
     * {@code FLAG_ACTIVITY_NEW_TASK} is needed: the launch uses the host
     * Activity/Fragment context, not an application context.
     */
    public static boolean requestTree() {
        if (treeLauncher == null || activity == null) {
            return false;
        }
        if (Looper.myLooper() == Looper.getMainLooper()) {
            treeLauncher.launch(null);
        } else {
            activity.runOnUiThread(() -> {
                if (treeLauncher != null) {
                    treeLauncher.launch(null);
                }
            });
        }
        return true;
    }

    /** Starts ACTION_CREATE_DOCUMENT. */
    public static void requestCreate(String defaultName) {
        if (createLauncher != null) {
            createLauncher.launch(defaultName == null ? "document" : defaultName);
        }
    }

    /**
     * SAF-8: reports currently persisted grants to Rust so revoked roots can
     * be dropped. Call on resume from the Android shell.
     */
    public static void reconcilePermissions() {
        if (activity == null) {
            return;
        }
        List<UriPermission> permissions = activity.getContentResolver().getPersistedUriPermissions();
        String[] uris = new String[permissions.size()];
        for (int i = 0; i < permissions.size(); i++) {
            uris[i] = permissions.get(i).getUri().toString();
        }
        nativeOnSafPermissions(uris);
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
            nativeOnSafFailure(requestCode, "persistable grant refused");
        }
        nativeOnSafResult(requestCode, Activity.RESULT_OK,
                new String[]{uri.toString()}, new int[]{flags});
    }

    /** Headless result sink: NativeActivity has no overridable onActivityResult. */
    public static final class ResultFragment extends Fragment {
        private ActivityResultRegistry owner;

        void bind(ActivityResultRegistry registry) {
            this.owner = registry;
        }

        @Override
        public void onActivityResult(int requestCode, int resultCode, Intent data) {
            if (owner != null) {
                owner.dispatchResult(requestCode, resultCode, data);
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
            registry.setCurrentState(Lifecycle.State.RESUMED);
        }

        void destroy() {
            Activity host = activity;
            if (host != null) {
                host.runOnUiThread(() ->
                        registry.setCurrentState(Lifecycle.State.DESTROYED));
            } else {
                registry.setCurrentState(Lifecycle.State.DESTROYED);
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

    public static native void nativeOnSafResult(int requestCode, int resultCode,
                                                String[] uris, int[] grantedFlags);

    public static native void nativeOnSafPermissions(String[] uris);

    public static native void nativeOnSafFailure(int requestCode, String message);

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
            ParcelFileDescriptor pfd;
            if ((flags(uri) & FLAG_VIRTUAL_DOCUMENT) != 0) {
                // Virtual documents have no stable backing file; use the typed
                // stream instead of openFileDescriptor (SAF-7).
                AssetFileDescriptor afd =
                        resolver.openTypedAssetFileDescriptor(uri, "*/*", null);
                if (afd == null) {
                    throw failure(ERR_NOT_FOUND, "virtual document is unavailable");
                }
                pfd = afd.getParcelFileDescriptor();
            } else {
                pfd = resolver.openFileDescriptor(uri, mode);
            }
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
                out.add(modifiedCol >= 0 && !cursor.isNull(modifiedCol)
                        ? Long.toString(cursor.getLong(modifiedCol)) : "");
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

    /** Permanently deletes a document. SAF has no recycle bin (ADR-0016 D4). */
    public static void delete(String uriString) {
        Uri uri = parse(uriString);
        requirePermission(uri);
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
        requirePermission(parent);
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
        requirePermission(uri);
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
        requirePermission(source);
        requirePermission(parent);
        try {
            String parentId = DocumentsContract.isTreeUri(parent)
                    ? DocumentsContract.getTreeDocumentId(parent)
                    : DocumentsContract.getDocumentId(parent);
            Uri document = DocumentsContract.buildDocumentUriUsingTree(parent, parentId);
            ContentResolver resolver = activity.getContentResolver();
            Uri target = DocumentsContract.createDocument(resolver, document, "*/*", name);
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
            throw failure(ERR_PERMISSION_DENIED, "grant expired during copy");
        } catch (IOException error) {
            throw failure(ERR_IO, "copy stream failed");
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

    /**
     * SAF-1/SAF-6: re-check the exact grant on every operation. READ and
     * WRITE are checked separately so a read-only grant still works.
     */
    private static int grantedFlags(Uri uri) {
        int pid = Process.myPid();
        int uid = Process.myUid();
        int flags = 0;
        if (activity.checkUriPermission(uri, pid, uid,
                Intent.FLAG_GRANT_READ_URI_PERMISSION) == PackageManager.PERMISSION_GRANTED) {
            flags |= Intent.FLAG_GRANT_READ_URI_PERMISSION;
        }
        if (activity.checkUriPermission(uri, pid, uid,
                Intent.FLAG_GRANT_WRITE_URI_PERMISSION) == PackageManager.PERMISSION_GRANTED) {
            flags |= Intent.FLAG_GRANT_WRITE_URI_PERMISSION;
        }
        return flags;
    }

    private static void requirePermission(Uri uri) {
        requirePermission(uri, Intent.FLAG_GRANT_READ_URI_PERMISSION
                | Intent.FLAG_GRANT_WRITE_URI_PERMISSION);
    }

    private static void requirePermission(Uri uri, int required) {
        int granted = grantedFlags(uri);
        if ((granted & required) != required) {
            throw failure(ERR_PERMISSION_DENIED, "missing URI permission");
        }
    }

    private static int flags(Uri uri) {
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
