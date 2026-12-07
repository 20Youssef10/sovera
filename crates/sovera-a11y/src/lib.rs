// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

//! Canonical accessibility tree derived from core browsing state.
//!
//! This crate is the single description of the SOVERA interface used by every
//! platform (ADR-0013 decision 1, ADR-0016 §D3):
//!
//! - **Mobile is authoritative.** `gui/android` converts `GuiSnapshot` into
//!   [`A11ySnapshot`], calls [`tree_for_snapshot`] with the same `Entry` slice
//!   that drives the Slint row model, and publishes
//!   [`A11yTree::to_tree_update`] through `accesskit_android::InjectingAdapter`.
//!   TalkBack actions arrive as an `accesskit::Action` plus `NodeId` and are
//!   translated by [`intent_from_action`] into an [`A11yIntent`] that the
//!   Android bridge maps onto a `GuiAction`.
//! - **Desktop is checked, not replaced.** Slint's own AccessKit producer stays
//!   authoritative on desktop; M3/M4 contract tests compare its tree with the
//!   shape produced here. This crate deliberately has no dependency on
//!   `gui/app` or `slint`, so it cannot create a platform dependency cycle.
//!
//! # Stable node ids
//!
//! Every id is derived from the position of the element in the canonical tree,
//! never from a hash, pointer or iteration order of a map:
//!
//! | Band | Element | Id |
//! |---|---|---|
//! | 1 | Window (document root) | [`ROOT_ID`] = 1 |
//! | 2 | Canonical file list | [`LIST_ID`] = 2 |
//! | 1 (legacy only) | `tree_for_entries` list | [`LEGACY_LIST_ID`] = 1 |
//! | 3 .. [`ROW_ID_LIMIT`] | Canonical row `index` | 3 + index |
//! | [`TAB_ID_BASE`] .. 2·[`ROW_ID_LIMIT`] | Tab `index` | 1_000_000_000 + index |
//! | 2·[`ROW_ID_LIMIT`] + | Status / alert / dialog / preview | [`STATUS_ID`], [`ALERT_ID`], [`DIALOG_ID`], [`PREVIEW_ID`] |
//!
//! Fixed ids live in a reserved high band ([`ROW_ID_LIMIT`] = 1_000_000_000),
//! far above any realistic row count, so rows and fixed nodes can never
//! collide. [`tree_for_snapshot`] clamps rows to [`MAX_SNAPSHOT_ROWS`] and tabs
//! to [`MAX_TABS`] to preserve this invariant by construction.
//!
//! The legacy [`tree_for_entries`] tree uses [`LEGACY_LIST_ID`] = 1 for its
//! root/list and rows 2 + index, which is exactly the original `A11yNode.id`
//! scheme. A snapshot tree adds
//! a separate Window root at id 1 and reserves id 2 for the list, so its row
//! `index` uses `node_id_for_row(index + 1)` (3 + index); the public
//! [`node_id_for_row`] helper retains its original 0-based legacy meaning.
//! `gui/android` inverts canonical row ids with [`row_index_from_node_id`] and
//! legacy row ids with [`legacy_row_index_from_node_id`]. `to_tree_update`
//! never renumbers: the AccessKit `NodeId` of every node is its `A11yNode.id`.
//!
//! # M4 limitation: no rich text
//!
//! The Android and iOS adapters do not expose AccessKit hypertext or rich-text
//! properties. Code and Markdown previews are therefore announced as a
//! labelled plain-text node with an explicit [`A11yRole::CodePreview`] role
//! (mapped to `accesskit::Role::Code` with the role description "Code preview").
//! This is an honest, documented limitation, not a gate (ADR-0013 consequence
//! 3).

#![forbid(unsafe_code)]

use std::collections::{HashMap, HashSet};

use accesskit::{Action, Live, Node, NodeId, Role as AccessKitRole, TreeId, TreeInfo, TreeUpdate};
use serde::{Deserialize, Serialize};
use sovera_vfs::Entry;

/// Document root (Window) node id.
pub const ROOT_ID: u64 = 1;
/// File-list container node id in the canonical snapshot tree.
pub const LIST_ID: u64 = 2;
/// Legacy `tree_for_entries` list container id. The original API documented
/// root/list id 1 with rows `2 + index`; it must stay disjoint from those rows
/// and must not adopt the canonical [`LIST_ID`] = 2.
pub const LEGACY_LIST_ID: u64 = 1;

/// Exclusive upper bound of the contiguous row-id band. Every fixed id lives
/// at or above this value, so rows can never collide with a tab, status,
/// dialog or preview node.
pub const ROW_ID_LIMIT: u64 = 1_000_000_000;
/// Maximum number of rows accepted by [`tree_for_snapshot`]. Longer listings
/// are clamped so the row-id band stays below [`ROW_ID_LIMIT`].
pub const MAX_SNAPSHOT_ROWS: usize = (ROW_ID_LIMIT - 3) as usize;
/// Base id for tab buttons (`TAB_ID_BASE + index`).
pub const TAB_ID_BASE: u64 = ROW_ID_LIMIT;
/// Maximum number of tabs accepted by [`tree_for_snapshot`].
pub const MAX_TABS: usize = (ROW_ID_LIMIT - 4) as usize;
/// Polite status live-region node id.
pub const STATUS_ID: u64 = 2 * ROW_ID_LIMIT;
/// Assertive alert (transfer error/completion) node id.
pub const ALERT_ID: u64 = STATUS_ID + 1;
/// Modal dialog node id.
pub const DIALOG_ID: u64 = STATUS_ID + 2;
/// Code/Markdown preview node id.
pub const PREVIEW_ID: u64 = STATUS_ID + 3;

