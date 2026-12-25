import { create } from 'zustand';
import type { NodeMeta } from '../bindings/index.ts';
import { errorMessage, ipc } from '../lib/ipc/index.ts';

interface NodeTypesState {
  status: 'idle' | 'loading' | 'ready' | 'error';
  error: string | null;
  list: NodeMeta[];
  byId: Record<string, NodeMeta>;
  /** Loads the registry once; it does not change while the app runs. */
  load(): Promise<void>;
}

export const useNodeTypes = create<NodeTypesState>((set, get) => ({
  status: 'idle',
  error: null,
  list: [],
  byId: {},
  async load() {
    if (get().status === 'loading' || get().status === 'ready') return;
    set({ status: 'loading', error: null });
    try {
      const list = await ipc.listNodeTypes();
      set({
        status: 'ready',
        list,
        byId: Object.fromEntries(list.map((meta) => [meta.id, meta])),
      });
    } catch (error) {
      set({ status: 'error', error: errorMessage(error) });
    }
  },
}));
