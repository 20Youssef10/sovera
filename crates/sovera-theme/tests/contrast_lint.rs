// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

//! WCAG contrast lint for the bundled theme tokens (ADR-0018 D1A).
//!
//! Token API (`sovera_theme::ThemeTokens`): each theme exposes exactly
//! three hex colour tokens — `bg_primary`, `fg_primary` and
//! `accent_primary`. Pairs checked, per bundled theme:
//!
//! | Pair | Role | Minimum ratio |
//! |---|---|---|
//! | `fg_primary` on `bg_primary` | primary body text | 4.5 : 1 (WCAG AA text) |
//! | `accent_primary` on `bg_primary` | accent used for selection, focus and links (large/UI elements) | 3.0 : 1 (WCAG AA large text / UI components) |
//!
//! Ratios are computed with the WCAG 2.x relative-luminance formula.
//! Every pair checked is printed (`CONTRAST theme=... pair=... ratio=...`)
//! so the CI log records the evidence, not just the verdict.

use sovera_theme::bundled;

const TEXT_MINIMUM: f64 = 4.5;
const LARGE_UI_MINIMUM: f64 = 3.0;

/// Parses a `#rrggbb` token into linearised sRGB channels.
fn parse_hex(token: &str) -> (f64, f64, f64) {
    let hex = token.strip_prefix('#').expect("token must be #rrggbb");
    assert_eq!(hex.len(), 6, "token {token:?} must be a 6-digit hex colour");
    let channel = |start: usize| -> f64 {
        let value =
            u8::from_str_radix(&hex[start..start + 2], 16).expect("token channel must be hex");
        let srgb = f64::from(value) / 255.0;
        if srgb <= 0.04045 {
            srgb / 12.92
        } else {
            ((srgb + 0.055) / 1.055).powf(2.4)
        }
    };
    (channel(0), channel(2), channel(4))
}

fn luminance(token: &str) -> f64 {
    let (r, g, b) = parse_hex(token);
    0.2126 * r + 0.7152 * g + 0.0722 * b
}

/// WCAG contrast ratio between a foreground token and a background token.
fn contrast(foreground: &str, background: &str) -> f64 {
    let fg = luminance(foreground);
    let bg = luminance(background);
    let (light, dark) = if fg >= bg { (fg, bg) } else { (bg, fg) };
    (light + 0.05) / (dark + 0.05)
}

#[test]
fn bundled_themes_meet_wcag_contrast_for_checked_pairs() {
    let themes = bundled();
    assert_eq!(
        themes.len(),
        3,
        "expected the dark, light and high-contrast bundled themes"
    );
    assert!(themes.iter().any(|t| t.id == "sovera.dark"));
    assert!(themes.iter().any(|t| t.id == "sovera.light"));
    assert!(themes.iter().any(|t| t.id == "sovera.high-contrast"));

    for theme in &themes {
        let text_ratio = contrast(&theme.tokens.fg_primary, &theme.tokens.bg_primary);
        eprintln!(
            "CONTRAST theme={} pair=fg_primary_on_bg_primary ratio={text_ratio:.2} minimum={TEXT_MINIMUM}",
            theme.id
        );
        assert!(
            text_ratio >= TEXT_MINIMUM,
            "{}: fg_primary on bg_primary is {text_ratio:.2}:1, below the \
             {TEXT_MINIMUM}:1 text minimum",
            theme.id
        );

        let accent_ratio = contrast(&theme.tokens.accent_primary, &theme.tokens.bg_primary);
        eprintln!(
            "CONTRAST theme={} pair=accent_primary_on_bg_primary ratio={accent_ratio:.2} minimum={LARGE_UI_MINIMUM}",
            theme.id
        );
        assert!(
            accent_ratio >= LARGE_UI_MINIMUM,
            "{}: accent_primary on bg_primary is {accent_ratio:.2}:1, below the \
             {LARGE_UI_MINIMUM}:1 large/UI minimum",
            theme.id
        );
    }
}
