// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

package com.exapps.sovera;

import android.Manifest;
import android.app.Activity;
import android.content.ContentResolver;
import android.content.ContentUris;
import android.content.pm.PackageManager;
import android.database.Cursor;
import android.net.Uri;
import android.os.Build;
import android.os.Bundle;
import android.os.Looper;
import android.provider.MediaStore;
import android.util.Log;

import androidx.activity.result.ActivityResultLauncher;
import androidx.activity.result.ActivityResultRegistry;
import androidx.activity.result.contract.ActivityResultContracts;

import java.util.ArrayList;
import java.util.HashSet;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Locale;
import java.util.Map;

/**
 * MediaStore bridge for the Explorer Library (04-android-saf-design §4,
 * 02-backend-architecture S5, synthesis D1 option B adopted).
 *
 * <p>The static methods below are the Java half of the Rust
 * {@code media_query} / {@code request_media_permissions} JNI wrappers in
 * {@code gui/native/src/android/jni.rs}, following the {@code SafBridge} /
 * {@code SoveraBridge.volumesJson} patterns exactly: Rust&nbsp;&rarr;&nbsp;Java
 * calls are statics invoked through {@code call_static_method} on the class
 * loaded via the Activity class loader, they never throw across JNI, and
 * nothing here ever logs a URI, a path or a display name (SAF-3 discipline —
 * log lines carry only an exception class name).
 *
 * <p>Verified against the official references at developer.android.com
 * (fetched for this slice):
 * <ul>
 *   <li>Media collections and the {@code Files} broad view —
 *       {@code MediaStore} reference and the "Access media files from shared
 *       storage" guide: typed collections {@code Images} / {@code Video} /
 *       {@code Audio} are organised by primary MIME type, plus
 *       {@code Downloads} (API 29+) and the unfiltered {@code Files}
 *       collection. Under scoped storage {@code Files} shows only this app's
 *       own media unless a storage permission is held, which is why the
 *       Documents collection below is honestly best-effort.</li>
 *   <li>Columns — {@code MediaStore.MediaColumns}: {@code DATA} (absolute
 *       path, may be {@code null}), {@code DISPLAY_NAME}, {@code SIZE},
 *       {@code DATE_ADDED} and {@code DATE_MODIFIED} (both already in Unix
 *       seconds, unlike SAF's millisecond {@code COLUMN_LAST_MODIFIED}),
 *       {@code RELATIVE_PATH} and {@code VOLUME_NAME}.</li>
 *   <li>Collection URIs — {@code <Kind>.Media.getContentUri(volumeName)}
 *       (API 29+) versus the legacy {@code EXTERNAL_CONTENT_URI}, and
 *       {@code MediaStore.Files.getContentUri(volumeName)}; the synthetic
 *       {@code VOLUME_EXTERNAL} view spans all shared volumes and is what
 *       this bridge queries, so per-device volume tabs are a later slice.</li>
 *   <li>Sort orders — {@code Images.Media.DEFAULT_SORT_ORDER},
 *       {@code Video.Media.DEFAULT_SORT_ORDER} and
 *       {@code Audio.Media.DEFAULT_SORT_ORDER} all exist (verified in each
 *       class reference); {@code MediaStore.Files.FileColumns} has no
 *       {@code DEFAULT_SORT_ORDER}, so Documents sorts by
 *       {@code DATE_MODIFIED DESC} instead (documented deviation).</li>
 *   <li>Paging — the {@code ContentResolver.query(Uri, String[], Bundle,
 *       CancellationSignal)} overload and the {@code QUERY_ARG_*} keys
 *       (including {@code QUERY_ARG_LIMIT}, "the max number of rows to
 *       include in a Cursor") were added in API 26, this app's minSdk, so no
 *       version guard is needed. A hand-rolled {@code LIMIT} in a legacy
 *       sort-order string is deliberately not used.</li>
 *   <li>Permissions — {@code READ_MEDIA_IMAGES} / {@code READ_MEDIA_VIDEO} /
 *       {@code READ_MEDIA_AUDIO} are the API 33+ runtime permissions for
 *       other apps' media; {@code READ_EXTERNAL_STORAGE} is the pre-33
 *       requirement and has no effect from API 33 for apps targeting 33+
 *       (manifest caps it at {@code maxSdkVersion="32"}). On API 34+,
 *       {@code READ_MEDIA_VISUAL_USER_SELECTED} (API 34) grants access to
 *       only the photos/videos the user selected in the permission dialog:
 *       the MediaStore provider then filters query rows itself, so no Java
 *       filtering is needed here — but the permission map below counts it
 *       as (partial) access for images/video. The official Android 14
 *       partial-access guide's own sample requests it alongside
 *       {@code READ_MEDIA_IMAGES}/{@code READ_MEDIA_VIDEO} on API 34+.</li>
 * </ul>
 *
 * <p>Permission requests reuse the {@code SafBridge} headless-fragment
 * plumbing rather than adding a parallel one: this class registers its
 * {@code RequestMultiplePermissions} launcher on SafBridge's
 * {@link SafBridge#currentRegistry()} with a {@code SafBridge} lifecycle
 * owner of its own, so process-death restore, the restored-fragment rebind
 * and the single result fragment all stay SafBridge's. No SafBridge code is
 * modified.
 */
