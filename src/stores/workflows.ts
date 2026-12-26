import { create } from 'zustand';
import type { ImportResult, Workflow, WorkflowSummary } from '../bindings/index.ts';
import { errorMessage, ipc } from '../lib/ipc/index.ts';

interface WorkflowsState {
  status: 'idle' | 'loading' | 'ready' | 'error';
  error: string | null;
  list: WorkflowSummary[];
  load(): Promise<void>;
  create(name: string): Promise<Workflow>;
  rename(id: string, name: string): Promise<void>;
  duplicate(id: string): Promise<void>;
  remove(id: string): Promise<void>;
  setEnabled(id: string, enabled: boolean): Promise<void>;
  /** Saves a workflow to a file the user chooses. Resolves with where, or `null` if cancelled. */
  exportFile(id: string): Promise<string | null>;
  /** Imports a workflow file the user chooses. Resolves with `null` if cancelled. */
  importFile(): Promise<ImportResult | null>;
}

/** Replaces one summary in place, keeping the list order stable while the user works in it. */
function replace(list: WorkflowSummary[], next: WorkflowSummary): WorkflowSummary[] {
  return list.map((item) => (item.id === next.id ? next : item));
}

export const useWorkflows = create<WorkflowsState>((set, get) => ({
  status: 'idle',
  error: null,
  list: [],
  async load() {
    if (get().status === 'idle') set({ status: 'loading' });
    try {
      set({ status: 'ready', error: null, list: await ipc.listWorkflows() });
    } catch (error) {
      set({ status: 'error', error: errorMessage(error) });
    }
  },
  async create(name) {
    const workflow = await ipc.createWorkflow(name);
    await get().load();
    return workflow;
  },
  async rename(id, name) {
    const workflow = await ipc.getWorkflow(id);
    const summary = await ipc.saveWorkflow({ ...workflow, name });
    set({ list: replace(get().list, summary) });
  },
  async duplicate(id) {
    await ipc.duplicateWorkflow(id);
    await get().load();
  },
  async remove(id) {
    await ipc.deleteWorkflow(id);
    set({ list: get().list.filter((item) => item.id !== id) });
  },
  async setEnabled(id, enabled) {
    const summary = await ipc.setWorkflowEnabled(id, enabled);
    set({ list: replace(get().list, summary) });
  },
  exportFile: (id) => ipc.exportWorkflow(id),
  async importFile() {
    const result = await ipc.importWorkflow();
    if (result) await get().load();
    return result;
  },
}));