// Compile-time guards for the disjoint id bands. These are invariants of the
// scheme itself, so they are checked once here rather than in a runtime test.
const _: () = assert!(ROW_ID_LIMIT > 3, "rows need a non-empty id band");
const _: () = assert!(TAB_ID_BASE == ROW_ID_LIMIT);
const _: () = assert!(
    STATUS_ID > TAB_ID_BASE + MAX_TABS as u64,
    "the tab band must end before the status band"
);
const _: () = assert!(PREVIEW_ID > DIALOG_ID && DIALOG_ID > STATUS_ID);

/// Stable row id in the legacy 0-based scheme: row `index` is `2 + index`.
const fn legacy_row_id(index: u64) -> u64 {
    2 + index
}

/// Stable row id used by [`tree_for_snapshot`].
///
/// The snapshot tree reserves id 2 for the list, so its 0-based row `index`
/// occupies `3 + index`. This still derives from the legacy scheme.
fn snapshot_row_id(index: usize) -> u64 {
    legacy_row_id(index.saturating_add(1) as u64)
}

/// Inverts a canonical (snapshot-tree) row id back to its 0-based row index.
///
/// Returns `None` for the root, the list, tabs and every fixed-status id.
/// Canonical row ids (`3 + index`) and legacy row ids (`2 + index`) overlap
/// numerically, so this helper always applies the canonical offset; callers
/// handling a legacy tree must use [`legacy_row_index_from_node_id`] instead.
/// `gui/android` calls this on the `NodeId` carried by an AccessKit action to
/// recover the row to open or select.
pub fn row_index_from_node_id(node: NodeId) -> Option<usize> {
    let id = u64::from(node);
    if (3..ROW_ID_LIMIT).contains(&id) {
        Some((id - 3) as usize)
    } else {
        None
    }
}

/// Inverts a legacy [`tree_for_entries`] row id (`2 + index`) to its 0-based
/// row index. Returns `None` for the list container id (1).
///
/// Canonical row ids (`3 + index`) numerically overlap legacy row ids, so the
/// caller must know which tree produced the id; this helper always applies the
/// legacy offset. `gui/android` uses [`row_index_from_node_id`] instead.
pub fn legacy_row_index_from_node_id(node: NodeId) -> Option<usize> {
    let id = u64::from(node);
    if (2..ROW_ID_LIMIT).contains(&id) {
        Some((id - 2) as usize)
    } else {
        None
    }
}

/// The role announced for a node.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum A11yRole {
    /// Top-level application window.
    Window,
    /// A file-browser pane.
    Pane,
    /// A list container.
    List,
    /// A single row inside a list.
    ListItem,
    /// An activatable control (a tab or a command button).
    Button,
    /// A modal dialog.
    Dialog,
    /// A transient status message, announced politely.
    Status,
    /// An urgent status message (transfer error/completion), announced
    /// assertively.
    Alert,
    /// A code or Markdown preview, announced as labelled plain text because
    /// the mobile adapters do not carry rich text (ADR-0013 M4 limitation).
    CodePreview,
}

impl From<A11yRole> for AccessKitRole {
    fn from(role: A11yRole) -> Self {
        match role {
            A11yRole::Window => Self::Window,
            A11yRole::Pane => Self::Pane,
            A11yRole::List => Self::List,
            A11yRole::ListItem => Self::ListItem,
            A11yRole::Button => Self::Button,
            A11yRole::Dialog => Self::Dialog,
            A11yRole::Status => Self::Status,
            A11yRole::Alert => Self::Alert,
            A11yRole::CodePreview => Self::Code,
        }
    }
}

/// One node in the accessibility tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct A11yNode {
    /// Identifier that is stable for the lifetime of the tree. This becomes
    /// the AccessKit `NodeId` unchanged.
    pub id: u64,
    /// Role announced to the screen reader.
    pub role: A11yRole,
    /// Spoken label.
    pub label: String,
    /// Whether the node is currently selected.
    pub selected: bool,
}

/// A flattened accessibility tree in traversal order.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct A11yTree {
    /// Nodes in the order they should be traversed. Parents precede children.
    pub nodes: Vec<A11yNode>,
}

