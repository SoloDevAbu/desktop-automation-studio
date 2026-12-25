import { memo, useState } from 'react';
import type { ExecutionStatus, LogLevel, NodeStatus } from '../bindings/index.ts';
import { Icon } from '../components/Icon.tsx';
import { formatClock, formatDuration } from '../lib/format.ts';
import { useEditor } from '../stores/editor.ts';
import { useRun } from '../stores/run.ts';
import type { RunState } from '../stores/run.ts';

type Tab = 'steps' | 'logs' | 'problems';

const NODE_TONE: Record<NodeStatus, string> = {
  pending: 'text-muted',
  running: 'text-info',
  success: 'text-ok',
  failed: 'text-danger',
  skipped: 'text-muted',
  cancelled: 'text-warn',
};

const LOG_TONE: Record<LogLevel, string> = {
  debug: 'text-muted',
  info: 'text-fg',
  warn: 'text-warn',
  error: 'text-danger',
};

const RUN_TEXT: Record<ExecutionStatus | 'starting', string> = {
  starting: 'Starting…',
  running: 'Running…',
  success: 'Succeeded',
  failed: 'Failed',
  cancelled: 'Cancelled',
};

function summary({ status, durationMs, error }: RunState): string {
  if (!status) return 'No run yet';
  const time = durationMs !== null ? ` in ${formatDuration(durationMs)}` : '';
  return `${RUN_TEXT[status]}${time}${error ? `: ${error}` : ''}`;
}

function StepsTab() {
  const order = useRun((state) => state.order);
  const nodes = useRun((state) => state.nodes);
  const [expanded, setExpanded] = useState<string | null>(null);

  if (order.length === 0) {
    return <p className="p-3 text-muted">Press Run to see what each step produced.</p>;
  }
  return (
    <ul aria-label="Step results">
      {order.map((id) => {
        const node = nodes[id];
        if (!node) return null;
        const open = expanded === id;
        return (
          <li key={id} className="border-b border-line">
            <button
              type="button"
              aria-expanded={open}
              className="flex w-full cursor-pointer items-center gap-2 px-3 py-1.5 text-left hover:bg-raised"
              onClick={() => {
                setExpanded(open ? null : id);
                useEditor.getState().selectOnly(id);
              }}
            >
              <Icon name={open ? 'chevron-up' : 'chevron-down'} size={14} className="text-muted" />
              <span className="min-w-0 flex-1 truncate">{node.name || id}</span>
              <span className={NODE_TONE[node.status]}>{node.status}</span>
              <span className="w-16 text-right text-muted">
                {node.status === 'running' || node.status === 'skipped'
                  ? ''
                  : formatDuration(node.duration_ms)}
              </span>
              <span className="w-14 text-right text-muted">
                {node.run_count > 1 ? `${node.run_count} runs` : ''}
              </span>
            </button>
            {open && (
              <div className="px-3 pb-2">
                {node.error && <p className="mb-1 text-danger">{node.error}</p>}
                <pre
                  aria-label={`Output of ${node.name || id}`}
                  className="mono max-h-48 overflow-auto rounded-md bg-bg p-2 whitespace-pre-wrap"
                >
                  {JSON.stringify(node.output, null, 2)}
                </pre>
              </div>
            )}
          </li>
        );
      })}
    </ul>
  );
}

function LogsTab() {
  const logs = useRun((state) => state.logs);
  const nodes = useRun((state) => state.nodes);
  if (logs.length === 0) return <p className="p-3 text-muted">Nothing was logged.</p>;
  return (
    <ol aria-label="Run log" className="mono p-2">
      {logs.map((entry, index) => (
        <li key={index} className={`flex gap-2 px-1 py-0.5 ${LOG_TONE[entry.level]}`}>
          <span className="shrink-0 text-muted">{formatClock(entry.timestamp)}</span>
          <span className="w-10 shrink-0 uppercase">{entry.level}</span>
          {entry.node_id && (
            <span className="shrink-0 text-muted">
              {nodes[entry.node_id]?.name || entry.node_id}
            </span>
          )}
          <span className="min-w-0 break-words whitespace-pre-wrap">{entry.message}</span>
        </li>
      ))}
    </ol>
  );
}

