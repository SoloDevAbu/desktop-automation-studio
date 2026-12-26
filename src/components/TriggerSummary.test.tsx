import { fireEvent, render, screen, waitFor } from '@testing-library/react';
import { beforeEach, describe, expect, it } from 'vitest';
import type { Workflow } from '../bindings/index.ts';
import type { Backend } from '../lib/ipc/index.ts';
import { setBackend } from '../lib/ipc/index.ts';
import { formatNextRun } from '../lib/triggers.ts';
import { createMockBackend } from '../lib/ipc/mock/index.ts';
import { WorkflowsPage } from '../pages/WorkflowsPage.tsx';
import { resetTriggers } from '../stores/triggers.ts';
import { useWorkflows } from '../stores/workflows.ts';
import { node, workflow } from '../test/workflows.ts';

let backend: Backend;
const NOW = Date.now();

function named(id: string, name: string, nodes: Workflow['nodes'], enabled = true): Workflow {
  return { ...workflow(nodes, [], id), name, enabled };
}

beforeEach(async () => {
  backend = createMockBackend({ stepMs: 0, now: () => NOW });
  setBackend(backend);
  resetTriggers();
  useWorkflows.setState({ status: 'idle', list: [], error: null });
  await backend.saveWorkflow(
    named('tick', 'Every ten minutes', [
      node('clock', 'trigger.schedule', { every: 10, unit: 'minutes' }),
    ]),
  );
  await backend.saveWorkflow(named('broken', 'Sort downloads', [node('w', 'trigger.file_watch')]));
  await backend.saveWorkflow(
    named('off', 'Switched off', [node('clock', 'trigger.schedule')], false),
  );
  await backend.saveWorkflow(named('manual', 'By hand', [node('start', 'trigger.manual')]));
});

const row = (name: string): HTMLElement =>
  screen.getByRole('link', { name }).closest('li') as HTMLElement;
const statusIn = (name: string): HTMLElement | null =>
  row(name).querySelector('[aria-label="Trigger status"]');

describe('trigger state in the workflow list', () => {
  it('shows what each enabled workflow is waiting for, loaded when the list opens', async () => {
    render(<WorkflowsPage />);
    await waitFor(() =>
      expect(statusIn('Every ten minutes')).toHaveTextContent(
        `Trigger active · next run ${formatNextRun(NOW + 600_000)}`,
      ),
    );
    const broken = statusIn('Sort downloads')!;
    expect(broken).toHaveTextContent('Trigger problem: Folder is required');
    expect(broken).toHaveAttribute('role', 'alert');
    // Nothing to say about a workflow that is off or only runs by hand.
    expect(statusIn('Switched off')).toBeNull();
    expect(statusIn('By hand')).toBeNull();
  });

  it('follows changes while the list is open', async () => {
    render(<WorkflowsPage />);
    await waitFor(() => expect(statusIn('Every ten minutes')).not.toBeNull());

    // Paused from the tray menu or the Settings page.
    await backend.setBackgroundSettings({ automations_paused: true });
    await waitFor(() =>
      expect(statusIn('Every ten minutes')).toHaveTextContent(/^Trigger paused$/),
    );
    // A problem is still a problem while paused.
    expect(statusIn('Sort downloads')).toHaveTextContent('Trigger problem');

    await backend.setBackgroundSettings({ automations_paused: false });
    fireEvent.click(screen.getByRole('switch', { name: 'Enable Switched off' }));
    await waitFor(() => expect(statusIn('Switched off')).toHaveTextContent('Trigger active'));
    fireEvent.click(screen.getByRole('switch', { name: 'Enable Every ten minutes' }));
    await waitFor(() => expect(statusIn('Every ten minutes')).toBeNull());
  });
});
