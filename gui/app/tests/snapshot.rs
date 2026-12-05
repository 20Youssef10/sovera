// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

#![cfg(feature = "gui")]

//! Pixel-independent `GuiSnapshot` signatures for the four M3 token states.
//!
//! Inline snapshots are assertions about state, not rendered pixels: the headless
//! Slint backend performs no rasterisation, and `GuiSnapshot` exposes only
//! fields we can predict from the actions we send. `root` and `status` are
//! environment-dependent (temp paths, localised item counts) and are therefore
//! elided from the signature and checked semantically instead. Tab and
//! selection indices are recorded as signed deltas from the state observed
//! immediately after `GuiApp::new()`, so the signature is stable across CI
//! hosts and across implementation choices for the initial tab count.
//!
//! ADR-0015 fixes the mapping under test: light is the default face with
//! `pro = false`, dark is the Pro face with `pro = true`, high contrast is a
//! theme rather than a layout, and RTL is an independent flag.

use std::cmp::Ordering;

use sovera_gui::{GuiApp, GuiSnapshot};

/// Canonical light theme id from `sovera-theme`.
const LIGHT: &str = "sovera.light";
/// Canonical dark/Pro theme id from `sovera-theme`.
const DARK: &str = "sovera.dark";
/// Candidate ids for the bundled high-contrast theme.
///
/// The id is not yet frozen in `sovera-theme::bundled()`; accepting the common
/// spellings keeps this gate about behaviour rather than spelling. The
/// signature itself always reports the canonical `high-contrast` class.
const HIGH_CONTRAST_IDS: &[&str] = &[
    "sovera.high-contrast",
    "sovera.contrast",
    "sovera.highcontrast",
    "sovera.hc",
    "sovera.accessible",
    "high-contrast",
];

/// Maps a theme id onto the stable appearance class used in signatures.
///
/// An empty id is treated as the implicit light default. Unknown ids are
/// reported as `other` so a silently ignored `set_theme` is visible in a diff.
fn theme_class(id: &str) -> &'static str {
    let lowered = id.to_ascii_lowercase();
    if lowered.contains("contrast") || lowered.contains("accessible") || lowered.ends_with(".hc") {
        "high-contrast"
    } else if lowered.contains("dark") {
        "dark"
    } else if lowered.is_empty() || lowered.contains("light") {
        "light"
    } else {
        "other"
    }
}

/// Formats a change relative to a baseline as `+N`, `-N` or `0`.
fn delta(current: usize, base: usize) -> String {
    match current.cmp(&base) {
        Ordering::Equal => "0".to_owned(),
        Ordering::Greater => format!("+{}", current - base),
        Ordering::Less => format!("-{}", base - current),
    }
}

/// Renders a deterministic, seven-field textual signature of a snapshot.
///
/// `root` and `status` appear as `<elided>` markers so every field in the
/// agreed API is represented while only portable values reach the snapshot.
fn signature(base: &GuiSnapshot, current: &GuiSnapshot) -> String {
    format!(
        "theme_class: {theme}\npro: {pro}\nrtl: {rtl}\nroot: <elided>\ntab_count_delta: {tabs}\nselected_delta: {selected}\nstatus: <elided>\n",
        theme = theme_class(&current.theme),
        pro = current.pro,
        rtl = current.rtl,
        tabs = delta(current.tab_count, base.tab_count),
        selected = delta(current.selected, base.selected),
    )
}

/// Asserts the theme/pro token mapping required by ADR-0015.
fn assert_mapping(snapshot: &GuiSnapshot, class: &str, pro: bool) {
    assert_eq!(
        theme_class(&snapshot.theme),
        class,
        "theme '{}' must map to class '{class}'",
        snapshot.theme
    );
    assert_eq!(
        snapshot.pro, pro,
        "theme '{}' must set pro={pro}",
        snapshot.theme
    );
}

