import type { NodeMeta } from '../bindings/index.ts';
import { titleCase } from '../lib/format.ts';

/** The drag-and-drop payload type the palette uses for a node type id. */
export const NODE_TYPE_MIME = 'application/x-das-node-type';

/** Display order of the known categories; categories added later follow alphabetically. */
const CATEGORY_ORDER = [
  'trigger',
  'logic',
  'files',
  'archive',
  'media',
  'app',
  'network',
  'script',
  'data',
  'utility',
];

const CATEGORY_LABELS: Record<string, string> = {
  trigger: 'Triggers',
  app: 'Apps',
  script: 'Scripts',
};

export function categoryLabel(category: string): string {
  return CATEGORY_LABELS[category] ?? titleCase(category);
}

function categoryRank(category: string): number {
  const index = CATEGORY_ORDER.indexOf(category);
  return index < 0 ? CATEGORY_ORDER.length : index;
}

/** Node types matching `query`, grouped by category, both in display order. */
export function groupByCategory(list: NodeMeta[], query: string): [string, NodeMeta[]][] {
  const terms = query.toLowerCase().split(/\s+/).filter(Boolean);
  const groups = new Map<string, NodeMeta[]>();
  for (const meta of list) {
    const text = `${meta.name} ${meta.description} ${meta.id} ${meta.category}`.toLowerCase();
    if (!terms.every((term) => text.includes(term))) continue;
    const group = groups.get(meta.category);
    if (group) group.push(meta);
    else groups.set(meta.category, [meta]);
  }
  return [...groups.entries()]
    .sort(([a], [b]) => categoryRank(a) - categoryRank(b) || a.localeCompare(b))
    .map(([category, items]) => [category, items.sort((a, b) => a.name.localeCompare(b.name))]);
}
