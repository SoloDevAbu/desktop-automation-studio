//! Commands for templates, import/export, settings and the data folder.
//!
//! File dialogs are opened here, on the Rust side, and files are read and written here too. The
//! webview therefore needs no dialog or file-system permission, and a path only ever comes from
//! a dialog the user answered.

use std::path::{Path, PathBuf};

use das_core::{ValidationIssue, Workflow, new_id};
use das_store::{HistoryStats, RetentionPolicy, WorkflowSummary};
use serde::{Deserialize, Serialize};
use tauri::{Runtime, State, Window};
use tauri_plugin_dialog::{DialogExt, FileDialogBuilder, FilePath};
use ts_rs::TS;

use super::templates::{self, Template};
use super::transfer;
use crate::background::Background;
use crate::background::settings::BackgroundSettings;
use crate::error::{CommandError, CommandResult};
use crate::state::AppState;

/// What importing a workflow file produced.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
pub struct ImportResult {
    /// The new workflow. It has a new id and is disabled.
    pub workflow: WorkflowSummary,
    /// Node types the file uses that this build does not have. While this is not empty the
    /// workflow is a draft: it can be opened and edited, but not run.
    pub missing_node_types: Vec<String>,
    /// Everything that keeps the workflow from running, missing node types included.
    pub issues: Vec<ValidationIssue>,
}

/// User preferences kept in the database.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct AppSettings {
    /// How much execution history is kept.
    pub retention: RetentionPolicy,
    /// Launch at login, close to tray and whether automations are paused. Changed with
    /// `set_background_settings`.
    pub background: BackgroundSettings,
}

/// Where the application keeps its data and how much there is.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct StorageInfo {
    /// Folder holding the database.
    pub data_dir: String,
    pub database_file: String,
    pub history: HistoryStats,
}

// --- templates ----------------------------------------------------------------------------------

/// Every built-in template, in display order.
#[tauri::command]
pub fn list_templates() -> Vec<Template> {
    templates::all()
}

/// Stores a new, disabled workflow made from a template and returns it.
#[tauri::command(rename_all = "snake_case")]
pub async fn create_from_template(
    state: State<'_, AppState>,
    template_id: String,
    name: Option<String>,
) -> CommandResult<Workflow> {
    let template = templates::find(&template_id)
        .ok_or_else(|| CommandError::not_found("template", &template_id))?;
    let workflow = templates::instantiate(&template, name.as_deref());
    let stored = workflow.clone();
    state
        .store
        .call(move |db| db.save_workflow(&stored))
        .await?;
    Ok(workflow)
}

// --- import / export ----------------------------------------------------------------------------

/// Writes the export file of a stored workflow to `path`.
pub async fn export_to_file(state: &AppState, id: &str, path: &Path) -> CommandResult<()> {
    let lookup = id.to_owned();
    let workflow = state
        .store
        .call(move |db| db.get_workflow(&lookup))
        .await?
        .ok_or_else(|| CommandError::not_found("workflow", id))?;
    let text = transfer::export(&workflow);
    let target = path.to_owned();
    tokio::task::spawn_blocking(move || std::fs::write(&target, text))
        .await
        .map_err(|err| CommandError::invalid(format!("the file could not be written: {err}")))?
        .map_err(|err| CommandError::invalid(format!("the file could not be written: {err}")))
}

/// Stores `workflow` (parsed from a file) under a new id and reports what it is missing.
pub async fn import_parsed(
    state: &AppState,
    mut workflow: Workflow,
) -> CommandResult<ImportResult> {
    workflow.id = new_id();
    workflow.enabled = false;
    let missing_node_types = transfer::missing_node_types(&workflow, state.engine.registry());
    let issues = state.engine.validate(&workflow);
    let summary = state
        .store
        .call(move |db| db.save_workflow(&workflow))
        .await?;
    Ok(ImportResult {
        workflow: summary,
        missing_node_types,
        issues,
    })
}

/// Imports the workflow file at `path` as a new, disabled workflow.
pub async fn import_from_file(state: &AppState, path: &Path) -> CommandResult<ImportResult> {
    let source = path.to_owned();
    let workflow = tokio::task::spawn_blocking(move || transfer::import_file(&source))
        .await
        .map_err(|err| CommandError::invalid(err.to_string()))?
        .map_err(|err| CommandError::invalid(err.to_string()))?;
    import_parsed(state, workflow).await
}

enum Pick {
    File,
    Folder,
    Save,
}

/// Shows a native dialog and waits for the answer without blocking a runtime thread.
async fn ask<R: Runtime>(dialog: FileDialogBuilder<R>, pick: Pick) -> Option<PathBuf> {
    let (answer, wait) = tokio::sync::oneshot::channel::<Option<FilePath>>();
    let reply = move |path| {
        let _ = answer.send(path);
    };
    match pick {
        Pick::File => dialog.pick_file(reply),
        Pick::Folder => dialog.pick_folder(reply),
        Pick::Save => dialog.save_file(reply),
    }
    wait.await.ok().flatten()?.into_path().ok()
}

/// Asks where to save the export of a workflow and writes it there. Returns the chosen path, or
/// `null` when the user cancelled.
#[tauri::command]
pub async fn export_workflow<R: Runtime>(
    window: Window<R>,
    state: State<'_, AppState>,
    id: String,
) -> CommandResult<Option<String>> {
    let lookup = id.clone();
    let name = state
        .store
        .call(move |db| Ok(db.workflow_summary(&lookup)?.map(|summary| summary.name)))
        .await?
        .ok_or_else(|| CommandError::not_found("workflow", &id))?;
    let dialog = window
        .dialog()
        .file()
        .set_parent(&window)
        .set_title("Export workflow")
        .set_file_name(transfer::file_name(&name))
        .add_filter("Workflow", &["json"]);
    let Some(path) = ask(dialog, Pick::Save).await else {
        return Ok(None);
    };
    export_to_file(&state, &id, &path).await?;
    Ok(Some(path.to_string_lossy().into_owned()))
}

