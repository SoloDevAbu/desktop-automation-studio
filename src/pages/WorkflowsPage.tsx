import { useEffect, useMemo, useState } from 'react';
import type { FormEvent } from 'react';
import type { ExecutionStatus, ImportResult, WorkflowSummary } from '../bindings/index.ts';
import { ConfirmDialog, Dialog } from '../components/Dialog.tsx';
import { Icon } from '../components/Icon.tsx';
import { Switch } from '../components/Switch.tsx';
import { TriggerSummary } from '../components/TriggerSummary.tsx';
import { formatRelativeTime } from '../lib/format.ts';
import { errorMessage } from '../lib/ipc/index.ts';
import { navigate, routePath } from '../lib/router.ts';
import { useTriggers } from '../stores/triggers.ts';
import { useWorkflows } from '../stores/workflows.ts';

type Pending =
  | { kind: 'create' }
  | { kind: 'rename'; workflow: WorkflowSummary }
  | { kind: 'delete'; workflow: WorkflowSummary }
  | null;

type Notice =
  { kind: 'exported'; name: string; place: string } | { kind: 'imported'; result: ImportResult };

/** Says what an export or import did; an import with unknown steps explains why it cannot run. */
function NoticeBar({ notice, onDismiss }: { notice: Notice; onDismiss: () => void }) {
  const missing = notice.kind === 'imported' ? notice.result.missing_node_types : [];
  const problems = notice.kind === 'imported' ? notice.result.issues.length : 0;
  return (
    <div role="status" className="flex items-start gap-3 border-b border-line bg-panel px-4 py-2">
      <div className="min-w-0 flex-1">
        {notice.kind === 'exported' ? (
          <>
            <p>
              Exported “{notice.name}” to <span className="mono break-all">{notice.place}</span>
            </p>
            <p className="mt-1 text-muted">
              The file contains every step’s settings as plain text, including any passwords, tokens
              or keys typed into them. Check it before you share it.
            </p>
          </>
        ) : (
          <>
            <p>
              Imported{' '}
              <a
                className="font-medium text-accent hover:underline"
                href={routePath({ page: 'editor', workflowId: notice.result.workflow.id })}
              >
                {notice.result.workflow.name}
              </a>{' '}
              as a new workflow. It is switched off.
            </p>
            {missing.length > 0 ? (
              <p className="mt-1 text-warn">
                It is a draft that cannot run yet: this version of the app does not have{' '}
                {missing.length === 1 ? 'the step type' : 'the step types'}{' '}
                <span className="mono">{missing.join(', ')}</span>. Replace those steps, or update
                the app.
              </p>
            ) : (
              problems > 0 && (
                <p className="mt-1 text-warn">
                  It has {problems} {problems === 1 ? 'problem' : 'problems'} to fix before it can
                  run. Open it to see them.
                </p>
              )
            )}
          </>
        )}
      </div>
      <button
        type="button"
        className="btn btn-ghost btn-icon h-6 w-6"
        aria-label="Dismiss"
        onClick={onDismiss}
      >
        <Icon name="x" size={14} />
      </button>
    </div>
  );
}

const STATUS_STYLE: Record<ExecutionStatus, string> = {
  success: 'text-ok',
  failed: 'text-danger',
  cancelled: 'text-warn',
  running: 'text-info',
};

function NameDialog({
  title,
  initial,
  submitLabel,
  onSubmit,
  onClose,
}: {
  title: string;
  initial: string;
  submitLabel: string;
  onSubmit: (name: string) => Promise<void>;
  onClose: () => void;
}) {
  const [name, setName] = useState(initial);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);

  async function submit(event: FormEvent): Promise<void> {
    event.preventDefault();
    setBusy(true);
    try {
      await onSubmit(name.trim());
    } catch (caught) {
      setError(errorMessage(caught));
      setBusy(false);
    }
  }

  return (
    <Dialog title={title} onClose={onClose}>
      <form onSubmit={(event) => void submit(event)} className="mt-3">
        <label className="block text-xs text-muted" htmlFor="workflow-name">
          Name
        </label>
        <input
          id="workflow-name"
          className="input mt-1"
          value={name}
          onChange={(event) => setName(event.target.value)}
          onFocus={(event) => event.target.select()}
          data-autofocus
          autoComplete="off"
        />
        {error && (
          <p role="alert" className="mt-2 text-danger">
            {error}
          </p>
        )}
        <div className="mt-4 flex justify-end gap-2">
          <button type="button" className="btn" onClick={onClose}>
            Cancel
          </button>
          <button type="submit" className="btn btn-primary" disabled={busy || !name.trim()}>
            {submitLabel}
          </button>
        </div>
      </form>
    </Dialog>
  );
}

