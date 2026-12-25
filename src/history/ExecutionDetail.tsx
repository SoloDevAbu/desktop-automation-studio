import { useState } from 'react';
import type { LogLevel, NodeRun } from '../bindings/index.ts';
import { ConfirmDialog } from '../components/Dialog.tsx';
import { Icon } from '../components/Icon.tsx';
import { formatBytes, formatClock, formatDateTime, formatDuration } from '../lib/format.ts';
import { errorMessage } from '../lib/ipc/index.ts';
import { navigate, routePath } from '../lib/router.ts';
import { useHistory } from '../stores/history.ts';
import { STATUS_LABEL, STATUS_TONE, describeOutput, triggerLabel } from './output.ts';

const LOG_TONE: Record<LogLevel, string> = {
  debug: 'text-muted',
  info: 'text-fg',
  warn: 'text-warn',
  error: 'text-danger',
};

function StepRow({ node }: { node: NodeRun }) {
  const [open, setOpen] = useState(node.status === 'failed');
  const name = node.node_name || node.node_id;
  const output = describeOutput(node.output);
  const timed = node.status !== 'running' && node.status !== 'skipped';
  return (
    <li className="border-b border-line">
      <button
        type="button"
        aria-expanded={open}
        className="flex w-full cursor-pointer items-center gap-2 px-3 py-1.5 text-left hover:bg-raised"
        onClick={() => setOpen(!open)}
      >
        <Icon name={open ? 'chevron-up' : 'chevron-down'} size={14} className="text-muted" />
        <span className="min-w-0 flex-1 truncate">{name}</span>
        <span className={STATUS_TONE[node.status]}>{STATUS_LABEL[node.status]}</span>
        <span className="w-16 text-right text-muted">
          {timed ? formatDuration(node.duration_ms) : ''}
        </span>
      </button>
      {open && (
        <div className="px-3 pb-2">
          <p className="mb-1 text-xs text-muted">
            <span className="mono">{node.node_id}</span>
            {node.node_type && ` · ${node.node_type}`}
            {node.started_at !== null && ` · started ${formatClock(node.started_at)}`}
            {node.ended_at !== null && ` · ended ${formatClock(node.ended_at)}`}
            {node.run_count > 1 && ` · ran ${node.run_count} times`}
          </p>
          {node.error && (
            <p role="alert" className="mb-1 break-words whitespace-pre-wrap text-danger">
              {node.error}
            </p>
          )}
          {output.truncatedFrom !== null && (
            <p className="mb-1 text-xs text-warn">
              Output truncated: it was {formatBytes(output.truncatedFrom)}, only the beginning was
              kept.
            </p>
          )}
          <pre
            aria-label={`Output of ${name}`}
            className="mono max-h-64 overflow-auto rounded-md bg-bg p-2 break-words whitespace-pre-wrap"
          >
            {output.text}
          </pre>
        </div>
      )}
    </li>
  );
}

interface ExecutionDetailProps {
  /** Whether the workflow of this run still exists (it can then be opened). */
  workflowExists: boolean;
  workflowId: string | undefined;
}