public final class MediaBridge {

    static {
        System.loadLibrary("sovera_android");
    }

    private static final String TAG = "SoveraMedia";
    private static final String KEY_PERMISSIONS = "sovera_media_permissions";

    /** Returned (instead of an array) when the provider refuses with a
     *  {@link SecurityException}: an empty array would be indistinguishable
     *  from an empty library, and the Rust provider maps this marker to a
     *  typed {@code PermissionDenied} so the face can offer the grant. */
    private static final String ERR_SECURITY_JSON = "{\"error\":\"security\"}";

    /** Page default when a caller passes {@code limit <= 0}; mirrors the core
     *  library page default (512) so both layers agree. */
    private static final int DEFAULT_LIMIT = 512;

    /** Hard Java-side bound on rows materialised per collection query, so a
     *  hostile limit cannot exhaust memory even if a provider ignored
     *  {@code QUERY_ARG_LIMIT}. */
    private static final int MAX_LIMIT = 10_000;

    private static final String[] PROJECTION = {
            MediaStore.MediaColumns._ID,
            MediaStore.MediaColumns.DATA,
            MediaStore.MediaColumns.DISPLAY_NAME,
            MediaStore.MediaColumns.SIZE,
            MediaStore.MediaColumns.DATE_MODIFIED,
    };

    // Volatile: written on the native/init thread, read on worker threads
    // running queries and on the UI thread launching permission requests.
    private static volatile Activity activity;
    private static SafBridge.BridgeLifecycleOwner lifecycleOwner;
    private static volatile ActivityResultLauncher<String[]> permissionsLauncher;
    private static volatile boolean initialised;

    private MediaBridge() {
    }

    // -----------------------------------------------------------------
    // Activity Result setup (parallel to SafBridge.init, reusing its
    // registry and lifecycle-owner class)
    // -----------------------------------------------------------------

