// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

//! Android-only wiring of the canonical JNI bridge (ADR-0016 D1/D2/D3/D4/D5).
//!
//! Registration order matters: the Java→Rust facade must exist before any
//! native callback can fire, the a11y tree/intent seams must exist before the
//! Java helper injects, and `SoveraBridge.init(Activity)` (typed seam
//! [`seams::attach_java_bridge`]) runs only after all three are installed.
//! Every callback is marshalled with `slint::invoke_from_event_loop`.

use std::collections::BTreeSet;
use std::path::Path;
use std::sync::{Arc, Mutex, RwLock, Weak};

use slint::ComponentHandle as _;
use sovera_a11y::{A11yIntent, A11yTree, tree_for_snapshot};
use sovera_gui::{GuiAction, GuiApp};
use sovera_gui_native::android::{
    A11yAction, JniBridgeAttacher, JniFacade, SafRequestKind, SafRoot, configure_a11y,
    register_android_saf, set_facade,
};
use sovera_vfs::{BackendRegistry, SafBackend, SafCaps, SafJni, VfsPath};

use crate::{MobileWindow, mobile, seams};

/// State shared by the installed JNI facade and the Slint UI thread.
pub struct BridgeState {
    pub(crate) controller: Arc<Mutex<GuiApp>>,
    ui: Mutex<Weak<MobileWindow>>,
    tree: Mutex<A11yTree>,
    rows: Mutex<usize>,
    /// The JNI facade is reused across backend rebuilds; never cached per root.
    saf_jni: Arc<dyn SafJni>,
    /// Concrete backend: `register_root`/`persist_grant` are inherent methods,
    /// not part of `VfsBackend`. Clones share its root allow-list.
    saf: RwLock<Option<SafBackend>>,
    /// Mirror of the delivered roots, used to rebuild after a grant is revoked.
    saf_roots: Mutex<BTreeSet<String>>,
    saf_caps: Mutex<SafCaps>,
}

impl BridgeState {
    fn new(controller: Arc<Mutex<GuiApp>>, saf_jni: Arc<dyn SafJni>) -> Self {
        Self {
            controller,
            ui: Mutex::new(Weak::new()),
            tree: Mutex::new(A11yTree::default()),
            rows: Mutex::new(0),
            saf_jni,
            saf: RwLock::new(None),
            saf_roots: Mutex::new(BTreeSet::new()),
            saf_caps: Mutex::new(SafCaps::none()),
        }
    }

    /// Called once the mobile window exists, so callbacks can refresh it.
    pub(crate) fn attach_ui(&self, ui: &MobileWindow) {
        *self.ui.lock().unwrap_or_else(|error| error.into_inner()) = ui.as_weak();
    }

    fn refresh_ui(&self, app: &GuiApp) {
        if let Some(ui) = self.ui.lock().ok().and_then(|weak| weak.upgrade()) {
            let _ = mobile::refresh(&ui, app);
        }
    }

    fn caps(&self) -> SafCaps {
        *self
            .saf_caps
            .lock()
            .unwrap_or_else(|error| error.into_inner())
    }

    fn backend(&self) -> Option<SafBackend> {
        self.saf
            .read()
            .ok()
            .and_then(|guard| guard.as_ref().cloned())
    }

    fn roots(&self) -> BTreeSet<String> {
        self.saf_roots
            .lock()
            .ok()
            .map(|guard| guard.clone())
            .unwrap_or_default()
    }

    /// Rebuilds the backend with exactly `roots` and publishes it for previews.
    ///
    /// `SafBackend` has no unregister operation: a revoked grant must be
    /// dropped by replacing the backend (and the allow-list shared with its
    /// clones) rather than by forgetting a flag.
    fn rebuild_saf_backend(&self, caps: SafCaps, roots: &BTreeSet<String>) {
        let backend = SafBackend::new(Arc::clone(&self.saf_jni), caps);
        for uri in roots {
            let _ = backend.register_root(uri);
        }
        if let Ok(mut slot) = self.saf.write() {
            *slot = Some(backend.clone());
        }
        *self
            .saf_roots
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = roots.clone();
        *self
            .saf_caps
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = caps;
        mobile::install_saf_backend(Arc::new(backend));
    }
}

/// Adapts the JNI agent's foreign trait to this crate's local seam.
///
/// `sovera-gui-native` cannot depend on `sovera-gui-android` (dependency
/// cycle), so this one-line adapter is the only legal implementation site.
#[derive(Debug, Default, Clone)]
struct Attacher(Arc<JniBridgeAttacher>);

impl seams::JavaBridgeAttacher for Attacher {
    fn attach(&self) {
        // The foreign trait's implementation logs its own JNI errors.
        sovera_gui_native::android::JavaBridgeAttacher::attach(&*self.0);
    }
}

/// Adapts the JNI agent's safe raw-pointer hand-off to this crate's local seam.
#[derive(Debug, Default, Clone, Copy)]
struct Supplier;

