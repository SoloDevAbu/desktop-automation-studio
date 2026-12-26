import { beforeEach, describe, expect, it, vi } from 'vitest';
import type { ExecutionEvent, TriggerStatusEvent, Workflow } from '../../bindings/index.ts';
import { IpcError } from './errors.ts';
import { createTauriBackend } from './tauri.ts';

const invoke = vi.hoisted(() => vi.fn());
const listen = vi.hoisted(() => vi.fn());
vi.mock('@tauri-apps/api/core', () => ({ invoke }));
vi.mock('@tauri-apps/api/event', () => ({ listen }));

const workflow: Workflow = {
  schema_version: 1,
  id: 'wf1',
  name: 'Demo',
  description: '',
  enabled: false,
  nodes: [],
  edges: [],
  variables: {},
};

const retention = { max_age_days: 7, max_per_workflow: null, max_total: 500 };

describe('Tauri backend', () => {
  const backend = createTauriBackend();

  beforeEach(() => {
    invoke.mockReset().mockResolvedValue(null);
    listen.mockReset();
  });

  it('calls every command with the snake_case arguments of docs/IPC.md', async () => {
    await backend.listNodeTypes();
    await backend.appInfo();
    await backend.listWorkflows();
    await backend.getWorkflow('wf1');
    await backend.createWorkflow('Demo', 'About');
    await backend.saveWorkflow(workflow);
    await backend.duplicateWorkflow('wf1');
    await backend.deleteWorkflow('wf1');
    await backend.setWorkflowEnabled('wf1', true);
    await backend.validateWorkflow(workflow);
    await backend.runWorkflow('wf1', { size: 1 });
    await backend.cancelExecution('ex1');
    await backend.listRunningExecutions();
    await backend.listExecutions({ workflow_id: 'wf1', limit: 10, search: 'fail' });
    await backend.getExecution('ex1');
    await backend.deleteExecution('ex1');
    await backend.clearHistory('wf1');
    await backend.search('demo', 5);
    await backend.listTemplates();
    await backend.createFromTemplate('filter-and-count', 'Mine');
    await backend.exportWorkflow('wf1');
    await backend.importWorkflow();
    await backend.pickPath('new_file', 'C:/tmp/out.zip');
    await backend.getSettings();
    await backend.setRetention(retention);
    await backend.storageInfo();
    await backend.openDataFolder();
    await backend.getBackgroundSettings();
    await backend.setBackgroundSettings({ close_to_tray: false });
    await backend.listTriggerStatus();
    await backend.listTriggerStatus('wf1');

    expect(invoke.mock.calls).toEqual([
      ['list_node_types', undefined],
      ['app_info', undefined],
      ['list_workflows', undefined],
      ['get_workflow', { id: 'wf1' }],
      ['create_workflow', { name: 'Demo', description: 'About' }],
      ['save_workflow', { workflow }],
      ['duplicate_workflow', { id: 'wf1' }],
      ['delete_workflow', { id: 'wf1' }],
      ['set_workflow_enabled', { id: 'wf1', enabled: true }],
      ['validate_workflow', { workflow }],
      ['run_workflow', { id: 'wf1', payload: { size: 1 } }],
      ['cancel_execution', { execution_id: 'ex1' }],
      ['list_running_executions', undefined],
      ['list_executions', { query: { workflow_id: 'wf1', limit: 10, search: 'fail' } }],
      ['get_execution', { execution_id: 'ex1' }],
      ['delete_execution', { execution_id: 'ex1' }],
      ['clear_history', { workflow_id: 'wf1' }],
      ['search', { query: 'demo', limit: 5 }],
      ['list_templates', undefined],
      ['create_from_template', { template_id: 'filter-and-count', name: 'Mine' }],
      ['export_workflow', { id: 'wf1' }],
      ['import_workflow', undefined],
      ['pick_path', { pick: 'new_file', current: 'C:/tmp/out.zip' }],
      ['get_settings', undefined],
      ['set_retention', { retention }],
      ['storage_info', undefined],
      ['open_data_folder', undefined],
      ['get_background_settings', undefined],
      ['set_background_settings', { settings: { close_to_tray: false } }],
      ['list_trigger_status', { workflow_id: undefined }],
      ['list_trigger_status', { workflow_id: 'wf1' }],
    ]);
  });

  it('returns what the command resolved with', async () => {
    invoke.mockResolvedValue('ex42');
    await expect(backend.runWorkflow('wf1')).resolves.toBe('ex42');
  });

  it('turns a CommandError into an IpcError with its code and issues', async () => {
    const issues = [
      {
        code: 'missing_config',
        message: 'Name is required',
        node_id: 'a',
        edge_id: null,
        field: 'name',
      },
    ];
    invoke.mockRejectedValue({ code: 'validation', message: 'cannot run', issues });
    const error = await backend.runWorkflow('wf1').catch((caught: unknown) => caught);
    expect(error).toBeInstanceOf(IpcError);
    expect(error).toMatchObject({ code: 'validation', message: 'cannot run', issues });
  });

  it("turns Tauri's plain-string rejections into an IpcError", async () => {
    invoke.mockRejectedValue('invalid args `id` for command `get_workflow`');
    await expect(backend.getWorkflow('')).rejects.toMatchObject({
      code: 'unknown',
      message: 'invalid args `id` for command `get_workflow`',
    });
  });

  it('subscribes to the execution-event event and unwraps the payload', async () => {
    const unlisten = vi.fn();
    listen.mockResolvedValue(unlisten);
    const handler = vi.fn();

    const stop = await backend.onExecutionEvent(handler);

    expect(listen).toHaveBeenCalledWith('execution-event', expect.any(Function));
    const event: ExecutionEvent = {
      type: 'node_started',
      execution_id: 'ex1',
      node_id: 'a',
      iteration: null,
      started_at: 1,
    };
    (listen.mock.calls[0]![1] as (event: { payload: ExecutionEvent }) => void)({ payload: event });
    expect(handler).toHaveBeenCalledWith(event);
    stop();
    expect(unlisten).toHaveBeenCalled();
  });

  it('subscribes to the trigger-status event and unwraps the payload', async () => {
    listen.mockResolvedValue(vi.fn());
    const handler = vi.fn();

    await backend.onTriggerStatus(handler);

    expect(listen).toHaveBeenCalledWith('trigger-status', expect.any(Function));
    const event: TriggerStatusEvent = { paused: true, triggers: [] };
    (listen.mock.calls[0]![1] as (event: { payload: TriggerStatusEvent }) => void)({
      payload: event,
    });
    expect(handler).toHaveBeenCalledWith(event);
  });
});
