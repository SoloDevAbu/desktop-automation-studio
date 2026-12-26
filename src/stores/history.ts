import { create } from 'zustand';
import type {
  ExecutionDetail,
  ExecutionEvent,
  ExecutionQuery,
  ExecutionStatus,
  ExecutionSummary,
  NodeRun,
} from '../bindings/index.ts';
import { errorMessage, ipc } from '../lib/ipc/index.ts';
import type { Unlisten } from '../lib/ipc/index.ts';

export interface HistoryFilters {
  workflowId: string | null;
  status: ExecutionStatus | null;
  /** Free text, matched by the backend's full-text index. */
  search: string;
  /** First and last day to show, as `YYYY-MM-DD` in local time; empty for no bound. */
  from: string;
  to: string;
}

export const NO_FILTERS: HistoryFilters = {
  workflowId: null,
  status: null,
  search: '',
  from: '',
  to: '',
};

export const PAGE_SIZE = 100;
const MAX_LOGS = 1000;
const REFRESH_DELAY_MS = 300;

interface HistoryState {
  filters: HistoryFilters;
  status: 'idle' | 'loading' | 'ready' | 'error';
  error: string | null;
  items: ExecutionSummary[];
  /** False once a page came back short: there is nothing older to load. */
  hasMore: boolean;
  loadingMore: boolean;

  selectedId: string | null;
  detail: ExecutionDetail | null;
  detailError: string | null;

  /** Loads the first page for `filters` (the current ones when omitted). */
  load(filters?: Partial<HistoryFilters>): Promise<void>;
  loadMore(): Promise<void>;
  select(executionId: string | null): Promise<void>;
  remove(executionId: string): Promise<void>;
  /** Clears the finished runs of one workflow, or of all. Resolves with how many were removed. */
  clear(workflowId: string | null): Promise<number>;
  cancel(executionId: string): Promise<void>;
  /** Fetches the newest runs for the current filters and merges them into the loaded list. */
  refreshNewest(): Promise<void>;
  handleEvent(event: ExecutionEvent): void;
  /** Starts following live execution events. Returns the function that stops it. */
  watch(): Unlisten;
}

/** Local midnight at the start of a `YYYY-MM-DD` day, plus `addDays`. */
function dayStart(day: string, addDays = 0): number | undefined {
  const match = /^(\d{4})-(\d{2})-(\d{2})$/.exec(day);
  if (!match) return undefined;
  const [, year, month, date] = match;
  return new Date(Number(year), Number(month) - 1, Number(date) + addDays).getTime();
}

export function toQuery(filters: HistoryFilters, before?: string): ExecutionQuery {
  const query: ExecutionQuery = { limit: PAGE_SIZE };
  if (filters.workflowId) query.workflow_id = filters.workflowId;
  if (filters.status) query.status = filters.status;
  if (filters.search.trim()) query.search = filters.search.trim();
  const after = dayStart(filters.from);
  const until = dayStart(filters.to, 1);
  if (after !== undefined) query.started_after = after;
  if (until !== undefined) query.started_before = until;
  if (before) query.before = before;
  return query;
}

/** True when only the backend can tell whether an execution belongs in the list. */
function needsBackend(filters: HistoryFilters): boolean {
  return filters.search.trim() !== '' || filters.from !== '' || filters.to !== '';
}

function upsertNode(nodes: NodeRun[], node: NodeRun): NodeRun[] {
  const index = nodes.findIndex((candidate) => candidate.node_id === node.node_id);
  if (index < 0) return [...nodes, node];
  return nodes.map((candidate, i) => (i === index ? node : candidate));
}

// Guards against answers that arrive after the question changed.
let listRequest = 0;
let detailRequest = 0;
let refreshTimer: ReturnType<typeof setTimeout> | null = null;

