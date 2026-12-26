import { beforeEach, describe, expect, it, vi } from 'vitest';
import type { ExecutionQuery, ExecutionSummary } from '../bindings/index.ts';
import type { Backend } from '../lib/ipc/index.ts';
import { setBackend } from '../lib/ipc/index.ts';
import { createMockBackend } from '../lib/ipc/mock/index.ts';
import { runToEnd, seedWorkflow } from '../test/history.ts';
import { NO_FILTERS, PAGE_SIZE, resetHistory, toQuery, useHistory } from './history.ts';

let backend: Backend;
const state = () => useHistory.getState();
const ids = () => state().items.map((item) => item.id);

beforeEach(() => {
  backend = createMockBackend({ stepMs: 0 });
  setBackend(backend);
  resetHistory();
});

describe('toQuery', () => {
  it('sends only the filters that are set', () => {
    expect(toQuery(NO_FILTERS)).toEqual({ limit: PAGE_SIZE });
    expect(
      toQuery({ ...NO_FILTERS, workflowId: 'wf1', status: 'failed', search: '  disk full ' }, 'e9'),
    ).toEqual({
      limit: PAGE_SIZE,
      workflow_id: 'wf1',
      status: 'failed',
      search: 'disk full',
      before: 'e9',
    });
  });

  it('turns local days into an inclusive range of timestamps', () => {
    const query = toQuery({ ...NO_FILTERS, from: '2026-03-14', to: '2026-03-14' });
    expect(query.started_after).toBe(new Date(2026, 2, 14).getTime());
    expect(query.started_before).toBe(new Date(2026, 2, 15).getTime());
    expect(toQuery({ ...NO_FILTERS, from: 'soon' }).started_after).toBeUndefined();
  });
});

describe('history list', () => {
  it('loads newest first and filters by workflow, status and text', async () => {
    const good = await seedWorkflow(backend, 'Backup photos');
    const bad = await seedWorkflow(backend, 'Sync notes', { fail: true });
    const first = await runToEnd(backend, good.id);
    const failed = await runToEnd(backend, bad.id);
    const last = await runToEnd(backend, good.id);

    await state().load();
    expect(state().status).toBe('ready');
    expect(ids()).toEqual([last, failed, first]);
    expect(state().hasMore).toBe(false);

    await state().load({ workflowId: good.id });
    expect(ids()).toEqual([last, first]);
    await state().load({ workflowId: null, status: 'failed' });
    expect(ids()).toEqual([failed]);
    await state().load({ status: null, search: 'connection refu' });
    expect(ids()).toEqual([failed]);
    await state().load({ search: 'upload' });
    expect(ids()).toEqual([failed]);
    await state().load({ search: 'nothing-like-it' });
    expect(ids()).toEqual([]);
    expect(state().filters.search).toBe('nothing-like-it');
  });

  it('pages with the id of the last row and stops at a short page', async () => {
    const summary = (index: number): ExecutionSummary => ({
      id: `e${index}`,
      workflow_id: 'wf',
      workflow_name: 'Paged',
      trigger_kind: 'manual',
      trigger_node_id: null,
      status: 'success',
      started_at: 1_000_000 - index,
      ended_at: 1_000_001 - index,
      duration_ms: 1,
      error: null,
    });
    const all = Array.from({ length: PAGE_SIZE + 30 }, (_, index) => summary(index));
    const listExecutions = vi.fn(async (query: ExecutionQuery = {}) => {
      const start = query.before ? all.findIndex((item) => item.id === query.before) + 1 : 0;
      return all.slice(start, start + (query.limit ?? 50));
    });
    setBackend({ ...backend, listExecutions });

    await state().load();
    expect(state().items).toHaveLength(PAGE_SIZE);
    expect(state().hasMore).toBe(true);

    // Two calls while one is under way fetch the page once.
    await Promise.all([state().loadMore(), state().loadMore()]);
    expect(listExecutions).toHaveBeenCalledTimes(2);
    expect(listExecutions.mock.calls[1]![0]).toMatchObject({ before: `e${PAGE_SIZE - 1}` });
    expect(state().items).toHaveLength(PAGE_SIZE + 30);
    expect(state().hasMore).toBe(false);

    await state().loadMore();
    expect(listExecutions).toHaveBeenCalledTimes(2);
  });

  it('ignores an answer that arrives after the filters changed', async () => {
    const workflow = await seedWorkflow(backend, 'Slow');
    const executionId = await runToEnd(backend, workflow.id);
    const real = backend.listExecutions.bind(backend);
    let releaseFirst: () => void = () => undefined;
    let calls = 0;
    setBackend({
      ...backend,
      listExecutions: async (query) => {
        calls += 1;
        if (calls === 1) await new Promise<void>((resolve) => (releaseFirst = resolve));
        return real(query);
      },
    });

    const stale = state().load();
    await state().load({ status: 'failed' });
    expect(ids()).toEqual([]);
    releaseFirst();
    await stale;
    expect(ids()).toEqual([]);

    await state().load({ status: null });
    expect(ids()).toEqual([executionId]);
  });

  it('reports a failing backend', async () => {
    setBackend({ ...backend, listExecutions: () => Promise.reject(new Error('boom')) });
    await state().load();
    expect(state().status).toBe('error');
    expect(state().error).toBeTruthy();
  });
});

