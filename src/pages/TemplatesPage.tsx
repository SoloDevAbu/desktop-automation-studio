import { useEffect, useMemo, useState } from 'react';
import type { Template } from '../bindings/index.ts';
import { Icon, NodeIcon } from '../components/Icon.tsx';
import { titleCase } from '../lib/format.ts';
import { topologicalOrder } from '../lib/graph.ts';
import { errorMessage } from '../lib/ipc/index.ts';
import { navigate } from '../lib/router.ts';
import { useNodeTypes } from '../stores/nodeTypes.ts';
import { filterTemplates, templateCategories, useTemplates } from '../stores/templates.ts';
import { useWorkflows } from '../stores/workflows.ts';

function stepCount(template: Template): string {
  const count = template.workflow.nodes.length;
  return `${count} ${count === 1 ? 'step' : 'steps'}`;
}

/** The steps of a template in the order they run, with their node type's icon and name. */
function Steps({ template }: { template: Template }) {
  const byId = useNodeTypes((state) => state.byId);
  const { nodes, edges } = template.workflow;
  const ordered = useMemo(() => {
    const { order } = topologicalOrder(
      nodes.map((node) => node.id),
      edges,
    );
    return order.flatMap((id) => nodes.find((node) => node.id === id) ?? []);
  }, [nodes, edges]);

  return (
    <ol aria-label="Steps" className="mt-1">
      {ordered.map((node, index) => {
        const meta = byId[node.type];
        const typeName = meta?.name ?? titleCase(node.type.slice(node.type.lastIndexOf('.') + 1));
        return (
          <li key={node.id} className="flex items-center gap-2 border-b border-line py-1.5">
            <span className="w-4 shrink-0 text-right text-xs text-muted">{index + 1}</span>
            <span className="shrink-0 text-muted">
              <NodeIcon meta={meta ?? { icon: '', category: node.type.split('.')[0] ?? '' }} />
            </span>
            <span className="min-w-0 flex-1 truncate">{node.name || typeName}</span>
            {node.name && <span className="shrink-0 text-xs text-muted">{typeName}</span>}
          </li>
        );
      })}
    </ol>
  );
}

/** The template library: browse by category, search, preview the steps, start a workflow. */
export default function TemplatesPage() {
  const status = useTemplates((state) => state.status);
  const list = useTemplates((state) => state.list);
  const loadError = useTemplates((state) => state.error);
  const [category, setCategory] = useState<string | null>(null);
  const [query, setQuery] = useState('');
  const [selectedId, setSelectedId] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [useError, setUseError] = useState<string | null>(null);

  useEffect(() => {
    void useTemplates.getState().load();
    void useNodeTypes.getState().load();
  }, []);

  const tabs = useMemo<{ name: string | null; label: string; count: number }[]>(
    () => [
      { name: null, label: 'All templates', count: list.length },
      ...templateCategories(list).map(({ name, count }) => ({ name, label: name, count })),
    ],
    [list],
  );
  const visible = useMemo(() => filterTemplates(list, category, query), [list, category, query]);
  const selected = visible.find((template) => template.id === selectedId) ?? visible[0] ?? null;

  async function startFrom(template: Template): Promise<void> {
    setBusy(true);
    setUseError(null);
    try {
      const workflow = await useTemplates.getState().create(template.id);
      void useWorkflows.getState().load();
      navigate({ page: 'editor', workflowId: workflow.id });
    } catch (error) {
      setUseError(errorMessage(error));
      setBusy(false);
    }
  }

  const error = useError ?? loadError;

  return (
    <section aria-label="Templates" className="flex h-full flex-col">
      <header className="flex h-12 shrink-0 items-center gap-3 border-b border-line px-4">
        <h1 className="text-sm font-semibold">Templates</h1>
        <div className="relative ml-auto w-64">
          <Icon name="search" className="pointer-events-none absolute top-2 left-2 text-muted" />
          <input
            type="search"
            className="input pl-7"
            placeholder="Search templates"
            aria-label="Search templates"
            value={query}
            onChange={(event) => setQuery(event.target.value)}
          />
        </div>
      </header>

      {error && (
        <p role="alert" className="shrink-0 border-b border-line bg-panel px-4 py-2 text-danger">
          {error}
        </p>
      )}

      <div className="flex min-h-0 flex-1">
        <nav
          aria-label="Template categories"
          className="w-40 shrink-0 overflow-y-auto border-r border-line p-2"
        >
          {tabs.map(({ name, label, count }) => (
            <button
              key={label}
              type="button"
              aria-pressed={category === name}
              className={`flex w-full cursor-pointer items-center justify-between rounded-md px-2 py-1.5 text-left ${
                category === name ? 'bg-raised font-medium' : 'text-muted hover:text-fg'
              }`}
              onClick={() => setCategory(name)}
            >
              <span className="truncate">{label}</span>
              <span className="text-xs text-muted">{count}</span>
            </button>
          ))}
        </nav>

        <div className="min-w-0 flex-1 overflow-y-auto p-3">
          {status === 'ready' && visible.length === 0 ? (
            <p className="p-6 text-center text-muted">
              {list.length === 0 ? 'No templates are available.' : 'No template matches.'}
            </p>
          ) : (
            <ul
              aria-label="Template list"
              className="grid grid-cols-[repeat(auto-fill,minmax(15rem,1fr))] gap-2"
            >
              {visible.map((template) => {
                const active = template.id === selected?.id;
                return (
                  <li key={template.id}>
                    <button
                      type="button"
                      aria-pressed={active}
                      className={`flex h-full w-full cursor-pointer flex-col rounded-lg border bg-panel p-3 text-left hover:border-accent ${
                        active ? 'border-accent' : 'border-line'
                      }`}
                      onClick={() => setSelectedId(template.id)}
                    >
                      <span className="font-medium">{template.name}</span>
                      <span className="mt-0.5 text-xs text-muted">
                        {template.category} · {stepCount(template)}
                      </span>
                      <span className="mt-1.5 line-clamp-3 text-muted">{template.description}</span>
                    </button>
                  </li>
                );
              })}
            </ul>
          )}
        </div>

        {selected && (
          <aside
            aria-label="Template preview"
            className="flex w-80 shrink-0 flex-col border-l border-line bg-panel"
          >
            <div className="min-h-0 flex-1 overflow-y-auto p-3">
              <h2 className="text-sm font-semibold">{selected.name}</h2>
              <p className="mt-0.5 text-xs text-muted">
                {selected.category} · {stepCount(selected)}
              </p>
              <p className="mt-2 text-muted">{selected.description}</p>
              <h3 className="mt-3 text-xs font-semibold text-muted uppercase">Steps</h3>
              <Steps template={selected} />
            </div>
            <div className="shrink-0 border-t border-line p-3">
              <button
                type="button"
                className="btn btn-primary w-full"
                disabled={busy}
                onClick={() => void startFrom(selected)}
              >
                <Icon name="plus" />
                Use template
              </button>
              <p className="mt-1.5 text-xs text-muted">
                Creates a new workflow you can change. It starts switched off.
              </p>
            </div>
          </aside>
        )}
      </div>
    </section>
  );
}
