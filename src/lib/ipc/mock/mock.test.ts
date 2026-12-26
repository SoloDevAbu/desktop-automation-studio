import { describe, expect, it } from 'vitest';
import type { ExecutionEvent, TriggerStatusEvent, Workflow } from '../../../bindings/index.ts';
import { edge, node, workflow } from '../../../test/workflows.ts';
import type { Backend } from '../backend.ts';
import { evaluate, render } from './expr.ts';
import { createMockBackend } from './index.ts';

/** Saves `draft`, runs it and resolves with every event once the execution has finished. */
async function runToEnd(backend: Backend, draft: Workflow): Promise<ExecutionEvent[]> {
  const events: ExecutionEvent[] = [];
  const finished = new Promise<void>((resolve) => {
    void backend.onExecutionEvent((event) => {
      events.push(event);
      if (event.type === 'execution_finished') resolve();
    });
  });
  const { id } = await backend.saveWorkflow(draft);
  await backend.runWorkflow(id);
  await finished;
  return events;
}

function statuses(events: ExecutionEvent[]): Record<string, string> {
  const result: Record<string, string> = {};
  for (const event of events) {
    if (event.type === 'node_finished') result[event.node.node_id] = event.node.status;
  }
  return result;
}

const fast = (): Backend => createMockBackend({ stepMs: 0 });

describe('mock expressions', () => {
  const scope = { input: { size: 2048, name: 'a.png', tags: ['x', 'y'] }, vars: { limit: 1024 } };

  it('evaluates comparisons, logic and access', () => {
    expect(evaluate('input.size > vars.limit && !vars.dry', scope)).toBe(true);
    expect(evaluate('input.tags[-1]', scope)).toBe('y');
    expect(evaluate('input.missing ?? "none"', scope)).toBe('none');
    expect(evaluate('input.size > 4096 ? "big" : "small"', scope)).toBe('small');
    expect(evaluate('{{ upper(input.name) }}', scope)).toBe('A.PNG');
  });

  it('keeps the type of a single placeholder and renders mixed text to a string', () => {
    expect(render('{{ input.size }}', scope)).toBe(2048);
    expect(render('{{ input.name }} is {{ input.size / 1024 }} KiB', scope)).toBe('a.png is 2 KiB');
  });

  it('reports syntax errors', () => {
    expect(() => evaluate('input.size >', scope)).toThrow();
  });
});

describe('mock backend: workflows', () => {
  it('serves node metadata sorted by id', async () => {
    const types = await fast().listNodeTypes();
    const ids = types.map((meta) => meta.id);
    expect(ids).toEqual([...ids].sort());
    expect(ids).toContain('trigger.manual');
    expect(types.find((meta) => meta.id === 'logic.if')?.outputs.map((port) => port.id)).toEqual([
      'true',
      'false',
    ]);
  });

  it('creates, saves, duplicates, toggles and deletes', async () => {
    const backend = fast();
    const created = await backend.createWorkflow('  First  ');
    expect(created).toMatchObject({ name: 'First', nodes: [], enabled: false });

    const summary = await backend.saveWorkflow({
      ...created,
      nodes: [node('manual', 'trigger.manual')],
    });
    expect(summary.node_count).toBe(1);

    const copy = await backend.duplicateWorkflow(created.id);
    expect(copy).toMatchObject({ name: 'First (copy)', enabled: false });
    expect(copy.id).not.toBe(created.id);

    expect((await backend.setWorkflowEnabled(created.id, true)).enabled).toBe(true);
    expect(await backend.listWorkflows()).toHaveLength(2);

    await backend.deleteWorkflow(created.id);
    expect((await backend.listWorkflows()).map((item) => item.id)).toEqual([copy.id]);
  });

  it('rejects like the real backend', async () => {
    const backend = fast();
    await expect(backend.createWorkflow('  ')).rejects.toMatchObject({ code: 'invalid' });
    await expect(backend.getWorkflow('nope')).rejects.toMatchObject({ code: 'not_found' });
    await expect(backend.getExecution('nope')).rejects.toMatchObject({ code: 'not_found' });
  });

  it('never hands out its own objects', async () => {
    const backend = fast();
    const created = await backend.createWorkflow('Mine');
    created.name = 'Changed outside';
    expect((await backend.getWorkflow(created.id)).name).toBe('Mine');
  });

  it('keeps workflows in the given storage', async () => {
    const data = new Map<string, string>();
    const storage = {
      getItem: (key: string) => data.get(key) ?? null,
      setItem: (key: string, value: string) => void data.set(key, value),
    };
    const created = await createMockBackend({ storage }).createWorkflow('Kept');
    const reopened = createMockBackend({ storage });
    expect((await reopened.getWorkflow(created.id)).name).toBe('Kept');
  });

  it('finds workflows by word prefix', async () => {
    const backend = fast();
    await backend.createWorkflow('Resize photos');
    await backend.createWorkflow('Backup documents');
    const results = await backend.search('pho');
    expect(results.workflows.map((item) => item.name)).toEqual(['Resize photos']);
  });
});

