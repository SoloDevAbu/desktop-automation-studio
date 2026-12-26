import { memo, useId, useMemo } from 'react';
import { NodeIcon } from '../components/Icon.tsx';
import { Switch } from '../components/Switch.tsx';
import { outputReference } from '../lib/graph.ts';
import { useEditor } from '../stores/editor.ts';
import { useNodeTypes } from '../stores/nodeTypes.ts';
import { useRun } from '../stores/run.ts';
import { ConfigForm } from './ConfigForm.tsx';
import { TriggerStatusPanel } from './TriggerStatusPanel.tsx';
import { buildSuggestions } from './suggestions.ts';

/** `''` for no selection, the node id for exactly one, `#<n>` for several. */
function selectionOf(nodes: readonly { id: string; selected?: boolean }[]): string {
  let count = 0;
  let id = '';
  for (const node of nodes) {
    if (node.selected) {
      count += 1;
      id = node.id;
    }
  }
  return count === 0 ? '' : count === 1 ? id : `#${count}`;
}

function StepSettings({ nodeId }: { nodeId: string }) {
  const data = useEditor((state) => state.nodes.find((node) => node.id === nodeId)?.data);
  const meta = useNodeTypes((state) => (data ? state.byId[data.type] : undefined));
  const edges = useEditor((state) => state.edges);
  const nodeCount = useEditor((state) => state.nodes.length);
  const variables = useEditor((state) => state.base?.variables);
  const runs = useRun((state) => state.nodes);
  // A string, so the panel only re-renders when this node's problems really change.
  const issueText = useEditor((state) =>
    JSON.stringify(
      state.issues
        .filter((issue) => issue.node_id === nodeId)
        .map((issue) => [issue.field ?? '', issue.message]),
    ),
  );
  const nameId = useId();

  const { fieldIssues, nodeIssues } = useMemo(() => {
    const all = JSON.parse(issueText) as [string, string][];
    return {
      fieldIssues: Object.fromEntries(all.filter(([field]) => field !== '')),
      nodeIssues: all.filter(([field]) => field === '').map(([, message]) => message),
    };
  }, [issueText]);

  const suggestions = useMemo(() => {
    const types = useNodeTypes.getState().byId;
    const steps = useEditor.getState().nodes.map((node) => ({
      id: node.id,
      name: node.data.name,
      meta: types[node.data.type],
      lastOutput: runs[node.id]?.output,
    }));
    return buildSuggestions(nodeId, steps, edges, Object.keys(variables ?? {}));
    // `nodeCount` stands in for the node list, which changes on every drag frame.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [nodeId, edges, nodeCount, variables, runs]);

  if (!data) return null;
  const { updateNode, setConfigValue } = useEditor.getState();

  return (
    <div className="space-y-4 p-3">
      <header className="flex items-start gap-2">
        <span className="flex size-8 shrink-0 items-center justify-center rounded-md bg-raised text-muted">
          <NodeIcon meta={meta} />
        </span>
        <div className="min-w-0">
          <h2 className="font-semibold">{meta?.name ?? data.type}</h2>
          <p className="text-xs text-muted">
            {meta?.description ?? 'This step type is not available in this version of the app.'}
          </p>
        </div>
      </header>

      {meta?.behavior === 'trigger' && data.type !== 'trigger.manual' && (
        <TriggerStatusPanel nodeId={nodeId} />
      )}

      {nodeIssues.length > 0 && (
        <ul
          role="alert"
          className="space-y-1 rounded-md border border-danger p-2 text-xs text-danger"
        >
          {nodeIssues.map((message) => (
            <li key={message}>{message}</li>
          ))}
        </ul>
      )}

      <div>
        <label htmlFor={nameId} className="mb-1 block font-medium">
          Name
        </label>
        <input
          id={nameId}
          className="input"
          value={data.name}
          placeholder={meta?.name ?? ''}
          autoComplete="off"
          onChange={(event) => updateNode(nodeId, { name: event.target.value }, `name:${nodeId}`)}
        />
        <p
          className="mono mt-1 truncate text-[11px] text-muted"
          title="How other steps refer to this one"
        >
          {outputReference(nodeId)}
        </p>
      </div>

      {meta && (
        <section aria-label="Settings">
          <ConfigForm
            meta={meta}
            config={data.config}
            onChange={(key, value) => setConfigValue(nodeId, key, value)}
            issues={fieldIssues}
            suggestions={suggestions}
          />
        </section>
      )}

      <section aria-label="Behaviour" className="space-y-2 border-t border-line pt-3">
        <div className="flex items-center justify-between gap-2">
          <span>Continue if this step fails</span>
          <Switch
            label="Continue if this step fails"
            checked={data.continue_on_error}
            onChange={(checked) => updateNode(nodeId, { continue_on_error: checked })}
          />
        </div>
        <div className="flex items-center justify-between gap-2">
          <span>Disabled</span>
          <Switch
            label="Disabled"
            checked={data.disabled}
            onChange={(checked) => updateNode(nodeId, { disabled: checked })}
          />
        </div>
      </section>
    </div>
  );
}

/** The right-hand panel: the form of the selected step. */
export const ConfigPanel = memo(function ConfigPanel() {
  const selection = useEditor((state) => selectionOf(state.nodes));
  return (
    <aside
      aria-label="Step settings"
      className="w-72 shrink-0 overflow-y-auto border-l border-line bg-panel"
    >
      {selection === '' || selection.startsWith('#') ? (
        <p className="p-4 text-muted">
          {selection === ''
            ? 'Select a step to change its settings. Add steps from the list on the left.'
            : `${selection.slice(1)} steps selected.`}
        </p>
      ) : (
        // Keyed by node, so half-typed drafts never leak from one step to the next.
        <StepSettings key={selection} nodeId={selection} />
      )}
    </aside>
  );
});
