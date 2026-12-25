import { create } from 'zustand';
import type {
  ExecutionEvent,
  ExecutionStatus,
  LogEntry,
  NodeRun,
  NodeStatus,
} from '../bindings/index.ts';
import { IpcError, errorMessage, ipc } from '../lib/ipc/index.ts';
import { selectDirty, useEditor } from './editor.ts';

/** Live state of one node in the run on screen. */
export interface NodeRunView {
  status: NodeStatus;
  duration_ms: number;
  run_count: number;
  started_at: number | null;
  output: NodeRun['output'];
  error: string | null;
  name: string;
}

export interface RunState {
  /** The workflow whose executions this store follows (the one open in the editor). */
  workflowId: string | null;
  executionId: string | null;
  /** `starting` covers the moment between pressing Run and the first event. */
  status: ExecutionStatus | 'starting' | null;
  startedAt: number | null;
  durationMs: number | null;
  error: string | null;
  nodes: Record<string, NodeRunView>;
  /** Node ids in the order they were first reached. */
  order: string[];
  logs: LogEntry[];

  follow(workflowId: string | null): Promise<void>;
  handleEvent(event: ExecutionEvent): void;
  run(): Promise<void>;
  cancel(): Promise<void>;
}

const MAX_LOGS = 1000;

const IDLE = {
  executionId: null,
  status: null,
  startedAt: null,
  durationMs: null,
  error: null,
  nodes: {},
  order: [],
  logs: [],
} satisfies Partial<RunState>;

function view(node: NodeRun): NodeRunView {
  return {
    status: node.status,
    duration_ms: node.duration_ms,
    run_count: node.run_count,
    started_at: node.started_at,
    output: node.output,
    error: node.error,
    name: node.node_name,
  };
}

export const useRun = create<RunState>((set, get) => ({
  workflowId: null,
  ...IDLE,

  async follow(workflowId) {
    set({ workflowId, ...IDLE });
    if (!workflowId) return;
    try {
      // Events are not replayed: pick up a run that was already going when the editor opened.
      const running = (await ipc.listRunningExecutions()).find(
        (execution) => execution.workflow_id === workflowId,
      );
      if (!running || get().workflowId !== workflowId || get().executionId) return;
      const detail = await ipc.getExecution(running.execution_id);
      if (get().workflowId !== workflowId || get().executionId) return;
      set({
        executionId: detail.execution.id,
        status: detail.execution.status,
        startedAt: detail.execution.started_at,
        durationMs: detail.execution.duration_ms,
        error: detail.execution.error,
        nodes: Object.fromEntries(detail.nodes.map((node) => [node.node_id, view(node)])),
        order: detail.nodes.map((node) => node.node_id),
        logs: detail.logs,
      });
    } catch {
      // Restoring is best effort; the next run starts from a clean slate anyway.
    }
  },

  handleEvent(event) {
    const state = get();
    if (event.type === 'execution_started') {
      if (event.workflow_id !== state.workflowId) return;
      set({
        ...IDLE,
        executionId: event.execution_id,
        status: 'running',
        startedAt: event.started_at,
      });
      return;
    }
    if (event.execution_id !== state.executionId) return;
    switch (event.type) {
      case 'node_started': {
        const previous = state.nodes[event.node_id];
        set({
          nodes: {
            ...state.nodes,
            [event.node_id]: {
              duration_ms: 0,
              run_count: 0,
              output: null,
              error: null,
              name: '',
              started_at: event.started_at,
              ...previous,
              status: 'running',
            },
          },
          order: previous ? state.order : [...state.order, event.node_id],
        });
        break;
      }
      case 'node_finished': {
        const id = event.node.node_id;
        set({
          nodes: { ...state.nodes, [id]: view(event.node) },
          order: state.nodes[id] ? state.order : [...state.order, id],
        });
        break;
      }
      case 'log':
        set({ logs: [...state.logs, event.entry].slice(-MAX_LOGS) });
        break;
      case 'execution_finished':
        set({ status: event.status, durationMs: event.duration_ms, error: event.error });
        break;
    }
  },

  async run() {
    const editor = useEditor.getState();
    const state = get();
    if (!editor.base || state.status === 'running' || state.status === 'starting') return;
    // The engine runs the stored workflow, so what is on screen has to be saved first.
    if (selectDirty(editor) && !(await editor.save())) return;
    set({ ...IDLE, status: 'starting' });
    try {
      const executionId = await ipc.runWorkflow(editor.base.id);
      // The first event may already have arrived and set all of this.
      if (get().status === 'starting') set({ executionId, status: 'running' });
    } catch (error) {
      set({ ...IDLE });
      if (error instanceof IpcError && error.code === 'validation') {
        useEditor.getState().setIssues(error.issues);
        useEditor.getState().setNotice('Fix the highlighted problems before running.');
      } else {
        useEditor.getState().setNotice(`Could not start the run: ${errorMessage(error)}`);
      }
    }
  },

  async cancel() {
    const { executionId } = get();
    if (!executionId) return;
    try {
      await ipc.cancelExecution(executionId);
    } catch (error) {
      useEditor.getState().setNotice(`Could not cancel: ${errorMessage(error)}`);
    }
  },
}));

export const selectIsRunning = (state: RunState): boolean =>
  state.status === 'running' || state.status === 'starting';