impl A11yTree {
    /// Returns the number of nodes in the tree.
    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    /// Returns `true` when the tree contains no nodes.
    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    /// Builds a complete AccessKit `TreeUpdate` from this tree.
    ///
    /// Node ids are copied verbatim from [`A11yNode::id`]; child order follows
    /// the order of [`A11yTree::nodes`]. The returned update always carries the
    /// root `TreeInfo`, the root `TreeId` and the current focus target, as
    /// required by AccessKit for every update.
    pub fn to_tree_update(&self) -> TreeUpdate {
        // Canonical trees always root at ROOT_ID. A diff patch may begin with a
        // row rather than the root, so never infer the root from node order.
        let root_id = ROOT_ID;
        let children = self.children_by_parent(root_id);
        let mut nodes = Vec::with_capacity(self.nodes.len());

        for node in &self.nodes {
            let mut ak = Node::new(AccessKitRole::from(node.role));
            ak.set_label(node.label.clone());
            ak.set_selected(node.selected);
            if let Some(descendants) = children.get(&node.id) {
                ak.set_children(descendants.clone());
            }

            match node.role {
                A11yRole::Window
                | A11yRole::Pane
                | A11yRole::List
                | A11yRole::ListItem
                | A11yRole::Button
                | A11yRole::Dialog => ak.add_action(Action::Focus),
                A11yRole::Status | A11yRole::Alert | A11yRole::CodePreview => {}
            }
            if matches!(
                node.role,
                A11yRole::Button | A11yRole::ListItem | A11yRole::Dialog
            ) {
                ak.add_action(Action::Click);
            }
            if node.role == A11yRole::Dialog {
                ak.set_modal();
            }
            if node.role == A11yRole::CodePreview {
                ak.set_role_description(String::from("Code preview"));
            }
            match node.role {
                A11yRole::Status => ak.set_live(Live::Polite),
                A11yRole::Alert => ak.set_live(Live::Assertive),
                _ => {}
            }

            nodes.push((NodeId::from(node.id), ak));
        }

        TreeUpdate {
            nodes,
            tree: Some(TreeInfo::new(NodeId::from(root_id))),
            tree_id: TreeId::ROOT,
            focus: NodeId::from(self.focus_id()),
        }
    }

    /// Returns the difference between this tree and `previous`.
    ///
    /// A property or focus change yields a small patch of changed nodes plus
    /// the focus anchor. An **id-set change** (a row or dialog added or
    /// removed) yields a clone of the complete tree: AccessKit partial updates
    /// never delete nodes, so a stale row would otherwise remain a child of
    /// the list, and container children inferred from a patch alone would be
    /// incomplete. The returned full tree makes `to_tree_update` emit every
    /// node with authoritative children and the root tree descriptor in a
    /// single update, under the stable `TreeId::ROOT` identity that platform
    /// adapters require.
    pub fn diff_since(&self, previous: &A11yTree) -> A11yTree {
        if self == previous {
            return A11yTree::default();
        }

        let before_ids: HashSet<u64> = previous.nodes.iter().map(|node| node.id).collect();
        let after_ids: HashSet<u64> = self.nodes.iter().map(|node| node.id).collect();
        if before_ids != after_ids {
            return self.clone();
        }

        let mut before: HashMap<u64, &A11yNode> = HashMap::with_capacity(previous.nodes.len());
        for node in &previous.nodes {
            before.insert(node.id, node);
        }

        let focus = self.focus_id();
        let mut nodes = Vec::new();
        for node in &self.nodes {
            let changed = before.get(&node.id).is_none_or(|old| *old != node);
            if changed || node.id == focus {
                nodes.push(node.clone());
            }
        }

        A11yTree { nodes }
    }

    /// Derives the focus target: an open dialog owns focus (the focus trap),
    /// otherwise the selected row owns it, otherwise the root does.
    fn focus_id(&self) -> u64 {
        if let Some(dialog) = self.nodes.iter().find(|node| node.role == A11yRole::Dialog) {
            return dialog.id;
        }
        if let Some(selected) = self.nodes.iter().find(|node| node.selected) {
            return selected.id;
        }
        self.nodes.first().map_or(ROOT_ID, |node| node.id)
    }

    /// Infers parent/child relationships from role and traversal order.
    fn children_by_parent(&self, root_id: u64) -> HashMap<u64, Vec<NodeId>> {
        let mut children: HashMap<u64, Vec<NodeId>> = HashMap::new();
        let mut stack: Vec<(u64, A11yRole)> = Vec::new();

        for node in &self.nodes {
            if node.id == root_id {
                if is_container(node.role) {
                    stack.push((node.id, node.role));
                }
                continue;
            }

            while stack
                .last()
                .is_some_and(|(_, role)| !can_contain(*role, node.role))
            {
                stack.pop();
            }
            let parent = stack.last().map_or(root_id, |(id, _)| *id);
            children
                .entry(parent)
                .or_default()
                .push(NodeId::from(node.id));

            if is_container(node.role) {
                stack.push((node.id, node.role));
            }
        }

        children
    }
}

/// `true` when `role` is a node that can own descendants in the flat tree.
fn is_container(role: A11yRole) -> bool {
    matches!(
        role,
        A11yRole::Window | A11yRole::Pane | A11yRole::List | A11yRole::Dialog
    )
}