function ProblemsTab() {
  const issues = useEditor((state) => state.issues);
  if (issues.length === 0) return <p className="p-3 text-muted">No problems found.</p>;
  return (
    <ul aria-label="Problems">
      {issues.map((issue, index) => (
        <li key={index} className="border-b border-line">
          <button
            type="button"
            disabled={!issue.node_id}
            className="flex w-full items-center gap-2 px-3 py-1.5 text-left enabled:cursor-pointer enabled:hover:bg-raised"
            onClick={() => useEditor.getState().selectOnly(issue.node_id)}
          >
            <Icon name="alert" size={14} className="shrink-0 text-danger" />
            {issue.node_id && <span className="mono shrink-0 text-muted">{issue.node_id}</span>}
            <span className="min-w-0">{issue.message}</span>
          </button>
        </li>
      ))}
    </ul>
  );
}

/** The bottom panel: the current run's per-step output, its log, and validation problems. */
export const RunPanel = memo(function RunPanel() {
  const run = useRun();
  const issueCount = useEditor((state) => state.issues.length);
  // What the user chose, remembered per run so that a new run opens the panel again.
  const [choice, setChoice] = useState<{ run: string | null; open?: boolean; tab?: Tab }>({
    run: null,
  });
  const mine: typeof choice = choice.run === run.executionId ? choice : { run: run.executionId };
  const open = mine.open ?? (run.status !== null || issueCount > 0);
  const tab = mine.tab ?? (run.status === null && issueCount > 0 ? 'problems' : 'steps');

  const tabs: { id: Tab; label: string }[] = [
    { id: 'steps', label: 'Steps' },
    { id: 'logs', label: `Logs${run.logs.length > 0 ? ` (${run.logs.length})` : ''}` },
    { id: 'problems', label: `Problems${issueCount > 0 ? ` (${issueCount})` : ''}` },
  ];

  return (
    <section
      aria-label="Run"
      className={`flex shrink-0 flex-col border-t border-line bg-panel ${open ? 'h-56' : ''}`}
    >
      <div className="flex h-8 shrink-0 items-center gap-1 border-b border-line px-2">
        <div role="tablist" aria-label="Run details" className="flex gap-1">
          {tabs.map(({ id, label }) => (
            <button
              key={id}
              type="button"
              role="tab"
              aria-selected={open && tab === id}
              className={`cursor-pointer rounded px-2 py-0.5 ${
                open && tab === id ? 'bg-raised font-medium' : 'text-muted hover:text-fg'
              }`}
              onClick={() => setChoice({ ...mine, open: true, tab: id })}
            >
              {label}
            </button>
          ))}
        </div>
        <p
          role="status"
          aria-label="Run status"
          className={`ml-2 min-w-0 flex-1 truncate ${
            run.status === 'failed' ? 'text-danger' : 'text-muted'
          }`}
        >
          {summary(run)}
        </p>
        <button
          type="button"
          className="btn btn-ghost btn-icon h-6 w-6"
          aria-label={open ? 'Collapse run panel' : 'Expand run panel'}
          aria-expanded={open}
          onClick={() => setChoice({ ...mine, open: !open })}
        >
          <Icon name={open ? 'chevron-down' : 'chevron-up'} size={14} />
        </button>
      </div>
      {open && (
        <div role="tabpanel" className="min-h-0 flex-1 overflow-y-auto">
          {tab === 'steps' && <StepsTab />}
          {tab === 'logs' && <LogsTab />}
          {tab === 'problems' && <ProblemsTab />}
        </div>
      )}
    </section>
  );
});
