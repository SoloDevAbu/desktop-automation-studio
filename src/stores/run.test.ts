import { beforeEach, describe, expect, it, vi } from 'vitest';
import type { Backend } from '../lib/ipc/index.ts';
import { setBackend } from '../lib/ipc/index.ts';
import { createMockBackend } from '../lib/ipc/mock/index.ts';
import { edge, node, workflow } from '../test/workflows.ts';
import { selectDirty, useEditor } from './editor.ts';
import { useNodeTypes } from './nodeTypes.ts';
import { selectIsRunning, useRun } from './run.ts';

const run = () => useRun.getState();
const editor = () => useEditor.getState();

let backend: Backend;

/** Opens `draft` the way the editor page does: load it, follow its runs, listen for events. */
async function open(draft = workflow([])): Promise<string> {
  const { id } = await backend.saveWorkflow(draft);
  await backend.onExecutionEvent((event) => run().handleEvent(event));
  await editor().load(id);
  await run().follow(id);
  return id;
}

const finished = () => vi.waitFor(() => expect(selectIsRunning(run())).toBe(false));

beforeEach(() => {
  backend = createMockBackend({ stepMs: 0 });
  setBackend(backend);
  useNodeTypes.setState({ status: 'idle', list: [], byId: {} });
});

describe('run store', () => {
  it('tracks live node statuses, outputs and logs of a manual run', async () => {
    await open(
      workflow(
        [
          node('manual', 'trigger.manual', { payload: { size: 5 } }),
          node('check', 'logic.if', { condition: 'input.size > 100' }),
          node('big', 'util.log', { message: 'big' }),
          node('small', 'util.log', { message: 'small {{ input.size }}' }),
        ],
        [edge('manual', 'check'), edge('check.true', 'big'), edge('check.false', 'small')],
      ),
    );

    await run().run();
    expect(selectIsRunning(run())).toBe(true);
    await finished();

    expect(run().status).toBe('success');
    expect(run().order).toEqual(['manual', 'check', 'big', 'small']);
    expect(
      Object.fromEntries(Object.entries(run().nodes).map(([id, item]) => [id, item.status])),
    ).toEqual({
      manual: 'success',
      check: 'success',
      big: 'skipped',
      small: 'success',
    });
    expect(run().nodes.small).toMatchObject({ output: { size: 5 }, run_count: 1, name: 'Log' });
    expect(run().logs.map((entry) => entry.message)).toEqual(['small 5']);
    expect(run().durationMs).not.toBeNull();
  });

  it('saves unsaved changes before running', async () => {
    const id = await open();
    editor().addNode('trigger.manual', { x: 0, y: 0 });
    expect(selectDirty(editor())).toBe(true);

    await run().run();
    await finished();

    expect(selectDirty(editor())).toBe(false);
    expect((await backend.getWorkflow(id)).nodes).toHaveLength(1);
    expect(run().status).toBe('success');
  });

  it('puts validation problems on the editor instead of running', async () => {
    await open(workflow([node('set', 'logic.set_variable')]));
    await run().run();

    expect(run().status).toBeNull();
    expect(editor().issues).toMatchObject([{ node_id: 'set', field: 'name' }]);
    expect(editor().notice).toMatch(/Fix the highlighted problems/);
  });

  it('shows a failure with its error', async () => {
    await open(
      workflow(
        [
          node('manual', 'trigger.manual'),
          node('call', 'network.http_request', { url: 'http://fail' }),
        ],
        [edge('manual', 'call')],
      ),
    );
    await run().run();
    await finished();

    expect(run().status).toBe('failed');
    expect(run().error).toMatch(/connection refused/);
    expect(run().nodes.call).toMatchObject({ status: 'failed' });
    expect(run().nodes.call!.error).toMatch(/connection refused/);
  });

  it('cancels the current run', async () => {
    await open(
      workflow(
        [node('manual', 'trigger.manual'), node('wait', 'logic.delay', { duration: 3 })],
        [edge('manual', 'wait')],
      ),
    );
    await run().run();
    await vi.waitFor(() => expect(run().nodes.wait?.status).toBe('running'));
    await run().cancel();
    await finished();

    expect(run().status).toBe('cancelled');
    expect(run().nodes.wait!.status).toBe('cancelled');
  });

  it('ignores executions of other workflows', async () => {
    await open(workflow([node('manual', 'trigger.manual')]));
    const other = await backend.saveWorkflow(workflow([node('manual', 'trigger.manual')]));
    await backend.runWorkflow(other.id);
    await vi.waitFor(async () => expect(await backend.listRunningExecutions()).toEqual([]));

    expect(run()).toMatchObject({ status: null, executionId: null, order: [] });
  });

  it('picks up a run that was already going when the editor opened', async () => {
    const { id } = await backend.saveWorkflow(
      workflow(
        [node('manual', 'trigger.manual'), node('wait', 'logic.delay', { duration: 3 })],
        [edge('manual', 'wait')],
      ),
    );
    const events: string[] = [];
    await backend.onExecutionEvent((event) => {
      events.push(event.type === 'node_started' ? `started:${event.node_id}` : event.type);
    });
    const executionId = await backend.runWorkflow(id);
    await vi.waitFor(() => expect(events).toContain('started:wait'));

    await backend.onExecutionEvent((event) => run().handleEvent(event));
    await run().follow(id);
    expect(run()).toMatchObject({ executionId, status: 'running' });
    expect(run().nodes.manual).toMatchObject({ status: 'success' });

    await run().cancel();
    await finished();
    expect(run().status).toBe('cancelled');
  });
});
