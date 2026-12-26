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
    let (data_dir, config_dir) = match data_dir {
        Some(dir) => (dir.clone(), dir),
        None => (app.path().app_data_dir()?, app.path().app_config_dir()?),
    };
    let emitter = app.clone();
    let ui_sink: Arc<dyn EventSink> = Arc::new(move |event: ExecutionEvent| {
        // No window may be open (tray mode); emitting to nobody is fine.
        let _ = emitter.emit(EXECUTION_EVENT, &event);
    });
    let state = state::AppState::init(&data_dir, handle, ui_sink)?;
    let background = background::Background::start(app, handle, &state, &config_dir, seams)?;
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
    configure(desktop::plugins(tauri::Builder::default()), handle.clone())
        .setup(move |app| desktop::setup(app, &handle, in_background))
        .build(tauri::generate_context!())
        .expect("failed to start Desktop Automation Studio")
        .run(desktop::on_run_event);
}

/// Version of the headless engine this shell was built with.
pub fn engine_version() -> &'static str {
    das_core::VERSION
}
