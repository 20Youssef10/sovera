// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

//! Canonical accessibility tree derived from core browsing state.
//!
//! Mobile adapters publish this tree to TalkBack and VoiceOver. The desktop GUI
//! keeps its toolkit's own producer and contract-tests that tree against this
//! shape, so one description of the interface serves every platform.

#![forbid(unsafe_code)]

use serde::{Deserialize, Serialize};
use sovera_vfs::Entry;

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
    /// An activatable control.
    Button,
    /// A modal dialog.
    Dialog,
    /// A transient status message.
    Status,
}

/// One node in the accessibility tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct A11yNode {
    /// Identifier that is stable for the lifetime of the tree.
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
    /// Nodes in the order they should be traversed.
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
}

/// Builds the accessibility tree for a directory listing.
///
/// Node `1` is the list container labelled `Files`. Each entry follows as a
/// `ListItem`, with ids `2, 3, ...` in listing order and the entry name as its
/// label. Rows start unselected; selection is applied by the face that owns the
/// UI state.
pub fn tree_for_entries(entries: &[Entry]) -> A11yTree {
    let mut nodes = Vec::with_capacity(entries.len().saturating_add(1));
    nodes.push(A11yNode {
        id: 1,
        role: A11yRole::List,
        label: String::from("Files"),
        selected: false,
    });

    let mut next_id: u64 = 2;
    for entry in entries {
        nodes.push(A11yNode {
            id: next_id,
            role: A11yRole::ListItem,
            label: entry.name.clone(),
            selected: false,
        });
        next_id = next_id.saturating_add(1);
    }

    A11yTree { nodes }
}

#[cfg(test)]
mod tests {
    use super::{A11yRole, tree_for_entries};
    use sovera_vfs::{Entry, EntryKind};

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

    #[test]
    fn two_entries_produce_a_list_and_two_rows() {
        let entries = [file("alpha.txt"), file("beta.rs")];
        let tree = tree_for_entries(&entries);

        assert_eq!(tree.len(), 3);
        assert!(!tree.is_empty());

        assert_eq!(tree.nodes[0].id, 1);
        assert_eq!(tree.nodes[0].role, A11yRole::List);
        assert_eq!(tree.nodes[0].label, "Files");

        assert_eq!(tree.nodes[1].id, 2);
        assert_eq!(tree.nodes[1].role, A11yRole::ListItem);
        assert_eq!(tree.nodes[1].label, "alpha.txt");

        assert_eq!(tree.nodes[2].id, 3);
        assert_eq!(tree.nodes[2].role, A11yRole::ListItem);
        assert_eq!(tree.nodes[2].label, "beta.rs");

        assert!(tree.nodes.iter().all(|node| !node.selected));
    }

    #[test]
    fn empty_listing_is_a_single_container() {
        let tree = tree_for_entries(&[]);

        assert_eq!(tree.len(), 1);
        assert_eq!(tree.nodes[0].role, A11yRole::List);
    }
}
