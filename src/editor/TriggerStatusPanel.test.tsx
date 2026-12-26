import { render, screen, waitFor, within } from '@testing-library/react';
import { beforeEach, describe, expect, it } from 'vitest';
import type { TriggerStatus, Workflow } from '../bindings/index.ts';
import type { Backend } from '../lib/ipc/index.ts';
import { setBackend } from '../lib/ipc/index.ts';
import { formatNextRun } from '../lib/triggers.ts';
import { createMockBackend } from '../lib/ipc/mock/index.ts';
import { useEditor } from '../stores/editor.ts';
import { useNodeTypes } from '../stores/nodeTypes.ts';
import { resetTriggers, useTriggers } from '../stores/triggers.ts';
import { node, workflow } from '../test/workflows.ts';
import { ConfigPanel } from './ConfigPanel.tsx';

let backend: Backend;
const NOW = Date.now();

async function open(enabled: boolean): Promise<void> {
  const saved: Workflow = {
    ...workflow(
      [
        node('clock', 'trigger.schedule', { every: 10, unit: 'minutes' }),
        node('start', 'trigger.manual'),
        node('log', 'util.log', { message: 'hi' }),
      ],
      [],
      'wf',
    ),
    enabled,
  };
  await backend.saveWorkflow(saved);
  await useEditor.getState().load('wf');
}

function select(id: string): void {
  useEditor.setState((state) => ({
    nodes: state.nodes.map((item) => ({ ...item, selected: item.id === id })),
  }));
}

const panel = (): HTMLElement => screen.getByRole('region', { name: 'Trigger status' });

beforeEach(() => {
  backend = createMockBackend({ stepMs: 0, now: () => NOW });
  setBackend(backend);
  resetTriggers();
  useNodeTypes.setState({ status: 'idle', list: [], byId: {} });
});

describe('trigger state in the step settings', () => {
  it('shows that the trigger is watching and when the schedule runs next', async () => {
    await open(true);
    select('clock');
    render(<ConfigPanel />);
    await waitFor(() => expect(panel()).toHaveTextContent('Active'));
    expect(panel()).toHaveTextContent(`Next run${formatNextRun(NOW + 600_000)}`);
    expect(panel()).toHaveTextContent('Last runnot yet');
    expect(panel()).toHaveTextContent('Runs started0');
  });

  it('follows a pause and a problem as they happen', async () => {
    await open(true);
    select('clock');
    render(<ConfigPanel />);
    await waitFor(() => expect(panel()).toHaveTextContent('Active'));

    await backend.setBackgroundSettings({ automations_paused: true });
    await waitFor(() => expect(panel()).toHaveTextContent('Paused'));
    expect(panel()).toHaveTextContent('All automations are paused');
    expect(panel()).not.toHaveTextContent('Next run');

    // What the backend reports when a watched folder disappears, or a run was dropped.
    const status = (extra: Partial<TriggerStatus>): TriggerStatus => ({
      workflow_id: 'wf',
      node_id: 'clock',
      type_id: 'trigger.schedule',
      state: 'active',
      message: null,
      next_run_at: null,
      last_fired_at: NOW - 60_000,
      fired: 7,
      skipped: 2,
      ...extra,
    });
    const problem = 'Switched off: it fired more than 60 times in 60 seconds.';
    useTriggers.setState({
      byWorkflow: { wf: [status({ state: 'error', message: problem })] },
    });
    await waitFor(() => expect(within(panel()).getByRole('alert')).toHaveTextContent(problem));
    expect(panel()).toHaveTextContent('Problem');
    expect(panel()).toHaveTextContent('Runs started7 (2 skipped)');
  });

  it('says why a trigger is not watching', async () => {
    await open(false);
    select('clock');
    render(<ConfigPanel />);
    await waitFor(() => expect(panel()).toHaveTextContent('Not watching'));
    expect(panel()).toHaveTextContent('when the workflow is switched on');
  });

  it('is only shown for triggers that watch for something', async () => {
    await open(true);
    select('start');
    const { rerender } = render(<ConfigPanel />);
    await screen.findByRole('heading', { name: 'Manual trigger' });
    expect(screen.queryByRole('region', { name: 'Trigger status' })).toBeNull();
    select('log');
    rerender(<ConfigPanel />);
    expect(screen.queryByRole('region', { name: 'Trigger status' })).toBeNull();
  });
});