function Row({
  workflow,
  onAction,
}: {
  workflow: WorkflowSummary;
  onAction: (action: 'rename' | 'duplicate' | 'delete' | 'toggle' | 'export') => void;
}) {
  const steps = `${workflow.node_count} ${workflow.node_count === 1 ? 'step' : 'steps'}`;
  return (
    <li className="flex items-center gap-3 border-b border-line px-4 py-2.5 hover:bg-panel">
      <Switch
        checked={workflow.enabled}
        onChange={() => onAction('toggle')}
        label={`Enable ${workflow.name}`}
      />
      <div className="min-w-0 flex-1">
        <a
          href={routePath({ page: 'editor', workflowId: workflow.id })}
          className="block truncate font-medium hover:text-accent"
        >
          {workflow.name}
        </a>
        <p className="truncate text-xs text-muted">
          {steps} · edited {formatRelativeTime(workflow.updated_at)}
          {workflow.last_run_at !== null && workflow.last_run_status && (
            <>
              {' · last run '}
              <span className={STATUS_STYLE[workflow.last_run_status]}>
                {workflow.last_run_status}
              </span>{' '}
              {formatRelativeTime(workflow.last_run_at)}
            </>
          )}
        </p>
        {workflow.enabled && <TriggerSummary workflowId={workflow.id} />}
      </div>
      <button
        type="button"
        className="btn btn-ghost btn-icon"
        aria-label={`History of ${workflow.name}`}
        title="Run history"
        onClick={() => navigate({ page: 'history', workflowId: workflow.id })}
      >
        <Icon name="history" />
      </button>
      <button
        type="button"
        className="btn btn-ghost btn-icon"
        aria-label={`Export ${workflow.name}`}
        title="Export to a file"
        onClick={() => onAction('export')}
      >
        <Icon name="download" />
      </button>
      <button
        type="button"
        className="btn btn-ghost btn-icon"
        aria-label={`Rename ${workflow.name}`}
        title="Rename"
        onClick={() => onAction('rename')}
      >
        <Icon name="pencil" />
      </button>
      <button
        type="button"
        className="btn btn-ghost btn-icon"
        aria-label={`Duplicate ${workflow.name}`}
        title="Duplicate"
        onClick={() => onAction('duplicate')}
      >
        <Icon name="copy" />
      </button>
      <button
        type="button"
        className="btn btn-ghost btn-icon hover:text-danger"
        aria-label={`Delete ${workflow.name}`}
        title="Delete"
        onClick={() => onAction('delete')}
      >
        <Icon name="trash" />
      </button>
    </li>
  );
}

