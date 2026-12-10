# SOVERA Android shell (M4 skeleton)

Native Slint shell packaged as a **plain `android.app.NativeActivity`** APK
(ADR-0016 amendment — no custom Activity subclass). This directory contains
**only** the Gradle project, manifest, resources and build documentation. The
Rust cdylib lives in `gui/android/`; the Java bridge helpers (`A11yBridge.java`,
`SafBridge.java`) are owned by a separate agent and belong in
`app/src/main/java/com/exapps/sovera/`.

CI launches the exported component with:

```sh
adb shell am start -W -n com.exapps.sovera/android.app.NativeActivity
```

## Toolchain contract (ADR-0016)

| Item | Value |
|---|---|
| AGP | 8.13.2 (root `build.gradle.kts`) |
| Gradle | 8.13 (wrapper properties, checksum-pinned) |
| Java | Temurin 17 (CI `actions/setup-java@v4`) |
| compileSdk / targetSdk | 36 (Android 16; Google Play submission floor since 31 Aug 2026) |
| minSdk | 26 |
| NDK | `30.0.16248370` (prebuilt Skia; do not downgrade) |
| ABIs | `arm64-v8a`, `armeabi-v7a`, `x86_64` |
| lib name | `sovera_android` (matches `gui/android/Cargo.toml` and the manifest) |
| Embedded dex | `android:useEmbeddedDex="true"` + `dex.isUseLegacyPackaging = false` |
| AndroidX | `androidx.activity:activity:1.9.3`, `androidx.lifecycle:lifecycle-runtime:2.8.7` (pinned in `app/build.gradle.kts`; verified against Google Maven as stable and compileSdk 36-compatible) |
| versionCode | Derived from the workspace version (`major*100_000_000 + minor*100_000 + patch*1_000 + qualifier`, release qualifier = 999; see `app/build.gradle.kts`) — never a permanent 1. Override with `-PversionCodeOverride=<int>` if a Play counter is adopted |

**Never set `SLINT_BACKEND` for Android.** The Slint backend is selected at
compile time by the `backend-android-activity-06` feature, which only
`sovera-gui-android` enables.

## Build from the repo root

CI builds Rust first, then Gradle. Gradle never invokes Cargo.

```sh
# 1. Native libraries -> android/app/src/main/jniLibs/<abi>/
cargo ndk -t arm64-v8a -t armeabi-v7a -t x86_64 \
  -o android/app/src/main/jniLibs \
  build --release --lib -p sovera-gui-android --locked

# 2. APKs (debug works without any secrets)
cd android
./gradlew assembleDebug
# Release: FAILS CLOSED without the signing env vars below (no debug
# fallback). For an explicitly UNSIGNED local dev build only:
./gradlew assembleRelease -PsoveraAllowUnsignedRelease=true
```

Outputs (ABI splits, no universal APK): per-ABI files such as
`android/app/build/outputs/apk/debug/app-arm64-v8a-debug.apk` and
`android/app/build/outputs/apk/release/app-arm64-v8a-release.apk`
(plus `armeabi-v7a` and `x86_64` siblings).

The official Gradle wrapper JAR is committed at
`gradle/wrapper/gradle-wrapper.jar`, so `./gradlew` works standalone in
CI; the distribution is checksum-pinned in
`gradle/wrapper/gradle-wrapper.properties` (`distributionSha256Sum`,
fetched from services.gradle.org for the pinned Gradle version).
`gradle/actions/setup-gradle@v4` is still used for caching only.

## Release signing (environment variables only)

No keystore or password is ever committed. Set all four:

| Variable | Meaning |
|---|---|
| `ANDROID_KEYSTORE_BASE64` | Base64 of the JKS/PKCS12 keystore (CI secret `ANDROID_KEYSTORE_BASE64`) |
| `ANDROID_KEYSTORE_FILE` | Alternative: path to an already-decoded keystore |
| `ANDROID_KEYSTORE_PASSWORD` | Store password |
| `ANDROID_KEY_ALIAS` | Key alias |
| `ANDROID_KEY_PASSWORD` | Key password |

Release builds **fail closed**: if any signing input is missing,
`assembleRelease` refuses to produce an artefact (there is no debug-signing
fallback — a debug-signed "release" cannot be updated by a correctly signed
build). The sole exception is the explicit
`-PsoveraAllowUnsignedRelease=true` opt-in for local unsigned dev builds;
that artefact is unsigned and must never be uploaded or distributed. When
`ANDROID_KEYSTORE_BASE64` is used, the decoded keystore is written to a
private temp directory outside the workspace with owner-only permissions
and deleted when the build finishes. Debug builds (`assembleDebug`) need
no signing environment at all. A local keystore should be created under
`~/.config/sovera/` (or `secrets/`) and is already gitignored at the repo root.

Published pre-release APKs are signed from these secrets in the release
workflow and labelled `CN=SOVERA GA` there (see `docs/release-signing.md` and
`SECURITY.md`); a debug-fallback artefact must never be described as signed.

## JNI hand-off points

`gui/android/src/lib.rs` contains two typed, safe reserve points:

- `// M4-JNI: AccessKit root view hook` — `inject_a11y(A11yHostView, A11yIntentSink)`.
  The Java `A11yBridge` obtains the root `View`; the real injector is installed
  with `install_a11y_injector` from `gui/native/src/android/a11y.rs`.
- `// M4-JNI: SAF host bridge` — `register_saf_host(SafResultSink)`.
  `SafBridge.java` delivers `content://` URI strings; the real bridge is
  installed with `install_saf_host_bridge`.

All callbacks are marshalled with `slint::invoke_from_event_loop`; no state is
touched on a JNI listener thread.