/** One run: when, how long, what every step produced, and its log. */
export function ExecutionDetail({ workflowExists, workflowId }: ExecutionDetailProps) {
  const detail = useHistory((state) => state.detail);
  const detailError = useHistory((state) => state.detailError);
  const [tab, setTab] = useState<'steps' | 'logs'>('steps');
  const [confirming, setConfirming] = useState(false);
  const [actionError, setActionError] = useState<string | null>(null);

  const close = (): void => navigate({ page: 'history', workflowId });

  async function act(action: () => Promise<void>): Promise<void> {
    setActionError(null);
    try {
      await action();
    } catch (error) {
      setActionError(errorMessage(error));
    }
  }

  const header = (title: string) => (
    <header className="flex h-10 shrink-0 items-center gap-2 border-b border-line px-3">
      <h2 className="min-w-0 flex-1 truncate text-sm font-semibold">{title}</h2>
      <button
        type="button"
        className="btn btn-ghost btn-icon h-7 w-7"
        aria-label="Close run details"
        onClick={close}
      >
        <Icon name="x" size={14} />
      </button>
    </header>
  );

  if (!detail) {
    return (
      <aside aria-label="Run details" className="flex h-full flex-col bg-panel">
        {header('Run')}
        {detailError ? (
          <p role="alert" className="p-3 text-danger">
            {detailError}
          </p>
        ) : (
          <p role="status" className="p-3 text-muted">
            Loading…
          </p>
        )}
      </aside>
    );
  }

  const { execution, nodes, logs } = detail;
  const running = execution.status === 'running';
  const nameOf = (nodeId: string): string =>
    nodes.find((node) => node.node_id === nodeId)?.node_name || nodeId;

  return (
    <aside aria-label="Run details" className="flex h-full min-h-0 flex-col bg-panel">
      {header(execution.workflow_name)}

      <div className="shrink-0 border-b border-line px-3 py-2">
        <dl className="grid grid-cols-[5rem_1fr] gap-x-2 gap-y-0.5">
          <dt className="text-muted">Status</dt>
          <dd className={STATUS_TONE[execution.status]}>{STATUS_LABEL[execution.status]}</dd>
          <dt className="text-muted">Started</dt>
          <dd>{formatDateTime(execution.started_at)}</dd>
          <dt className="text-muted">Duration</dt>
          <dd>{execution.duration_ms === null ? '—' : formatDuration(execution.duration_ms)}</dd>
          <dt className="text-muted">Trigger</dt>
          <dd>{triggerLabel(execution.trigger_kind)}</dd>
        </dl>
        {execution.error && (
          <p role="alert" className="mt-2 break-words whitespace-pre-wrap text-danger">
            {execution.error}
          </p>
        )}
        <div className="mt-2 flex flex-wrap gap-2">
          {workflowExists ? (
            <a
              className="btn"
              href={routePath({ page: 'editor', workflowId: execution.workflow_id })}
            >
              <Icon name="external-link" size={14} />
              Open workflow
            </a>
          ) : (
            <span className="self-center text-xs text-muted">The workflow was deleted.</span>
          )}
          {running ? (
            <button
              type="button"
              className="btn"
              onClick={() => void act(() => useHistory.getState().cancel(execution.id))}
            >
              <Icon name="stop" size={14} />
              Stop
            </button>
          ) : (
            <button
              type="button"
              className="btn hover:text-danger"
              onClick={() => setConfirming(true)}
            >
              <Icon name="trash" size={14} />
              Delete run
            </button>
          )}
        </div>
        {actionError && (
          <p role="alert" className="mt-2 text-danger">
            {actionError}
          </p>
        )}
      </div>

      <div
        role="tablist"
        aria-label="Run contents"
        className="flex shrink-0 gap-1 border-b border-line px-2 py-1"
      >
        {(['steps', 'logs'] as const).map((id) => (
          <button
            key={id}
            type="button"
            role="tab"
            aria-selected={tab === id}
            className={`cursor-pointer rounded px-2 py-0.5 ${
              tab === id ? 'bg-raised font-medium' : 'text-muted hover:text-fg'
            }`}
            onClick={() => setTab(id)}
          >
            {id === 'steps' ? `Steps (${nodes.length})` : `Logs (${logs.length})`}
          </button>
        ))}
      </div>

      <div role="tabpanel" className="min-h-0 flex-1 overflow-y-auto">
        {tab === 'steps' &&
          (nodes.length === 0 ? (
            <p className="p-3 text-muted">
              {running ? 'Waiting for the first step…' : 'No step was reached.'}
            </p>
          ) : (
            <ul aria-label="Step results">
              {nodes.map((node) => (
                <StepRow key={node.node_id} node={node} />
              ))}
            </ul>
          ))}
        {tab === 'logs' &&
          (logs.length === 0 ? (
            <p className="p-3 text-muted">Nothing was logged.</p>
          ) : (
            <ol aria-label="Run log" className="mono p-2">
              {logs.map((entry, index) => (
                <li key={index} className={`flex gap-2 px-1 py-0.5 ${LOG_TONE[entry.level]}`}>
                  <span className="shrink-0 text-muted">{formatClock(entry.timestamp)}</span>
                  <span className="w-10 shrink-0 uppercase">{entry.level}</span>
                  {entry.node_id && (
                    <span className="shrink-0 text-muted">{nameOf(entry.node_id)}</span>
                  )}
                  <span className="min-w-0 break-words whitespace-pre-wrap">{entry.message}</span>
                </li>
              ))}
            </ol>
          ))}
      </div>

      {confirming && (
        <ConfirmDialog
          title="Delete this run?"
          message="Its step outputs and log are removed from history. The workflow itself is not affected."
          confirmLabel="Delete"
          danger
          onCancel={() => setConfirming(false)}
          onConfirm={() => {
            setConfirming(false);
            void act(async () => {
              await useHistory.getState().remove(execution.id);
              close();
            });
          }}
        />
      )}
    </aside>
  );
}