export function WorkflowsPage() {
  const status = useWorkflows((state) => state.status);
  const list = useWorkflows((state) => state.list);
  const loadError = useWorkflows((state) => state.error);
  const [query, setQuery] = useState('');
  const [pending, setPending] = useState<Pending>(null);
  const [actionError, setActionError] = useState<string | null>(null);
  const [notice, setNotice] = useState<Notice | null>(null);

  useEffect(() => {
    void useWorkflows.getState().load();
    useTriggers.getState().watch();
  }, []);

  const visible = useMemo(() => {
    const terms = query.toLowerCase().split(/\s+/).filter(Boolean);
    if (terms.length === 0) return list;
    return list.filter((workflow) => {
      const text = `${workflow.name} ${workflow.description}`.toLowerCase();
      return terms.every((term) => text.includes(term));
    });
  }, [list, query]);

  async function act(action: () => Promise<void>): Promise<void> {
    setActionError(null);
    setNotice(null);
    try {
      await action();
    } catch (error) {
      setActionError(errorMessage(error));
    }
  }

  const store = useWorkflows.getState();

  async function exportWorkflow(workflow: WorkflowSummary): Promise<void> {
    const place = await store.exportFile(workflow.id);
    if (place) setNotice({ kind: 'exported', name: workflow.name, place });
  }

  async function importWorkflow(): Promise<void> {
    const result = await store.importFile();
    if (result) setNotice({ kind: 'imported', result });
  }

  const error = actionError ?? loadError;

  return (
    <section aria-label="Workflows" className="flex h-full flex-col">
      <header className="flex h-12 shrink-0 items-center gap-3 border-b border-line px-4">
        <h1 className="text-sm font-semibold">Workflows</h1>
        <div className="relative ml-auto w-56">
          <Icon name="search" className="pointer-events-none absolute top-2 left-2 text-muted" />
          <input
            type="search"
            className="input pl-7"
            placeholder="Search workflows"
            aria-label="Search workflows"
            value={query}
            onChange={(event) => setQuery(event.target.value)}
          />
        </div>
        <button type="button" className="btn" onClick={() => void act(importWorkflow)}>
          <Icon name="upload" />
          Import
        </button>
        <button
          type="button"
          className="btn btn-primary"
          onClick={() => setPending({ kind: 'create' })}
        >
          <Icon name="plus" />
          New workflow
        </button>
      </header>

      {error && (
        <p role="alert" className="border-b border-line bg-panel px-4 py-2 text-danger">
          {error}
        </p>
      )}

      {notice && <NoticeBar notice={notice} onDismiss={() => setNotice(null)} />}

      {status === 'ready' && list.length === 0 ? (
        <div className="flex flex-1 flex-col items-center justify-center gap-2 p-6 text-center">
          <h2 className="text-base font-medium">No workflows yet</h2>
          <p className="max-w-xs text-muted">
            A workflow is a chain of steps that runs when you press Run, or on a trigger.
          </p>
          <button
            type="button"
            className="btn btn-primary mt-2"
            onClick={() => setPending({ kind: 'create' })}
          >
            Create your first workflow
          </button>
        </div>
      ) : (
        <ul aria-label="Workflow list" className="min-h-0 flex-1 overflow-y-auto">
          {visible.map((workflow) => (
            <Row
              key={workflow.id}
              workflow={workflow}
              onAction={(action) => {
                if (action === 'rename' || action === 'delete') {
                  setPending({ kind: action, workflow });
                } else if (action === 'export') {
                  void act(() => exportWorkflow(workflow));
                } else if (action === 'duplicate') {
                  void act(() => store.duplicate(workflow.id));
                } else {
                  void act(() => store.setEnabled(workflow.id, !workflow.enabled));
                }
              }}
            />
          ))}
          {status === 'ready' && visible.length === 0 && (
            <li className="p-6 text-center text-muted">No workflow matches “{query}”.</li>
          )}
        </ul>
      )}

      {pending?.kind === 'create' && (
        <NameDialog
          title="New workflow"
          initial="Untitled workflow"
          submitLabel="Create"
          onClose={() => setPending(null)}
          onSubmit={async (name) => {
            const workflow = await store.create(name);
            setPending(null);
            navigate({ page: 'editor', workflowId: workflow.id });
          }}
        />
      )}
      {pending?.kind === 'rename' && (
        <NameDialog
          title="Rename workflow"
          initial={pending.workflow.name}
          submitLabel="Rename"
          onClose={() => setPending(null)}
          onSubmit={async (name) => {
            await store.rename(pending.workflow.id, name);
            setPending(null);
          }}
        />
      )}
      {pending?.kind === 'delete' && (
        <ConfirmDialog
          title="Delete workflow?"
          message={`“${pending.workflow.name}” and its run history will be deleted. This cannot be undone.`}
          confirmLabel="Delete"
          danger
          onCancel={() => setPending(null)}
          onConfirm={() => {
            const { id } = pending.workflow;
            setPending(null);
            void act(() => store.remove(id));
          }}
        />
      )}
    </section>
  );
}
