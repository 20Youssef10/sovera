// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

//! Compiles the declarative shell. `slint::include_modules!()` in `src/lib.rs`
//! consumes the generated code.
//!
//! Localisation (ADR-0018 D1C): when `locales/` exists next to this crate,
//! translations are bundled from `locales/<lang>/LC_MESSAGES/sovera-gui.po`
//! (gettext format) and the default translation context is disabled, so
//! catalogues key on msgid alone. The English catalogue's msgstrs equal the
//! msgids, so default rendering is unchanged. When `locales/` is absent the
//! build falls back to a plain compile (English msgids, no catalogues) —
//! `src/i18n.rs::apply_locale` then reports Unsupported and the face logs
//! and continues in English. Locale *selection* is a runtime concern
//! (`slint::select_bundled_translation`), so no build-time env is read.

fn main() {
    println!("cargo:rerun-if-changed=ui/app.slint");
    println!("cargo:rerun-if-changed=locales");
    println!("cargo:rerun-if-env-changed=SOVERA_GUI_LANG");

    let result = if std::path::Path::new("locales").is_dir() {
        let config = slint_build::CompilerConfiguration::new()
            .with_bundled_translations("locales")
            .with_default_translation_context(slint_build::DefaultTranslationContext::None);
        slint_build::compile_with_config("ui/app.slint", config)
    } else {
        slint_build::compile("ui/app.slint")
    };

    match result {
        Ok(()) => {}
        Err(error) => {
            eprintln!("sovera-gui: failed to compile ui/app.slint: {error}");
            std::process::exit(1);
        }
    }
}
