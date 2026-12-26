import type { TriggerStatus } from '../bindings/index.ts';

export type TriggerTone = 'ok' | 'paused' | 'warn' | 'problem';

export interface TriggerSummary {
  tone: TriggerTone;
  /** `Trigger active`, `2 triggers paused`, `Trigger problem`. */
  label: string;
  /** The problem, or the last thing that went wrong on a trigger that is still watching. */
  message: string | null;
  /** The earliest next run of the workflow's schedules (ms since the epoch). */
  nextRunAt: number | null;
}

/**
 * What one line can say about the triggers of a workflow: a problem beats everything, then a
 * pause; otherwise they are watching. `null` when there is nothing to say (no triggers armed).
 */
export function summarizeTriggers(statuses: readonly TriggerStatus[]): TriggerSummary | null {
  if (statuses.length === 0) return null;
  const many = statuses.length > 1;
  const broken = statuses.filter((status) => status.state === 'error');
  if (broken.length > 0) {
    return {
      tone: 'problem',
      label:
        broken.length === statuses.length
          ? `Trigger problem`
          : `Problem with ${broken.length} of ${statuses.length} triggers`,
      message: broken[0]!.message,
      nextRunAt: null,
    };
  }
  if (statuses.every((status) => status.state === 'paused')) {
    return {
      tone: 'paused',
      label: many ? `${statuses.length} triggers paused` : 'Trigger paused',
      message: null,
      nextRunAt: null,
    };
  }
  const upcoming = statuses
    .map((status) => status.next_run_at)
    .filter((time): time is number => time !== null);
  const message = statuses.find((status) => status.message !== null)?.message ?? null;
  return {
    tone: message === null ? 'ok' : 'warn',
    label: many ? `${statuses.length} triggers active` : 'Trigger active',
    message,
    nextRunAt: upcoming.length > 0 ? Math.min(...upcoming) : null,
  };
}

/** `14:05` for a time in the next 24 hours, `14 Mar, 14:05` otherwise. */
export function formatNextRun(timestamp: number, now = Date.now()): string {
  const date = new Date(timestamp);
  const time = date.toLocaleTimeString(undefined, {
    hour: '2-digit',
    minute: '2-digit',
    hour12: false,
  });
  if (Math.abs(timestamp - now) < 86_400_000) return time;
  const day = date.toLocaleDateString(undefined, { day: 'numeric', month: 'short' });
  return `${day}, ${time}`;
}

export const STATE_LABEL: Record<TriggerStatus['state'], string> = {
  active: 'Active',
  paused: 'Paused',
  error: 'Problem',
};

export const TONE_CLASS: Record<TriggerTone, string> = {
  ok: 'text-ok',
  paused: 'text-muted',
  warn: 'text-warn',
  problem: 'text-danger',
};
