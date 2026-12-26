//! The settings of background operation, and where they are kept.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use ts_rs::TS;

/// How the application behaves when no window is open.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct BackgroundSettings {
    /// Start with the computer, in the tray and without a window. Read from the operating
    /// system each time, so it is right even if the entry was removed by hand.
    pub launch_at_login: bool,
    /// Closing the window keeps the application (and its triggers) running in the tray.
    pub close_to_tray: bool,
    /// No trigger starts a run while this is set. Manual runs still work.
    pub automations_paused: bool,
}

/// A change to [`BackgroundSettings`]; fields left out stay as they are.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct BackgroundSettingsPatch {
    #[serde(default)]
    #[ts(optional)]
    pub launch_at_login: Option<bool>,
    #[serde(default)]
    #[ts(optional)]
    pub close_to_tray: Option<bool>,
    #[serde(default)]
    #[ts(optional)]
    pub automations_paused: Option<bool>,
}

/// The part of the settings this application stores itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Stored {
    pub close_to_tray: bool,
    pub automations_paused: bool,
}

impl Default for Stored {
    fn default() -> Self {
        Self {
            close_to_tray: true,
            automations_paused: false,
        }
    }
}

/// Where [`Stored`] is kept: one small text document.
pub trait SettingsBackend: Send + Sync + 'static {
    /// The stored text, or `None` if nothing was stored yet or it cannot be read.
    fn read(&self) -> Option<String>;
    fn write(&self, text: &str) -> Result<(), String>;
}

/// A JSON file in the application's configuration folder.
pub struct SettingsFile {
    path: PathBuf,
}

/// File name of the background settings inside the configuration folder.
pub const SETTINGS_FILE: &str = "background.json";

impl SettingsFile {
    pub fn in_dir(dir: &Path) -> Self {
        Self {
            path: dir.join(SETTINGS_FILE),
        }
    }
}

impl SettingsBackend for SettingsFile {
    fn read(&self) -> Option<String> {
        std::fs::read_to_string(&self.path).ok()
    }

    fn write(&self, text: &str) -> Result<(), String> {
        let failed = |err: std::io::Error| format!("cannot save {}: {err}", self.path.display());
        if let Some(dir) = self.path.parent() {
            std::fs::create_dir_all(dir).map_err(failed)?;
        }
        // Written beside the file and moved into place, so a crash never leaves half a file.
        let temporary = self.path.with_extension("json.tmp");
        std::fs::write(&temporary, text).map_err(failed)?;
        std::fs::rename(&temporary, &self.path).map_err(failed)
    }
}

/// Reads the stored settings. Anything missing or unreadable falls back to the defaults.
pub fn load(backend: &dyn SettingsBackend) -> Stored {
    backend
        .read()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

pub fn save(backend: &dyn SettingsBackend, stored: &Stored) -> Result<(), String> {
    let text = serde_json::to_string_pretty(stored).map_err(|err| err.to_string())?;
    backend.write(&text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_keep_the_app_in_the_tray_and_automations_running() {
        let dir = std::env::temp_dir().join(format!("das-settings-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let file = SettingsFile::in_dir(&dir.join("nested"));
        assert_eq!(
            load(&file),
            Stored {
                close_to_tray: true,
                automations_paused: false
            }
        );

        let changed = Stored {
            close_to_tray: false,
            automations_paused: true,
        };
        save(&file, &changed).expect("saves, creating the folder");
        assert_eq!(load(&file), changed);
        assert!(!dir.join("nested").join("background.json.tmp").exists());

        // A damaged file, or one from a build with fewer settings, never stops the app.
        std::fs::write(dir.join("nested").join(SETTINGS_FILE), "{ not json").unwrap();
        assert_eq!(load(&file), Stored::default());
        std::fs::write(
            dir.join("nested").join(SETTINGS_FILE),
            r#"{"automations_paused":true}"#,
        )
        .unwrap();
        assert_eq!(
            load(&file),
            Stored {
                close_to_tray: true,
                automations_paused: true
            }
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
