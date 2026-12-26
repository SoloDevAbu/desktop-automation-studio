import { create } from 'zustand';
import type { TriggerStatus } from '../bindings/index.ts';
import { ipc } from '../lib/ipc/index.ts';

interface TriggerState {
  /** False until the first list has arrived. */
  loaded: boolean;
  /** Whether all automations are paused. */
  paused: boolean;
  /** The triggers of each enabled workflow, by workflow id. */
  byWorkflow: Record<string, TriggerStatus[]>;
  /**
   * Loads the state of every trigger and keeps following it. Every component that shows trigger
   * state calls this when it mounts; the subscription is made once and kept for the session.
   */
  watch(): void;
}

function group(triggers: readonly TriggerStatus[]): Record<string, TriggerStatus[]> {
  const byWorkflow: Record<string, TriggerStatus[]> = {};
  for (const status of triggers) (byWorkflow[status.workflow_id] ??= []).push(status);
  return byWorkflow;
}

let watching = false;

export const useTriggers = create<TriggerState>((set) => ({
  loaded: false,
  paused: false,
  byWorkflow: {},
  watch() {
    if (watching) return;
    watching = true;
    // An event always carries the whole list, so one that arrives first is newer than the
    // answer to the first request and wins.
    let live = false;
    const failed = (): void => {
      watching = false;
    };
    ipc
      .onTriggerStatus(({ paused, triggers }) => {
        live = true;
        set({ loaded: true, paused, byWorkflow: group(triggers) });
      })
      .catch(failed);
    ipc
      .listTriggerStatus()
      .then((triggers) => {
        if (live) return;
        const paused = triggers.length > 0 && triggers.every((t) => t.state === 'paused');
        set({ loaded: true, paused, byWorkflow: group(triggers) });
      })
      .catch(failed);
  },
}));

const NONE: TriggerStatus[] = [];

/** The triggers of one workflow; empty while it is switched off. */
export function useWorkflowTriggers(workflowId: string): TriggerStatus[] {
  return useTriggers((state) => state.byWorkflow[workflowId] ?? NONE);
}

/** Forgets everything, so the next `watch` starts over (tests). */
export function resetTriggers(): void {
  watching = false;
  useTriggers.setState({ loaded: false, paused: false, byWorkflow: {} });
}
