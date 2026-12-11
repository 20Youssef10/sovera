// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

//! On-disk user configuration: appearance preferences and behaviour toggles.
//!
//! The document is a single TOML file. Every field has a default, so a
//! partial file is valid and an absent file is not an error: [`load_or_default`]
//! returns [`Config::default`] when the path does not exist. Unknown keys are
//! ignored rather than rejected, so a file written by a newer build still
//! loads in an older one.
//!
//! Writes are not atomic: [`Config::save`] truncates and rewrites the file in
//! place. A crash mid-write can therefore leave a truncated document, which
//! [`load_or_default`] reports as [`ConfigError::Toml`] instead of silently
//! reverting to defaults.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Theme identifier used when the file does not name one.
///
/// `sovera.auto` defers to the platform's light/dark preference.
pub const DEFAULT_THEME: &str = "sovera.auto";

/// Language tag used when the file does not name one.
pub const DEFAULT_LANGUAGE: &str = "en";

/// Default age window, in days, for the library "recent files" view.
///
/// Seven days is the single definition of recent files used by the
/// faces: regular files whose modified time falls inside the window,
/// newest first.
pub const DEFAULT_LIBRARY_RECENT_WINDOW_DAYS: u32 = 7;

/// The complete user configuration document.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// Appearance preferences.
    pub ui: UiConfig,
    /// Toggles that change what file operations do.
    pub behaviour: BehaviourConfig,
}

/// Appearance preferences.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct UiConfig {
    /// Theme identifier, for example `sovera.auto` or a theme package name.
    pub theme: String,
    /// BCP 47 language tag for the interface, for example `en` or `ar`.
    pub language: String,
}

impl Default for UiConfig {
    fn default() -> Self {
        Self {
            theme: DEFAULT_THEME.to_owned(),
            language: DEFAULT_LANGUAGE.to_owned(),
        }
    }
}

/// Toggles that change what file operations do.
///
/// The deletion defaults are the conservative choice: deletions go to the
/// trash, and an operation that cannot use the trash asks before it becomes
/// permanent. The recent-files window defaults to seven days.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct BehaviourConfig {
    /// Send deletions to the platform trash instead of removing them.
    pub trash_by_default: bool,
    /// Ask the user before an irreversible deletion.
    pub confirm_permanent_delete: bool,
    /// Age window, in days, for the library "recent files" view.
    #[serde(default = "default_library_recent_window_days")]
    pub library_recent_window_days: u32,
}

fn default_library_recent_window_days() -> u32 {
    DEFAULT_LIBRARY_RECENT_WINDOW_DAYS
}

impl Default for BehaviourConfig {
    fn default() -> Self {
        Self {
            trash_by_default: true,
            confirm_permanent_delete: true,
            library_recent_window_days: DEFAULT_LIBRARY_RECENT_WINDOW_DAYS,
        }
    }
}

/// Errors produced while reading or writing the configuration file.
#[derive(Debug, Error)]
pub enum ConfigError {
    /// The file could not be read or written, with a human-readable cause.
    #[error("config I/O error: {0}")]
    Io(String),
    /// The file is not valid TOML for [`Config`].
    #[error("invalid config TOML: {0}")]
    Toml(String),
}

impl Config {
    /// Writes the configuration to `path` as pretty-printed TOML.
    ///
    /// Missing parent directories are created, so the first save on a fresh
    /// install succeeds without a separate setup step.
    ///
    /// # Errors
    ///
    /// Returns [`ConfigError::Io`] when the parent directory cannot be created
    /// or the file cannot be written, and [`ConfigError::Toml`] when the
    /// document cannot be serialised.
    pub fn save(&self, path: &Path) -> Result<(), ConfigError> {
        if let Some(parent) = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
        {
            std::fs::create_dir_all(parent).map_err(|err| ConfigError::Io(err.to_string()))?;
        }
        let text =
            toml::to_string_pretty(self).map_err(|err| ConfigError::Toml(err.to_string()))?;
        std::fs::write(path, text).map_err(|err| ConfigError::Io(err.to_string()))
    }
}

