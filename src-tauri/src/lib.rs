//! Thin Tauri shell: application state, commands and event forwarding. Tray, window lifecycle
//! and autostart arrive in later phases.
//!
//! Business logic belongs in `crates/*`, which never depend on Tauri.

use std::path::PathBuf;
use std::sync::Arc;

use das_core::{EventSink, ExecutionEvent};
use tauri::{Emitter, Manager, Runtime};
use tokio::runtime::Handle;

#[cfg(test)]
mod bindings;
pub mod commands;
pub mod error;
pub mod library;
pub mod state;
#[cfg(test)]
mod tests;

/// Name of the event carrying [`ExecutionEvent`] payloads to every window.
pub const EXECUTION_EVENT: &str = "execution-event";

/// Creates the application state and registers it with Tauri.
///
/// `data_dir` overrides the platform application data directory (used by tests).
pub fn init<R: Runtime>(
    app: &tauri::AppHandle<R>,
    handle: &Handle,
    data_dir: Option<PathBuf>,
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
    app.manage(state::AppState::init(&data_dir, handle, ui_sink)?);
    Ok(())
}

/// Adds the commands and the state setup to a Tauri builder.
///
/// Generic over the runtime so tests can drive the real commands on the mock runtime.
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
        ])
}

/// Starts the desktop application and blocks until it exits.
pub fn run() {
    // One small runtime for everything: Tauri's async commands, the engine and the store.
    let runtime = das_core::build_runtime().expect("failed to start the async runtime");
    tauri::async_runtime::set(runtime.handle().clone());

    configure(tauri::Builder::default(), runtime.handle().clone())
        .run(tauri::generate_context!())
        .expect("failed to run Desktop Automation Studio");
}

/// Version of the headless engine this shell was built with.
pub fn engine_version() -> &'static str {
    das_core::VERSION
}
