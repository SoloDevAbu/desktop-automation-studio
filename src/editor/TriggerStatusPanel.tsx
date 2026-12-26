import { useEffect } from 'react';
import { formatDateTime } from '../lib/format.ts';
import { STATE_LABEL, TONE_CLASS, formatNextRun } from '../lib/triggers.ts';
import type { TriggerTone } from '../lib/triggers.ts';
import { useEditor } from '../stores/editor.ts';
import { useTriggers, useWorkflowTriggers } from '../stores/triggers.ts';

/**
 * The live state of one trigger step: whether it is watching, when a schedule runs next, what
 * went wrong. Shown in the settings panel of a trigger.
 */
export function TriggerStatusPanel({ nodeId }: { nodeId: string }) {
  const workflowId = useEditor((state) => state.base?.id ?? '');
  const enabled = useEditor((state) => state.base?.enabled ?? false);
  const status = useWorkflowTriggers(workflowId).find((entry) => entry.node_id === nodeId);

  useEffect(() => {
    useTriggers.getState().watch();
  }, []);

  if (!status) {
    return (
      <section aria-label="Trigger status" className="rounded-md border border-line p-2 text-xs">
        <p className="font-medium">Not watching</p>
        <p className="mt-0.5 text-muted">
          {enabled
            ? 'Save the workflow to start this trigger. A disabled step does not watch.'
            : 'This trigger starts watching when the workflow is switched on.'}
        </p>
      </section>
    );
  }

  const tone: TriggerTone =
    status.state === 'error'
      ? 'problem'
      : status.state === 'paused'
        ? 'paused'
        : status.message
          ? 'warn'
          : 'ok';
  return (
    <section
      aria-label="Trigger status"
      className={`rounded-md border p-2 text-xs ${tone === 'problem' ? 'border-danger' : 'border-line'}`}
    >
      <p className={`font-medium ${TONE_CLASS[tone]}`}>{STATE_LABEL[status.state]}</p>
      {status.state === 'paused' && (
        <p className="mt-0.5 text-muted">
          All automations are paused (Settings, or the tray menu).
        </p>
      )}
      {status.message && (
        <p role={status.state === 'error' ? 'alert' : undefined} className="mt-0.5 break-words">
          {status.message}
        </p>
      )}
      <dl className="mt-1 grid grid-cols-[auto_1fr] gap-x-2 gap-y-0.5 text-muted">
        {status.next_run_at !== null && (
          <>
            <dt>Next run</dt>
            <dd title={formatDateTime(status.next_run_at)}>{formatNextRun(status.next_run_at)}</dd>
          </>
        )}
        <dt>Last run</dt>
        <dd>{status.last_fired_at === null ? 'not yet' : formatDateTime(status.last_fired_at)}</dd>
        <dt>Runs started</dt>
        <dd>
          {status.fired}
          {status.skipped > 0 && ` (${status.skipped} skipped)`}
        </dd>
      </dl>
    </section>
  );
}