/// Loads the configuration at `path`, falling back to the defaults.
///
/// A missing file is not an error: first run and a user who deleted the file
/// both land on [`Config::default`]. Any other read failure is reported, so a
/// permissions problem is never mistaken for "no configuration yet".
///
/// # Errors
///
/// Returns [`ConfigError::Toml`] when the file exists but does not parse, and
/// [`ConfigError::Io`] when it exists but cannot be read.
pub fn load_or_default(path: &Path) -> Result<Config, ConfigError> {
    match std::fs::read_to_string(path) {
        Ok(text) => toml::from_str(&text).map_err(|err| ConfigError::Toml(err.to_string())),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(Config::default()),
        Err(err) => Err(ConfigError::Io(err.to_string())),
    }
}

/// Returns the default location of the configuration file.
///
/// Resolution order:
///
/// 1. `SOVERA_CONFIG_DIR`, used verbatim as the directory holding
///    `config.toml`. This is the hook for tests, portable installs and
///    sandboxed runs.
/// 2. The platform configuration directory plus `sovera/config.toml`, for
///    example `~/.config/sovera/config.toml` on Linux.
/// 3. `./.sovera/config.toml` when the platform exposes no configuration
///    directory, so the faces still have a writable location.
pub fn default_path() -> PathBuf {
    if let Some(dir) = std::env::var_os("SOVERA_CONFIG_DIR") {
        return PathBuf::from(dir).join("config.toml");
    }
    match dirs::config_dir() {
        Some(dir) => dir.join("sovera").join("config.toml"),
        None => PathBuf::from(".sovera").join("config.toml"),
    }
}

#[cfg(test)]
mod tests {
    use super::{BehaviourConfig, Config, ConfigError, DEFAULT_LANGUAGE, DEFAULT_THEME, UiConfig};

    #[test]
    fn missing_file_yields_defaults() {
        let dir = tempfile::tempdir().expect("create temp dir");
        let path = dir.path().join("absent.toml");

        let config = super::load_or_default(&path).expect("load missing config");

        assert_eq!(config, Config::default());
        assert_eq!(config.ui.theme, DEFAULT_THEME);
        assert_eq!(config.ui.language, DEFAULT_LANGUAGE);
        assert!(config.behaviour.trash_by_default);
        assert!(config.behaviour.confirm_permanent_delete);
        assert_eq!(config.behaviour.library_recent_window_days, 7);
    }

    #[test]
    fn save_then_load_round_trips() {
        let dir = tempfile::tempdir().expect("create temp dir");
        // A nested path also proves the parent directories are created.
        let path = dir.path().join("nested").join("config.toml");
        let config = Config {
            ui: UiConfig {
                theme: "sovera.dark".to_owned(),
                language: "ar".to_owned(),
            },
            behaviour: BehaviourConfig {
                trash_by_default: false,
                confirm_permanent_delete: false,
                library_recent_window_days: 30,
            },
        };

        config.save(&path).expect("save config");
        let loaded = super::load_or_default(&path).expect("load config");

        assert_eq!(loaded, config);
    }

    #[test]
    fn partial_file_fills_remaining_defaults() {
        let dir = tempfile::tempdir().expect("create temp dir");
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "[ui]\ntheme = \"sovera.light\"\n").expect("write config");

        let config = super::load_or_default(&path).expect("load partial config");

        assert_eq!(config.ui.theme, "sovera.light");
        assert_eq!(config.ui.language, DEFAULT_LANGUAGE);
        assert_eq!(config.behaviour, BehaviourConfig::default());
    }

    #[test]
    fn old_behaviour_file_without_recent_window_uses_default() {
        let dir = tempfile::tempdir().expect("create temp dir");
        let path = dir.path().join("config.toml");
        // A file written before `library_recent_window_days` existed:
        // the missing field must fill from the default, not fail.
        std::fs::write(&path, "[behaviour]\ntrash_by_default = false\n").expect("write config");

        let config = super::load_or_default(&path).expect("load old config");

        assert!(!config.behaviour.trash_by_default);
        assert!(config.behaviour.confirm_permanent_delete);
        assert_eq!(config.behaviour.library_recent_window_days, 7);
    }

    #[test]
    fn invalid_toml_is_reported() {
        let dir = tempfile::tempdir().expect("create temp dir");
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "[ui\ntheme = ").expect("write broken config");

        let result = super::load_or_default(&path);

        assert!(
            matches!(result, Err(ConfigError::Toml(_))),
            "expected a TOML error, got {result:?}"
        );
    }
}