impl seams::JavaActivitySupplier for Supplier {
    fn set_activity(&self, handle: seams::JavaActivityHandle) {
        let _ = sovera_gui_native::android::set_java_activity_from_ptr(handle.raw());
    }
}

/// Installed before `seams::set_java_activity` in `android_main`, so the
/// unowned Activity pointer is promoted to an owned GlobalRef on first launch.
pub(crate) fn install_activity_supplier() {
    let _ = seams::install_java_activity_supplier(std::sync::Arc::new(Supplier));
}

/// Installs all three bridges in the mandated order and attaches Java last.
pub(crate) fn install(controller: Arc<Mutex<GuiApp>>) -> Result<Arc<BridgeState>, String> {
    let mut registry = BackendRegistry::new();
    // The JNI agent's mount registers the `saf` scheme and hands us the same
    // AndroidSafBridge facade used by all its other entry points.
    let mount = register_android_saf(&mut registry, SafCaps::none())
        .map_err(|error| format!("register_android_saf: {error}"))?;
    let state = Arc::new(BridgeState::new(controller, mount.jni()));

    // 1. Java -> Rust facade first, before any native callback can fire.
    set_facade(Arc::new(SoveraJniFacade(Arc::clone(&state))))
        .map_err(|error| format!("set_facade: {error}"))?;

    // 2. A11y tree/intent seams, before the Java helper injects.
    let tree_state = Arc::clone(&state);
    let intent_state = Arc::clone(&state);
    configure_a11y(
        Arc::new(move || build_tree(&tree_state).map(|tree| tree.to_tree_update())),
        Arc::new(move |intent| enqueue_intent(&intent_state, intent)),
    )
    .map_err(|error| format!("configure_a11y: {error}"))?;

    // 3. The live backend is bridge-owned: `register_root`/`persist_grant` are
    // inherent methods on SafBackend and its clones share the root allow-list.
    // Capabilities start empty and are built from the first delivered SafRoot.
    let placeholder = SafBackend::new(Arc::clone(&state.saf_jni), SafCaps::none());
    if let Ok(mut slot) = state.saf.write() {
        *slot = Some(placeholder.clone());
    }
    mobile::install_saf_backend(Arc::new(placeholder));

    // M4-JNI: SoveraBridge.init(Activity) — typed seam for the JNI agent.
    // Must run only after set_facade/configure_a11y/register_android_saf.
    let _installed =
        seams::install_java_bridge_attacher(Arc::new(Attacher(Arc::new(JniBridgeAttacher))));
    let _attached = seams::attach_java_bridge();
    Ok(state)
}

/// Lazily builds a canonical tree. Called by AccessKit on the UI thread only.
fn build_tree(state: &BridgeState) -> Option<A11yTree> {
    let app = state.controller.lock().ok()?;
    let snapshot = app.a11y_snapshot();
    let entries = mobile::entries_for(&snapshot.root);
    let tree = tree_for_snapshot(&snapshot, &entries);
    // Same lock order as `enqueue_intent` (tree then rows); guards are dropped
    // at the end of each statement, so no nested locks are held.
    *state.tree.lock().ok()? = tree.clone();
    *state.rows.lock().ok()? = entries.len();
    Some(tree)
}

/// Marshals a TalkBack intent to the UI thread and validates its node id.
fn enqueue_intent(state: &Arc<BridgeState>, intent: A11yIntent) {
    let node_id = seams::intent_node_id(intent);
    let (label, row_count) = {
        let Ok(tree) = state.tree.lock() else {
            return;
        };
        let label = tree
            .nodes
            .iter()
            .find(|node| node.id == node_id)
            .map(|node| node.label.clone())
            .unwrap_or_default();
        (label, *state.rows.lock().unwrap_or_else(|e| e.into_inner()))
    };

    // Activate must open a resolvable path, not just the spoken row label.
    let label = if matches!(intent, A11yIntent::Activate(_)) {
        let root = state
            .controller
            .lock()
            .map(|app| app.snapshot_state().root)
            .unwrap_or_default();
        Path::new(&root).join(label).to_string_lossy().into_owned()
    } else {
        label
    };

    let Some(action) = seams::validated_a11y_action(intent, row_count, &label) else {
        return;
    };
    let state = Arc::clone(state);
    let _ = slint::invoke_from_event_loop(move || {
        let Ok(mut app) = state.controller.lock() else {
            return;
        };
        app.handle_action(action);
        state.refresh_ui(&app);
    });
}

/// Java→Rust facade. Every method runs on a JNI thread and only enqueues work.
struct SoveraJniFacade(Arc<BridgeState>);

