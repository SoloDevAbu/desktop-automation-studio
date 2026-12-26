//! The IPC surface. Every command is a thin adapter over `das-core` and `das-store`; see
//! `docs/IPC.md` for the contract.
//!
//! Arguments use snake_case on the JavaScript side too (`rename_all = "snake_case"`), matching
//! the field names of the generated TypeScript bindings.

use das_core::{
    NodeMeta, RunningExecution, SCHEMA_VERSION, TriggerInfo, ValidationIssue, Workflow, new_id,
};
use das_store::{
    ExecutionDetail, ExecutionQuery, ExecutionSummary, SearchResults, WorkflowSummary,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tauri::State;
use ts_rs::TS;

use crate::background::Background;
use crate::error::{CommandError, CommandResult};
use crate::state::AppState;

/// Build information, for the about box and bug reports.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct AppInfo {
    pub version: String,
    pub engine_version: String,
    /// Workflow format version this build reads and writes.
    pub schema_version: u32,
    pub node_type_count: u32,
}

async fn load_workflow(state: &AppState, id: String) -> CommandResult<Workflow> {
    let lookup = id.clone();
    state
        .store
        .call(move |db| db.get_workflow(&lookup))
        .await?
        .ok_or_else(|| CommandError::not_found("workflow", &id))
}

#[tauri::command]
pub fn app_info(state: State<'_, AppState>) -> AppInfo {
    AppInfo {
        version: env!("CARGO_PKG_VERSION").to_owned(),
        engine_version: das_core::VERSION.to_owned(),
        schema_version: SCHEMA_VERSION,
        node_type_count: u32::try_from(state.engine.registry().len()).unwrap_or(u32::MAX),
    }
}

/// Metadata of every node type, sorted by id. The palette and config forms render from this.
#[tauri::command]
pub fn list_node_types(state: State<'_, AppState>) -> Vec<NodeMeta> {
    state.engine.node_types()
}

#[tauri::command]
pub async fn list_workflows(state: State<'_, AppState>) -> CommandResult<Vec<WorkflowSummary>> {
    Ok(state.store.call(|db| db.list_workflows()).await?)
}

#[tauri::command]
pub async fn get_workflow(state: State<'_, AppState>, id: String) -> CommandResult<Workflow> {
    load_workflow(&state, id).await
}

/// Creates and stores an empty workflow.
#[tauri::command(rename_all = "snake_case")]
pub async fn create_workflow(
    state: State<'_, AppState>,
    name: String,
    description: Option<String>,
) -> CommandResult<Workflow> {
    let mut workflow = Workflow::new(name.trim());
    workflow.id = new_id();
    workflow.description = description.unwrap_or_default();
    let stored = workflow.clone();
    state
        .store
        .call(move |db| db.save_workflow(&stored))
        .await?;
    Ok(workflow)
}

/// Stores a workflow, replacing the one with the same id. A workflow without an id (an import)
/// gets a new one. Drafts that do not validate can be saved; they just cannot run.
#[tauri::command]
pub async fn save_workflow(
    state: State<'_, AppState>,
    background: State<'_, Background>,
    mut workflow: Workflow,
) -> CommandResult<WorkflowSummary> {
    if workflow.schema_version > SCHEMA_VERSION {
        return Err(CommandError::invalid(format!(
            "this workflow uses format version {}, this build supports up to {SCHEMA_VERSION}",
            workflow.schema_version
        )));
    }
    workflow.schema_version = SCHEMA_VERSION;
    if workflow.id.is_empty() {
        workflow.id = new_id();
    }
    let stored = workflow.clone();
    let summary = state
        .store
        .call(move |db| db.save_workflow(&stored))
        .await?;
    // Arms, re-arms or disarms its triggers.
    background.workflow_changed(workflow);
    Ok(summary)
}

/// Stores a copy of a workflow under a new id. The copy starts disabled.
#[tauri::command]
pub async fn duplicate_workflow(state: State<'_, AppState>, id: String) -> CommandResult<Workflow> {
    let mut workflow = load_workflow(&state, id).await?;
    workflow.id = new_id();
    workflow.name = format!("{} (copy)", workflow.name);
    workflow.enabled = false;
    let stored = workflow.clone();
    state
        .store
        .call(move |db| db.save_workflow(&stored))
        .await?;
    Ok(workflow)
}

