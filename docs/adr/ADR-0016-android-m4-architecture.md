# ADR-0016: Android M4 architecture — Slint native, AccessKit bridge, SAF and release preparation

Status: Accepted (implemented; CI run 48198273585 green) | Date: 2026-12-05 | Extends ADR-0009, ADR-0010, ADR-0013, ADR-0014, ADR-0015 | Purpose: unblock four parallel M4 implementation agents

## Context

M0–M3 are complete and CI is green on 12 jobs. The desktop shell is Slint 1.19 with a headless `GuiApp` state machine, a value-free `GuiSnapshot`, `apply_snapshot`, `create_ui`, authored a11y labels in `gui/app/ui/app.slint`, and theme globals. `gui/native` holds desktop `rfd`/`global-hotkey` bridges under `#![forbid(unsafe_code)]`; `platform()` already knows `"android"` but selects the no-op fallback. `sovera-a11y` is a pure placeholder (`A11yNode`, `A11yTree`, `tree_for_entries`), `sovera-vfs` has an async `VfsBackend` trait but `VfsPath` only accepts `sovera://local`, `Session` hardcodes `LocalBackend`, and there is no Gradle/JNI/Android code, no release workflow, and `dist-workspace.toml` is intent-only.

Owner constraints: Slint native (no webview); store-free distribution; iOS nightly-only and non-gating; all compilation/verification in GitHub Actions; public alpha **prepared only, never published**; Android keystore generated locally and gitignored with CI secrets documented; TalkBack physical-device sign-off is a manual handoff (CI asserts only the a11y tree); budgets P-G2 (<600 ms cold TTI on M1) and P-M3 (<300 MB PSS); a11y patch cost must fit a 16 ms frame.

