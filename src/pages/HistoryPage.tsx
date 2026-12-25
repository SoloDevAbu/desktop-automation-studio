import { useEffect, useState } from 'react';
import type { ExecutionStatus } from '../bindings/index.ts';
import { ConfirmDialog } from '../components/Dialog.tsx';
import { Icon } from '../components/Icon.tsx';
import { ExecutionDetail } from '../history/ExecutionDetail.tsx';
import { ExecutionList } from '../history/ExecutionList.tsx';
import { errorMessage } from '../lib/ipc/index.ts';
import { navigate } from '../lib/router.ts';
import { useHistory } from '../stores/history.ts';
import { useWorkflows } from '../stores/workflows.ts';

const STATUSES: { value: ExecutionStatus; label: string }[] = [
  { value: 'success', label: 'Succeeded' },
  { value: 'failed', label: 'Failed' },
  { value: 'cancelled', label: 'Cancelled' },
  { value: 'running', label: 'Running' },
];

const SEARCH_DELAY_MS = 250;

interface HistoryPageProps {
  /** The run shown in the detail panel (`#/history/<id>`). */
  executionId?: string;
  /** Only this workflow's runs (`#/history?workflow=<id>`). */
  workflowId?: string;
}

/** Past runs: a filterable list that follows live executions, and the details of one run. */
export default function HistoryPage({ executionId, workflowId }: HistoryPageProps) {
  const status = useHistory((state) => state.status);
  const error = useHistory((state) => state.error);
  const filters = useHistory((state) => state.filters);
  const count = useHistory((state) => state.items.length);
  const selectedWorkflowId = useHistory((state) => state.detail?.execution.workflow_id);
  const workflows = useWorkflows((state) => state.list);
  const [search, setSearch] = useState(filters.search);
  const [clearing, setClearing] = useState(false);
  const [notice, setNotice] = useState<string | null>(null);

  useEffect(() => useHistory.getState().watch(), []);
  useEffect(() => {
    void useWorkflows.getState().load();
  }, []);
  useEffect(() => {
    void useHistory.getState().load({ workflowId: workflowId ?? null });
  }, [workflowId]);
  useEffect(() => {
    void useHistory.getState().select(executionId ?? null);
  }, [executionId]);

  // Search as the user types, but not on every keystroke.
  useEffect(() => {
    if (search === useHistory.getState().filters.search) return;
    const timer = setTimeout(() => void useHistory.getState().load({ search }), SEARCH_DELAY_MS);
    return () => clearTimeout(timer);
  }, [search]);

  const filterWorkflow = workflows.find((workflow) => workflow.id === workflowId);
  const filtered =
    Boolean(workflowId) ||
    filters.status !== null ||
    filters.search !== '' ||
    filters.from !== '' ||
    filters.to !== '';
  const clearTarget = workflowId
    ? `the finished runs of “${filterWorkflow?.name ?? 'this workflow'}”`
    : 'every finished run of every workflow';

  function resetFilters(): void {
    setSearch('');
    void useHistory.getState().load({ status: null, search: '', from: '', to: '' });
    navigate({ page: 'history', executionId });
  }

  return (
    <section aria-label="History" className="flex h-full flex-col">
      <header className="flex h-12 shrink-0 items-center gap-3 border-b border-line px-4">
        <h1 className="text-sm font-semibold">History</h1>
        <div className="relative ml-auto w-64">
          <Icon name="search" className="pointer-events-none absolute top-2 left-2 text-muted" />
          <input
            type="search"
            className="input pl-7"
            placeholder="Search runs, steps and errors"
            aria-label="Search history"
            value={search}
            onChange={(event) => setSearch(event.target.value)}
          />
        </div>
        <button
          type="button"
          className="btn"
          disabled={count === 0}
          onClick={() => setClearing(true)}
        >
          <Icon name="trash" size={14} />
          Clear history
        </button>
      </header>

      <div className="flex shrink-0 flex-wrap items-center gap-2 border-b border-line px-4 py-2">
        <select
          className="input w-48"
          aria-label="Workflow"
          value={workflowId ?? ''}
          onChange={(event) =>
            navigate({ page: 'history', executionId, workflowId: event.target.value || undefined })
          }
        >
          <option value="">All workflows</option>
          {workflowId && !filterWorkflow && <option value={workflowId}>Deleted workflow</option>}
          {workflows.map((workflow) => (
            <option key={workflow.id} value={workflow.id}>
              {workflow.name}
            </option>
          ))}
        </select>
        <select
          className="input w-36"
          aria-label="Status"
          value={filters.status ?? ''}
          onChange={(event) =>
            void useHistory
              .getState()
              .load({ status: (event.target.value || null) as ExecutionStatus | null })
          }
        >
          <option value="">Any status</option>
          {STATUSES.map(({ value, label }) => (
            <option key={value} value={value}>
              {label}
            </option>
          ))}
        </select>
        <label className="flex items-center gap-1.5 text-muted">
          From
          <input
            type="date"
            className="input w-36"
            value={filters.from}
            max={filters.to || undefined}
            onChange={(event) => void useHistory.getState().load({ from: event.target.value })}
          />
        </label>
        <label className="flex items-center gap-1.5 text-muted">
          To
          <input
            type="date"
            className="input w-36"
            value={filters.to}
            min={filters.from || undefined}
            onChange={(event) => void useHistory.getState().load({ to: event.target.value })}
          />
        </label>
        {filtered && (
          <button type="button" className="btn btn-ghost" onClick={resetFilters}>
            Reset filters
          </button>
        )}
      </div>

      {(error ?? notice) && (
        <p
          role={error ? 'alert' : 'status'}
          className={`shrink-0 border-b border-line bg-panel px-4 py-2 ${error ? 'text-danger' : 'text-muted'}`}
        >
          {error ?? notice}
        </p>
      )}

      <div className="flex min-h-0 flex-1">
        <div className="flex min-w-0 flex-1 flex-col">
          {status === 'ready' && count === 0 ? (
            <div className="flex flex-1 flex-col items-center justify-center gap-2 p-6 text-center">
              <h2 className="text-base font-medium">
                {filtered ? 'No runs match these filters' : 'No runs yet'}
              </h2>
              <p className="max-w-xs text-muted">
                {filtered
                  ? 'Try other words, another status or a wider date range.'
                  : 'Every time a workflow runs, by hand or on a trigger, it is recorded here with the output of each step.'}
              </p>
            </div>
          ) : status === 'loading' || status === 'idle' ? (
            <p role="status" className="p-4 text-muted">
              Loading…
            </p>
          ) : (
            <ExecutionList compact={Boolean(executionId)} workflowId={workflowId} />
          )}
        </div>
        {executionId && (
          <div className="w-[26rem] max-w-[55%] shrink-0 border-l border-line">
            <ExecutionDetail
              workflowExists={workflows.some((workflow) => workflow.id === selectedWorkflowId)}
              workflowId={workflowId}
            />
          </div>
        )}
      </div>

      {clearing && (
        <ConfirmDialog
          title="Clear history?"
          message={`This deletes ${clearTarget}, with their step outputs and logs. Workflows are not affected. This cannot be undone.`}
          confirmLabel="Clear history"
          danger
          onCancel={() => setClearing(false)}
          onConfirm={() => {
            setClearing(false);
            useHistory
              .getState()
              .clear(workflowId ?? null)
              .then((removed) => {
                setNotice(`Removed ${removed} ${removed === 1 ? 'run' : 'runs'} from history.`);
                void useWorkflows.getState().load();
              })
              .catch((caught: unknown) => setNotice(errorMessage(caught)));
          }}
        />
      )}
    </section>
  );
}
