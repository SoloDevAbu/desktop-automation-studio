//! Desktop integration: the tray icon, the window's life cycle, single instance, launch at login
//! and global shortcuts. This is the only module that needs a real desktop, so it holds no
//! logic of its own: decisions are made in `crate::background`, which the tests cover.
//!
//! # Tray mode
//!
//! Closing the window destroys it, webview included, so the WebView processes exit and only
//! this process stays, with the triggers armed. Opening it again builds a new window. With
//! `--background` (how launch at login starts the app) no window is created at all.

use std::collections::HashMap;
use std::str::FromStr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use das_core::TriggerInfo;
use das_triggers::HotkeyBackend;
use serde_json::Value;
use tauri::menu::{Menu, MenuBuilder, MenuItemBuilder};
use tauri::plugin::TauriPlugin;
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Manager, RunEvent, WebviewWindowBuilder, Wry};
use tauri_plugin_autostart::ManagerExt as _;
use tauri_plugin_global_shortcut::{GlobalShortcutExt as _, Shortcut, ShortcutState};
use tokio::runtime::Handle;

use crate::background::tray_model::{MenuAction, TrayModel, tray_model};
use crate::background::{
    Autostart, BACKGROUND_FLAG, Background, Change, Seams, emit_status, keeps_running,
    settings::BackgroundSettingsPatch, starts_in_background,
};
use crate::state::AppState;

const MAIN_WINDOW: &str = "main";
const TRAY_ID: &str = "main";
/// How long quitting waits for cancelled runs to wind down and be written to history.
const SHUTDOWN_PATIENCE: Duration = Duration::from_secs(3);

/// Global shortcuts through `tauri-plugin-global-shortcut`.
struct PluginHotkeys {
    app: AppHandle,
    /// Registered shortcut id → the accelerator text the trigger manager knows it by.
    by_id: Mutex<HashMap<u32, String>>,
}

impl PluginHotkeys {
    fn parse(accelerator: &str) -> Result<Shortcut, String> {
        Shortcut::from_str(accelerator)
            .map_err(|err| format!("`{accelerator}` is not a usable shortcut: {err}"))
    }

    fn pressed(&self, shortcut: &Shortcut) {
        let accelerator = self
            .by_id
            .lock()
            .expect("hotkey lock")
            .get(&shortcut.id())
            .cloned();
        if let (Some(accelerator), Some(background)) =
            (accelerator, self.app.try_state::<Background>())
        {
            background.manager.hotkey_pressed(&accelerator);
        }
    }
}

impl HotkeyBackend for PluginHotkeys {
    // Called on the trigger manager's task. The plugin hands the work to the main thread and
    // waits for it, so the main thread must never wait for the trigger manager in turn.
    fn register(&self, accelerator: &str) -> Result<(), String> {
        let shortcut = Self::parse(accelerator)?;
        self.app
            .global_shortcut()
            .register(shortcut)
            .map_err(|err| {
                format!(
                    "Could not register {accelerator}; it is probably used by another application \
                 ({err})"
                )
            })?;
        self.by_id
            .lock()
            .expect("hotkey lock")
            .insert(shortcut.id(), accelerator.to_owned());
        Ok(())
    }

    fn unregister(&self, accelerator: &str) {
        if let Ok(shortcut) = Self::parse(accelerator) {
            let _ = self.app.global_shortcut().unregister(shortcut);
            self.by_id
                .lock()
                .expect("hotkey lock")
                .remove(&shortcut.id());
        }
    }
}

/// Launch at login through `tauri-plugin-autostart`.
struct PluginAutostart(AppHandle);

impl Autostart for PluginAutostart {
    fn is_enabled(&self) -> Result<bool, String> {
        self.0
            .autolaunch()
            .is_enabled()
            .map_err(|err| err.to_string())
    }

    fn set_enabled(&self, enabled: bool) -> Result<(), String> {
        let autolaunch = self.0.autolaunch();
        let result = if enabled {
            autolaunch.enable()
        } else {
            autolaunch.disable()
        };
        result.map_err(|err| err.to_string())
    }
}

/// The plugins of the desktop build, in the order they must be registered: single instance
/// first, so a second launch stops before it sets anything else up.
pub fn plugins(builder: tauri::Builder<Wry>) -> tauri::Builder<Wry> {
    builder
        .plugin(tauri_plugin_single_instance::init(|app, args, _cwd| {
            second_launch(app, &args);
        }))
        .plugin(tauri_plugin_autostart::init(
            tauri_plugin_autostart::MacosLauncher::LaunchAgent,
            Some(vec![BACKGROUND_FLAG]),
        ))
        .plugin(hotkey_plugin())
}