describe('live updates', () => {
  it('adds a run when it starts and completes it when it finishes', async () => {
    const workflow = await seedWorkflow(backend, 'Live');
    await state().load();
    const stop = state().watch();
    await Promise.resolve();

    const executionId = await runToEnd(backend, workflow.id);
    expect(ids()).toEqual([executionId]);
    expect(state().items[0]).toMatchObject({ status: 'success', workflow_name: 'Live' });
    expect(state().items[0]!.duration_ms).not.toBeNull();

    stop();
    await runToEnd(backend, workflow.id);
    expect(ids()).toEqual([executionId]);
  });

  it('keeps the list true to the status and workflow filters', async () => {
    const good = await seedWorkflow(backend, 'Good');
    const bad = await seedWorkflow(backend, 'Bad', { fail: true });

    await state().load({ status: 'running' });
    state().handleEvent({
      type: 'execution_started',
      execution_id: 'live1',
      workflow_id: good.id,
      workflow_name: 'Good',
      trigger_kind: 'manual',
      trigger_node_id: null,
      started_at: 5,
    });
    expect(ids()).toEqual(['live1']);
    state().handleEvent({
      type: 'execution_finished',
      execution_id: 'live1',
      workflow_id: good.id,
      status: 'success',
      ended_at: 9,
      duration_ms: 4,
      error: null,
    });
    expect(ids()).toEqual([]);

    // A run of another workflow never enters a list filtered to one workflow.
    await state().load({ status: null, workflowId: good.id });
    const stop = state().watch();
    await Promise.resolve();
    await runToEnd(backend, bad.id);
    expect(ids()).toEqual([]);
    stop();
  });

  it('asks the backend when only it can tell whether a finished run matches', async () => {
    vi.useFakeTimers();
    try {
      const bad = await seedWorkflow(backend, 'Bad', { fail: true });
      await state().load({ status: 'failed' });
      const stop = state().watch();
      await Promise.resolve();

      const executionId = await backend.runWorkflow(bad.id);
      await vi.advanceTimersByTimeAsync(50);
      expect(ids()).toEqual([]);
      await vi.advanceTimersByTimeAsync(400);
      expect(ids()).toEqual([executionId]);
      stop();
    } finally {
      vi.useRealTimers();
    }
  });

  it('keeps the pages already loaded when a run arrives under a search or date filter', async () => {
    vi.useFakeTimers();
    try {
      const summary = (index: number): ExecutionSummary => ({
        id: `e${index}`,
        workflow_id: 'wf',
        workflow_name: 'Every minute',
        trigger_kind: 'manual',
        trigger_node_id: null,
        status: 'success',
        started_at: 1_000_000 - index,
        ended_at: 1_000_001 - index,
        duration_ms: 1,
        error: null,
      });
      // 2.5 pages of matching runs; index 0 is the newest.
      let all = Array.from({ length: PAGE_SIZE * 2 + 50 }, (_, index) => summary(index));
      const listExecutions = vi.fn(async (query: ExecutionQuery = {}) => {
        const start = query.before ? all.findIndex((item) => item.id === query.before) + 1 : 0;
        return all.slice(start, start + (query.limit ?? 50));
      });
      setBackend({ ...backend, listExecutions });

      for (const patch of [{ search: 'minute' }, { search: '', from: '2020-01-01' }]) {
        all = all.filter((item) => item.id !== 'new' && item.id !== 'newer');
        listExecutions.mockClear();
        await state().load({ ...NO_FILTERS, ...patch });
        await state().loadMore();
        expect(state().items).toHaveLength(PAGE_SIZE * 2);
        expect(state().hasMore).toBe(true);
        const loaded = ids();

        // A run starts and one that was never listed finishes; both match the filter.
        all = [
          { ...summary(-2), id: 'newer', status: 'running', ended_at: null, duration_ms: null },
          { ...summary(-1), id: 'new' },
          // The backend has news about a row that is already shown, too.
          { ...all[0]!, error: 'updated' },
          ...all.slice(1),
        ];
        state().handleEvent({
          type: 'execution_started',
          execution_id: 'newer',
          workflow_id: 'wf',
          workflow_name: 'Every minute',
          trigger_kind: 'manual',
          trigger_node_id: null,
          started_at: 1_000_002,
        });
        state().handleEvent({
          type: 'execution_finished',
          execution_id: 'new',
          workflow_id: 'wf',
          status: 'success',
          ended_at: 1_000_002,
          duration_ms: 1,
          error: null,
        });
        expect(ids()).toEqual(loaded); // nothing happens before the debounce
        await vi.advanceTimersByTimeAsync(400);

        // Both pages are still there, with the new runs on top and the changed row updated.
        expect(ids()).toEqual(['newer', 'new', ...loaded]);
        expect(state().items[2]).toMatchObject({ id: 'e0', error: 'updated' });
        expect(state().hasMore).toBe(true);
        // One query for the first page only: the two events were answered together.
        expect(listExecutions).toHaveBeenCalledTimes(3);
        expect(listExecutions.mock.calls[2]![0]).not.toHaveProperty('before');

        // Paging continues from the same last row.
        await state().loadMore();
        expect(listExecutions.mock.calls[3]![0]).toMatchObject({ before: `e${PAGE_SIZE * 2 - 1}` });
        expect(state().items).toHaveLength(PAGE_SIZE * 2 + 50 + 2);
        expect(state().hasMore).toBe(false);
      }
    } finally {
      vi.useRealTimers();
    }
  });

  it('keeps loaded pages under a status filter when a run joins it', async () => {
    vi.useFakeTimers();
    try {
      const summary = (index: number): ExecutionSummary => ({
        id: `f${index}`,
        workflow_id: 'wf',
        workflow_name: 'Flaky',
        trigger_kind: 'manual',
        trigger_node_id: null,
        status: 'failed',
        started_at: 1_000_000 - index,
        ended_at: 1_000_001 - index,
        duration_ms: 1,
        error: 'boom',
      });
      let all = Array.from({ length: PAGE_SIZE * 2 + 1 }, (_, index) => summary(index));
      setBackend({
        ...backend,
        listExecutions: async (query: ExecutionQuery = {}) => {
          const start = query.before ? all.findIndex((item) => item.id === query.before) + 1 : 0;
          return all.slice(start, start + (query.limit ?? 50));
        },
      });
      await state().load({ status: 'failed' });
      await state().loadMore();
      const loaded = ids();
      expect(loaded).toHaveLength(PAGE_SIZE * 2);

      all = [{ ...summary(-1), id: 'late' }, ...all];
      state().handleEvent({
        type: 'execution_finished',
        execution_id: 'late',
        workflow_id: 'wf',
        status: 'failed',
        ended_at: 1_000_002,
        duration_ms: 1,
        error: 'boom',
      });
      await vi.advanceTimersByTimeAsync(400);
      expect(ids()).toEqual(['late', ...loaded]);
      expect(state().hasMore).toBe(true);
    } finally {
      vi.useRealTimers();
    }
  });

  it('starts the list afresh when a whole page of runs arrived while it was not watched', async () => {
    const summary = (index: number): ExecutionSummary => ({
      id: `g${index}`,
      workflow_id: 'wf',
      workflow_name: 'Busy',
      trigger_kind: 'manual',
      trigger_node_id: null,
      status: 'success',
      started_at: 1_000_000 - index,
      ended_at: 1_000_001 - index,
      duration_ms: 1,
      error: null,
    });
    let all = Array.from({ length: 10 }, (_, index) => summary(index));
    setBackend({
      ...backend,
      listExecutions: async (query: ExecutionQuery = {}) => all.slice(0, query.limit ?? 50),
    });
    await state().load({ search: 'busy' });
    expect(state().items).toHaveLength(10);

    // More new runs than a page holds: merging could leave a hole between the pages.
    all = [
      ...Array.from({ length: PAGE_SIZE + 5 }, (_, index) => summary(-1 - index)).reverse(),
      ...all,
    ];
    await state().refreshNewest();
    expect(ids()).toEqual(all.slice(0, PAGE_SIZE).map((item) => item.id));
    expect(state().hasMore).toBe(true);
  });
});

