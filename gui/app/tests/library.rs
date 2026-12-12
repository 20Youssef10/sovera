// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

#![cfg(feature = "gui")]

//! Explorer desktop Library slice: collection-view state coverage.
//!
//! The query seam is the one the desktop worker drives
//! (`library_query_with_provider`, re-exported from the preview
//! adapter): these tests hand it a `DesktopLibraryProvider` over a
//! tempdir fixture tree, exactly as a worker page would arrive.
//! The state machine owns the mirror, the sentinel stack and the
//! item-open routing, so the round-trips below drive `GuiApp`
//! directly with no Slint rendering.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use sovera_core::roots::{RootAvailability, RootEntry, RootId};
use sovera_core::{DesktopLibraryProvider, LibraryCollection, LibraryItem, LibraryPage};
use sovera_gui::{GuiAction, GuiApp, HomeActivation, library_query_with_provider};

/// A throwaway fixture tree under the system temp directory.
struct TempTree {
    root: PathBuf,
}

impl TempTree {
    fn new(label: &str) -> Self {
        static NEXT_ID: AtomicUsize = AtomicUsize::new(0);
        let id = NEXT_ID.fetch_add(1, Ordering::SeqCst);
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0);
        let root = std::env::temp_dir().join(format!(
            "sovera-gui-library-{label}-{}-{id}-{stamp}",
            std::process::id()
        ));
        std::fs::create_dir_all(&root).expect("create fixture tree");
        Self { root }
    }

    fn write(&self, relative: &str, contents: &[u8]) -> PathBuf {
        let path = self.root.join(relative);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).expect("create fixture parent");
        }
        std::fs::write(&path, contents).expect("write fixture file");
        path
    }
}

