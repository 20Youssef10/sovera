// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

//! Android-only wiring of the canonical JNI bridge (ADR-0016 D1/D2/D3/D4/D5).
//!
//! Registration order matters: the Java→Rust facade must exist before any
//! native callback can fire, the a11y tree/intent seams must exist before the
//! Java helper injects, and `SoveraBridge.init(Activity)` (typed seam
//! [`seams::attach_java_bridge`]) runs only after all three are installed.
//!
//! `JniFacade: Send + Sync`, while Slint's generated window handle is not.
//! Therefore the facade holds **only** plain, lock-protected data and an mpsc
//! sender. The receiver lives on the UI thread in a Slint `Timer`, which drains
//! [`UiCommand`] values and touches the window there. No JNI callback ever
//! captures a Slint handle, and no `unsafe` is needed in this crate.

use std::collections::BTreeSet;
use std::path::Path;
use std::sync::{Arc, Mutex, RwLock, mpsc};

use sovera_a11y::{A11yIntent, A11yTree, tree_for_snapshot};
use sovera_gui::{GuiAction, GuiApp};
use sovera_gui_native::android::{
    A11yAction, JniBridgeAttacher, JniFacade, SafRequestKind, SafRoot, configure_a11y,
    default_root_path, jni_entry_points, register_android_saf, set_facade,
};
use sovera_vfs::{BackendRegistry, SafBackend, SafCaps, SafJni, VfsPath};

use crate::{mobile, seams};

/// Pure-data work item sent from a JNI thread to the Slint UI thread.
#[derive(Debug)]
pub(crate) enum UiCommand {
    /// Canonical AccessKit intent from the UI-thread tree source.
    Intent(A11yIntent),
    /// Wire-form action delivered by the JNI agent.
    A11yAction(seams::A11yActionWire),
    /// A SAF root delivered by the Activity Result callback.
    SafRoot {
        uri: String,
        caps: SafCaps,
        persistable: bool,
    },
    /// Currently held SAF URIs after a permissions reconciliation.
    SafPermissions(BTreeSet<String>),
    /// Navigate to an already-validated path.
    Open(String),
}

/// Send + Sync state behind [`SoveraJniFacade`]. No Slint types live here.
pub(crate) struct FacadeState {
    pub(crate) controller: Arc<Mutex<GuiApp>>,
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
    /// Bounded: a JNI burst must never grow the queue without limit.
    tx: mpsc::SyncSender<UiCommand>,
}

impl FacadeState {
    fn new(
        controller: Arc<Mutex<GuiApp>>,
        saf_jni: Arc<dyn SafJni>,
        tx: mpsc::SyncSender<UiCommand>,
    ) -> Self {
        Self {
            controller,
            tree: Mutex::new(A11yTree::default()),
            rows: Mutex::new(0),
            saf_jni,
            saf: RwLock::new(None),
            saf_roots: Mutex::new(BTreeSet::new()),
            saf_caps: Mutex::new(SafCaps::none()),
            tx,
        }
    }