/// Whether a container of role `parent` may directly own a child of `child`.
fn can_contain(parent: A11yRole, child: A11yRole) -> bool {
    match parent {
        A11yRole::List => matches!(child, A11yRole::ListItem),
        // A dialog owns only its own controls. The code preview emitted after
        // it must attach to the Window, not become a descendant of the dialog.
        A11yRole::Dialog => matches!(
            child,
            A11yRole::List | A11yRole::ListItem | A11yRole::Button
        ),
        A11yRole::Window | A11yRole::Pane => matches!(
            child,
            A11yRole::List
                | A11yRole::ListItem
                | A11yRole::Button
                | A11yRole::Status
                | A11yRole::Alert
                | A11yRole::Pane
                | A11yRole::Dialog
                | A11yRole::CodePreview
        ),
        A11yRole::ListItem
        | A11yRole::Button
        | A11yRole::Status
        | A11yRole::Alert
        | A11yRole::CodePreview => false,
    }
}

/// Platform-agnostic view of the shell state used to build the a11y tree.
///
/// `gui/app` supplies `impl From<&GuiSnapshot> for A11ySnapshot`; fields not
/// present in `GuiSnapshot` (`dialog_open`, `preview_label`, …) are filled by
/// that adapter. The struct is intentionally free of Slint and JNI types.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct A11ySnapshot {
    /// Path/title announced for the window root.
    pub root: String,
    /// Number of open tabs.
    pub tab_count: usize,
    /// Index of the active tab.
    pub active_tab: usize,
    /// Index of the selected file row.
    pub selected: usize,
    /// Status or transfer-progress message (polite live region).
    pub status: String,
    /// Whether a modal dialog is open; focus is trapped inside it.
    pub dialog_open: bool,
    /// Label of the open dialog; defaults to "Dialog" when empty.
    pub dialog_label: String,
    /// Label of the visible code/Markdown preview, when there is one.
    pub preview_label: String,
    /// Announce `status` assertively (transfer failure/completion).
    pub status_assertive: bool,
}

impl A11ySnapshot {
    /// Label used for the Window node.
    fn root_label(&self) -> String {
        if self.root.is_empty() {
            String::from("SOVERA")
        } else {
            self.root.clone()
        }
    }

    /// Label used for the modal dialog node.
    fn dialog_label(&self) -> String {
        if self.dialog_label.is_empty() {
            String::from("Dialog")
        } else {
            self.dialog_label.clone()
        }
    }
}

/// A user action routed back to the capability facade (`GuiAction` on
/// Android). AccessKit has no native `Activate`/`Select`/`Dismiss` actions, so
/// [`intent_from_action`] maps its `Click`/`Focus`/`ShowContextMenu`/`Blur`
/// onto these intents.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum A11yIntent {
    /// Invoke the default action (open a row, press a button).
    Activate(NodeId),
    /// Move keyboard focus to the node.
    Focus(NodeId),
    /// Select the node or invoke its context action.
    Select(NodeId),
    /// Dismiss the node (close a dialog).
    Dismiss(NodeId),
}

/// Builds the accessibility tree for a directory listing.
///
/// Node [`LEGACY_LIST_ID`] = 1 is the list container labelled `Files`. Each
/// entry follows as a `ListItem`, with ids `2, 3, ...` in listing order and the
/// entry name as its label. Rows start unselected; selection is applied by the
/// face that owns the UI state. This is the legacy API and is kept unchanged.
pub fn tree_for_entries(entries: &[Entry]) -> A11yTree {
    let mut nodes = Vec::with_capacity(entries.len().saturating_add(1));
    nodes.push(A11yNode {
        id: LEGACY_LIST_ID,
        role: A11yRole::List,
        label: String::from("Files"),
        selected: false,
    });

    for (index, entry) in entries.iter().enumerate() {
        nodes.push(A11yNode {
            id: legacy_row_id(index as u64),
            role: A11yRole::ListItem,
            label: entry.name.clone(),
            selected: false,
        });
    }

    A11yTree { nodes }
}

/// Builds the canonical accessibility tree from a snapshot and the entries
/// that drive the Slint row model.
///
/// Nodes are emitted in traversal order: Window root, list, rows, tabs,
/// status/alert, dialog (when open), then the code preview (when present).
/// Rows and tabs are clamped to [`MAX_SNAPSHOT_ROWS`] / [`MAX_TABS`] so ids
/// stay inside their reserved bands.
pub fn tree_for_snapshot(snapshot: &A11ySnapshot, entries: &[Entry]) -> A11yTree {
    let mut nodes = Vec::with_capacity(entries.len().saturating_add(8));

    nodes.push(A11yNode {
        id: ROOT_ID,
        role: A11yRole::Window,
        label: snapshot.root_label(),
        selected: false,
    });
    nodes.push(A11yNode {
        id: LIST_ID,
        role: A11yRole::List,
        label: String::from("Files"),
        selected: false,
    });

    for (index, entry) in entries.iter().take(MAX_SNAPSHOT_ROWS).enumerate() {
        nodes.push(A11yNode {
            id: snapshot_row_id(index),
            role: A11yRole::ListItem,
            label: entry.name.clone(),
            selected: index == snapshot.selected,
        });
    }

    for index in 0..snapshot.tab_count.min(MAX_TABS) {
        nodes.push(A11yNode {
            id: TAB_ID_BASE + index as u64,
            role: A11yRole::Button,
            label: format!("Tab {}", index + 1),
            selected: index == snapshot.active_tab,
        });
    }

    if !snapshot.status.is_empty() {
        let (id, role) = if snapshot.status_assertive {
            (ALERT_ID, A11yRole::Alert)
        } else {
            (STATUS_ID, A11yRole::Status)
        };
        nodes.push(A11yNode {
            id,
            role,
            label: snapshot.status.clone(),
            selected: false,
        });
    }

    if snapshot.dialog_open {
        nodes.push(A11yNode {
            id: DIALOG_ID,
            role: A11yRole::Dialog,
            label: snapshot.dialog_label(),
            selected: false,
        });
    }

    if !snapshot.preview_label.is_empty() {
        nodes.push(A11yNode {
            id: PREVIEW_ID,
            role: A11yRole::CodePreview,
            label: format!("Code preview: {}", snapshot.preview_label),
            selected: false,
        });
    }

    A11yTree { nodes }
}