#[test]
fn default_light_snapshot_has_a_stable_signature() {
    let app = GuiApp::new().unwrap();
    let base = app.snapshot_state();
    let snapshot = app.snapshot_state();

    assert_mapping(&snapshot, "light", false);
    assert!(!snapshot.rtl, "RTL must be off by default");

    insta::assert_snapshot!(signature(&base, &snapshot).as_str(), @r###"
theme_class: light
pro: false
rtl: false
root: <elided>
tab_count_delta: 0
selected_delta: 0
status: <elided>
"###);
}

#[test]
fn dark_theme_snapshot_enables_pro() {
    let mut app = GuiApp::new().unwrap();
    let base = app.snapshot_state();

    // The dark Pro face is entered with F8 / `TogglePro`: that single verb
    // flips `pro` and switches the theme id to the dark default (ADR-0015).
    app.toggle_pro();
    let snapshot = app.snapshot_state();

    assert_mapping(&snapshot, "dark", true);
    assert_eq!(
        snapshot.theme, DARK,
        "the Pro face must use the dark theme id"
    );

    insta::assert_snapshot!(signature(&base, &snapshot).as_str(), @r###"
theme_class: dark
pro: true
rtl: false
root: <elided>
tab_count_delta: 0
selected_delta: 0
status: <elided>
"###);
}

#[test]
fn rtl_flag_flips_both_ways_without_touching_theme() {
    let mut app = GuiApp::new().unwrap();
    let base = app.snapshot_state();
    assert!(!base.rtl);

    app.set_rtl(true);
    let enabled = app.snapshot_state();
    assert!(enabled.rtl);
    assert_mapping(&enabled, "light", false);

    insta::assert_snapshot!(signature(&base, &enabled).as_str(), @r###"
theme_class: light
pro: false
rtl: true
root: <elided>
tab_count_delta: 0
selected_delta: 0
status: <elided>
"###);

    app.set_rtl(false);
    let disabled = app.snapshot_state();
    assert!(!disabled.rtl);
    assert_mapping(&disabled, "light", false);

    insta::assert_snapshot!(signature(&base, &disabled).as_str(), @r###"
theme_class: light
pro: false
rtl: false
root: <elided>
tab_count_delta: 0
selected_delta: 0
status: <elided>
"###);
}

#[test]
fn high_contrast_theme_has_a_stable_signature() {
    let mut app = GuiApp::new().unwrap();
    let base = app.snapshot_state();

    let mut accepted = None;
    for id in HIGH_CONTRAST_IDS {
        app.set_theme(id);
        if theme_class(&app.snapshot_state().theme) == "high-contrast" {
            accepted = Some(*id);
            break;
        }
        // Restore the default before trying the next candidate so a rejected
        // id cannot leak into the following attempt.
        app.set_theme(LIGHT);
    }

    assert!(
        accepted.is_some(),
        "no high-contrast theme id was recognised; tried {HIGH_CONTRAST_IDS:?}"
    );
    let snapshot = app.snapshot_state();
    assert_eq!(theme_class(&snapshot.theme), "high-contrast");
    assert!(
        !snapshot.pro,
        "high contrast is a theme, not the Pro layout (ADR-0015)"
    );

    insta::assert_snapshot!(signature(&base, &snapshot).as_str(), @r###"
theme_class: high-contrast
pro: false
rtl: false
root: <elided>
tab_count_delta: 0
selected_delta: 0
status: <elided>
"###);
}

#[test]
fn theme_ids_map_to_pro_and_rtl_flags() {
    let mut app = GuiApp::new().unwrap();

    app.set_theme(LIGHT);
    let light = app.snapshot_state();
    assert_mapping(&light, "light", false);
    assert!(!light.rtl, "light must not imply RTL");

    app.toggle_pro();
    let dark = app.snapshot_state();
    assert_mapping(&dark, "dark", true);
    assert!(!dark.rtl, "dark must not imply RTL");

    app.set_rtl(true);
    let dark_rtl = app.snapshot_state();
    assert_mapping(&dark_rtl, "dark", true);
    assert!(dark_rtl.rtl, "RTL must be independent of the face");

    app.toggle_pro();
    let light_rtl = app.snapshot_state();
    assert_mapping(&light_rtl, "light", false);
    assert!(light_rtl.rtl, "changing face must not reset the RTL flag");

    app.set_rtl(false);
    let light_ltr = app.snapshot_state();
    assert_mapping(&light_ltr, "light", false);
    assert!(!light_ltr.rtl);
}