Research basis: Slint Android needs `slint = { version = "1.19", features = ["backend-android-activity-06"] }`, `[lib] crate-type = ["cdylib"]`, `#[unsafe(no_mangle)] fn android_main(app: slint::android::AndroidApp)` calling `slint::android::init(app)`, NativeActivity plus `android.app.lib_name`, `cargo ndk -t arm64-v8a -t armeabi-v7a -t x86_64 -o jniLibs build --release --lib`, AGP 8.7, compileSdk 35, minSdk 26, NDK r30+ for prebuilt Skia, and `build.rs` using `slint_build::compile` ([Slint Android guide](https://docs.slint.dev/latest/docs/slint/guide/platforms/mobile/android/), [Slint cargo features](https://docs.rs/slint/1.19.1/slint/docs/cargo_features/index.html)). `accesskit_android` 0.9.1 `InjectingAdapter::new(env, host, activation_handler, action_handler)` requires a `JNIEnv` and the root `View` on the UI thread; publish with `update_if_active(|| TreeUpdate)` then `events.raise(env, host)` on that thread; live regions use `AccessibilityNodeInfo.setLiveRegion`; never inject where a delegate already exists ([InjectingAdapter docs](https://docs.rs/accesskit_android/0.9.1/accesskit_android/struct.InjectingAdapter.html)). Version pin: 0.9.1 replaces the originally evaluated 0.7.3 because crates.io metadata ([0.7.3 dependencies](https://crates.io/api/v1/crates/accesskit_android/0.7.3/dependencies), [0.9.1 dependencies](https://crates.io/api/v1/crates/accesskit_android/0.9.1/dependencies)) shows 0.7.3 requires `accesskit ^0.24.0` while 0.9.1 requires `accesskit ^0.25.2` (with `accesskit_consumer 0.39.2`, `jni 0.21.1` and `embedded-dex` still present); SOVERA pins `accesskit = "=0.25.2"` in `sovera-a11y` to match Slint 1.19.1, a tree 0.7.3 cannot accept. The `InjectingAdapter`/`embedded-dex`/live-region design is unchanged, and the 0.25 macOS list-item label fix (upstream accesskit#756) remains applicable, still verified via `sovera doctor a11y`. SAF has no mature Rust crate: use a thin Java/Kotlin Activity Result API bridge (`ACTION_OPEN_DOCUMENT[_TREE]`, `ACTION_CREATE_DOCUMENT`), pass `content://` URI strings to Rust, open via `ContentResolver.openFileDescriptor` → `detachFd` → owned `File`, persist grants with `takePersistableUriPermission`, list/delete via `DocumentsContract`; `JNIEnv` is valid only on its caller thread, native threads attach through `JavaVM`. Slint mobile supplies `Window.safe-area-insets`, `virtual-keyboard-size/position`, `Flickable`/`ScrollView` auto-scroll and `TouchArea`/`SwipeGestureHandler` with 1.19 inertial scrolling.

## Decision

### D1 — Module boundaries and exact paths

**New paths**

| Path | Crate / role | Boundary |
|---|---|---|
| `gui/android/` | `sovera-gui-android`, `[lib] crate-type = ["cdylib"]` | Owns `android_main`, `slint::android::init`, `inject_a11y`, `A11yIntent → GuiAction` mapping, UI-thread marshalling. Depends on `sovera-gui`, `sovera-a11y`, `sovera-gui-native`. Only place enabling `slint/backend-android-activity-06`. |
| `gui/native/src/android/mod.rs`, `contract.rs`, `jni.rs`, `a11y.rs` | Android bridge inside `sovera-gui-native` | `contract.rs` is pure and host-testable (`JniFacade`, `A11yHost` traits, fake impls); `jni.rs`/`a11y.rs` are `#[cfg(target_os = "android")]` and hold all real JNI/AccessKit calls. |
| `crates/sovera-vfs/src/saf.rs` | `SafBackend`, `SafJni` trait, `SafMode`, `SafCaps` | Implements all eight `VfsBackend` methods over URI strings; zero JNI types in this crate. |
| `android/app/src/main/AndroidManifest.xml`, `java/com/exapps/sovera/SoveraBridge.java`, `A11yBridge.java`, `SafBridge.java` | JNI helper classes, NOT an Activity subclass; NativeActivity remains the entry. SAF Activity Result bridge and root-`View`/live-region helper. | Java owns all Android framework objects and callbacks; Rust owns state. `A11yBridge.attach(Activity)` resolves `findViewById(android.R.id.content)`, posts `nativeInjectA11y(View)` via `runOnUiThread`, and skips injection when a delegate exists. |
| `android/{settings.gradle.kts,build.gradle.kts,gradle.properties}`, `android/app/build.gradle.kts`, `gradlew` | AGP 8.7, compileSdk 35, minSdk 26, `useLegacyPackaging = false`, `jniLibs` from cargo-ndk | Gradle never invokes Cargo in CI; Rust artefacts are uploaded first. |
| `.github/workflows/release.yml` | Prepare-only alpha pipeline | Dispatch-only; no tag, no publish. |

**Existing files that change:** root `Cargo.toml` (workspace member `gui/android`, workspace deps `accesskit`, `accesskit_android`, `jni`, version `0.1.0-alpha.1`) and `Cargo.lock`; `gui/app/Cargo.toml` (add `sovera-a11y`), `gui/app/src/lib.rs` (`impl From<&GuiSnapshot> for A11ySnapshot`), `gui/app/ui/app.slint` (mobile variant with insets; existing a11y labels unchanged); `gui/native/{Cargo.toml,src/lib.rs}`; `crates/sovera-a11y/{Cargo.toml,src/lib.rs}`; `crates/sovera-vfs/{Cargo.toml,src/lib.rs,src/path.rs,src/local.rs}`; `crates/sovera-core/src/lib.rs`; `crates/sovera-testkit/src/{conformance.rs,write_conformance.rs}`; `.gitignore` (keystore, `jniLibs/`, `.gradle/`); `.github/workflows/ci.yml`; `docs/adr/README.md` (index row).

**Stay untouched:** `dist-workspace.toml` (still intent-only at M4), `gui/app/src/{main.rs,state.rs,preview.rs}`, `gui/native/src/{desktop.rs,fallback.rs}`, all of `sovera-preview`, `sovera-theme`, `sovera-tui`, `sovera-term`, `sovera-ext*`, `sovera-hash`, `sovera-search` logic, and ADRs 0001–0015.

### D2 — Android entry point

`android_main` creates the Slint UI with `create_ui()`, constructs `GuiApp`, applies `GuiSnapshot` via `apply_snapshot`, reaches the JavaVM/Activity via `AndroidApp::vm_as_ptr()`/`activity_as_ptr()` (a global ref, do not wrap), calls `A11yBridge.attach`, and the UI-thread JNI callback `nativeInjectA11y(View)` constructs `InjectingAdapter`; no GameActivity, no winit handler, no low-level Adapter; then runs the Slint event loop. All callbacks (SAF results, AccessKit actions) marshal with `slint::invoke_from_event_loop`; no state is touched on a JNI listener thread. `gui/app/build.rs` keeps `slint_build::compile("ui/app.slint")`; one shared `.slint` tree with a mobile variant guarded by a `mobile` property, never a second UI. Insets are fed from the Activity reached via `activity_as_ptr()` into Slint properties; `Flickable` rows keep the 16 ms frame budget.

### D3 — Accessibility data flow

```text
GuiApp::handle_action → GuiApp::snapshot_state() → GuiSnapshot
  → sovera-a11y: A11ySnapshot (From<&GuiSnapshot>) + entries
  → tree_for_snapshot(...) -> A11yTree { id: u64, role, label, selected }
  → A11yTree::to_tree_update() -> accesskit::TreeUpdate (stable NodeId = id)
  → InjectingAdapter::update_if_active(|| update) → events.raise(env, host)  [UI thread]
  → TalkBack
TalkBack action → AccessKit Action/NodeId
  → ActionHandler → A11yIntent::{Activate,Focus,Select,Dismiss}(NodeId)   [sovera-a11y, JNI-free]
  → gui/android maps to GuiAction::Open/Select/CloseTab/Help → GuiApp::handle_action
```

New API in `sovera-a11y`: `A11ySnapshot`, `A11yIntent`, `tree_for_snapshot(&A11ySnapshot, &[Entry]) -> A11yTree`, `A11yTree::to_tree_update()`, `A11yTree::diff_since(&A11yTree) -> A11yTree`, `intent_from_action(accesskit::Action, accesskit::NodeId) -> Option<A11yIntent>`. Map `A11yRole` to `accesskit::Role` explicitly; code/Markdown preview stays a labelled plain-text node with a "code preview" role (ADR-0013 limitation). Push a patch only when `GuiSnapshot` differs (`PartialEq`) or focus moves; build the `TreeUpdate` lazily inside `update_if_active`; assert patch construction <16 ms for 1000 rows. `A11yBridge` skips injection when `View.getAccessibilityDelegate() != null` and sets `setLiveRegion` on the status node.

### D4 — SAF data flow

```text
SafBridge (Activity Result API) --content:// URI strings--> JniFacade.on_saf_result
  → SafPath::from_uri(&str) → VfsPath ("sovera://saf/<uri>")
  → SafBackend (VfsBackend) → open_read/open_write/read_dir/metadata/...
  → Session::with_backend(root, Arc<dyn VfsBackend>) → core list/ops
Rust request → SafJni::{open,list,persist,delete,create,rename,copy} → SafBridge
  → ContentResolver.openFileDescriptor → detachFd → JNI int fd → OwnedFd → File
  → set_nonblocking(true) → tokio::fs::File::from_std → boxed AsyncRead/AsyncWrite
```

`VfsPath` gains `pub fn saf(uri: &str) -> Self`, `pub fn scheme(&self) -> &str` and `pub fn saf_uri(&self) -> Option<&str>`; `parse` accepts `sovera://saf/…` and still rejects unknown schemes. `Session.backend` becomes `Arc<dyn VfsBackend>` with `Session::open` unchanged and a new `Session::with_backend`. Grants are capped: `SafCaps` reports whether write/persist/list-tree are available and the UI degrades to "copy into app storage" when absent. `ops.rs`/`transfer.rs` stay `LocalBackend`-only in M4; a SAF root passed to them returns a documented unsupported error.

### D5 — Unsafe policy

`sovera-a11y` keeps `#![forbid(unsafe_code)]`. `sovera-vfs` and `sovera-gui-native` change crate roots from `forbid` to `#![deny(unsafe_code)]`. Exactly three unsafe sites are allowed, each with a `// SAFETY:` comment stating the ownership/thread invariant and a host test covering the safe wrapper: (1) `saf.rs` `unsafe fn owned_fd_from_jint(i32) -> OwnedFd` — sole owner of a `detachFd` result; (2) `gui/native/src/android/jni.rs` local `JNIEnv` borrows on the calling thread only, never cached; (3) `gui/native/src/android/a11y.rs` the `InjectingAdapter` construction on the UI thread. Both android modules carry `#![allow(unsafe_code)]`. Everything else keeps deny-by-default; `gui/android` uses `#![deny(unsafe_code)]` except the `#[unsafe(no_mangle)]` entry symbol. Separately from the three logic sites, the six `#[unsafe(no_mangle)]` JNI exports (`Java_com_exapps_sovera_*`) and the `gui/android` `android_main` symbol are sanctioned as ABI entry points rather than unsafe logic; each carries a brief adjacent comment that it must not be called from Rust and that `JNIEnv` is valid only on the calling thread.

### D6 — Testability and CI

Java-free seams: `JniFacade` (in `gui/native/src/android/contract.rs`) and `SafJni` (in `saf.rs`) have `FakeJni`/`MemoryJni` implementations, so tree building, URI validation, fd-lifetime wrappers and all eight backend methods are host-tested. `crates/sovera-testkit` runs `assert_read_dir_contract` and `assert_write_contract` against `SafBackend` via `SafFixtureWriter`; a11y tests assert stable `NodeId`s, role mapping, focus/diff behaviour and the <16 ms patch budget.

| CI job | Runs | Exact commands / steps |
|---|---|---|
| `android-contract` (ubuntu-latest) | a11y, SAF, JNI-facade, conformance | `cargo test -p sovera-a11y -p sovera-vfs -p sovera-gui-native -p sovera-testkit --locked`; `cargo clippy -p sovera-a11y -p sovera-vfs -p sovera-gui-native --all-targets --locked -- -D warnings` |
| `android-build` (ubuntu-latest) | APKs | `actions/setup-java@v4` (temurin 17), `android-actions/setup-android@v3` (API 35, NDK r30), `gradle/actions/setup-gradle@v4`, `dtolnay/rust-toolchain@master` (1.100.0), `cargo install cargo-ndk --locked`, then `cargo ndk -t arm64-v8a -t armeabi-v7a -t x86_64 -o android/app/src/main/jniLibs build --release --lib -p sovera-gui-android --locked`, then `cd android && ./gradlew assembleRelease`; upload APKs. Sign with secrets `ANDROID_KEYSTORE_BASE64`, `ANDROID_KEYSTORE_PASSWORD`, `ANDROID_KEY_ALIAS`, `ANDROID_KEY_PASSWORD`; PRs use unsigned debug APKs. |
| `android-ui` (KVM emulator, API 35 x86_64) | tree/UIAutomator, P-G2, P-M3 | `reactivecircus/android-emulator-runner@v2`; install APK; `uiautomator dump` assertions on labels/roles; TTI sampled from first-frame timestamp (<600 ms); `adb shell dumpsys meminfo` PSS (<300 MB). |
| `ios-nightly` (cron) | non-gating smoke | `cargo check --target aarch64-apple-ios --locked`; never blocks merge or release. |

**Manual only:** spoken TalkBack output, focus-trap feel, two physical-device acceptance journeys (ADR-0013 §4) and the final alpha sign-off. CI asserts the tree, not speech.

### D7 — Release preparation (no publication)

`release.yml` is `workflow_dispatch`-only with a `version` input default `0.1.0-alpha.1`. It reuses `android-build`, builds desktop archives (`tar.gz`/`zip` for the three host targets), writes `SHA256SUMS`, `RELEASE_NOTES.md` and `MANIFEST.json`, and uploads one artefact `sovera-0.1.0-alpha.1-prepared`. It deliberately does **not** call `gh release create`, create a tag, or publish. `dist-workspace.toml` stays intent-only; at M7 `cargo dist init` generates the real workflow and replaces/absorbs `release.yml`. Version is set once in `[workspace.package]` and read by `build.gradle.kts` (`versionName`/`versionCode`).

## Risks and reversal triggers

- Slint's Android backend feature or Skia/NDK mismatch: pin Slint 1.19.1 + NDK r30 and fail fast in `android-build`; do not silently downgrade.
- `InjectingAdapter` cannot find the root `View` at attach time: defer activation until the view is attached; if a delegate exists, skip injection (never double-inject). If injection still exceeds the 16 ms budget, ship a static tree with fewer nodes and record the limitation.
- SAF grant caps or fd ownership prove unreliable: fall back to Java-side byte streaming (slower) and delete the `OwnedFd` unsafe site; surface degraded capabilities via `SafCaps`.
- `armeabi-v7a` lacks a prebuilt Skia: drop to `arm64-v8a`/`x86_64` by a recorded decision, not a silent omission.
- P-M3 risk from Skia + embedded dex: measure in `android-ui` on every PR; disable unused Slint features before trimming UI.
- JNI thread affinity: no cached `JNIEnv`; native threads attach via `JavaVM`; violations are treated as bugs, not tolerated.

## Implementation order (four agents)

```text
Agent A (a11y)  ──┐
                  ├──> Agent C (Android UI/entry) ──> Agent D (CI/release)
Agent B (SAF)   ──┘            ^                          ^
                               └── contract seams ────────┘
```

A and B start in parallel and publish their trait/type contracts first; C scaffolds against those contracts immediately and wires the cdylib, manifest and Gradle; D scaffolds CI and release with the documented commands and finalises once C lands. No agent edits another's paths.

## Consequences

Aligns with ADR-0013 (Android `embedded-dex` bridge is the 1.0 GA commitment, with `android:useEmbeddedDex="true"` and `useLegacyPackaging = false` retained as mandated even though not proven AccessKit prerequisites), ADR-0014 (iOS is nightly-only and gating-free), ADR-0010 (store-free APK distribution; IzzyOnDroid is M7), ADR-0015 (one `.slint` tree, mobile variant) and ADR-0009 (Slint native, no webview). One small APK size increase from the `.dex`; P-G2/P-M3 become measurable CI gates.

**Verified amendment (D1/D2):** the JNI-helper/root-`View` wiring above replaces the earlier `SoveraActivity` sketch after research and architect review: AOSP `NativeActivity` creates its own `NativeContentView`, so `A11yBridge.attach(Activity)` uses `findViewById(android.R.id.content)` rather than a custom Activity subclass, and `runOnUiThread` supplies the UI-thread `JNIEnv` required by `InjectingAdapter`. This ADR remains **Proposed** until the implementation is verified.

Explicitly out of scope: publishing any release or creating tags; spoken-output verification; iOS beyond nightly smoke; store channels; cloud/archive VFS backends; making `ops.rs`/`transfer.rs` backend-generic; WASM extension hosting on Android; changing desktop UI semantics. Re-promoting iOS or enabling SAF transfer jobs requires a new ADR.

## Alternatives considered

- **WebView/Capacitor wrapper**: rejected — ADR-0009/0015 require one native Slint tree and no webview.
- **Rust-only SAF via `jni` crate with no Java bridge**: rejected — Activity Result contracts and persistable grants are framework-side; a thin Java bridge is smaller and testable behind `SafJni`.
- **Wait for Slint to wire mobile a11y**: rejected — ADR-0013 assigns ownership to SOVERA; waiting leaves the M4 gate unresolved.
- **`forbid(unsafe_code)` everywhere**: rejected — fd ownership and JNI/`InjectingAdapter` calls need three localised, commented sites; deny-by-default keeps the blast radius small.
- **Publishing an alpha at M4**: rejected by owner — prepare artefacts only.
