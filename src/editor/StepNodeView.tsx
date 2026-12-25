import { Handle, Position } from '@xyflow/react';
import type { NodeProps } from '@xyflow/react';
import { memo } from 'react';
import type { NodeStatus, PortMeta } from '../bindings/index.ts';
import { Icon, NodeIcon } from '../components/Icon.tsx';
import { formatDuration } from '../lib/format.ts';
import { useEditor } from '../stores/editor.ts';
import type { StepNode } from '../stores/editor.ts';
import { useNodeTypes } from '../stores/nodeTypes.ts';
import { useRun } from '../stores/run.ts';

const STATUS: Record<NodeStatus, { icon: string; tone: string; border: string; label: string }> = {
  pending: { icon: '', tone: '', border: '', label: 'Pending' },
  running: { icon: 'loader', tone: 'text-info', border: 'border-info', label: 'Running' },
  success: { icon: 'check', tone: 'text-ok', border: 'border-ok', label: 'Succeeded' },
  failed: { icon: 'x', tone: 'text-danger', border: 'border-danger', label: 'Failed' },
  skipped: { icon: 'skip', tone: 'text-muted', border: 'border-line', label: 'Skipped' },
  cancelled: { icon: 'stop', tone: 'text-warn', border: 'border-warn', label: 'Cancelled' },
};

const HANDLE = '!size-2.5 !border-2 !border-panel !bg-muted hover:!bg-accent';

/** Ports that need a row of their own: several of them, or one that has a label. */
function needsRows(ports: PortMeta[]): boolean {
  return ports.length > 1 || ports.some((port) => port.label !== '');
}

/**
 * One step on the canvas. Everything it shows comes from the node type's metadata, so new node
 * types need no code here. It subscribes only to its own slice of each store, which keeps a run
 * or an edit elsewhere from re-rendering the whole graph.
 */
export const StepNodeView = memo(function StepNodeView({
  id,
  data,
  selected,
}: NodeProps<StepNode>) {
  const meta = useNodeTypes((state) => state.byId[data.type]);
  const run = useRun((state) => state.nodes[id]);
  const problems = useEditor((state) =>
    state.issues
      .filter((issue) => issue.node_id === id)
      .map((issue) => issue.message)
      .join('\n'),
  );

  const inputs = meta?.inputs ?? [];
  const outputs = meta?.outputs ?? [];
  const inputRows = needsRows(inputs);
  const outputRows = needsRows(outputs);
  const status = run ? STATUS[run.status] : STATUS.pending;
  const title = data.name || meta?.name || data.type;

  const border = problems
    ? 'border-danger'
    : selected
      ? 'border-accent'
      : status.border || 'border-line';

  return (
    <div
      data-testid={`step-${id}`}
      data-status={run?.status ?? 'pending'}
      className={`w-52 rounded-lg border bg-panel text-fg shadow-sm ${border} ${
        selected ? 'ring-2 ring-accent/40' : ''
      } ${data.disabled ? 'opacity-55' : ''}`}
    >
      <div className="relative flex items-center gap-2 px-2.5 py-2">
        {!inputRows &&
          inputs.map((port) => (
            <Handle
              key={port.id}
              id={port.id}
              type="target"
              position={Position.Left}
              className={HANDLE}
            />
          ))}
        <span
          className={`flex size-7 shrink-0 items-center justify-center rounded-md bg-raised ${
            meta?.behavior === 'trigger' ? 'text-accent' : 'text-muted'
          }`}
        >
          <NodeIcon meta={meta} />
        </span>
        <div className="min-w-0 flex-1">
          <div className="truncate font-medium">{title}</div>
          <div className="truncate text-[11px] text-muted">
            {!meta ? 'Unknown step type' : data.disabled ? 'Disabled' : data.name ? meta.name : id}
          </div>
        </div>
        {problems && (
          <span
            className="text-danger"
            title={problems}
            role="img"
            aria-label={`Problem: ${problems}`}
          >
            <Icon name="alert" />
          </span>
        )}
        {run && status.icon && (
          <span
            className={`flex items-center gap-1 text-[11px] ${status.tone}`}
            title={run.error ?? status.label}
            role="img"
            aria-label={status.label}
          >
            <Icon name={status.icon} size={14} className={run.status === 'running' ? 'spin' : ''} />
          </span>
        )}
        {!outputRows &&
          outputs.map((port) => (
            <Handle
              key={port.id}
              id={port.id}
              type="source"
              position={Position.Right}
              className={HANDLE}
            />
          ))}
      </div>

      {(inputRows || outputRows) && (
        <div className="grid grid-cols-2 border-t border-line py-1 text-[11px] text-muted">
          <div>
            {inputRows &&
              inputs.map((port) => (
                <div key={port.id} className="relative px-2.5 py-0.5">
                  <Handle id={port.id} type="target" position={Position.Left} className={HANDLE} />
                  {port.label || port.id}
                </div>
              ))}
          </div>
          <div>
            {outputRows &&
              outputs.map((port) => (
                <div key={port.id} className="relative px-2.5 py-0.5 text-right">
                  {port.label || port.id}
                  <Handle id={port.id} type="source" position={Position.Right} className={HANDLE} />
                </div>
              ))}
          </div>
        </div>
      )}

      {run && run.status !== 'running' && run.status !== 'pending' && (
        <div className={`border-t border-line px-2.5 py-1 text-[11px] ${status.tone}`}>
          {status.label}
          {run.status !== 'skipped' && ` · ${formatDuration(run.duration_ms)}`}
          {run.run_count > 1 && ` · ${run.run_count} runs`}
        </div>
      )}
    </div>
  );
});