fn hotkey_plugin() -> TauriPlugin<Wry> {
    tauri_plugin_global_shortcut::Builder::new()
        .with_handler(|app, shortcut, event| {
            if event.state == ShortcutState::Pressed
                && let Some(hotkeys) = app.try_state::<Arc<PluginHotkeys>>()
            {
                hotkeys.pressed(shortcut);
            }
        })
        .build()
}

/// Another copy of the application was started: bring this one forward instead, unless that
/// launch was itself a background start.
fn second_launch(app: &AppHandle, args: &[String]) {
    if starts_in_background(args) {
        return;
    }
    show_main_window(app);
}

/// Tauri's setup hook for the desktop build.
pub fn setup(
    app: &mut tauri::App,
    handle: &Handle,
    in_background: bool,
    data_dir: Option<std::path::PathBuf>,
) -> Result<(), Box<dyn std::error::Error>> {
    let app = app.handle();
    let hotkeys = Arc::new(PluginHotkeys {
        app: app.clone(),
        by_id: Mutex::new(HashMap::new()),
    });
    app.manage(hotkeys.clone());
    let seams = Seams {
        hotkeys: Some(hotkeys),
        autostart: Arc::new(PluginAutostart(app.clone())),
    };
    crate::init_with(app, handle, data_dir, seams)?;

    app.manage(Tray::default());
    if let Err(err) = create_tray(app) {
        // Linux desktops without a tray: the app still runs, and starting it a second time
        // brings the window back.
        eprintln!("the tray icon is not available: {err}");
    }
    let listener = app.clone();
    app.state::<Background>()
        .set_listener(move |change| match change {
            Change::Workflows => refresh_tray_workflows(&listener),
            Change::Status | Change::Settings => refresh_tray(&listener),
        });
    refresh_tray_workflows(app);

    if !in_background {
        show_main_window(app);
    }
    Ok(())
}

/// Shows the main window, creating it if it was closed. Callable from any thread.
///
/// The window is never built on the thread that asks: the tray and its menu call this from
/// inside an event handler on the event loop, and building a webview there can deadlock on
/// Windows (WebView2 waits for the very loop that is waiting for it).
pub fn show_main_window(app: &AppHandle) {
    if focus_main_window(app) {
        return;
    }
    let app = app.clone();
    std::thread::spawn(move || create_main_window(&app));
}

/// Brings the main window forward. False if there is none.
fn focus_main_window(app: &AppHandle) -> bool {
    let Some(window) = app.get_webview_window(MAIN_WINDOW) else {
        return false;
    };
    let _ = window.unminimize();
    let _ = window.show();
    let _ = window.set_focus();
    true
}

fn create_main_window(app: &AppHandle) {
    let Some(config) = app
        .config()
        .app
        .windows
        .iter()
        .find(|window| window.label == MAIN_WINDOW)
    else {
        return;
    };
    match WebviewWindowBuilder::from_config(app, config).and_then(|builder| builder.build()) {
        Ok(window) => {
            let _ = window.set_focus();
        }
        // Asked twice in quick succession: the first request made it.
        Err(_) if focus_main_window(app) => {}
        Err(err) => eprintln!("cannot open the window: {err}"),
    }
}

/// Handles the application's run events: staying alive in the tray and shutting down cleanly.
pub fn on_run_event(app: &AppHandle, event: RunEvent) {
    match event {
        RunEvent::ExitRequested { code, api, .. } => {
            let close_to_tray = app
                .try_state::<Background>()
                .is_none_or(|background| background.close_to_tray());
            if keeps_running(code, close_to_tray) {
                // The window is gone; this process stays for the triggers.
                api.prevent_exit();
            }
        }
        RunEvent::Exit => shutdown(app),
        #[cfg(target_os = "macos")]
        RunEvent::Reopen { .. } => show_main_window(app),
        _ => {}
    }
}

/// Stops the triggers, cancels what is running and lets history catch up. Runs on the main
/// thread while the application exits.
fn shutdown(app: &AppHandle) {
    if let Some(background) = app.try_state::<Background>() {
        background.manager.shutdown();
    }
    let Some(state) = app.try_state::<AppState>() else {
        return;
    };
    state.engine.cancel_all(None);
    let deadline = Instant::now() + SHUTDOWN_PATIENCE;
    while !state.engine.running().is_empty() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    let recorder = state.recorder.clone();
    tauri::async_runtime::block_on(async move {
        let _ = tokio::time::timeout(SHUTDOWN_PATIENCE, recorder.flush()).await;
    });
}

/// What the tray currently shows, to skip updates that would change nothing.
#[derive(Default)]
struct Tray {
    /// `(id, name)` of the enabled workflows, most recently edited first.
    workflows: Mutex<Vec<(String, String)>>,
    shown: Mutex<Option<TrayModel>>,
}