impl Drop for TempTree {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn ready_root(path: &Path) -> RootEntry {
    RootEntry {
        id: RootId::Home,
        label: String::from("Fixture"),
        path: Some(path.to_string_lossy().into_owned()),
        availability: RootAvailability::Ready,
        capacity_bytes: None,
        free_bytes: None,
        bookmarked: false,
    }
}

fn page(items: Vec<LibraryItem>, truncated: bool) -> LibraryPage {
    LibraryPage {
        items,
        truncated,
        skipped_errors: 0,
    }
}

fn item(name: &str, path: &str, collection: LibraryCollection) -> LibraryItem {
    LibraryItem {
        path: String::from(path),
        name: String::from(name),
        size: Some(5),
        modified: Some(1_700_000_000),
        collection,
    }
}

#[test]
fn provider_seam_queries_a_tempdir_tree_per_collection() {
    let tree = TempTree::new("provider");
    tree.write("pic.jpg", b"image");
    tree.write("song.mp3", b"audio");
    tree.write("notes.txt", b"text");
    let provider = DesktopLibraryProvider::new(vec![ready_root(&tree.root)]);

    let images = library_query_with_provider(&provider, LibraryCollection::Images)
        .expect("the images query must succeed");
    let names: Vec<&str> = images.items.iter().map(|item| item.name.as_str()).collect();
    assert_eq!(names, vec!["pic.jpg"]);
    assert_eq!(images.items[0].size, Some(5));
    assert!(images.items[0].path.ends_with("pic.jpg"));
    assert!(!images.truncated);

    let audio = library_query_with_provider(&provider, LibraryCollection::Audio)
        .expect("the audio query must succeed");
    assert_eq!(audio.items.len(), 1);
    assert_eq!(audio.items[0].name, "song.mp3");

    // Freshly written files all fall inside the default recent window.
    let recent = library_query_with_provider(&provider, LibraryCollection::Recent)
        .expect("the recent query must succeed");
    assert_eq!(
        recent.items.len(),
        3,
        "recent is temporal, not by extension"
    );
}

#[test]
fn home_activations_include_the_library_collections() {
    let mut app = GuiApp::new().unwrap();
    app.set_roots(vec![
        RootEntry {
            id: RootId::Desktop,
            label: String::from("Desktop"),
            path: Some(String::from("/home/test/Desktop")),
            availability: RootAvailability::Ready,
            capacity_bytes: None,
            free_bytes: None,
            bookmarked: false,
        },
        RootEntry {
            id: RootId::Network,
            label: String::from("Network"),
            path: None,
            availability: RootAvailability::Ready,
            capacity_bytes: None,
            free_bytes: None,
            bookmarked: false,
        },
    ]);

    let activations = app.home_activations();
    assert_eq!(activations[0], HomeActivation::Root(RootId::Desktop));
    assert_eq!(
        activations[1..6],
        [
            HomeActivation::Library(LibraryCollection::Images),
            HomeActivation::Library(LibraryCollection::Audio),
            HomeActivation::Library(LibraryCollection::Videos),
            HomeActivation::Library(LibraryCollection::Documents),
            HomeActivation::Library(LibraryCollection::Recent),
        ],
        "the Library section sits between Primary folders and Network"
    );
    assert_eq!(
        app.home_activation_at(2),
        Some(HomeActivation::Library(LibraryCollection::Audio))
    );
}

#[test]
fn open_item_and_back_roundtrip_through_home_and_directory() {
    // From Home: item opens, Back reopens the collection, Back lands Home.
    let mut app = GuiApp::new().unwrap();
    assert!(app.home_open());
    app.handle_action(GuiAction::OpenLibrary(LibraryCollection::Documents));
    assert_eq!(app.library_open(), Some(LibraryCollection::Documents));
    assert!(app.library_loading() && app.library_stale());
    assert_eq!(app.snapshot_state().status, "Open: Documents");

    assert!(app.set_library_page(
        LibraryCollection::Documents,
        page(
            vec![item(
                "report.pdf",
                "/home/test/Documents/report.pdf",
                LibraryCollection::Documents,
            )],
            false,
        ),
    ));
    assert_eq!(app.library_entries().len(), 1);
    assert!(!app.library_loading());

    app.handle_action(GuiAction::OpenLibraryItem(0));
    assert_eq!(app.library_open(), None);
    assert_eq!(app.snapshot_state().root, "/home/test/Documents/report.pdf");

    app.handle_action(GuiAction::Back);
    assert_eq!(app.library_open(), Some(LibraryCollection::Documents));
    assert!(
        app.library_entries().is_empty(),
        "the view re-queries on show"
    );
    app.handle_action(GuiAction::Back);
    assert!(app.home_open(), "Back from the collection returns to Home");

    // From a directory: Back returns to that directory, not Home.
    let mut app = GuiApp::new().unwrap();
    app.set_root("/home/test").unwrap();
    app.handle_action(GuiAction::OpenLibrary(LibraryCollection::Recent));
    app.handle_action(GuiAction::Back);
    assert_eq!(app.snapshot_state().root, "/home/test");
    assert!(!app.home_open());
    assert_eq!(app.library_open(), None);
}

#[test]
fn late_pages_for_a_left_collection_are_dropped() {
    let mut app = GuiApp::new().unwrap();
    app.handle_action(GuiAction::OpenLibrary(LibraryCollection::Images));
    app.handle_action(GuiAction::OpenLibrary(LibraryCollection::Videos));

    // The Images page lands after the user moved to Videos: dropped.
    assert!(!app.set_library_page(
        LibraryCollection::Images,
        page(
            vec![item("cat.jpg", "/x/cat.jpg", LibraryCollection::Images)],
            false,
        ),
    ));
    assert!(app.library_entries().is_empty());
    assert_eq!(app.snapshot_state().status, "Open: Videos");

    // The current collection's page applies, truncated state distinct.
    assert!(app.set_library_page(
        LibraryCollection::Videos,
        page(
            vec![item("film.mkv", "/x/film.mkv", LibraryCollection::Videos)],
            true,
        ),
    ));
    assert!(app.library_truncated());
    assert_eq!(app.snapshot_state().status, "Showing first 1 items");

    // An error for the showing collection is its own state, not empty.
    assert!(app.set_library_error(LibraryCollection::Videos, "disk gone"));
    assert_eq!(app.library_error(), Some("disk gone"));
    assert_eq!(app.snapshot_state().status, "Cannot load Videos: disk gone");
}
