//! Background operation: triggers, the settings around them and what the tray needs to know.
//!
//! Everything here is generic over the Tauri runtime and has no desktop integration of its own,
//! so the tests drive it on the mock runtime. The parts that need a real desktop (global
//! shortcuts, launch at login, the tray icon, windows) sit behind the small seams defined here
//! and are implemented in `crate::desktop`.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use das_core::Workflow;
use das_triggers::{EngineLauncher, HotkeyBackend, ManagerOptions, TriggerManager, TriggerStatus};
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, Manager, Runtime};
use tokio::runtime::Handle;
use ts_rs::TS;

use crate::state::AppState;

pub mod commands;
pub mod memory;
pub mod settings;
pub mod tray_model;

use settings::{BackgroundSettings, BackgroundSettingsPatch, SettingsBackend, Stored};

/// Name of the event carrying [`TriggerStatusEvent`] payloads to every window.
pub const TRIGGER_STATUS_EVENT: &str = "trigger-status";

/// Command-line flag that starts the application in the tray, without a window. Launch at login
/// uses it.
pub const BACKGROUND_FLAG: &str = "--background";

/// Whether the command line asks for a start without a window.
pub fn starts_in_background<S: AsRef<str>>(args: impl IntoIterator<Item = S>) -> bool {
    args.into_iter().any(|arg| arg.as_ref() == BACKGROUND_FLAG)
}

/// Whether the process keeps running after its last window was closed. `exit_code` is `None`
/// when the user closed the window and `Some` when the application asked to quit.
pub fn keeps_running(exit_code: Option<i32>, close_to_tray: bool) -> bool {
    exit_code.is_none() && close_to_tray
}

/// Payload of the `trigger-status` event: the state of every trigger of every enabled workflow.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct TriggerStatusEvent {
    /// Whether all automations are paused.
    pub paused: bool,
    pub triggers: Vec<TriggerStatus>,
}

/// Registers the application to start when the user logs in.
pub trait Autostart: Send + Sync + 'static {
    fn is_enabled(&self) -> Result<bool, String>;
    fn set_enabled(&self, enabled: bool) -> Result<(), String>;
}

/// Remembers the choice in memory only. For tests and builds without desktop integration.
#[derive(Default)]
pub struct MemoryAutostart(AtomicBool);

impl Autostart for MemoryAutostart {
    fn is_enabled(&self) -> Result<bool, String> {
        Ok(self.0.load(Ordering::SeqCst))
    }

    fn set_enabled(&self, enabled: bool) -> Result<(), String> {
        self.0.store(enabled, Ordering::SeqCst);
        Ok(())
    }
}

/// The desktop integration the background needs.
pub struct Seams {
    /// Without one, hotkey triggers report that shortcuts are unavailable.
    pub hotkeys: Option<Arc<dyn HotkeyBackend>>,
    pub autostart: Arc<dyn Autostart>,
}

impl Seams {
    /// No desktop integration: for tests.
    pub fn headless() -> Self {
        Self {
            hotkeys: None,
            autostart: Arc::<MemoryAutostart>::default(),
        }
    }
}

/// What changed, for whoever mirrors the background state (the tray).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Change {
    /// The status of a trigger.
    Status,
    /// The set of enabled workflows, or one of their names.
    Workflows,
    Settings,
}

type Listener = Arc<dyn Fn(Change) + Send + Sync>;

/// Managed by Tauri next to [`AppState`].
pub struct Background {
    pub manager: TriggerManager,
    stored: Mutex<Stored>,
    backend: Box<dyn SettingsBackend>,
    autostart: Arc<dyn Autostart>,
    listener: Mutex<Option<Listener>>,
}

impl Background {
    /// Starts the trigger manager and arms the triggers of every enabled workflow.
    pub fn start<R: Runtime>(
        app: &AppHandle<R>,
        handle: &Handle,
        state: &AppState,
        seams: Seams,
    ) -> Result<Self, Box<dyn std::error::Error>> {
        let backend: Box<dyn SettingsBackend> =
            Box::new(settings::StoreSettings(state.store.clone()));
        let stored = backend.load();

        let emitter = app.clone();
        let options = ManagerOptions {
            hotkeys: seams.hotkeys,
            memory: Some(Arc::new(memory::StoreMemory(state.store.clone()))),
            on_change: Some(Arc::new(move || {
                emit_status(&emitter);
                if let Some(background) = emitter.try_state::<Background>() {
                    background.notify(Change::Status);
                }
            })),
            ..ManagerOptions::default()
        };
        let launcher = Arc::new(EngineLauncher::new(state.engine.clone()));
        let manager = TriggerManager::spawn(handle, launcher, options);
        if stored.automations_paused {
            manager.set_paused(true);
        }
        let enabled = state
            .store
            .call_blocking(|db| db.list_enabled_workflows())?;
        manager.replace_all(enabled);

        Ok(Self {
            manager,
            stored: Mutex::new(stored),
            backend,
            autostart: seams.autostart,
            listener: Mutex::new(None),
        })
    }