/// Stable AccessKit id for the legacy row at `index` (0-based).
pub fn node_id_for_row(index: usize) -> NodeId {
    NodeId::from(legacy_row_id(index as u64))
}

/// Translates an AccessKit action on `node` into a facade-ready [`A11yIntent`].
///
/// `Click` is the default invocation (Activate), `Focus` moves focus,
/// `ShowContextMenu` is the secondary/context action (Select) and `Blur`
/// dismisses (e.g. a modal dialog). Every other AccessKit action returns
/// `None` so the bridge can ignore it safely.
pub fn intent_from_action(action: Action, node: NodeId) -> Option<A11yIntent> {
    match action {
        Action::Click => Some(A11yIntent::Activate(node)),
        Action::Focus => Some(A11yIntent::Focus(node)),
        Action::ShowContextMenu => Some(A11yIntent::Select(node)),
        Action::Blur => Some(A11yIntent::Dismiss(node)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::{
        A11yIntent, A11yRole, A11ySnapshot, A11yTree, ALERT_ID, DIALOG_ID, LIST_ID, PREVIEW_ID,
        ROOT_ID, STATUS_ID, TAB_ID_BASE, intent_from_action, legacy_row_index_from_node_id,
        node_id_for_row, row_index_from_node_id, tree_for_entries, tree_for_snapshot,
    };
    use accesskit::{Action, Live, NodeId};
    use sovera_vfs::{Entry, EntryKind};
    use std::collections::{HashMap, HashSet};
    use std::time::{Duration, Instant};

    fn file(name: &str) -> Entry {
        Entry {
            name: String::from(name),
            kind: EntryKind::File,
            size: 0,
            modified: None,
            read_only: false,
            hidden: false,
            extension: None,
        }
    }

    fn files(names: &[&str]) -> Vec<Entry> {
        names.iter().map(|name| file(name)).collect()
    }

    fn snapshot() -> A11ySnapshot {
        A11ySnapshot {
            root: String::from("/"),
            tab_count: 2,
            selected: 0,
            status: String::from("Ready"),
            ..A11ySnapshot::default()
        }
    }

    fn node_by_id(tree: &A11yTree, id: u64) -> &super::A11yNode {
        tree.nodes
            .iter()
            .find(|node| node.id == id)
            .unwrap_or_else(|| panic!("no node with id {id}"))
    }

    #[test]
    fn legacy_tree_for_entries_keeps_its_original_ids_and_labels() {
        let tree = tree_for_entries(&[file("alpha.txt"), file("beta.rs")]);

        assert_eq!(tree.len(), 3);
        assert!(!tree.is_empty());
        assert_eq!(node_by_id(&tree, 1).role, A11yRole::List);
        assert_eq!(node_by_id(&tree, 1).label, "Files");
        assert_eq!(node_by_id(&tree, 2).label, "alpha.txt");
        assert_eq!(node_by_id(&tree, 3).label, "beta.rs");
        assert_eq!(node_id_for_row(0), NodeId::from(2));
        assert_eq!(node_id_for_row(1), NodeId::from(3));
        assert!(tree.nodes.iter().all(|node| !node.selected));
    }

    #[test]
    fn empty_listing_is_still_a_single_container() {
        let tree = tree_for_entries(&[]);
        assert_eq!(tree.len(), 1);
        assert_eq!(tree.nodes[0].role, A11yRole::List);
    }

    #[test]
    fn repeated_snapshot_builds_produce_identical_stable_ids() {
        let state = snapshot();
        let entries = files(&["alpha.txt", "beta.rs"]);

        let first = tree_for_snapshot(&state, &entries);
        let second = tree_for_snapshot(&state, &entries);

        assert_eq!(first, second);
        let first_ids: Vec<u64> = first.nodes.iter().map(|node| node.id).collect();
        let second_ids: Vec<u64> = second.nodes.iter().map(|node| node.id).collect();
        assert_eq!(first_ids, second_ids);
    }

    #[test]
    fn snapshot_ids_never_collide_across_root_list_rows_tabs_and_dialog() {
        let state = A11ySnapshot {
            dialog_open: true,
            preview_label: String::from("notes.md"),
            ..snapshot()
        };
        let tree = tree_for_snapshot(&state, &files(&["a", "b", "c"]));

        let ids: HashSet<u64> = tree.nodes.iter().map(|node| node.id).collect();
        assert_eq!(ids.len(), tree.len(), "duplicate NodeIds in canonical tree");
        assert!(ids.contains(&ROOT_ID));
        assert!(ids.contains(&LIST_ID));
        assert!(ids.contains(&3));
        assert!(ids.contains(&4));
        assert!(ids.contains(&5));
        assert!(ids.contains(&TAB_ID_BASE));
        assert!(ids.contains(&STATUS_ID));
        assert!(ids.contains(&DIALOG_ID));
        assert!(ids.contains(&PREVIEW_ID));
    }

    #[test]
    fn tree_update_contains_no_duplicate_node_ids() {
        let tree = tree_for_snapshot(&snapshot(), &files(&["a", "b", "c"]));
        let update = tree.to_tree_update();

        let ids: HashSet<NodeId> = update.nodes.iter().map(|(id, _)| *id).collect();
        assert_eq!(ids.len(), update.nodes.len());
        assert_eq!(ids.len(), tree.len());
    }

    #[test]
    fn tree_update_maps_roles_and_labels_from_the_snapshot() {
        let state = A11ySnapshot {
            root: String::from("/home"),
            tab_count: 1,
            ..snapshot()
        };
        let tree = tree_for_snapshot(&state, &files(&["alpha.txt"]));
        let update = tree.to_tree_update();
        let nodes: HashMap<NodeId, &accesskit::Node> =
            update.nodes.iter().map(|(id, node)| (*id, node)).collect();

        assert_eq!(
            nodes[&NodeId::from(ROOT_ID)].role(),
            accesskit::Role::Window
        );
        assert_eq!(nodes[&NodeId::from(ROOT_ID)].label(), Some("/home"));
        assert_eq!(nodes[&NodeId::from(LIST_ID)].role(), accesskit::Role::List);
        assert_eq!(nodes[&NodeId::from(3)].role(), accesskit::Role::ListItem);
        assert_eq!(nodes[&NodeId::from(3)].label(), Some("alpha.txt"));
        assert_eq!(
            nodes[&NodeId::from(TAB_ID_BASE)].role(),
            accesskit::Role::Button
        );
        assert_eq!(nodes[&NodeId::from(TAB_ID_BASE)].label(), Some("Tab 1"));
    }

    #[test]
    fn selection_and_focus_are_represented_in_the_tree_update() {
        let state = A11ySnapshot {
            selected: 1,
            ..snapshot()
        };
        let tree = tree_for_snapshot(&state, &files(&["a", "b", "c"]));
        let update = tree.to_tree_update();
        let nodes: HashMap<NodeId, &accesskit::Node> =
            update.nodes.iter().map(|(id, node)| (*id, node)).collect();

        assert_eq!(nodes[&NodeId::from(4)].is_selected(), Some(true));
        assert_eq!(nodes[&NodeId::from(3)].is_selected(), Some(false));
        assert_eq!(update.focus, NodeId::from(4));
    }

    #[test]
    fn open_dialog_is_modal_and_becomes_the_focus_target() {
        let state = A11ySnapshot {
            dialog_open: true,
            dialog_label: String::from("Confirm"),
            ..snapshot()
        };
        let tree = tree_for_snapshot(&state, &files(&["a"]));
        let update = tree.to_tree_update();
        let nodes: HashMap<NodeId, &accesskit::Node> =
            update.nodes.iter().map(|(id, node)| (*id, node)).collect();

        assert_eq!(
            nodes[&NodeId::from(DIALOG_ID)].role(),
            accesskit::Role::Dialog
        );
        assert_eq!(nodes[&NodeId::from(DIALOG_ID)].label(), Some("Confirm"));
        assert!(nodes[&NodeId::from(DIALOG_ID)].is_modal());
        assert_eq!(update.focus, NodeId::from(DIALOG_ID));
    }

    #[test]
    fn status_is_a_polite_live_region_and_alert_is_assertive() {
        let tree = tree_for_snapshot(&snapshot(), &files(&["a"]));
        let update = tree.to_tree_update();
        let nodes: HashMap<NodeId, &accesskit::Node> =
            update.nodes.iter().map(|(id, node)| (*id, node)).collect();
        assert_eq!(nodes[&NodeId::from(STATUS_ID)].live(), Some(Live::Polite));

        let urgent = A11ySnapshot {
            status_assertive: true,
            status: String::from("Transfer failed"),
            ..snapshot()
        };
        let urgent_tree = tree_for_snapshot(&urgent, &files(&["a"]));
        let urgent_update = urgent_tree.to_tree_update();
        let urgent_nodes: HashMap<NodeId, &accesskit::Node> = urgent_update
            .nodes
            .iter()
            .map(|(id, node)| (*id, node))
            .collect();
        assert_eq!(
            urgent_nodes[&NodeId::from(ALERT_ID)].live(),
            Some(Live::Assertive)
        );
    }

    #[test]
    fn code_preview_is_a_labelled_plain_text_node_with_an_explicit_role() {
        let state = A11ySnapshot {
            preview_label: String::from("notes.md"),
            ..snapshot()
        };
        let tree = tree_for_snapshot(&state, &files(&["a"]));
        let update = tree.to_tree_update();
        let nodes: HashMap<NodeId, &accesskit::Node> =
            update.nodes.iter().map(|(id, node)| (*id, node)).collect();

        assert_eq!(
            nodes[&NodeId::from(PREVIEW_ID)].role(),
            accesskit::Role::Code
        );
        assert_eq!(
            nodes[&NodeId::from(PREVIEW_ID)].label(),
            Some("Code preview: notes.md")
        );
        assert_eq!(
            nodes[&NodeId::from(PREVIEW_ID)].role_description(),
            Some("Code preview")
        );
    }

    #[test]
    fn identical_snapshots_produce_an_empty_patch() {
        let state = snapshot();
        let entries = files(&["a", "b"]);
        let before = tree_for_snapshot(&state, &entries);
        let after = tree_for_snapshot(&state, &entries);

        assert!(after.diff_since(&before).is_empty());
    }

    #[test]
    fn diff_since_emits_only_changed_nodes_and_the_focus_anchor() {
        let state = snapshot();
        let entries = files(&["a", "b", "c"]);
        let before = tree_for_snapshot(&state, &entries);

        let mut changed_state = state.clone();
        changed_state.status = String::from("Copying");
        let after = tree_for_snapshot(&changed_state, &files(&["a", "B", "c"]));

        let patch = after.diff_since(&before);
        let ids: HashSet<u64> = patch.nodes.iter().map(|node| node.id).collect();

        // Row 1 changed its label, the status node changed, and row 0 is the
        // selected focus anchor. Unchanged row 2 and the tabs are omitted.
        assert!(ids.contains(&4), "changed row must be in the patch");
        assert!(
            ids.contains(&STATUS_ID),
            "changed status must be in the patch"
        );
        assert!(ids.contains(&3), "focus anchor must be in the patch");
        assert!(!ids.contains(&5), "unchanged row must not be in the patch");
        assert!(
            !ids.contains(&TAB_ID_BASE),
            "unchanged tab must not be in the patch"
        );
        assert_eq!(ids.len(), patch.len(), "patch has duplicate NodeIds");

        let update = patch.to_tree_update();
        let update_ids: HashSet<NodeId> = update.nodes.iter().map(|(id, _)| *id).collect();
        assert_eq!(update_ids.len(), update.nodes.len());
        assert_eq!(
            update.tree.as_ref().map(|info| info.root),
            Some(NodeId::from(ROOT_ID)),
            "a patch must still describe the canonical root tree"
        );
    }

    #[test]
    fn moving_selection_alone_produces_a_two_node_patch() {
        let state = snapshot();
        let entries = files(&["a", "b"]);
        let before = tree_for_snapshot(&state, &entries);

        let moved = A11ySnapshot {
            selected: 1,
            ..state
        };
        let after = tree_for_snapshot(&moved, &entries);
        let patch = after.diff_since(&before);
        let ids: HashSet<u64> = patch.nodes.iter().map(|node| node.id).collect();

        assert_eq!(ids, HashSet::from([3, 4]));
        assert!(
            patch.len() < after.len(),
            "focus movement must stay a patch"
        );
        let update = patch.to_tree_update();
        assert_eq!(update.focus, NodeId::from(4));
        let unchanged_ids: HashSet<u64> = before.nodes.iter().map(|node| node.id).collect();
        for (id, _) in &update.nodes {
            assert!(unchanged_ids.contains(&u64::from(*id)));
        }
    }

    #[test]
    fn intent_from_action_maps_accesskit_actions_to_facade_intents() {
        let row = NodeId::from(42);

        assert_eq!(
            intent_from_action(Action::Click, row),
            Some(A11yIntent::Activate(row))
        );
        assert_eq!(
            intent_from_action(Action::Focus, row),
            Some(A11yIntent::Focus(row))
        );
        assert_eq!(
            intent_from_action(Action::ShowContextMenu, row),
            Some(A11yIntent::Select(row))
        );
        assert_eq!(
            intent_from_action(Action::Blur, row),
            Some(A11yIntent::Dismiss(row))
        );
        assert_eq!(intent_from_action(Action::ScrollDown, row), None);
    }

    #[test]
    fn full_one_thousand_row_tree_has_unique_ids_across_every_band() {
        let entries: Vec<Entry> = (0..1000).map(|i| file(&format!("row-{i}"))).collect();
        let state = A11ySnapshot {
            tab_count: 64,
            dialog_open: true,
            preview_label: String::from("notes.md"),
            ..snapshot()
        };
        let tree = tree_for_snapshot(&state, &entries);

        let ids: HashSet<u64> = tree.nodes.iter().map(|node| node.id).collect();
        assert_eq!(ids.len(), tree.len(), "full tree has duplicate NodeIds");

        let update = tree.to_tree_update();
        let update_ids: HashSet<NodeId> = update.nodes.iter().map(|(id, _)| *id).collect();
        assert_eq!(update_ids.len(), update.nodes.len());
        assert_eq!(update_ids.len(), tree.len());
    }

    #[test]
    fn row_id_inversion_helpers_recover_indices_without_guessing_fixed_ids() {
        assert_eq!(row_index_from_node_id(NodeId::from(3)), Some(0));
        assert_eq!(row_index_from_node_id(NodeId::from(3 + 999)), Some(999));
        assert_eq!(row_index_from_node_id(NodeId::from(TAB_ID_BASE)), None);
        assert_eq!(row_index_from_node_id(NodeId::from(STATUS_ID)), None);
        assert_eq!(row_index_from_node_id(NodeId::from(DIALOG_ID)), None);
        assert_eq!(legacy_row_index_from_node_id(node_id_for_row(0)), Some(0));
        assert_eq!(legacy_row_index_from_node_id(node_id_for_row(7)), Some(7));
        assert_eq!(legacy_row_index_from_node_id(NodeId::from(ROOT_ID)), None);
    }

    #[test]
    fn deleting_a_row_returns_a_full_tree_with_no_stale_child() {
        let state = snapshot();
        let before = tree_for_snapshot(&state, &files(&["a", "b", "c"]));
        let after = tree_for_snapshot(&state, &files(&["a", "b"]));

        let patch = after.diff_since(&before);
        assert_eq!(patch, after, "structural change must return the full tree");

        let update = patch.to_tree_update();
        let ids: HashSet<NodeId> = update.nodes.iter().map(|(id, _)| *id).collect();
        assert!(
            !ids.contains(&NodeId::from(5)),
            "deleted row is still reachable"
        );
        assert_eq!(ids.len(), after.len());

        let nodes: HashMap<NodeId, &accesskit::Node> =
            update.nodes.iter().map(|(id, node)| (*id, node)).collect();
        let children = nodes[&NodeId::from(LIST_ID)].children();
        assert!(!children.contains(&NodeId::from(5)));
        assert_eq!(children, &[NodeId::from(3), NodeId::from(4)][..]);
    }

    #[test]
    fn inserting_a_row_returns_a_full_tree_with_authoritative_list_children() {
        let state = snapshot();
        let before = tree_for_snapshot(&state, &files(&["a", "b"]));
        let after = tree_for_snapshot(&state, &files(&["a", "b", "c"]));

        let patch = after.diff_since(&before);
        assert_eq!(patch, after);

        let update = patch.to_tree_update();
        let nodes: HashMap<NodeId, &accesskit::Node> =
            update.nodes.iter().map(|(id, node)| (*id, node)).collect();
        assert_eq!(
            nodes[&NodeId::from(LIST_ID)].children(),
            &[NodeId::from(3), NodeId::from(4), NodeId::from(5)][..]
        );
        assert_eq!(update.nodes.len(), after.len());
    }

    #[test]
    fn dialog_open_and_close_are_structural_full_updates() {
        let state = snapshot();
        let closed = tree_for_snapshot(&state, &files(&["a"]));
        let open_state = A11ySnapshot {
            dialog_open: true,
            dialog_label: String::from("Confirm"),
            preview_label: String::from("notes.md"),
            ..state.clone()
        };
        let open = tree_for_snapshot(&open_state, &files(&["a"]));

        let opened = open.diff_since(&closed);
        assert_eq!(opened, open);
        let opened_update = opened.to_tree_update();
        assert_eq!(opened_update.focus, NodeId::from(DIALOG_ID));
        let opened_nodes: HashMap<NodeId, &accesskit::Node> = opened_update
            .nodes
            .iter()
            .map(|(id, node)| (*id, node))
            .collect();
        assert!(opened_nodes[&NodeId::from(DIALOG_ID)].children().is_empty());

        let closed_again = closed.diff_since(&open);
        assert_eq!(closed_again, closed);
        let closed_update = closed_again.to_tree_update();
        let closed_ids: HashSet<NodeId> = closed_update.nodes.iter().map(|(id, _)| *id).collect();
        assert!(!closed_ids.contains(&NodeId::from(DIALOG_ID)));
        assert!(!closed_ids.contains(&NodeId::from(PREVIEW_ID)));
        assert_eq!(closed_update.focus, NodeId::from(3));
    }

    #[test]
    fn patch_construction_for_one_thousand_rows_fits_the_release_budget() {
        let names: Vec<String> = (0..1000).map(|i| format!("row-{i}")).collect();
        let entries: Vec<Entry> = names.iter().map(|name| file(name)).collect();

        let before_state = snapshot();
        let before = tree_for_snapshot(&before_state, &entries);
        let full_ids: HashSet<u64> = before.nodes.iter().map(|node| node.id).collect();
        assert_eq!(
            full_ids.len(),
            before.len(),
            "full 1000-row tree has duplicate NodeIds"
        );

        let mut after_state = before_state.clone();
        after_state.status = String::from("Transfer complete");
        let after = tree_for_snapshot(&after_state, &entries);
        let patch = after.diff_since(&before);

        // The 16 ms budget applies in release on target hardware. Debug CI is
        // deliberately given a generous ceiling so this test measures gross
        // algorithmic regressions, not host scheduling jitter.
        let ceiling = if cfg!(debug_assertions) {
            Duration::from_millis(500)
        } else {
            Duration::from_millis(16)
        };

        let started = Instant::now();
        let update = patch.to_tree_update();
        let elapsed = started.elapsed();

        assert!(
            elapsed < ceiling,
            "patch construction took {elapsed:?}, ceiling is {ceiling:?}"
        );
        assert!(update.nodes.len() < after.len());
        let ids: HashSet<NodeId> = update.nodes.iter().map(|(id, _)| *id).collect();
        assert_eq!(ids.len(), update.nodes.len());
    }
}