    /**
     * Registers the multiple-permissions contract against the host Activity
     * through SafBridge's registry (see the class doc). Registration is
     * posted to the UI thread for the same reason SafBridge posts its own:
     * {@code SoveraBridge.init} runs on the native thread while the main
     * thread is blocked in the resume handshake, and lifecycle/registry work
     * is main-thread confined.
     *
     * <p>If SafBridge has not initialised yet there is no registry to bind
     * to and the launcher stays {@code null}; {@link #requestMediaPermissions}
     * then returns {@code false} (retryable) instead of pretending a dialog
     * is showing. {@code SoveraBridge.init} always initialises SafBridge
     * first, so this is only the defensive branch.
     */
    public static synchronized void init(Activity host) {
        if (host == null) {
            return;
        }
        if (initialised && activity == host) {
            return;
        }
        if (initialised) {
            dispose();
        }
        activity = host;
        SafBridge.BridgeLifecycleOwner owner = new SafBridge.BridgeLifecycleOwner();
        lifecycleOwner = owner;
        ActivityResultRegistry registry = SafBridge.currentRegistry();
        final Activity captured = host;
        host.runOnUiThread(() -> {
            // Disposed or replaced before the posted registration ran: do
            // not resurrect a launcher on a dead lifecycle.
            if (activity != captured) {
                return;
            }
            if (registry == null) {
                Log.w(TAG, "media permission registry unavailable; "
                        + "permission requests will report not-launched");
                return;
            }
            try {
                permissionsLauncher = registry.register(KEY_PERMISSIONS, owner,
                        new ActivityResultContracts.RequestMultiplePermissions(),
                        MediaBridge::deliverPermissions);
                owner.markResumed();
            } catch (RuntimeException failure) {
                Log.w(TAG, "media permission registration failed ("
                        + failure.getClass().getSimpleName() + ")");
                permissionsLauncher = null;
            }
        });
        initialised = true;
    }

    /** Releases this bridge's lifecycle owner and launcher; idempotent. */
    public static synchronized void dispose() {
        if (lifecycleOwner != null) {
            lifecycleOwner.destroy();
            lifecycleOwner = null;
        }
        permissionsLauncher = null;
        activity = null;
        initialised = false;
    }

    /** The host Activity when bound, falling back to SoveraBridge's. */
    private static Activity host() {
        Activity bound = activity;
        return bound != null ? bound : SoveraBridge.activity();
    }

    /**
     * Permission dialog result, delivered on the UI thread by AndroidX and
     * forwarded to Rust as parallel arrays ({@code String[]} names,
     * {@code int[]} {@link PackageManager#PERMISSION_GRANTED} /
     * {@link PackageManager#PERMISSION_DENIED} results, in request order).
     * An empty map (dialog cancelled before any choice) forwards two empty
     * arrays, which Rust treats as "no change".
     */
    private static void deliverPermissions(Map<String, Boolean> results) {
        if (results == null || results.isEmpty()) {
            nativeOnPermissionsResult(new String[0], new int[0]);
            return;
        }
        String[] permissions = new String[results.size()];
        int[] grantResults = new int[results.size()];
        int index = 0;
        for (Map.Entry<String, Boolean> entry : results.entrySet()) {
            permissions[index] = entry.getKey();
            grantResults[index] = Boolean.TRUE.equals(entry.getValue())
                    ? PackageManager.PERMISSION_GRANTED
                    : PackageManager.PERMISSION_DENIED;
            index++;
        }
        nativeOnPermissionsResult(permissions, grantResults);
    }

    // -----------------------------------------------------------------
    // Java -> Rust callback
    // -----------------------------------------------------------------

    // Package-private (WS8 LOW-10, SafBridge precedent): JNI resolution is
    // by mangled name, so visibility changes nothing for Rust, but arbitrary
    // in-process Java should not be able to forge permission results.
    static native void nativeOnPermissionsResult(String[] permissions, int[] grantResults);

    // -----------------------------------------------------------------
    // Rust -> Java: permission request and current grant state
    // -----------------------------------------------------------------

    /**
     * Launches the system runtime-permission dialog for the media
     * permissions this API level needs: on API 33+ the three
     * {@code READ_MEDIA_*} permissions, plus
     * {@code READ_MEDIA_VISUAL_USER_SELECTED} on API 34+ (the official
     * partial-access sample requests it in the same single operation so the
     * user can choose selected-photos access); below API 33 the single
     * legacy {@code READ_EXTERNAL_STORAGE}.
     *
     * <p>Already-granted permissions are included anyway: the system answers
     * them immediately without a dialog and the callback still reports the
     * full map, which keeps the Rust-side cache authoritative. Callers must
     * invoke this from a user gesture with rationale (official
     * permission-request guidance), never at cold start.
     *
     * @return {@code true} when the launch was performed or posted to the UI
     *         thread; {@code false} while no Activity/launcher is registered
     *         yet, so the Rust caller can retry instead of believing a dialog
     *         is showing. The outcome arrives asynchronously through
     *         {@link #deliverPermissions} → {@code nativeOnPermissionsResult}.
     */
    public static boolean requestMediaPermissions() {
        Activity host = host();
        if (host == null || permissionsLauncher == null) {
            Log.w(TAG, "requestMediaPermissions: bridge not ready; not launched");
            return false;
        }
        final String[] permissions = mediaPermissionsToRequest();
        return postToUi(host, () -> {
            ActivityResultLauncher<String[]> launcher = permissionsLauncher;
            if (launcher != null) {
                launcher.launch(permissions);
            }
        });
    }