/// Asks for a workflow file and imports it as a new, disabled workflow. Returns `null` when the
/// user cancelled. Rejects with `invalid` when the file is not a workflow this build can read.
#[tauri::command]
pub async fn import_workflow<R: Runtime>(
    window: Window<R>,
    state: State<'_, AppState>,
) -> CommandResult<Option<ImportResult>> {
    let dialog = window
        .dialog()
        .file()
        .set_parent(&window)
        .set_title("Import workflow")
        .add_filter("Workflow", &["json"]);
    let Some(path) = ask(dialog, Pick::File).await else {
        return Ok(None);
    };
    import_from_file(&state, &path).await.map(Some)
}

/// What the path dialog of a `path` config field lets the user choose.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum PathPick {
    /// A file that exists (an open dialog).
    File,
    /// A file that may not exist yet (a save dialog), for paths a node writes to.
    NewFile,
    /// A folder.
    Folder,
}

/// Where a path dialog starts and which file name it proposes, from what the field holds now:
/// the folder itself, or the folder of the file it names. Text with a template, or pointing
/// nowhere, gives no starting folder; a save dialog still proposes the file name.
pub fn dialog_start(current: Option<&str>, pick: PathPick) -> (Option<PathBuf>, Option<String>) {
    let Some(current) = current
        .map(str::trim)
        .filter(|text| !text.is_empty() && !text.contains("{{"))
    else {
        return (None, None);
    };
    let path = Path::new(current);
    if path.is_dir() {
        return (Some(path.to_owned()), None);
    }
    let folder = path
        .parent()
        .filter(|parent| parent.is_dir())
        .map(Path::to_owned);
    let ends_like_a_folder = current.ends_with(['/', '\\']);
    let name = (pick == PathPick::NewFile && !ends_like_a_folder)
        .then(|| path.file_name())
        .flatten()
        .map(|name| name.to_string_lossy().into_owned());
    (folder, name)
}

/// Lets the user choose a file or folder for a `path` config field. Returns `null` when the
/// user cancelled.
#[tauri::command]
pub async fn pick_path<R: Runtime>(
    window: Window<R>,
    pick: PathPick,
    current: Option<String>,
) -> Result<Option<String>, CommandError> {
    let mut dialog = window.dialog().file().set_parent(&window);
    let (folder, name) = dialog_start(current.as_deref(), pick);
    if let Some(folder) = folder {
        dialog = dialog.set_directory(folder);
    }
    if let Some(name) = name {
        dialog = dialog.set_file_name(name);
    }
    let pick = match pick {
        PathPick::File => Pick::File,
        PathPick::NewFile => Pick::Save,
        PathPick::Folder => Pick::Folder,
    };
    Ok(ask(dialog, pick)
        .await
        .map(|path| path.to_string_lossy().into_owned()))
}

// --- settings -----------------------------------------------------------------------------------

#[tauri::command]
pub async fn get_settings(
    state: State<'_, AppState>,
    background: State<'_, Background>,
) -> CommandResult<AppSettings> {
    let retention = state.store.call(|db| db.retention_policy()).await?;
    Ok(AppSettings {
        retention,
        background: background.settings(),
    })
}

/// Stores the history retention policy and applies it right away. Returns how many executions
/// were deleted. `invalid` when a limit is zero.
#[tauri::command]
pub async fn set_retention(
    state: State<'_, AppState>,
    retention: RetentionPolicy,
) -> CommandResult<u32> {
    let deleted = state
        .store
        .call(move |db| {
            db.set_retention_policy(&retention)?;
            db.prune(&retention)
        })
        .await?;
    state.recorder.set_retention(retention);
    Ok(u32::try_from(deleted).unwrap_or(u32::MAX))
}

async fn database_path(state: &AppState) -> CommandResult<PathBuf> {
    state
        .store
        .call(|db| Ok(db.path()))
        .await?
        .ok_or_else(|| CommandError::invalid("the database is not stored in a file"))
}

/// Where the data lives and how much history there is.
#[tauri::command]
pub async fn storage_info(state: State<'_, AppState>) -> CommandResult<StorageInfo> {
    let path = database_path(&state).await?;
    let history = state.store.call(|db| db.history_stats()).await?;
    Ok(StorageInfo {
        data_dir: path
            .parent()
            .map(|dir| dir.to_string_lossy().into_owned())
            .unwrap_or_default(),
        database_file: path.to_string_lossy().into_owned(),
        history,
    })
}

/// Opens `folder` in the system's file manager.
fn reveal(folder: &Path) -> std::io::Result<()> {
    let program = if cfg!(windows) {
        "explorer"
    } else if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    let mut child = std::process::Command::new(program).arg(folder).spawn()?;
    // Reap the helper when it exits; nothing depends on its exit code (Explorer's is always 1).
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

/// Opens the data folder in the system's file manager.
#[tauri::command]
pub async fn open_data_folder(state: State<'_, AppState>) -> CommandResult<()> {
    let path = database_path(&state).await?;
    let folder = path
        .parent()
        .ok_or_else(|| CommandError::invalid("the data folder is unknown"))?;
    reveal(folder)
        .map_err(|err| CommandError::invalid(format!("the folder could not be opened: {err}")))
}