/// Deletes a workflow and its history, cancelling its running executions first.
#[tauri::command]
pub async fn delete_workflow(
    state: State<'_, AppState>,
    background: State<'_, Background>,
    id: String,
) -> CommandResult<()> {
    background.workflow_removed(&id);
    state.engine.cancel_all(Some(&id));
    let lookup = id.clone();
    if state
        .store
        .call(move |db| db.delete_workflow(&lookup))
        .await?
    {
        Ok(())
    } else {
        Err(CommandError::not_found("workflow", &id))
    }
}

#[tauri::command]
pub async fn set_workflow_enabled(
    state: State<'_, AppState>,
    background: State<'_, Background>,
    id: String,
    enabled: bool,
) -> CommandResult<WorkflowSummary> {
    let lookup = id.clone();
    let summary = state
        .store
        .call(move |db| db.set_workflow_enabled(&lookup, enabled))
        .await?
        .ok_or_else(|| CommandError::not_found("workflow", &id))?;
    background.workflow_changed(load_workflow(&state, id).await?);
    Ok(summary)
}

/// Checks a workflow (saved or not) without running it, including the settings of its trigger
/// nodes. An empty list means it can run.
#[tauri::command]
pub fn validate_workflow(state: State<'_, AppState>, workflow: Workflow) -> Vec<ValidationIssue> {
    let mut issues = state.engine.validate(&workflow);
    issues.extend(das_triggers::validate_workflow(&workflow));
    issues
}

/// Starts a manual run of a stored workflow and returns the execution id. Progress arrives as
/// `execution-event` events.
#[tauri::command]
pub async fn run_workflow(
    state: State<'_, AppState>,
    id: String,
    payload: Option<Value>,
) -> CommandResult<String> {
    let workflow = load_workflow(&state, id).await?;
    let trigger = TriggerInfo::manual(payload.unwrap_or(Value::Null));
    let handle = state.engine.start(workflow, trigger)?;
    Ok(handle.execution_id().to_owned())
}

/// Asks a running execution to stop. Returns `false` if it is not running (any more).
#[tauri::command(rename_all = "snake_case")]
pub fn cancel_execution(state: State<'_, AppState>, execution_id: String) -> bool {
    state.engine.cancel(&execution_id)
}

#[tauri::command]
pub fn list_running_executions(state: State<'_, AppState>) -> Vec<RunningExecution> {
    state.engine.running()
}

/// A page of history, newest first.
#[tauri::command]
pub async fn list_executions(
    state: State<'_, AppState>,
    query: Option<ExecutionQuery>,
) -> CommandResult<Vec<ExecutionSummary>> {
    let query = query.unwrap_or_default();
    Ok(state
        .store
        .call(move |db| db.list_executions(&query))
        .await?)
}

#[tauri::command(rename_all = "snake_case")]
pub async fn get_execution(
    state: State<'_, AppState>,
    execution_id: String,
) -> CommandResult<ExecutionDetail> {
    let lookup = execution_id.clone();
    state
        .store
        .call(move |db| db.get_execution(&lookup))
        .await?
        .ok_or_else(|| CommandError::not_found("execution", &execution_id))
}

/// Removes one finished execution from history.
#[tauri::command(rename_all = "snake_case")]
pub async fn delete_execution(
    state: State<'_, AppState>,
    execution_id: String,
) -> CommandResult<()> {
    if state.engine.is_running(&execution_id) {
        return Err(CommandError::invalid(
            "cancel the execution before deleting it",
        ));
    }
    let lookup = execution_id.clone();
    if state
        .store
        .call(move |db| db.delete_execution(&lookup))
        .await?
    {
        Ok(())
    } else {
        Err(CommandError::not_found("execution", &execution_id))
    }
}

/// Removes the finished executions of one workflow, or of all workflows. Returns how many.
#[tauri::command(rename_all = "snake_case")]
pub async fn clear_history(
    state: State<'_, AppState>,
    workflow_id: Option<String>,
) -> CommandResult<u32> {
    let deleted = state
        .store
        .call(move |db| db.clear_history(workflow_id.as_deref()))
        .await?;
    Ok(u32::try_from(deleted).unwrap_or(u32::MAX))
}

/// Full-text search over workflows and history.
#[tauri::command]
pub async fn search(
    state: State<'_, AppState>,
    query: String,
    limit: Option<u32>,
) -> CommandResult<SearchResults> {
    Ok(state
        .store
        .call(move |db| db.search(&query, limit.unwrap_or(20)))
        .await?)
}
