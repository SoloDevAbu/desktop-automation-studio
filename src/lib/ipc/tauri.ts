import { invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import { EXECUTION_EVENT, TRIGGER_STATUS_EVENT } from '../../bindings/index.ts';
import type { ExecutionEvent, TriggerStatusEvent } from '../../bindings/index.ts';
import type { Backend } from './backend.ts';
import { toIpcError } from './errors.ts';

async function call<T>(command: string, args?: Record<string, unknown>): Promise<T> {
  try {
    return await invoke<T>(command, args);
  } catch (error) {
    throw toIpcError(error);
  }
}

async function callVoid(command: string, args?: Record<string, unknown>): Promise<void> {
  await call<null>(command, args);
}

/** The real backend: Tauri commands and events (see `docs/IPC.md`). */
export function createTauriBackend(): Backend {
  return {
    listNodeTypes: () => call('list_node_types'),
    appInfo: () => call('app_info'),

    listWorkflows: () => call('list_workflows'),
    getWorkflow: (id) => call('get_workflow', { id }),
    createWorkflow: (name, description) => call('create_workflow', { name, description }),
    saveWorkflow: (workflow) => call('save_workflow', { workflow }),
    duplicateWorkflow: (id) => call('duplicate_workflow', { id }),
    deleteWorkflow: (id) => callVoid('delete_workflow', { id }),
    setWorkflowEnabled: (id, enabled) => call('set_workflow_enabled', { id, enabled }),
    validateWorkflow: (workflow) => call('validate_workflow', { workflow }),

    runWorkflow: (id, payload) => call('run_workflow', { id, payload }),
    cancelExecution: (executionId) => call('cancel_execution', { execution_id: executionId }),
    listRunningExecutions: () => call('list_running_executions'),
    listExecutions: (query) => call('list_executions', { query }),
    getExecution: (executionId) => call('get_execution', { execution_id: executionId }),
    deleteExecution: (executionId) => callVoid('delete_execution', { execution_id: executionId }),
    clearHistory: (workflowId) => call('clear_history', { workflow_id: workflowId }),
    search: (query, limit) => call('search', { query, limit }),

    listTemplates: () => call('list_templates'),
    createFromTemplate: (templateId, name) =>
      call('create_from_template', { template_id: templateId, name }),
    exportWorkflow: (id) => call('export_workflow', { id }),
    importWorkflow: () => call('import_workflow'),
    pickPath: (pick, current) => call('pick_path', { pick, current }),

    getSettings: () => call('get_settings'),
    setRetention: (retention) => call('set_retention', { retention }),
    storageInfo: () => call('storage_info'),
    openDataFolder: () => callVoid('open_data_folder'),
    getBackgroundSettings: () => call('get_background_settings'),
    setBackgroundSettings: (settings) => call('set_background_settings', { settings }),
    listTriggerStatus: (workflowId) => call('list_trigger_status', { workflow_id: workflowId }),

    onExecutionEvent: (handler) =>
      listen<ExecutionEvent>(EXECUTION_EVENT, (event) => handler(event.payload)),
    onTriggerStatus: (handler) =>
      listen<TriggerStatusEvent>(TRIGGER_STATUS_EVENT, (event) => handler(event.payload)),
  };
}
