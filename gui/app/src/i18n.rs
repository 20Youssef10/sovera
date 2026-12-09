// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

//! GUI localisation entry point (ADR-0018 D1C).
//!
//! Strings in `ui/app.slint` are externalised with `@tr(...)` and bundled
//! into the binary at build time from `locales/<lang>/LC_MESSAGES/
//! sovera-gui.po` (see `build.rs`). Runtime selection uses Slint 1.19's
//! bundled-translation API, `slint::select_bundled_translation`, which
//! exists in 1.19.1 and must be called **after the first component has
//! been created** — `run_gui` therefore applies the locale immediately
//! after `create_ui()`. (Verified against docs.rs slint/slint-build
//! 1.19.1 and the Slint translations guide; Context7 had no indexed
//! 1.19 docs, so the versioned docs.rs pages were used.)
//!
//! Spike outcome (ADR-0018 D1C): runtime switching **is** available in
//! Slint 1.19 bundled mode, so no build-time `SOVERA_GUI_LANG` fallback
//! is needed; `build.rs` always bundles when the `locales/` directory is
//! present and falls back to a plain compile (English msgids) when it is
//! absent. `apply_locale` then returns [`I18nError::Unsupported`] and
//! callers log and continue in English — selection never panics.

use std::fmt;

/// Locales shipped in `locales/`, as catalogue folder names.
pub const SUPPORTED_LOCALES: &[&str] = &["en", "de", "fr", "es", "zh-CN"];

/// Errors returned by [`apply_locale`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum I18nError {
    /// Bundled translation selection is unavailable in this build (no
    /// bundled catalogues compiled in, the locale is not shipped, or no
    /// component exists yet). English msgids remain in effect.
    Unsupported(String),
}

impl fmt::Display for I18nError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unsupported(detail) => write!(f, "unsupported locale: {detail}"),
        }
    }
}

impl std::error::Error for I18nError {}

/// Selects the bundled translation catalogue for `lang`.
///
/// `lang` may be a raw locale value (`de_DE.UTF-8`, `zh_CN`, …); it is
/// normalised by [`parse_locale_env`] first, so callers may pass either an
/// already-resolved catalogue name or a raw environment value.
///
/// Must be called after the first Slint component exists (Slint requires
/// this ordering in bundled mode).
///
/// # Errors
///
/// Returns [`I18nError::Unsupported`] when selection fails — notably when
/// the binary was compiled without bundled translations (absent
/// `locales/` directory at build time) or when no component exists yet.
pub fn apply_locale(lang: &str) -> Result<(), I18nError> {
    let normalized = parse_locale_env(Some(lang));
    slint::select_bundled_translation(&normalized).map_err(|_| {
        I18nError::Unsupported(format!(
            "bundled translation '{normalized}' unavailable \
             (compiled without bundled translations, unsupported locale, \
             or called before first component)"
        ))
    })
}

/// Resolves the startup locale: `$SOVERA_GUI_LANG` when set and non-empty,
/// else `$LANG`, else `"en"`. Pure apart from reading the two variables.
pub fn resolve_locale() -> String {
    if let Ok(value) = std::env::var("SOVERA_GUI_LANG")
        && !value.trim().is_empty()
    {
        return parse_locale_env(Some(&value));
    }
    match std::env::var("LANG") {
        Ok(value) => parse_locale_env(Some(&value)),
        Err(_) => "en".to_owned(),
    }
}

/// Normalises a raw locale string to a bundled catalogue name.
///
/// Strips encoding/modifier suffixes (`.UTF-8`, `@euro`), unifies `-`/`_`
/// separators (`zh_CN` → `zh-CN`), maps the shipped languages to their
/// catalogue folders (`en_US` → `en`, any `zh*` → `zh-CN` — the only
/// Chinese catalogue shipped), and passes unknown tags through normalised
/// (`pt_BR` → `pt-BR`) so [`apply_locale`] can report them unsupported.
/// Empty, `C` and `POSIX` values map to `"en"`.
pub fn parse_locale_env(raw: Option<&str>) -> String {
    let Some(raw) = raw else {
        return "en".to_owned();
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed == "C" || trimmed == "POSIX" {
        return "en".to_owned();
    }
    let base = trimmed.split('.').next().unwrap_or("");
    let base = base.split('@').next().unwrap_or("").trim();
    if base.is_empty() {
        return "en".to_owned();
    }
    let hyphenated = base.replace('_', "-");
    let mut parts = hyphenated.split('-');
    let language = parts.next().unwrap_or("").to_ascii_lowercase();
    let region = parts
        .next()
        .filter(|region| !region.is_empty())
        .map(str::to_ascii_uppercase);
    let normalized = match &region {
        Some(region) => format!("{language}-{region}"),
        None => language.clone(),
    };
    match language.as_str() {
        "en" => "en".to_owned(),
        "de" => "de".to_owned(),
        "fr" => "fr".to_owned(),
        "es" => "es".to_owned(),
        // Only one Chinese catalogue ships; every zh variant maps to it.
        "zh" => "zh-CN".to_owned(),
        _ => normalized,
    }
}

#[cfg(test)]
mod tests {
    use super::parse_locale_env;

    #[test]
    fn alias_and_suffix_parsing() {
        let cases = [
            (None, "en"),
            (Some(""), "en"),
            (Some("   "), "en"),
            (Some("C"), "en"),
            (Some("POSIX"), "en"),
            (Some("en"), "en"),
            (Some("en_US.UTF-8"), "en"),
            (Some("en_GB"), "en"),
            (Some("de_DE.UTF-8"), "de"),
            (Some("de"), "de"),
            (Some("fr_FR"), "fr"),
            (Some("es_ES@euro"), "es"),
            (Some("zh"), "zh-CN"),
            (Some("zh_CN.UTF-8"), "zh-CN"),
            (Some("zh-SG"), "zh-CN"),
            (Some("zh_Hans_CN"), "zh-CN"),
            (Some("  de  "), "de"),
            // Unknown tags pass through normalised for apply_locale to reject.
            (Some("pt_BR"), "pt-BR"),
            (Some("ja_JP.UTF-8"), "ja-JP"),
        ];
        for (raw, expected) in cases {
            assert_eq!(parse_locale_env(raw), expected, "raw={raw:?}");
        }
    }
}