    fn enqueue(&self, command: UiCommand) {
        match self.tx.try_send(command) {
            Ok(()) => {}
            Err(mpsc::TrySendError::Full(_)) => {
                eprintln!("sovera-gui-android: UI command queue full; dropping command");
            }
            Err(mpsc::TrySendError::Disconnected(_)) => {
                eprintln!("sovera-gui-android: UI command queue closed");
            }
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

/// Resolves the app-owned default root through `SoveraBridge.defaultRootPath()`.
///
/// Returns `"/"` only as a last resort (no Activity attached, or both
/// app-owned dirs unavailable); that case is logged to stderr and never
/// panics. Callers then rely on listing-error surfacing in `mobile` rather
/// than showing a silently empty folder.
fn resolve_default_root() -> String {
    match default_root_path() {
        Ok(path) if path != "/" => path,
        Ok(_) => {
            eprintln!(
                "sovera-gui-android: no app-owned default root available; \
                 falling back to / (listing may fail under scoped storage)"
            );
            String::from("/")
        }
        Err(error) => {
            eprintln!("sovera-gui-android: default root unavailable ({error}); falling back to /");
            String::from("/")
        }
    }
}

/// Installed before `seams::set_java_activity` in `android_main`, so the
/// unowned Activity pointer is promoted to an owned GlobalRef on first launch.
pub(crate) fn install_activity_supplier() {
    let _ = seams::install_java_activity_supplier(std::sync::Arc::new(Supplier));
}

/// Installs all bridges and returns the UI-thread command receiver.
pub(crate) fn install(
    controller: Arc<Mutex<GuiApp>>,
) -> Result<(Arc<FacadeState>, mpsc::Receiver<UiCommand>), String> {
    // Retain every Java-called JNI export in the cdylib (see
    // `sovera_gui_native::android::jni_entry_points`).
    std::hint::black_box(jni_entry_points());
    let (tx, rx) = mpsc::sync_channel(256);
    let mut registry = BackendRegistry::new();
    let mount = register_android_saf(&mut registry, SafCaps::none())
        .map_err(|error| format!("register_android_saf: {error}"))?;
    let state = Arc::new(FacadeState::new(controller, mount.jni(), tx));

    // 1. Java -> Rust facade first, before any native callback can fire.
    set_facade(Arc::new(SoveraJniFacade(Arc::clone(&state))))
        .map_err(|error| format!("set_facade: {error}"))?;

    // 2. A11y tree/intent seams, before the Java helper injects.
    let tree_state = Arc::clone(&state);
    let intent_state = Arc::clone(&state);
    configure_a11y(
        Arc::new(move || build_tree(&tree_state).map(|tree| tree.to_tree_update())),
        Arc::new(move |intent| intent_state.enqueue(UiCommand::Intent(intent))),
    )
    .map_err(|error| format!("configure_a11y: {error}"))?;

    // 3. Live backend; capabilities start empty and come from the first root.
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

    // Startup root: `GuiApp::new()` defaults to "/", which the local backend
    // cannot list under Android scoped-storage rules (blank file list).
    // Seed the app-owned default root instead, via `set_root` so no "/"
    // entry is pushed onto the back stack. Resolution failure keeps "/"
    // as a logged last resort; listing errors then surface in the status
    // line (see `mobile::listing_for`) instead of silently emptying.
    let default_root = resolve_default_root();
    if default_root != "/" {
        match state.controller.lock() {
            Ok(mut app) => {
                if let Err(error) = app.set_root(&default_root) {
                    eprintln!(
                        "sovera-gui-android: cannot set default root '{default_root}': {error}; keeping /"
                    );
                } else {
                    // set_root reports "Root: <path>"; the canonical idle
                    // status the a11y tree and smoke-CI expect is "Ready".
                    // Listing errors overwrite this via mobile::refresh.
                    app.set_status("Ready");
                }
            }
            Err(_) => {
                eprintln!("sovera-gui-android: GUI state lock poisoned; keeping default root /");
            }
        }
    }
    Ok((state, rx))
}

/// Lazily builds a canonical tree. Called by AccessKit on the UI thread only.
fn build_tree(state: &FacadeState) -> Option<A11yTree> {
    let app = state.controller.lock().ok()?;
    let snapshot = app.a11y_snapshot();
    let entries = mobile::entries_for(&snapshot.root);
    let tree = tree_for_snapshot(&snapshot, &entries);
    // Same lock order as the command handlers (tree then rows); guards are
    // dropped at the end of each statement, so no nested locks are held.
    *state.tree.lock().ok()? = tree.clone();
    *state.rows.lock().ok()? = entries.len();
    Some(tree)
}

/// Validates a canonical intent against the cached tree and current row count.
fn action_for_intent(state: &FacadeState, intent: A11yIntent, root: &str) -> Option<GuiAction> {
    let node_id = seams::intent_node_id(intent);
    let label = state
        .tree
        .lock()
        .ok()?
        .nodes
        .iter()
        .find(|node| node.id == node_id)
        .map(|node| node.label.clone())
        .unwrap_or_default();
    let row_count = *state.rows.lock().ok()?;
    let label = if matches!(intent, A11yIntent::Activate(_)) {
        Path::new(root).join(label).to_string_lossy().into_owned()
    } else {
        label
    };
    seams::validated_a11y_action(intent, row_count, &label)
}

/// Validates a JNI wire action against the same canonical mapping.
fn action_for_wire(
    state: &FacadeState,
    wire: seams::A11yActionWire,
    root: &str,
) -> Option<GuiAction> {
    let label = state
        .tree
        .lock()
        .ok()?
        .nodes
        .iter()
        .find(|node| node.id == wire.node_id())
        .map(|node| node.label.clone())
        .unwrap_or_default();
    let row_count = *state.rows.lock().ok()?;
    let label = if matches!(
        wire,
        seams::A11yActionWire::Activate(_) | seams::A11yActionWire::Focus(_)
    ) {
        Path::new(root).join(label).to_string_lossy().into_owned()
    } else {
        label
    };
    seams::map_a11y_intent(wire, row_count, &label)
}

/// Applies one queued command. Called only on the Slint UI thread.
pub(crate) fn apply_command(state: &FacadeState, app: &mut GuiApp, command: UiCommand) {
    match command {
        UiCommand::Open(target) => app.handle_action(GuiAction::Open(target)),
        UiCommand::Intent(intent) => {
            let root = app.snapshot_state().root;
            if let Some(action) = action_for_intent(state, intent, &root) {
                app.handle_action(action);
            }
        }
        UiCommand::A11yAction(wire) => {
            let root = app.snapshot_state().root;
            if let Some(action) = action_for_wire(state, wire, &root) {
                app.handle_action(action);
            }
        }
        UiCommand::SafRoot {
            uri,
            caps: added,
            persistable,
        } => {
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
                    // Persisting a grant touches ContentResolver; keep it off
                    // the 16 ms UI pump so a slow provider cannot stall a frame.
                    std::thread::spawn(move || {
                        if let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
                            .enable_all()
                            .build()
                        {
                            if let Err(error) = runtime.block_on(backend.persist_grant(&uri)) {
                                eprintln!("sovera-gui-android: persist_grant failed: {error}");
                            }
                        }
                    });
                }
            }
            // Navigation is already queued by `on_saf_result`; do not open twice.
        }
        UiCommand::SafPermissions(retained) => {
            if state.roots() == retained {
                return;
            }
            let caps = state.caps();
            state.rebuild_saf_backend(caps, &retained);
            let root = app.snapshot_state().root;
            if root.starts_with(&VfsPath::saf("").to_string())
                && !retained.iter().any(|uri| root.ends_with(uri))
            {
                // A revoked SAF root must not fall back to "/" (unlistable
                // under scoped storage); reopen the app-owned default root.
                app.handle_action(GuiAction::Open(resolve_default_root()));
            }
        }
    }
}

/// Java→Rust facade. Holds no Slint handle: every method only enqueues data.
struct SoveraJniFacade(Arc<FacadeState>);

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
        self.0.enqueue(UiCommand::Open(root.to_string()));
    }

    fn on_saf_root(&self, root: SafRoot) {
        // Validation only: navigation comes from `on_saf_result`, which the
        // JNI agent delivers before this root-registration callback.
        if VfsPath::try_saf(&root.uri).is_err() {
            eprintln!(
                "sovera-gui-android: rejecting invalid SAF root '{}'",
                root.uri
            );
            return;
        }
        let (write, persist, list_tree) = root.capabilities();
        self.0.enqueue(UiCommand::SafRoot {
            uri: root.uri.trim_end_matches('/').to_owned(),
            caps: seams::saf_caps_from_flags(write, persist, list_tree),
            persistable: root.persistable,
        });
    }

    fn on_saf_permissions_changed(&self, uris: &[String]) {
        let retained = uris
            .iter()
            .map(|uri| uri.trim_end_matches('/').to_owned())
            .collect();
        self.0.enqueue(UiCommand::SafPermissions(retained));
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
        self.0.enqueue(UiCommand::A11yAction(wire));
    }

    fn on_a11y_injected(&self, injected: bool) {
        // Focus gating is a future concern; the value is deliberately not used
        // to mutate state on the JNI thread.
        let _ = injected;
    }

    fn on_bridge_attached(&self) {}
}