    /// Sets who is told about changes. There is one listener: the tray.
    pub fn set_listener(&self, listener: impl Fn(Change) + Send + Sync + 'static) {
        *self.listener.lock().expect("listener lock") = Some(Arc::new(listener));
    }

    fn notify(&self, change: Change) {
        let listener = self.listener.lock().expect("listener lock").clone();
        if let Some(listener) = listener {
            listener(change);
        }
    }

    fn stored(&self) -> Stored {
        *self.stored.lock().expect("settings lock")
    }

    pub fn settings(&self) -> BackgroundSettings {
        let stored = self.stored();
        BackgroundSettings {
            // If the OS cannot be asked, the safe answer is "not registered".
            launch_at_login: self.autostart.is_enabled().unwrap_or(false),
            close_to_tray: stored.close_to_tray,
            automations_paused: stored.automations_paused,
        }
    }

    pub fn close_to_tray(&self) -> bool {
        self.stored().close_to_tray
    }

    pub fn is_paused(&self) -> bool {
        self.stored().automations_paused
    }

    /// Applies a change and stores it. Nothing is changed when a step fails.
    pub fn apply(&self, patch: BackgroundSettingsPatch) -> Result<BackgroundSettings, String> {
        if let Some(enabled) = patch.launch_at_login
            && self.autostart.is_enabled().ok() != Some(enabled)
        {
            self.autostart
                .set_enabled(enabled)
                .map_err(|err| format!("Could not change launch at login: {err}"))?;
        }
        let before = self.stored();
        let after = Stored {
            close_to_tray: patch.close_to_tray.unwrap_or(before.close_to_tray),
            automations_paused: patch
                .automations_paused
                .unwrap_or(before.automations_paused),
        };
        if after != before {
            self.backend.save(&after)?;
            *self.stored.lock().expect("settings lock") = after;
            if after.automations_paused != before.automations_paused {
                self.manager.set_paused(after.automations_paused);
            }
        }
        self.notify(Change::Settings);
        Ok(self.settings())
    }

    /// A workflow was saved, enabled or disabled: its triggers follow.
    pub fn workflow_changed(&self, workflow: Workflow) {
        self.manager.set_workflow(workflow);
        self.notify(Change::Workflows);
    }

    /// A workflow was deleted.
    pub fn workflow_removed(&self, workflow_id: &str) {
        self.manager.remove_workflow(workflow_id);
        self.notify(Change::Workflows);
    }

    /// The current state of all triggers, as the `trigger-status` event carries it.
    pub fn status_event(&self) -> TriggerStatusEvent {
        TriggerStatusEvent {
            paused: self.is_paused(),
            triggers: self.manager.status(),
        }
    }
}

/// Sends the trigger statuses to the windows, if there are any. In tray mode this does nothing:
/// there is no webview to serialize for.
pub fn emit_status<R: Runtime>(app: &AppHandle<R>) {
    if app.webview_windows().is_empty() {
        return;
    }
    if let Some(background) = app.try_state::<Background>() {
        let _ = app.emit(TRIGGER_STATUS_EVENT, background.status_event());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_background_flag_suppresses_the_window() {
        assert!(starts_in_background(["app.exe", "--background"]));
        assert!(!starts_in_background(["app.exe"]));
        assert!(!starts_in_background([
            "app.exe",
            "--backgrounds",
            "background"
        ]));
        assert!(!starts_in_background(Vec::<String>::new()));
    }

    #[test]
    fn closing_the_window_keeps_the_app_only_with_close_to_tray() {
        assert!(keeps_running(None, true));
        assert!(!keeps_running(None, false));
        // Quit from the tray menu always quits.
        assert!(!keeps_running(Some(0), true));
    }
}
