import { beforeEach, describe, expect, it } from 'vitest';
import type { Backend } from '../lib/ipc/index.ts';
import { setBackend } from '../lib/ipc/index.ts';
import { createMockBackend } from '../lib/ipc/mock/index.ts';
import { runToEnd, seedWorkflow } from '../test/history.ts';
import { fromDraft, toDraft, useSettings } from './settings.ts';

let backend: Backend;

beforeEach(() => {
  backend = createMockBackend({ stepMs: 0 });
  setBackend(backend);
  useSettings.setState({
    status: 'idle',
    error: null,
    retention: null,
    background: null,
    storage: null,
    info: null,
  });
});

describe('retention draft', () => {
  it('round-trips a policy, keeping a sensible number behind a switched-off limit', () => {
    const policy = { max_age_days: 7, max_per_workflow: null, max_total: 500 };
    const draft = toDraft(policy);
    expect(draft.max_age_days).toEqual({ enabled: true, text: '7' });
    expect(draft.max_per_workflow).toEqual({ enabled: false, text: '200' });
    expect(fromDraft(draft)).toEqual({ policy });
  });

  it('names the first field that is not a whole number of at least 1', () => {
    const draft = toDraft({ max_age_days: 30, max_per_workflow: 200, max_total: 5000 });
    for (const text of ['0', '-3', '1.5', 'many', '', '99999999']) {
      expect(fromDraft({ ...draft, max_total: { enabled: true, text } })).toEqual({
        invalid: 'max_total',
      });
    }
    // A switched-off limit is not checked.
    expect(fromDraft({ ...draft, max_total: { enabled: false, text: 'x' } })).toEqual({
      policy: { max_age_days: 30, max_per_workflow: 200, max_total: null },
    });
    expect(fromDraft({ ...draft, max_age_days: { enabled: true, text: ' 14 ' } })).toMatchObject({
      policy: { max_age_days: 14 },
    });
  });
});

describe('settings store', () => {
  it('loads the settings, storage numbers and versions together', async () => {
    await useSettings.getState().load();
    const state = useSettings.getState();
    expect(state.status).toBe('ready');
    expect(state.retention).toEqual({ max_age_days: 30, max_per_workflow: 200, max_total: 5000 });
    expect(state.background).toEqual({
      launch_at_login: false,
      close_to_tray: true,
      automations_paused: false,
    });
    expect(state.storage?.history.execution_count).toBe(0);
    expect(state.info?.schema_version).toBe(1);
  });

  it('saves the retention, reports what was pruned and refreshes the numbers', async () => {
    const workflow = await seedWorkflow(backend, 'Busy');
    for (let i = 0; i < 3; i += 1) await runToEnd(backend, workflow.id);
    await useSettings.getState().load();
    expect(useSettings.getState().storage?.history.execution_count).toBe(3);

    const policy = { max_age_days: null, max_per_workflow: 1, max_total: null };
    expect(await useSettings.getState().saveRetention(policy)).toBe(2);
    expect(useSettings.getState().retention).toEqual(policy);
    expect(useSettings.getState().storage?.history.execution_count).toBe(1);
    expect((await backend.getSettings()).retention).toEqual(policy);

    await expect(
      useSettings.getState().saveRetention({ ...policy, max_total: 0 }),
    ).rejects.toMatchObject({ code: 'invalid' });
    expect(useSettings.getState().retention).toEqual(policy);
  });

  it('changes a background setting and keeps what the backend answered', async () => {
    await useSettings.getState().load();
    await useSettings.getState().setBackground({ automations_paused: true });
    expect(useSettings.getState().background?.automations_paused).toBe(true);
    expect((await backend.getSettings()).background.automations_paused).toBe(true);
  });

  it('reports a failing backend', async () => {
    setBackend({ ...backend, getSettings: () => Promise.reject(new Error('boom')) });
    await useSettings.getState().load();
    expect(useSettings.getState().status).toBe('error');
  });
});
