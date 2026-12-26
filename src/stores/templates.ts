import { create } from 'zustand';
import type { Template, Workflow } from '../bindings/index.ts';
import { errorMessage, ipc } from '../lib/ipc/index.ts';

interface TemplatesState {
  status: 'idle' | 'loading' | 'ready' | 'error';
  error: string | null;
  list: Template[];
  load(): Promise<void>;
  /** Creates a new, disabled workflow from a template. */
  create(templateId: string): Promise<Workflow>;
}

/** The built-in templates. They never change while the app runs, so they are loaded once. */
export const useTemplates = create<TemplatesState>((set, get) => ({
  status: 'idle',
  error: null,
  list: [],
  async load() {
    if (get().status === 'ready' || get().status === 'loading') return;
    set({ status: 'loading', error: null });
    try {
      set({ status: 'ready', list: await ipc.listTemplates() });
    } catch (error) {
      set({ status: 'error', error: errorMessage(error) });
    }
  },
  create: (templateId) => ipc.createFromTemplate(templateId),
}));

/** Category labels in the order they first appear, with how many templates each has. */
export function templateCategories(list: readonly Template[]): { name: string; count: number }[] {
  const counts = new Map<string, number>();
  for (const template of list)
    counts.set(template.category, (counts.get(template.category) ?? 0) + 1);
  return [...counts].map(([name, count]) => ({ name, count }));
}

/** Templates of `category` (all when `null`) whose text contains every word of `query`. */
export function filterTemplates(
  list: readonly Template[],
  category: string | null,
  query: string,
): Template[] {
  const terms = query.toLowerCase().split(/\s+/).filter(Boolean);
  return list.filter((template) => {
    if (category && template.category !== category) return false;
    const text = [
      template.name,
      template.description,
      template.category,
      ...template.workflow.nodes.flatMap((node) => [node.name, node.type]),
    ]
      .join(' ')
      .toLowerCase();
    return terms.every((term) => text.includes(term));
  });
}