    /** The permission set for this device's API level (see the class doc). */
    private static String[] mediaPermissionsToRequest() {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.UPSIDE_DOWN_CAKE) {
                return new String[]{
                        Manifest.permission.READ_MEDIA_IMAGES,
                        Manifest.permission.READ_MEDIA_VIDEO,
                        Manifest.permission.READ_MEDIA_AUDIO,
                        Manifest.permission.READ_MEDIA_VISUAL_USER_SELECTED,
                };
            }
            return new String[]{
                    Manifest.permission.READ_MEDIA_IMAGES,
                    Manifest.permission.READ_MEDIA_VIDEO,
                    Manifest.permission.READ_MEDIA_AUDIO,
            };
        }
        return new String[]{Manifest.permission.READ_EXTERNAL_STORAGE};
    }

    /**
     * Current media-grant state as {@code {"images":bool,"audio":bool,
     * "video":bool}} — the persisted check behind the Rust permission cache,
     * so a grant made in a previous session (or changed in system settings)
     * is visible without a fresh dialog.
     *
     * <p>Per-type from {@code checkSelfPermission}: on API 33+ each type is
     * its own {@code READ_MEDIA_*} permission, with images/video additionally
     * counting API 34+ {@code READ_MEDIA_VISUAL_USER_SELECTED} (partial
     * access still returns the user's selected subset — the provider filters
     * rows, so for access purposes selected access is real access for those
     * collections; audio has no partial analogue). Below API 33 the single
     * {@code READ_EXTERNAL_STORAGE} grant gates all three types.
     *
     * <p>Never throws across JNI: no host, or any runtime failure, yields the
     * all-false object (logged data-free).
     */
    public static String hasMediaPermissions() {
        Activity host = host();
        boolean images = false;
        boolean audio = false;
        boolean video = false;
        if (host != null) {
            try {
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
                    boolean visualSelected = Build.VERSION.SDK_INT
                            >= Build.VERSION_CODES.UPSIDE_DOWN_CAKE
                            && isGranted(host,
                                    Manifest.permission.READ_MEDIA_VISUAL_USER_SELECTED);
                    images = visualSelected
                            || isGranted(host, Manifest.permission.READ_MEDIA_IMAGES);
                    video = visualSelected
                            || isGranted(host, Manifest.permission.READ_MEDIA_VIDEO);
                    audio = isGranted(host, Manifest.permission.READ_MEDIA_AUDIO);
                } else {
                    boolean legacy = isGranted(host,
                            Manifest.permission.READ_EXTERNAL_STORAGE);
                    images = legacy;
                    audio = legacy;
                    video = legacy;
                }
            } catch (RuntimeException failure) {
                Log.w(TAG, "hasMediaPermissions failed ("
                        + failure.getClass().getSimpleName() + "); reporting no grants");
                images = false;
                audio = false;
                video = false;
            }
        }
        StringBuilder out = new StringBuilder();
        out.append('{');
        appendJsonKey(out, "images");
        out.append(images ? "true" : "false");
        out.append(',');
        appendJsonKey(out, "audio");
        out.append(audio ? "true" : "false");
        out.append(',');
        appendJsonKey(out, "video");
        out.append(video ? "true" : "false");
        out.append('}');
        return out.toString();
    }

    private static boolean isGranted(Activity host, String permission) {
        return host.checkSelfPermission(permission) == PackageManager.PERMISSION_GRANTED;
    }

    // -----------------------------------------------------------------
    // Rust -> Java: MediaStore queries
    // -----------------------------------------------------------------

    /**
     * Queries one Library collection and returns a JSON array string of
     * items {@code [{"uri":String,"path":String|null,"name":String,
     * "size":number,"modified":number|null}, ...]}.
     *
     * <p>{@code collection} is one of {@code images}, {@code audio},
     * {@code video}, {@code documents}, {@code recent}:
     * <ul>
     *   <li>{@code images}/{@code video}/{@code audio} query the typed
     *       collections ({@code MediaStore.Images.Media} /
     *       {@code Video.Media} / {@code Audio.Media}) in their
     *       {@code DEFAULT_SORT_ORDER}.</li>
     *   <li>{@code documents} queries {@code MediaStore.Files} on the
     *       {@code VOLUME_EXTERNAL} view (see {@link #filesCollectionUri()}
     *       for the honest scoped-storage caveat), filtered to non-media
     *       MIME types and sorted {@code DATE_ADDED}/{@code DATE_MODIFIED}
     *       newest-first, there being no {@code DEFAULT_SORT_ORDER} on
     *       {@code FileColumns}.</li>
     *   <li>{@code recent} unions the three typed collections plus
     *       {@code Files}, each restricted to {@code DATE_ADDED >= sinceSec}
     *       (Unix seconds) and sorted {@code DATE_MODIFIED DESC}, then merges
     *       in Java: deduped first by item URI and then — because the same
     *       underlying file appears under a {@code Files} URI
     *       ({@code content://media/external/file/<id>}) and a typed URI
     *       ({@code .../images/media/<id>}) — by non-null {@code DATA} path,
     *       keeping the typed row; merged order is modified-descending with
     *       URI ascending as tie-break, truncated to {@code limit}.</li>
     * </ul>
     *
     * <p>Per item: {@code uri} is {@code ContentUris.withAppendedId} over the
     * queried collection URI (the media guide's pattern), {@code path} is the
     * {@code DATA} column verbatim (it may be {@code null} — callers must fall
     * back to {@code uri} and must not assume a listed path is openable
     * without the matching permission), {@code name} is {@code DISPLAY_NAME}
     * (control/directional characters replaced, SAF-3), {@code size} is
     * {@code SIZE} (0 when the column is null) and {@code modified} is
     * {@code DATE_MODIFIED} in Unix seconds ({@code null} when the column is
     * null).
     *
     * <p>Limiting is done in the query itself: the {@code Bundle} query args
     * carry {@code QUERY_ARG_LIMIT} (and {@code QUERY_ARG_SQL_SELECTION} /
     * {@code QUERY_ARG_SQL_SELECTION_ARGS} / {@code QUERY_ARG_SQL_SORT_ORDER}
     * for recent/documents), with a defensive client-side cap at the same
     * bound in case a provider ignores the key. {@code limit <= 0} selects
     * the 512 default; larger values are clamped to {@link #MAX_LIMIT}.
     *
     * <p>Failure contract (never throws across JNI): no host Activity or an
     * unknown collection yields {@code "[]"} (logged data-free); a
     * {@link SecurityException} from the provider yields
     * {@code {"error":"security"}} so Rust can distinguish "permission
     * denied" from "empty library" (for {@code recent}, the marker is
     * returned only when every sub-collection was refused; a partial union
     * still returns its rows); any other runtime failure yields {@code "[]"}.
     * Queries run on the caller's (Rust worker) thread, never the UI thread.
     */
    public static String query(String collection, int limit, long sinceSec) {
        Activity host = host();
        if (host == null) {
            Log.w(TAG, "query: no host activity attached; returning empty page");
            return "[]";
        }
        if (collection == null) {
            Log.w(TAG, "query: null collection; returning empty page");
            return "[]";
        }
        int effectiveLimit = limit <= 0 ? DEFAULT_LIMIT : Math.min(limit, MAX_LIMIT);
        try {
            ContentResolver resolver = host.getContentResolver();
            switch (collection) {
                case "images":
                case "video":
                case "audio":
                    return querySingle(resolver, collection, effectiveLimit);
                case "documents":
                    return queryDocuments(resolver, effectiveLimit);
                case "recent":
                    return queryRecent(resolver, effectiveLimit, sinceSec);
                default:
                    Log.w(TAG, "query: unknown collection; returning empty page");
                    return "[]";
            }
        } catch (SecurityException denied) {
            Log.w(TAG, "query: media provider refused access (SecurityException)");
            return ERR_SECURITY_JSON;
        } catch (RuntimeException failure) {
            Log.w(TAG, "query failed (" + failure.getClass().getSimpleName()
                    + "); returning empty page");
            return "[]";
        }
    }

    /** One typed collection in its {@code DEFAULT_SORT_ORDER}. */
    private static String querySingle(ContentResolver resolver, String collection,
                                      int limit) {
        Uri collectionUri;
        String sortOrder;
        switch (collection) {
            case "images":
                collectionUri = imagesUri();
                sortOrder = MediaStore.Images.Media.DEFAULT_SORT_ORDER;
                break;
            case "video":
                collectionUri = videoUri();
                sortOrder = MediaStore.Video.Media.DEFAULT_SORT_ORDER;
                break;
            default: // "audio" (callers have already validated the token)
                collectionUri = audioUri();
                sortOrder = MediaStore.Audio.Media.DEFAULT_SORT_ORDER;
                break;
        }
        List<MediaItem> items = queryOne(resolver, collectionUri, limit, null, null, sortOrder);
        return itemsToJson(items);
    }

    /**
     * The Documents collection from {@code MediaStore.Files}.
     *
     * <p>Honest limitation (04-android-saf-design §4): under scoped storage
     * the {@code Files} collection shows other apps' files only with
     * {@code READ_EXTERNAL_STORAGE} (pre-API-33) and, on API 33+, only the
     * media the caller may already see through the typed collections, so
     * this tab is near-empty for many users until SAF-granted document
     * folders are merged in by the walk provider. The non-media MIME filter
     * keeps media rows out of the tab either way.
     */
    private static String queryDocuments(ContentResolver resolver, int limit) {
        String mime = MediaStore.MediaColumns.MIME_TYPE;
        String selection = mime + " NOT LIKE 'image/%' AND "
                + mime + " NOT LIKE 'video/%' AND "
                + mime + " NOT LIKE 'audio/%'";
        String sortOrder = MediaStore.MediaColumns.DATE_MODIFIED + " DESC";
        List<MediaItem> items = queryOne(resolver, filesCollectionUri(), limit,
                selection, null, sortOrder);
        return itemsToJson(items);
    }

    /** Recent: union of typed collections + Files by date-added (see class
     *  and {@link #query} docs for the merge/dedup rule). */
    private static String queryRecent(ContentResolver resolver, int limit, long sinceSec) {
        Uri[] collections = {
                imagesUri(),
                videoUri(),
                audioUri(),
                filesCollectionUri(),
        };
        String selection = MediaStore.MediaColumns.DATE_ADDED + " >= ?";
        String[] selectionArgs = {Long.toString(sinceSec)};
        String sortOrder = MediaStore.MediaColumns.DATE_MODIFIED + " DESC";

        Map<String, MediaItem> byUri = new LinkedHashMap<>();
        HashSet<String> seenPaths = new HashSet<>();
        boolean anySuccess = false;
        boolean anySecurityRefusal = false;
        for (Uri collectionUri : collections) {
            List<MediaItem> items;
            try {
                items = queryOne(resolver, collectionUri, limit,
                        selection, selectionArgs, sortOrder);
                anySuccess = true;
            } catch (SecurityException denied) {
                // One refused collection (e.g. no READ_MEDIA_AUDIO yet) must
                // not poison the others; the marker is due only when every
                // sub-query was refused.
                anySecurityRefusal = true;
                Log.w(TAG, "recent: one collection refused access; merging the rest");
                continue;
            } catch (RuntimeException failure) {
                Log.w(TAG, "recent: one collection failed ("
                        + failure.getClass().getSimpleName() + "); merging the rest");
                continue;
            }
            for (MediaItem item : items) {
                if (byUri.containsKey(item.uri)) {
                    continue;
                }
                if (item.path != null && seenPaths.contains(item.path)) {
                    // Same file already merged under its typed-collection
                    // URI; the Files URI for it is a different string.
                    continue;
                }
                byUri.put(item.uri, item);
                if (item.path != null) {
                    seenPaths.add(item.path);
                }
            }
        }
        if (!anySuccess) {
            return anySecurityRefusal ? ERR_SECURITY_JSON : "[]";
        }
        List<MediaItem> merged = new ArrayList<>(byUri.values());
        merged.sort((left, right) -> {
            int byModified = compareModifiedDesc(left.modified, right.modified);
            return byModified != 0 ? byModified : left.uri.compareTo(right.uri);
        });
        if (merged.size() > limit) {
            merged = new ArrayList<>(merged.subList(0, limit));
        }
        return itemsToJson(merged);
    }

    /** Modified-descending comparison with nulls last. */
    private static int compareModifiedDesc(Long left, Long right) {
        if (left == null && right == null) {
            return 0;
        }
        if (left == null) {
            return 1;
        }
        if (right == null) {
            return -1;
        }
        return Long.compare(right, left);
    }

    /**
     * Runs one collection query with Bundle query args and materialises at
     * most {@code limit} rows. {@link SecurityException} propagates to the
     * caller (which maps it to the error marker); a {@code null} cursor is
     * an empty page, not an error. Column indices are cached once, and the
     * cursor is always closed (try-with-resources).
     */
    private static List<MediaItem> queryOne(ContentResolver resolver, Uri collectionUri,
                                            int limit, String selection,
                                            String[] selectionArgs, String sortOrder) {
        Bundle queryArgs = new Bundle();
        queryArgs.putInt(ContentResolver.QUERY_ARG_LIMIT, limit);
        if (selection != null) {
            queryArgs.putString(ContentResolver.QUERY_ARG_SQL_SELECTION, selection);
            if (selectionArgs != null) {
                queryArgs.putStringArray(
                        ContentResolver.QUERY_ARG_SQL_SELECTION_ARGS, selectionArgs);
            }
        }
        if (sortOrder != null) {
            queryArgs.putString(ContentResolver.QUERY_ARG_SQL_SORT_ORDER, sortOrder);
        }
        List<MediaItem> items = new ArrayList<>();
        try (Cursor cursor = resolver.query(collectionUri, PROJECTION, queryArgs, null)) {
            if (cursor == null) {
                return items;
            }
            int idCol = cursor.getColumnIndex(MediaStore.MediaColumns._ID);
            int dataCol = cursor.getColumnIndex(MediaStore.MediaColumns.DATA);
            int nameCol = cursor.getColumnIndex(MediaStore.MediaColumns.DISPLAY_NAME);
            int sizeCol = cursor.getColumnIndex(MediaStore.MediaColumns.SIZE);
            int modifiedCol = cursor.getColumnIndex(MediaStore.MediaColumns.DATE_MODIFIED);
            while (cursor.moveToNext() && items.size() < limit) {
                if (idCol < 0 || cursor.isNull(idCol)) {
                    continue;
                }
                long id = cursor.getLong(idCol);
                String uri = ContentUris.withAppendedId(collectionUri, id).toString();
                // DATA may legitimately be null (redacted rows on some
                // builds); the item still carries its content URI.
                String path = dataCol >= 0 && !cursor.isNull(dataCol)
                        ? cursor.getString(dataCol) : null;
                String name = nameCol >= 0 && !cursor.isNull(nameCol)
                        ? safeText(cursor.getString(nameCol)) : "";
                long size = sizeCol >= 0 && !cursor.isNull(sizeCol)
                        ? cursor.getLong(sizeCol) : 0L;
                // DATE_MODIFIED is already Unix SECONDS in MediaStore
                // (MediaColumns reference), unlike SAF's milliseconds.
                Long modified = modifiedCol >= 0 && !cursor.isNull(modifiedCol)
                        ? cursor.getLong(modifiedCol) : null;
                items.add(new MediaItem(uri, path, name, size, modified));
            }
        }
        return items;
    }

    // Typed-collection URIs on the synthetic VOLUME_EXTERNAL view.
    // getContentUri(volumeName) was added in API 29; below that the legacy
    // EXTERNAL_CONTENT_URI is the only external view. The branch must live
    // inside each helper (not at a call site passing both values): Java
    // evaluates arguments eagerly, so a call-site ternary would still invoke
    // the API-29-only method on an API 26 device and throw
    // NoSuchMethodError before any guard could select the legacy URI.

    private static Uri imagesUri() {
        return Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q
                ? MediaStore.Images.Media.getContentUri(MediaStore.VOLUME_EXTERNAL)
                : MediaStore.Images.Media.EXTERNAL_CONTENT_URI;
    }

    private static Uri videoUri() {
        return Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q
                ? MediaStore.Video.Media.getContentUri(MediaStore.VOLUME_EXTERNAL)
                : MediaStore.Video.Media.EXTERNAL_CONTENT_URI;
    }

    private static Uri audioUri() {
        return Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q
                ? MediaStore.Audio.Media.getContentUri(MediaStore.VOLUME_EXTERNAL)
                : MediaStore.Audio.Media.EXTERNAL_CONTENT_URI;
    }

    /**
     * The {@code Files} collection URI. {@code VOLUME_EXTERNAL} is the
     * synthetic all-volumes view ({@code "external"}); the same
     * {@code getContentUri(String)} entry point serves pre-29 devices under
     * that legacy volume name. Device-verify on API 26–28 (see the delivery
     * caveats): if a build resolves no Files table there, the query fails
     * into the empty-page branch rather than throwing across JNI.
     */
    private static Uri filesCollectionUri() {
        return MediaStore.Files.getContentUri(MediaStore.VOLUME_EXTERNAL);
    }

    /** One materialised media row; {@code path} and {@code modified} are
     *  nullable exactly when the provider column was. */
    private static final class MediaItem {
        final String uri;
        final String path;
        final String name;
        final long size;
        final Long modified;

        MediaItem(String uri, String path, String name, long size, Long modified) {
            this.uri = uri;
            this.path = path;
            this.name = name;
            this.size = size;
            this.modified = modified;
        }
    }

    // -----------------------------------------------------------------
    // JSON emission (same hand-rolled style as SoveraBridge.volumesJson)
    // -----------------------------------------------------------------

    private static String itemsToJson(List<MediaItem> items) {
        StringBuilder out = new StringBuilder();
        out.append('[');
        boolean first = true;
        for (MediaItem item : items) {
            if (!first) {
                out.append(',');
            }
            first = false;
            out.append('{');
            appendJsonKey(out, "uri");
            appendJsonValue(out, item.uri);
            out.append(',');
            appendJsonKey(out, "path");
            appendJsonValue(out, item.path);
            out.append(',');
            appendJsonKey(out, "name");
            appendJsonValue(out, item.name);
            out.append(',');
            appendJsonKey(out, "size");
            out.append(item.size);
            out.append(',');
            appendJsonKey(out, "modified");
            if (item.modified == null) {
                out.append("null");
            } else {
                out.append(item.modified.longValue());
            }
            out.append('}');
        }
        out.append(']');
        return out.toString();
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

    /** SAF-3 mirror: strip control and directional characters from names. */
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

    /**
     * Posts {@code task} to the host's UI thread when called off it, or runs
     * it inline on the main thread (SafBridge WS8 MEDIUM-1 pattern).
     *
     * @return {@code false} when no Activity is bound
     */
    private static boolean postToUi(Activity host, Runnable task) {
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
}
