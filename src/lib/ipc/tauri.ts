import { invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import { EXECUTION_EVENT } from '../../bindings/index.ts';
import type { ExecutionEvent } from '../../bindings/index.ts';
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

/** The real backend: Tauri commands and the `execution-event` event (see `docs/IPC.md`). */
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

    onExecutionEvent: (handler) =>
      listen<ExecutionEvent>(EXECUTION_EVENT, (event) => handler(event.payload)),
  };
}