describe('run details', () => {
  it('loads one run and follows it while it is running', async () => {
    const workflow = await seedWorkflow(backend, 'Detail');
    const executionId = await runToEnd(backend, workflow.id);

    await state().select(executionId);
    expect(state().selectedId).toBe(executionId);
    expect(state().detail?.nodes.map((node) => node.node_id)).toEqual(['start', 'greet']);
    expect(state().detail?.logs.map((entry) => entry.message)).toEqual(['hello from Detail']);

    // Live events of the open run are folded into the detail.
    const detail = state().detail!;
    useHistory.setState({
      detail: { ...detail, execution: { ...detail.execution, status: 'running' }, nodes: [] },
    });
    state().handleEvent({
      type: 'node_started',
      execution_id: executionId,
      node_id: 'start',
      iteration: null,
      started_at: 1,
    });
    expect(state().detail?.nodes).toMatchObject([{ node_id: 'start', status: 'running' }]);
    state().handleEvent({
      type: 'node_finished',
      execution_id: executionId,
      iteration: null,
      node: { ...detail.nodes[0]!, output: { fresh: true } },
    });
    expect(state().detail?.nodes).toMatchObject([{ status: 'success', output: { fresh: true } }]);
    state().handleEvent({
      type: 'log',
      execution_id: executionId,
      entry: { node_id: 'start', level: 'warn', message: 'live line', timestamp: 2 },
    });
    expect(state().detail?.logs.at(-1)?.message).toBe('live line');
    // Events of other runs are ignored.
    state().handleEvent({
      type: 'log',
      execution_id: 'someone-else',
      entry: { node_id: null, level: 'info', message: 'not mine', timestamp: 3 },
    });
    expect(state().detail?.logs.at(-1)?.message).toBe('live line');

    await state().select(null);
    expect(state().detail).toBeNull();
  });

  it('reports a run that no longer exists', async () => {
    await state().select('gone');
    expect(state().detail).toBeNull();
    expect(state().detailError).toContain('gone');
  });

  it('deletes one run and clears the rest', async () => {
    const one = await seedWorkflow(backend, 'One');
    const two = await seedWorkflow(backend, 'Two');
    const first = await runToEnd(backend, one.id);
    const second = await runToEnd(backend, two.id);
    const third = await runToEnd(backend, two.id);
    await state().load();
    await state().select(first);

    await state().remove(first);
    expect(ids()).toEqual([third, second]);
    expect(state().selectedId).toBeNull();
    await expect(backend.getExecution(first)).rejects.toMatchObject({ code: 'not_found' });

    await state().select(second);
    expect(await state().clear(two.id)).toBe(2);
    expect(ids()).toEqual([]);
    expect(state().selectedId).toBeNull();
  });
});
