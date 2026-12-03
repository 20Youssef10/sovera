// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

//! Theme token schema and the bundled base themes.
//!
//! These values are the seed data for both renderers: the GUI maps them onto
//! toolkit globals and the TUI maps them onto its colour capabilities, so the
//! product looks like one application everywhere.

#![forbid(unsafe_code)]

use serde::{Deserialize, Serialize};

/// The colour tokens a renderer needs to paint a window.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThemeTokens {
    /// Window background colour.
    pub bg_primary: String,
    /// Primary body text colour.
    pub fg_primary: String,
    /// Accent colour for selection, focus and links.
    pub accent_primary: String,
}

/// A named theme together with the tokens it applies.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Theme {
    /// Stable identifier, for example `sovera.dark`.
    pub id: String,
    /// Human-readable name shown in the theme picker.
    pub name: String,
    /// Colour tokens applied when the theme is active.
    pub tokens: ThemeTokens,
}

/// Returns the themes shipped inside the binary.
///
/// The order is the order the theme picker should present them in.
pub fn bundled() -> Vec<Theme> {
    vec![
        Theme {
            id: String::from("sovera.dark"),
            name: String::from("Sovera Dark"),
            tokens: ThemeTokens {
                bg_primary: String::from("#14161c"),
                fg_primary: String::from("#e6e9f0"),
                accent_primary: String::from("#5b9dff"),
            },
        },
        Theme {
            id: String::from("sovera.light"),
            name: String::from("Sovera Light"),
            tokens: ThemeTokens {
                bg_primary: String::from("#f7f8fa"),
                fg_primary: String::from("#1b1e26"),
                accent_primary: String::from("#2f6fed"),
            },
        },
    ]
}

#[cfg(test)]
mod tests {
    use super::bundled;
    use std::collections::BTreeSet;

    #[test]
    fn bundled_themes_have_unique_ids() {
        let themes = bundled();
        let ids: BTreeSet<&str> = themes.iter().map(|theme| theme.id.as_str()).collect();

        assert_eq!(themes.len(), 2);
        assert_eq!(ids.len(), themes.len(), "theme ids must be unique");
        assert!(ids.contains("sovera.dark"));
        assert!(ids.contains("sovera.light"));
    }

    #[test]
    fn bundled_tokens_are_hex_colours() {
        for theme in bundled() {
            let id = theme.id.as_str();
            for value in [
                &theme.tokens.bg_primary,
                &theme.tokens.fg_primary,
                &theme.tokens.accent_primary,
            ] {
                assert!(
                    value.starts_with('#') && value.len() == 7,
                    "token {value} in {id} is not a 6-digit hex colour"
                );
            }
        }
    }
}
