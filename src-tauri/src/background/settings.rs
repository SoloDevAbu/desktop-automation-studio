//! The settings of background operation, and where they are kept.

use das_store::Store;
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

/// Where [`Stored`] is kept.
pub trait SettingsBackend: Send + Sync + 'static {
    /// The stored settings. Anything missing or unreadable falls back to the defaults.
    fn load(&self) -> Stored;
    fn save(&self, stored: &Stored) -> Result<(), String>;
}

/// Key of the background settings in the `settings` table of the database.
pub const SETTINGS_KEY: &str = "background";

/// The `settings` table of the application's database: one JSON value under [`SETTINGS_KEY`].
pub struct StoreSettings(pub Store);

impl SettingsBackend for StoreSettings {
    fn load(&self) -> Stored {
        self.0
            .call_blocking(|db| db.setting::<Stored>(SETTINGS_KEY))
            .ok()
            .flatten()
            .unwrap_or_default()
    }

    fn save(&self, stored: &Stored) -> Result<(), String> {
        self.0
            .call_blocking(|db| db.set_setting(SETTINGS_KEY, stored))
            .map_err(|err| format!("cannot save the settings: {err}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_keep_the_app_in_the_tray_and_automations_running() {
        let store = Store::open_in_memory().expect("opens");
        let settings = StoreSettings(store.clone());
        assert_eq!(
            settings.load(),
            Stored {
                close_to_tray: true,
                automations_paused: false
            }
        );

        let changed = Stored {
            close_to_tray: false,
            automations_paused: true,
        };
        settings.save(&changed).expect("saves");
        assert_eq!(settings.load(), changed);

        // A damaged value, or one from a build with fewer settings, never stops the app.
        store
            .call_blocking(|db| db.set_setting(SETTINGS_KEY, &"not settings"))
            .expect("writes");
        assert_eq!(settings.load(), Stored::default());
        store
            .call_blocking(|db| {
                db.set_setting(
                    SETTINGS_KEY,
                    &serde_json::json!({ "automations_paused": true }),
                )
            })
            .expect("writes");
        assert_eq!(
            settings.load(),
            Stored {
                close_to_tray: true,
                automations_paused: true
            }
        );
    }
}