describe('mock backend: validation', () => {
  it('reports an empty workflow', async () => {
    expect(await fast().validateWorkflow(workflow([]))).toMatchObject([{ code: 'empty' }]);
  });

  it('points at missing required fields and bad expressions', async () => {
    const issues = await fast().validateWorkflow(
      workflow([
        node('manual', 'trigger.manual'),
        node('set', 'logic.set_variable'),
        node('check', 'logic.if', { condition: 'input.size >' }),
        node('later', 'future.node'),
      ]),
    );
    expect(issues).toEqual(
      expect.arrayContaining([
        expect.objectContaining({ code: 'missing_config', node_id: 'set', field: 'name' }),
        expect.objectContaining({
          code: 'invalid_expression',
          node_id: 'check',
          field: 'condition',
        }),
        expect.objectContaining({ code: 'unknown_node_type', node_id: 'later' }),
      ]),
    );
  });

  it('only requires a conditional field while it is shown', async () => {
    const backend = fast();
    const request = (method: string) =>
      workflow([node('http', 'network.http_request', { url: 'https://example.com', method })]);
    expect(await backend.validateWorkflow(request('GET'))).toEqual([]);
    expect(await backend.validateWorkflow(request('POST'))).toMatchObject([
      { code: 'missing_config', field: 'body' },
    ]);
  });

  it('reports unknown ports and cycles', async () => {
    const backend = fast();
    const nodes = [node('a', 'util.log'), node('b', 'util.log')];
    expect(await backend.validateWorkflow(workflow(nodes, [edge('a.nope', 'b')]))).toMatchObject([
      { code: 'unknown_port', edge_id: 'a.nope->b' },
    ]);
    expect(
      await backend.validateWorkflow(workflow(nodes, [edge('a', 'b'), edge('b', 'a')])),
    ).toMatchObject([{ code: 'cycle' }]);
  });

  it('refuses to run an invalid workflow and returns the issues', async () => {
    const backend = fast();
    const { id } = await backend.saveWorkflow(workflow([node('set', 'logic.set_variable')]));
    await expect(backend.runWorkflow(id)).rejects.toMatchObject({
      code: 'validation',
      issues: [{ code: 'missing_config', node_id: 'set', field: 'name' }],
    });
  });
});

