//! Commands for the background settings and the trigger statuses; see `docs/IPC.md`.

use das_triggers::TriggerStatus;
use tauri::{AppHandle, Runtime, State};

use super::settings::{BackgroundSettings, BackgroundSettingsPatch};
use super::{Background, emit_status};
use crate::error::{CommandError, CommandResult};

/// Launch at login, close to tray and whether automations are paused.
#[tauri::command]
pub fn get_background_settings(background: State<'_, Background>) -> BackgroundSettings {
    background.settings()
}

/// Changes the given settings and returns all of them.
#[tauri::command]
pub async fn set_background_settings<R: Runtime>(
    app: AppHandle<R>,
    background: State<'_, Background>,
    settings: BackgroundSettingsPatch,
) -> CommandResult<BackgroundSettings> {
    let applied = background.apply(settings).map_err(CommandError::invalid)?;
    // Pausing changes every trigger's state: wait for that, so a status read after this
    // command (and the event below) already shows it.
    background.manager.settled().await;
    emit_status(&app);
    Ok(applied)
}

/// The state of every trigger of every enabled workflow, or of one workflow.
#[tauri::command(rename_all = "snake_case")]
pub async fn list_trigger_status(
    background: State<'_, Background>,
    workflow_id: Option<String>,
) -> CommandResult<Vec<TriggerStatus>> {
    // A workflow saved just before this call may still be arming its triggers.
    background.manager.settled().await;
    let mut status = background.manager.status();
    if let Some(id) = workflow_id {
        status.retain(|trigger| trigger.workflow_id == id);
    }
    Ok(status)
}
