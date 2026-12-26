import { describe, expect, it } from 'vitest';
import type { TriggerStatus } from '../bindings/index.ts';
import { formatNextRun, summarizeTriggers } from './triggers.ts';

function status(extra: Partial<TriggerStatus> = {}): TriggerStatus {
  return {
    workflow_id: 'wf',
    node_id: 'n',
    type_id: 'trigger.schedule',
    state: 'active',
    message: null,
    next_run_at: null,
    last_fired_at: null,
    fired: 0,
    skipped: 0,
    ...extra,
  };
}

describe('summarizeTriggers', () => {
  it('has nothing to say without armed triggers', () => {
    expect(summarizeTriggers([])).toBeNull();
  });

  it('reports watching triggers with the earliest next run', () => {
    expect(summarizeTriggers([status({ next_run_at: 500 })])).toEqual({
      tone: 'ok',
      label: 'Trigger active',
      message: null,
      nextRunAt: 500,
    });
    const two = [status({ next_run_at: 900 }), status({ next_run_at: 700 }), status()];
    expect(summarizeTriggers(two)).toMatchObject({ label: '3 triggers active', nextRunAt: 700 });
  });

  it('puts a problem before everything else', () => {
    const message = 'The folder C:\\in is no longer there.';
    expect(
      summarizeTriggers([status({ next_run_at: 5 }), status({ state: 'error', message })]),
    ).toEqual({
      tone: 'problem',
      label: 'Problem with 1 of 2 triggers',
      message,
      nextRunAt: null,
    });
    expect(summarizeTriggers([status({ state: 'error', message })])).toMatchObject({
      label: 'Trigger problem',
    });
  });

  it('reports a pause', () => {
    expect(summarizeTriggers([status({ state: 'paused' })])).toMatchObject({
      tone: 'paused',
      label: 'Trigger paused',
    });
  });

  it('warns when a watching trigger had trouble', () => {
    const message = 'A run was dropped because it waited too long for a free slot.';
    expect(summarizeTriggers([status({ message })])).toMatchObject({ tone: 'warn', message });
  });
});

describe('formatNextRun', () => {
  it('gives the time for today and adds the day for later', () => {
    const now = new Date(2026, 5, 1, 8, 0).getTime();
    const soon = formatNextRun(new Date(2026, 5, 1, 14, 5).getTime(), now);
    expect(soon).toMatch(/^14[:.]05$/);
    const later = formatNextRun(new Date(2026, 5, 9, 9, 0).getTime(), now);
    expect(later).toMatch(/9/);
    expect(later).toMatch(/09[:.]00$/);
    expect(later.length).toBeGreaterThan(soon.length);
  });
});
