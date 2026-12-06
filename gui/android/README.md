# sovera-gui-android (M4 skeleton)

`[lib] crate-type = ["cdylib"]`, library name `sovera_android` — it must match
`android.app.lib_name` in `android/app/src/main/AndroidManifest.xml`.

This is the **only** crate that enables Slint's
`backend-android-activity-06` feature. It is a workspace member but **not** a
default member: host-side builds exclude it because it needs the Android NDK.

## Shared UI tree

`build.rs` compiles `../app/ui/app.slint` (the same file `gui/app` compiles).
That file exports:

- `AppWindow` — the untouched M3 desktop face.
- `MobileWindow` — the ADR-0016 mobile face, selected by the `mobile`
  property, with safe-area insets, virtual-keyboard avoidance, long-press,
  horizontal swipe tabs and labelled controls.

Nothing in `gui/app/src/{lib.rs,state.rs,preview.rs,main.rs}` changes:
`create_ui()` and `apply_snapshot()` keep their desktop signatures, and this
crate adds a thin `create_mobile_ui()` / `apply_mobile_snapshot()` pair that
mirrors the same `GuiSnapshot` into `MobileWindow`.

## JNI seams (no JNI types here)

`src/seams.rs` defines safe, typed seams only. The real JNI/AccessKit and SAF
implementations belong to the bridge agent in `gui/native/src/android/` and
`android/app/src/main/java/`. `android_main` calls `inject_a11y(...)` and
`register_saf_host(...)`; they are no-ops until an implementation is installed
with `install_a11y_injector` / `install_saf_host_bridge`.

## Build (CI only, NDK r30+)

```sh
cargo ndk -t arm64-v8a -t armeabi-v7a -t x86_64 \
  -o android/app/src/main/jniLibs \
  build --release --lib -p sovera-gui-android --locked
```
