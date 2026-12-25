import { memo, useMemo, useState } from 'react';
import type { DragEvent } from 'react';
import { Icon, NodeIcon } from '../components/Icon.tsx';
import { useNodeTypes } from '../stores/nodeTypes.ts';
import { NODE_TYPE_MIME, categoryLabel, groupByCategory } from './paletteGroups.ts';

interface PaletteProps {
  /** Adds a node of this type in the middle of the canvas (click or Enter). */
  onAdd: (typeId: string) => void;
}

function onDragStart(event: DragEvent, typeId: string): void {
  event.dataTransfer.setData(NODE_TYPE_MIME, typeId);
  event.dataTransfer.effectAllowed = 'copy';
}

/** The node palette: every node type the backend reports, grouped by category. */
export const Palette = memo(function Palette({ onAdd }: PaletteProps) {
  const list = useNodeTypes((state) => state.list);
  const [query, setQuery] = useState('');
  const groups = useMemo(() => groupByCategory(list, query), [list, query]);

  return (
    <aside aria-label="Steps" className="flex w-56 shrink-0 flex-col border-r border-line bg-panel">
      <div className="relative border-b border-line p-2">
        <Icon name="search" className="pointer-events-none absolute top-4 left-4 text-muted" />
        <input
          type="search"
          className="input pl-7"
          placeholder="Search steps"
          aria-label="Search steps"
          value={query}
          onChange={(event) => setQuery(event.target.value)}
        />
      </div>
      <div className="min-h-0 flex-1 overflow-y-auto p-2">
        {groups.map(([category, items]) => (
          <section key={category} aria-label={categoryLabel(category)}>
            <h3 className="px-1 pt-2 pb-1 text-[11px] font-semibold tracking-wide text-muted uppercase">
              {categoryLabel(category)}
            </h3>
            <ul>
              {items.map((meta) => (
                <li key={meta.id}>
                  <button
                    type="button"
                    draggable
                    onDragStart={(event) => onDragStart(event, meta.id)}
                    onClick={() => onAdd(meta.id)}
                    title={meta.description}
                    aria-label={`Add ${meta.name}`}
                    className="flex w-full cursor-grab items-center gap-2 rounded-md px-1.5 py-1.5 text-left hover:bg-raised active:cursor-grabbing"
                  >
                    <span className="flex size-6 shrink-0 items-center justify-center rounded bg-raised text-muted">
                      <NodeIcon meta={meta} size={14} />
                    </span>
                    <span className="truncate">{meta.name}</span>
                  </button>
                </li>
              ))}
            </ul>
          </section>
        ))}
        {groups.length === 0 && <p className="p-2 text-muted">No step matches “{query}”.</p>}
      </div>
    </aside>
  );
});
