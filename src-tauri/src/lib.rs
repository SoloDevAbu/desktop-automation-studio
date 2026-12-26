//! Thin Tauri shell: application state, commands, event forwarding, triggers, the tray and the
//! window's life cycle.
//!
//! Business logic belongs in `crates/*`, which never depend on Tauri.

use std::path::PathBuf;
use std::sync::Arc;

use das_core::{EventSink, ExecutionEvent};
use tauri::{Emitter, Manager, Runtime};
use tokio::runtime::Handle;

pub mod background;
#[cfg(test)]
mod bindings;
pub mod commands;
mod desktop;
pub mod error;
pub mod library;
pub mod state;
#[cfg(test)]
mod tests;

/// Name of the event carrying [`ExecutionEvent`] payloads to every window.
pub const EXECUTION_EVENT: &str = "execution-event";

/// Environment variable that makes the application keep its database in another folder than
/// the platform application data folder. For measurements and experiments that must not touch
/// the workflows and history of the person at the computer; see `docs/PERFORMANCE.md`.
pub const DATA_DIR_ENV: &str = "DAS_DATA_DIR";

/// Reads the data folder override from the value of [`DATA_DIR_ENV`].
///
/// Unset or empty means no override. The path must be absolute: a relative one would depend on
/// the folder the application happened to be started from.
pub fn data_dir_override(value: Option<std::ffi::OsString>) -> Result<Option<PathBuf>, String> {
    let Some(value) = value.filter(|value| !value.is_empty()) else {
        return Ok(None);
    };
    let path = PathBuf::from(value);
    if path.is_absolute() {
        Ok(Some(path))
    } else {
        Err(format!(
            "{DATA_DIR_ENV} must be an absolute path, not `{}`",
            path.display()
        ))
    }
}

/// Creates the application state without any desktop integration and registers it with Tauri.
///
/// `data_dir` overrides the platform application data directory (used by tests).
pub fn init<R: Runtime>(
    app: &tauri::AppHandle<R>,
    handle: &Handle,
    data_dir: Option<PathBuf>,
) -> Result<(), Box<dyn std::error::Error>> {
    init_with(app, handle, data_dir, background::Seams::headless())
}

/// Creates the application state, starts the triggers of the enabled workflows and registers
/// both with Tauri. `seams` is the desktop integration the triggers and settings use.
pub fn init_with<R: Runtime>(
    app: &tauri::AppHandle<R>,
    handle: &Handle,
    data_dir: Option<PathBuf>,
    seams: background::Seams,
) -> Result<(), Box<dyn std::error::Error>> {
    let data_dir = match data_dir {
        Some(dir) => dir,
        None => app.path().app_data_dir()?,
    };
    let emitter = app.clone();
    let ui_sink: Arc<dyn EventSink> = Arc::new(move |event: ExecutionEvent| {
        // No window may be open (tray mode); emitting to nobody is fine.
        let _ = emitter.emit(EXECUTION_EVENT, &event);
    });
    let state = state::AppState::init(&data_dir, handle, ui_sink)?;
    let background = background::Background::start(app, handle, &state, seams)?;
    app.manage(state);
    app.manage(background);
    Ok(())
}

/// Adds the commands and a headless state setup to a Tauri builder.
///
/// Generic over the runtime so tests can drive the real commands on the mock runtime. The
/// desktop build replaces the setup hook with one that adds the tray and the plugins.
pub fn configure<R: Runtime>(builder: tauri::Builder<R>, handle: Handle) -> tauri::Builder<R> {
    builder
        .plugin(tauri_plugin_dialog::init())
        .setup(move |app| init(app.handle(), &handle, None))
        .invoke_handler(tauri::generate_handler![
            commands::app_info,
            commands::list_node_types,
            commands::list_workflows,
            commands::get_workflow,
            commands::create_workflow,
            commands::save_workflow,
            commands::duplicate_workflow,
            commands::delete_workflow,
            commands::set_workflow_enabled,
            commands::validate_workflow,
            commands::run_workflow,
            commands::cancel_execution,
            commands::list_running_executions,
            commands::list_executions,
            commands::get_execution,
            commands::delete_execution,
            commands::clear_history,
            commands::search,
            library::commands::list_templates,
            library::commands::create_from_template,
            library::commands::export_workflow,
            library::commands::import_workflow,
            library::commands::pick_path,
            library::commands::get_settings,
            library::commands::set_retention,
            library::commands::storage_info,
            library::commands::open_data_folder,
            background::commands::get_background_settings,
            background::commands::set_background_settings,
            background::commands::list_trigger_status,
        ])
}

/// Starts the desktop application and blocks until it exits.
pub fn run() {
    // One small runtime for everything: Tauri's async commands, the engine and the store.
    let runtime = das_core::build_runtime().expect("failed to start the async runtime");
    tauri::async_runtime::set(runtime.handle().clone());

    let handle = runtime.handle().clone();
    let in_background = background::starts_in_background(std::env::args());
    // A value that cannot be used stops the start. Falling back to the real folder would do
    // exactly what whoever set the variable wanted to avoid.
    let data_dir =
        data_dir_override(std::env::var_os(DATA_DIR_ENV)).unwrap_or_else(|err| panic!("{err}"));
    configure(desktop::plugins(tauri::Builder::default()), handle.clone())
        .setup(move |app| desktop::setup(app, &handle, in_background, data_dir.clone()))
        .build(tauri::generate_context!())
        .expect("failed to start Desktop Automation Studio")
        .run(desktop::on_run_event);
}

/// Version of the headless engine this shell was built with.
pub fn engine_version() -> &'static str {
    das_core::VERSION
}