describe('mock backend: simulated executions', () => {
  it('emits events in order and records the run', async () => {
    const backend = fast();
    const events = await runToEnd(
      backend,
      workflow(
        [
          node('manual', 'trigger.manual', { payload: { size: 2048 } }),
          node('say', 'util.log', { message: 'size is {{ input.size }}' }),
        ],
        [edge('manual', 'say')],
      ),
    );

    expect(events.map((event) => event.type)).toEqual([
      'execution_started',
      'node_started',
      'node_finished',
      'node_started',
      'log',
      'node_finished',
      'execution_finished',
    ]);
    expect(events.at(-1)).toMatchObject({ status: 'success', error: null });
    const log = events.find((event) => event.type === 'log');
    expect(log).toMatchObject({
      entry: { node_id: 'say', level: 'info', message: 'size is 2048' },
    });

    const executionId = events[0]!.execution_id;
    const detail = await backend.getExecution(executionId);
    expect(detail.execution.status).toBe('success');
    expect(detail.nodes.map((entry) => entry.node_id)).toEqual(['manual', 'say']);
    expect(detail.nodes[1]).toMatchObject({
      status: 'success',
      output: { size: 2048 },
      run_count: 1,
    });
    expect(await backend.listRunningExecutions()).toEqual([]);
    expect((await backend.listWorkflows())[0]).toMatchObject({ last_run_status: 'success' });
  });

  it('follows one branch of an if/else and skips the other', async () => {
    const events = await runToEnd(
      fast(),
      workflow(
        [
          node('manual', 'trigger.manual', { payload: { size: 10 } }),
          node('set', 'logic.set_variable', { name: 'limit', value: 100 }),
          node('check', 'logic.if', { condition: 'input.size > vars.limit' }),
          node('big', 'util.log', { message: 'big' }),
          node('small', 'util.log', { message: 'small' }),
          node('after_big', 'util.log'),
          node('unreached', 'util.log'),
        ],
        [
          edge('manual', 'set'),
          edge('set', 'check'),
          edge('check.true', 'big'),
          edge('check.false', 'small'),
          edge('big', 'after_big'),
        ],
      ),
    );
    expect(statuses(events)).toEqual({
      manual: 'success',
      set: 'success',
      check: 'success',
      big: 'skipped',
      small: 'success',
      after_big: 'skipped',
    });
  });

  it('runs a loop body once per item, then continues from done', async () => {
    const events = await runToEnd(
      fast(),
      workflow(
        [
          node('manual', 'trigger.manual', { payload: ['a', 'b', 'c'] }),
          node('each', 'logic.loop'),
          node('say', 'util.log', { message: '{{ index }}:{{ item }}' }),
          node('end', 'util.log', { message: 'did {{ input.count }}' }),
        ],
        [edge('manual', 'each'), edge('each.item', 'say'), edge('each.done', 'end')],
      ),
    );
    const logs = events.flatMap((event) => (event.type === 'log' ? [event.entry.message] : []));
    expect(logs).toEqual(['0:a', '1:b', '2:c', 'did 3']);
    const iterations = events.flatMap((event) =>
      event.type === 'node_finished' && event.node.node_id === 'say' ? [event.iteration] : [],
    );
    expect(iterations).toEqual([0, 1, 2]);
    const last = events.findLast(
      (event) => event.type === 'node_finished' && event.node.node_id === 'say',
    );
    expect(last).toMatchObject({ node: { run_count: 3, status: 'success' } });
  });

  it('fails the execution when a node fails, unless it continues on error', async () => {
    const failing = (extra: object) =>
      workflow(
        [
          node('manual', 'trigger.manual'),
          node('call', 'network.http_request', { url: 'https://fail.test' }, extra),
          node('after', 'util.log', { message: 'got {{ input.error }}' }),
        ],
        [edge('manual', 'call'), edge('call', 'after')],
      );

    const stopped = await runToEnd(fast(), failing({}));
    expect(statuses(stopped)).toEqual({ manual: 'success', call: 'failed' });
    expect(stopped.at(-1)).toMatchObject({ status: 'failed' });

    const continued = await runToEnd(fast(), failing({ continue_on_error: true }));
    expect(statuses(continued)).toEqual({ manual: 'success', call: 'failed', after: 'success' });
    expect(continued.at(-1)).toMatchObject({ status: 'success' });
  });

  it('skips disabled nodes and what only they feed', async () => {
    const events = await runToEnd(
      fast(),
      workflow(
        [
          node('manual', 'trigger.manual'),
          node('off', 'util.log', {}, { disabled: true }),
          node('after', 'util.log'),
        ],
        [edge('manual', 'off'), edge('off', 'after')],
      ),
    );
    expect(statuses(events)).toEqual({ manual: 'success', off: 'skipped', after: 'skipped' });
  });

  it('cancels a running execution', async () => {
    const backend = fast();
    const events: ExecutionEvent[] = [];
    const finished = new Promise<void>((resolve) => {
      void backend.onExecutionEvent((event) => {
        events.push(event);
        if (event.type === 'node_started' && event.node_id === 'wait') {
          void backend.cancelExecution(event.execution_id);
        }
        if (event.type === 'execution_finished') resolve();
      });
    });
    const { id } = await backend.saveWorkflow(
      workflow(
        [
          node('manual', 'trigger.manual'),
          node('wait', 'logic.delay', { duration: 2, unit: 'seconds' }),
          node('after', 'util.log'),
        ],
        [edge('manual', 'wait'), edge('wait', 'after')],
      ),
    );
    const executionId = await backend.runWorkflow(id);
    await finished;

    expect(statuses(events)).toEqual({ manual: 'success', wait: 'cancelled' });
    expect(events.at(-1)).toMatchObject({ status: 'cancelled' });
    expect(await backend.cancelExecution(executionId)).toBe(false);
  });

  it('stops delivering events after unsubscribing', async () => {
    const backend = fast();
    const seen: ExecutionEvent[] = [];
    const stop = await backend.onExecutionEvent((event) => seen.push(event));
    stop();
    await runToEnd(backend, workflow([node('manual', 'trigger.manual')]));
    expect(seen).toEqual([]);
  });

  it('lists, filters and clears history', async () => {
    const backend = fast();
    await runToEnd(backend, workflow([node('manual', 'trigger.manual')], [], 'one'));
    await runToEnd(backend, workflow([node('manual', 'trigger.manual')], [], 'two'));
    expect(await backend.listExecutions()).toHaveLength(2);
    expect(await backend.listExecutions({ workflow_id: 'one' })).toHaveLength(1);
    expect(await backend.clearHistory('one')).toBe(1);
    expect(await backend.listExecutions()).toHaveLength(1);
  });
});