export const useHistory = create<HistoryState>((set, get) => ({
  filters: NO_FILTERS,
  status: 'idle',
  error: null,
  items: [],
  hasMore: false,
  loadingMore: false,
  selectedId: null,
  detail: null,
  detailError: null,

  async load(patch) {
    const filters = { ...get().filters, ...patch };
    const request = ++listRequest;
    set({ filters, status: get().status === 'ready' ? 'ready' : 'loading' });
    try {
      const items = await ipc.listExecutions(toQuery(filters));
      if (request !== listRequest) return;
      set({
        status: 'ready',
        error: null,
        items,
        hasMore: items.length === PAGE_SIZE,
        loadingMore: false,
      });
    } catch (error) {
      if (request === listRequest) set({ status: 'error', error: errorMessage(error) });
    }
  },

  async loadMore() {
    const { items, hasMore, loadingMore, filters, status } = get();
    const last = items.at(-1);
    if (!last || !hasMore || loadingMore || status !== 'ready') return;
    const request = listRequest;
    set({ loadingMore: true });
    try {
      const page = await ipc.listExecutions(toQuery(filters, last.id));
      if (request !== listRequest) return;
      const known = new Set(get().items.map((item) => item.id));
      set({
        items: [...get().items, ...page.filter((item) => !known.has(item.id))],
        hasMore: page.length === PAGE_SIZE,
        loadingMore: false,
      });
    } catch (error) {
      if (request === listRequest) set({ loadingMore: false, error: errorMessage(error) });
    }
  },

  async select(executionId) {
    const request = ++detailRequest;
    if (!executionId) {
      set({ selectedId: null, detail: null, detailError: null });
      return;
    }
    if (get().selectedId !== executionId) {
      set({ selectedId: executionId, detail: null, detailError: null });
    }
    try {
      const detail = await ipc.getExecution(executionId);
      if (request === detailRequest) set({ detail, detailError: null });
    } catch (error) {
      if (request === detailRequest) set({ detail: null, detailError: errorMessage(error) });
    }
  },

  async remove(executionId) {
    await ipc.deleteExecution(executionId);
    set({ items: get().items.filter((item) => item.id !== executionId) });
    if (get().selectedId === executionId) await get().select(null);
  },

  async clear(workflowId) {
    const removed = await ipc.clearHistory(workflowId ?? undefined);
    const { selectedId, detail } = get();
    await get().load();
    // The open run may be among those cleared; a running one is kept.
    if (selectedId && detail?.execution.status !== 'running') {
      if (!get().items.some((item) => item.id === selectedId)) await get().select(null);
    }
    return removed;
  },

  async cancel(executionId) {
    await ipc.cancelExecution(executionId);
  },

  async refreshNewest() {
    const { filters, status } = get();
    if (status !== 'ready') return;
    const request = listRequest;
    let newest: ExecutionSummary[];
    try {
      newest = await ipc.listExecutions(toQuery(filters));
    } catch {
      return; // The list stays as it is; the next event or reload tries again.
    }
    if (request !== listRequest) return;
    const items = get().items;
    const fresh = new Map(newest.map((item) => [item.id, item]));
    const overlaps = items.some((item) => fresh.has(item.id));
    if (items.length > 0 && !overlaps && newest.length === PAGE_SIZE) {
      // A whole page of runs is newer than anything shown: rows may be missing in between, so
      // only a fresh list is correct.
      set({ items: newest, hasMore: true });
      return;
    }
    // Rows already loaded stay (updated where the backend has news), new ones join them, and
    // the pages loaded so far and `hasMore` are left alone.
    const known = new Set(items.map((item) => item.id));
    const merged = [
      ...newest.filter((item) => !known.has(item.id)),
      ...items.map((item) => fresh.get(item.id) ?? item),
    ];
    merged.sort((a, b) => b.started_at - a.started_at);
    set({ items: merged });
  },

  handleEvent(event) {
    const { filters, items, selectedId, detail } = get();
    const refresh = (): void => {
      if (refreshTimer) clearTimeout(refreshTimer);
      refreshTimer = setTimeout(() => {
        refreshTimer = null;
        void get().refreshNewest();
      }, REFRESH_DELAY_MS);
    };

    if (event.type === 'execution_started') {
      if (filters.workflowId && filters.workflowId !== event.workflow_id) return;
      if (needsBackend(filters)) refresh();
      else if (
        (!filters.status || filters.status === 'running') &&
        !items.some((item) => item.id === event.execution_id)
      ) {
        const started: ExecutionSummary = {
          id: event.execution_id,
          workflow_id: event.workflow_id,
          workflow_name: event.workflow_name,
          trigger_kind: event.trigger_kind,
          trigger_node_id: event.trigger_node_id,
          status: 'running',
          started_at: event.started_at,
          ended_at: null,
          duration_ms: null,
          error: null,
        };
        set({ items: [started, ...items] });
      }
      return;
    }

    if (event.type === 'execution_finished') {
      const known = items.some((item) => item.id === event.execution_id);
      const patch = {
        status: event.status,
        ended_at: event.ended_at,
        duration_ms: event.duration_ms,
        error: event.error,
      };
      if (known && filters.status && filters.status !== event.status) {
        set({ items: items.filter((item) => item.id !== event.execution_id) });
      } else if (known) {
        set({
          items: items.map((item) =>
            item.id === event.execution_id ? { ...item, ...patch } : item,
          ),
        });
      } else if (!filters.workflowId || filters.workflowId === event.workflow_id) {
        // Not listed yet although it may belong here now (e.g. the "failed" filter).
        if (filters.status === event.status || needsBackend(filters)) refresh();
      }
      if (selectedId === event.execution_id) {
        if (detail) set({ detail: { ...detail, execution: { ...detail.execution, ...patch } } });
        // History is committed before the event is sent: fetch the final record.
        void get().select(selectedId);
      }
      return;
    }

    if (selectedId !== event.execution_id || !detail) return;
    if (event.type === 'node_started') {
      if (detail.nodes.some((node) => node.node_id === event.node_id)) return;
      const running: NodeRun = {
        node_id: event.node_id,
        node_type: '',
        node_name: event.node_id,
        status: 'running',
        started_at: event.started_at,
        ended_at: null,
        duration_ms: 0,
        run_count: 1,
        output: null,
        error: null,
      };
      set({ detail: { ...detail, nodes: [...detail.nodes, running] } });
    } else if (event.type === 'node_finished') {
      set({ detail: { ...detail, nodes: upsertNode(detail.nodes, event.node) } });
    } else if (detail.logs.length < MAX_LOGS) {
      set({ detail: { ...detail, logs: [...detail.logs, event.entry] } });
    }
  },

  watch() {
    let stopped = false;
    let unlisten: Unlisten | null = null;
    void ipc
      .onExecutionEvent((event) => get().handleEvent(event))
      .then((stop) => {
        if (stopped) stop();
        else unlisten = stop;
      })
      .catch(() => {
        // Without live events the list still works; it just needs a reload to update.
      });
    return () => {
      stopped = true;
      unlisten?.();
      if (refreshTimer) clearTimeout(refreshTimer);
      refreshTimer = null;
    };
  },
}));

/** Puts the store back to its initial state (tests, and leaving the page). */
export function resetHistory(): void {
  listRequest += 1;
  detailRequest += 1;
  if (refreshTimer) clearTimeout(refreshTimer);
  refreshTimer = null;
  useHistory.setState({
    filters: NO_FILTERS,
    status: 'idle',
    error: null,
    items: [],
    hasMore: false,
    loadingMore: false,
    selectedId: null,
    detail: null,
    detailError: null,
  });
}
