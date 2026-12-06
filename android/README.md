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
| AGP | 8.7.0 (root `build.gradle.kts`) |
| Gradle | 8.9 (wrapper properties) |
| Java | Temurin 17 (CI `actions/setup-java@v4`) |
| compileSdk / targetSdk | 35 |
| minSdk | 26 |
| NDK | `30.0.16248370` (prebuilt Skia; do not downgrade) |
| ABIs | `arm64-v8a`, `armeabi-v7a`, `x86_64` |
| lib name | `sovera_android` (matches `gui/android/Cargo.toml` and the manifest) |
| Embedded dex | `android:useEmbeddedDex="true"` + `dex.isUseLegacyPackaging = false` |
| AndroidX | `androidx.activity:activity:1.9.3`, `androidx.lifecycle:lifecycle-runtime:2.8.7` (pinned in `app/build.gradle.kts`; verified against Google Maven as stable and compileSdk 35-compatible) |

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
# Release: uses debug signing unless the env vars below are all present.
./gradlew assembleRelease
```

Outputs: `android/app/build/outputs/apk/debug/app-debug.apk` and
`android/app/build/outputs/apk/release/app-release.apk`.

The official Gradle 8.9 wrapper JAR is committed at
`gradle/wrapper/gradle-wrapper.jar` (fetched from the `gradle/gradle` v8.9.0
tag, SHA-256 `498495120a03b9a6ab5d155f5de3c8f0d986a449153702fb80fc80e134484f17`),
so `./gradlew` works standalone in CI. `gradle/actions/setup-gradle@v4` is
still used for caching only.

## Release signing (environment variables only)

No keystore or password is ever committed. Set all four:

| Variable | Meaning |
|---|---|
| `ANDROID_KEYSTORE_BASE64` | Base64 of the JKS/PKCS12 keystore (CI secret `ANDROID_KEYSTORE_BASE64`) |
| `ANDROID_KEYSTORE_FILE` | Alternative: path to an already-decoded keystore |
| `ANDROID_KEYSTORE_PASSWORD` | Store password |
| `ANDROID_KEY_ALIAS` | Key alias |
| `ANDROID_KEY_PASSWORD` | Key password |

If any is missing, `assembleRelease` silently falls back to the debug signing
config so PR builds still succeed. A local keystore should be created under
`~/.config/sovera/` (or `secrets/`) and is already gitignored at the repo root.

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