describe('mock backend: background', () => {
  const scheduled = (id: string, enabled: boolean): Workflow => ({
    ...workflow([node('clock', 'trigger.schedule'), node('manual', 'trigger.manual')], [], id),
    enabled,
  });

  it('serves the trigger node types', async () => {
    const ids = (await fast().listNodeTypes()).map((meta) => meta.id);
    expect(ids).toEqual(
      expect.arrayContaining([
        'trigger.app_launched',
        'trigger.file_watch',
        'trigger.hotkey',
        'trigger.schedule',
      ]),
    );
  });

  it('keeps settings and applies a patch field by field', async () => {
    const backend = fast();
    expect(await backend.getBackgroundSettings()).toEqual({
      launch_at_login: false,
      close_to_tray: true,
      automations_paused: false,
    });
    expect(await backend.setBackgroundSettings({ launch_at_login: true })).toEqual({
      launch_at_login: true,
      close_to_tray: true,
      automations_paused: false,
    });
  });

  it('lists the triggers of enabled workflows and announces changes', async () => {
    const backend = fast();
    const seen: TriggerStatusEvent[] = [];
    const stop = await backend.onTriggerStatus((event) => seen.push(event));

    await backend.saveWorkflow(scheduled('on', true));
    await backend.saveWorkflow(scheduled('off', false));
    expect(await backend.listTriggerStatus()).toMatchObject([
      { workflow_id: 'on', node_id: 'clock', type_id: 'trigger.schedule', state: 'active' },
    ]);
    expect(await backend.listTriggerStatus('off')).toEqual([]);

    await backend.setWorkflowEnabled('off', true);
    expect(await backend.listTriggerStatus('off')).toHaveLength(1);
    await backend.setBackgroundSettings({ automations_paused: true });
    expect(seen.at(-1)).toMatchObject({ paused: true });
    expect(seen.at(-1)!.triggers.map((trigger) => trigger.state)).toEqual(['paused', 'paused']);

    await backend.deleteWorkflow('off');
    expect(seen.at(-1)!.triggers).toHaveLength(1);
    stop();
    await backend.deleteWorkflow('on');
    expect(seen.at(-1)!.triggers).toHaveLength(1);
  });

  it('gives an interval schedule a next run and reports a trigger that cannot be armed', async () => {
    let time = 1_000_000;
    const backend = createMockBackend({ stepMs: 0, now: () => time });
    await backend.saveWorkflow({
      ...workflow(
        [
          node('clock', 'trigger.schedule', { every: 10, unit: 'minutes' }),
          node('cron', 'trigger.schedule', { mode: 'cron', cron: '0 9 * * *' }),
          node('watch', 'trigger.file_watch'),
        ],
        [],
        'wf',
      ),
      enabled: true,
    });
    const status = await backend.listTriggerStatus('wf');
    expect(status).toMatchObject([
      { node_id: 'clock', state: 'active', message: null, next_run_at: 1_600_000 },
      { node_id: 'cron', state: 'active', next_run_at: null },
      { node_id: 'watch', state: 'error', message: 'Folder is required', next_run_at: null },
    ]);

    // The schedule keeps its rhythm as time passes.
    time += 1_500_000;
    expect((await backend.listTriggerStatus('wf'))[0]!.next_run_at).toBe(2_800_000);
  });

  it('mirrors the guard settings of the trigger types', async () => {
    const types = await fast().listNodeTypes();
    const defaultOf = (id: string, key: string) =>
      types.find((meta) => meta.id === id)!.config.find((field) => field.key === key)?.default;
    expect(defaultOf('trigger.file_watch', 'rate_limit')).toBe(600);
    expect(defaultOf('trigger.hotkey', 'rate_limit')).toBe(60);
    expect(defaultOf('trigger.app_launched', 'rate_limit')).toBe(60);
    expect(defaultOf('trigger.schedule', 'rate_limit')).toBeUndefined();
    expect(defaultOf('trigger.schedule', 'catch_up')).toBe(true);
  });
});
