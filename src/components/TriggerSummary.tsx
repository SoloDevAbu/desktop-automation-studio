import { TONE_CLASS, formatNextRun, summarizeTriggers } from '../lib/triggers.ts';
import { useWorkflowTriggers } from '../stores/triggers.ts';

/**
 * One line about the triggers of a workflow: watching (with the next run of a schedule), paused,
 * or what is wrong. Renders nothing for a workflow without armed triggers.
 */
export function TriggerSummary({ workflowId }: { workflowId: string }) {
  const summary = summarizeTriggers(useWorkflowTriggers(workflowId));
  if (!summary) return null;
  const { tone, label, message, nextRunAt } = summary;
  return (
    <p
      className="truncate text-xs text-muted"
      aria-label="Trigger status"
      title={message ?? undefined}
      role={tone === 'problem' ? 'alert' : undefined}
    >
      <span className={TONE_CLASS[tone]}>{label}</span>
      {nextRunAt !== null && <> · next run {formatNextRun(nextRunAt)}</>}
      {message !== null && <>: {message}</>}
    </p>
  );
}