fn build_menu(app: &AppHandle, model: &TrayModel) -> tauri::Result<Menu<Wry>> {
    let mut menu = MenuBuilder::new(app)
        .text(MenuAction::Open.id(), "Open Desktop Automation Studio")
        .separator()
        .text(
            MenuAction::TogglePause.id(),
            if model.paused {
                "Resume automations"
            } else {
                "Pause all automations"
            },
        );
    if !model.workflows.is_empty() {
        menu = menu.separator();
        for (id, name) in &model.workflows {
            menu = menu.text(MenuAction::Run(id.clone()).id(), format!("Run now: {name}"));
        }
        if model.hidden > 0 {
            let more = MenuItemBuilder::new(format!("... and {} more", model.hidden))
                .enabled(false)
                .build(app)?;
            menu = menu.item(&more);
        }
    }
    menu.separator().text(MenuAction::Quit.id(), "Quit").build()
}

fn current_model(app: &AppHandle) -> Option<TrayModel> {
    let background = app.try_state::<Background>()?;
    let tray = app.try_state::<Tray>()?;
    let workflows = tray.workflows.lock().expect("tray lock").clone();
    Some(tray_model(
        &workflows,
        &background.manager.status(),
        background.is_paused(),
    ))
}

fn create_tray(app: &AppHandle) -> tauri::Result<()> {
    let model = current_model(app).unwrap_or_else(|| tray_model(&[], &[], false));
    let mut builder = TrayIconBuilder::with_id(TRAY_ID)
        .tooltip(&model.tooltip)
        .menu(&build_menu(app, &model)?)
        .show_menu_on_left_click(false)
        .on_menu_event(|app, event| {
            if let Some(action) = MenuAction::parse(event.id().as_ref()) {
                menu_action(app, action);
            }
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                show_main_window(tray.app_handle());
            }
        });
    if let Some(icon) = app.default_window_icon() {
        builder = builder.icon(icon.clone());
    }
    builder.build(app)?;
    if let Some(tray) = app.try_state::<Tray>() {
        *tray.shown.lock().expect("tray lock") = Some(model);
    }
    Ok(())
}

/// Updates the tooltip and menu if what they should show has changed. Callable from any thread.
fn refresh_tray(app: &AppHandle) {
    let (Some(model), Some(tray)) = (current_model(app), app.try_state::<Tray>()) else {
        return;
    };
    {
        let mut shown = tray.shown.lock().expect("tray lock");
        // No icon (creation failed), or nothing new to show.
        if shown.is_none() || shown.as_ref() == Some(&model) {
            return;
        }
        *shown = Some(model.clone());
    }
    let handle = app.clone();
    let _ = app.run_on_main_thread(move || {
        let Some(icon) = handle.tray_by_id(TRAY_ID) else {
            return;
        };
        let _ = icon.set_tooltip(Some(&model.tooltip));
        if let Ok(menu) = build_menu(&handle, &model) {
            let _ = icon.set_menu(Some(menu));
        }
    });
}

/// Reads the enabled workflows again, then updates the tray.
fn refresh_tray_workflows(app: &AppHandle) {
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let Some(state) = app.try_state::<AppState>() else {
            return;
        };
        let Ok(summaries) = state.store.call(|db| db.list_workflows()).await else {
            return;
        };
        let enabled = summaries
            .into_iter()
            .filter(|workflow| workflow.enabled)
            .map(|workflow| (workflow.id, workflow.name))
            .collect();
        if let Some(tray) = app.try_state::<Tray>() {
            *tray.workflows.lock().expect("tray lock") = enabled;
        }
        refresh_tray(&app);
    });
}

fn menu_action(app: &AppHandle, action: MenuAction) {
    match action {
        MenuAction::Open => show_main_window(app),
        MenuAction::Quit => app.exit(0),
        MenuAction::TogglePause => {
            let Some(background) = app.try_state::<Background>() else {
                return;
            };
            let patch = BackgroundSettingsPatch {
                automations_paused: Some(!background.is_paused()),
                ..BackgroundSettingsPatch::default()
            };
            if let Err(err) = background.apply(patch) {
                eprintln!("{err}");
            }
            emit_status(app);
        }
        MenuAction::Run(workflow_id) => {
            let app = app.clone();
            tauri::async_runtime::spawn(async move {
                let Some(state) = app.try_state::<AppState>() else {
                    return;
                };
                let Ok(Some(workflow)) = state
                    .store
                    .call(move |db| db.get_workflow(&workflow_id))
                    .await
                else {
                    return;
                };
                // A workflow that does not validate cannot run; the editor shows why.
                let _ = state
                    .engine
                    .start(workflow, TriggerInfo::manual(Value::Null));
            });
        }
    }
}