impl JniFacade for SoveraJniFacade {
    fn on_saf_result(&self, _request: SafRequestKind, uris: &[String]) {
        let Some(uri) = uris.first() else {
            return;
        };
        // `try_saf` quarantines malformed URIs; `VfsPath::saf` would not.
        let Ok(root) = VfsPath::try_saf(uri) else {
            eprintln!("sovera-gui-android: rejecting invalid SAF root '{uri}'");
            return;
        };
        let target = root.to_string();
        let state = Arc::clone(&self.0);
        let _ = slint::invoke_from_event_loop(move || {
            let Ok(mut app) = state.controller.lock() else {
                return;
            };
            app.handle_action(GuiAction::Open(target));
            state.refresh_ui(&app);
        });
    }

    fn on_saf_root(&self, root: SafRoot) {
        let Ok(path) = VfsPath::try_saf(&root.uri) else {
            eprintln!(
                "sovera-gui-android: rejecting invalid SAF root '{}'",
                root.uri
            );
            return;
        };
        let target = path.to_string();
        let uri = root.uri.trim_end_matches('/').to_owned();
        let (write, persist, list_tree) = root.capabilities();
        let persistable = root.persistable;
        let state = Arc::clone(&self.0);

        let _ = slint::invoke_from_event_loop(move || {
            let added = seams::saf_caps_from_flags(write, persist, list_tree);
            let merged = seams::merge_saf_caps(state.caps(), added);
            let mut roots = state.roots();
            roots.insert(uri.clone());

            if merged != state.caps() || state.backend().is_none() {
                state.rebuild_saf_backend(merged, &roots);
            } else if let Some(backend) = state.backend() {
                // Idempotent; the allow-list is shared with the preview backend.
                if let Err(error) = backend.register_root(&uri) {
                    eprintln!("sovera-gui-android: register_root failed: {error}");
                }
            }
            // Keep the mirror in sync in both branches (rebuild also writes it).
            *state
                .saf_roots
                .lock()
                .unwrap_or_else(|error| error.into_inner()) = roots;

            if persistable {
                if let Some(backend) = state.backend() {
                    if let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build()
                    {
                        if let Err(error) = runtime.block_on(backend.persist_grant(&uri)) {
                            eprintln!("sovera-gui-android: persist_grant failed: {error}");
                        }
                    }
                }
            }

            let Ok(mut app) = state.controller.lock() else {
                return;
            };
            app.handle_action(GuiAction::Open(target));
            state.refresh_ui(&app);
        });
    }

    fn on_saf_permissions_changed(&self, uris: &[String]) {
        let retained: BTreeSet<String> = uris
            .iter()
            .map(|uri| uri.trim_end_matches('/').to_owned())
            .collect();
        let state = Arc::clone(&self.0);
        let _ = slint::invoke_from_event_loop(move || {
            let current = state.roots();
            if current == retained {
                return;
            }
            // Drop revoked roots by rebuilding: the backend has no unregister,
            // and its clone shared with previews would otherwise keep the grant.
            let caps = state.caps();
            state.rebuild_saf_backend(caps, &retained);

            let Ok(mut app) = state.controller.lock() else {
                return;
            };
            let root = app.snapshot_state().root;
            if root.starts_with(&VfsPath::saf("").to_string())
                && !retained.iter().any(|uri| root.ends_with(uri))
            {
                app.handle_action(GuiAction::Open(String::from("/")));
            }
            state.refresh_ui(&app);
        });
    }

    fn on_saf_failure(&self, request: SafRequestKind, message: &str) {
        // GuiSnapshot has no status setter; never mutate state off the UI thread.
        eprintln!("sovera-gui-android: SAF {request:?} failed: {message}");
    }

    fn on_a11y_action(&self, action: A11yAction) {
        let wire = match action {
            A11yAction::Activate(id) => seams::A11yActionWire::Activate(id),
            A11yAction::Focus(id) => seams::A11yActionWire::Focus(id),
            A11yAction::Select(id) => seams::A11yActionWire::Select(id),
            A11yAction::Dismiss(id) => seams::A11yActionWire::Dismiss(id),
        };
        let state = Arc::clone(&self.0);
        let _ = slint::invoke_from_event_loop(move || {
            let row_count = *state.rows.lock().unwrap_or_else(|e| e.into_inner());
            let label = state
                .tree
                .lock()
                .ok()
                .and_then(|tree| {
                    tree.nodes
                        .iter()
                        .find(|node| node.id == wire.node_id())
                        .map(|node| node.label.clone())
                })
                .unwrap_or_default();
            let Some(action) = seams::map_a11y_intent(wire, row_count, &label) else {
                return;
            };
            let Ok(mut app) = state.controller.lock() else {
                return;
            };
            app.handle_action(action);
            state.refresh_ui(&app);
        });
    }

    fn on_a11y_injected(&self, injected: bool) {
        // Focus gating is a future concern; the value is deliberately not used
        // to mutate state on the JNI thread.
        let _ = injected;
    }

    fn on_bridge_attached(&self) {}
}
