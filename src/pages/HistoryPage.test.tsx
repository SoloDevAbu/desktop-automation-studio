import { act, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { beforeEach, describe, expect, it } from 'vitest';
import { App } from '../App.tsx';
import type { Backend } from '../lib/ipc/index.ts';
import { setBackend } from '../lib/ipc/index.ts';
import { createMockBackend } from '../lib/ipc/mock/index.ts';
import { resetHistory } from '../stores/history.ts';
import { useWorkflows } from '../stores/workflows.ts';
import { runToEnd, seedWorkflow } from '../test/history.ts';

let backend: Backend;

beforeEach(() => {
  backend = createMockBackend({ stepMs: 0 });
  setBackend(backend);
  resetHistory();
  useWorkflows.setState({ status: 'idle', list: [], error: null });
  window.location.hash = '#/history';
});

const runs = () => screen.getByRole('list', { name: 'Runs' });
const rowNames = () =>
  within(runs())
    .getAllByRole('link')
    .map((link) => link.getAttribute('aria-label')!.split(',').slice(0, 2).join(','));

async function openHistory(): Promise<void> {
  render(<App />);
  await screen.findByRole('heading', { level: 1, name: 'History' });
}

describe('History page', () => {
  it('explains itself while there is nothing to show', async () => {
    await openHistory();
    expect(await screen.findByRole('heading', { name: 'No runs yet' })).toBeVisible();
    expect(screen.getByRole('button', { name: 'Clear history' })).toBeDisabled();
  });

  it('lists runs newest first and filters them', async () => {
    const good = await seedWorkflow(backend, 'Backup photos');
    const bad = await seedWorkflow(backend, 'Sync notes', { fail: true });
    await runToEnd(backend, good.id);
    await runToEnd(backend, bad.id);
    await runToEnd(backend, good.id);
    await openHistory();

    await waitFor(() =>
      expect(rowNames()).toEqual([
        'Backup photos, Succeeded',
        'Sync notes, Failed',
        'Backup photos, Succeeded',
      ]),
    );
    expect(screen.getByText('3 runs')).toBeVisible();

    fireEvent.change(screen.getByRole('combobox', { name: 'Status' }), {
      target: { value: 'failed' },
    });
    await waitFor(() => expect(rowNames()).toEqual(['Sync notes, Failed']));

    fireEvent.click(screen.getByRole('button', { name: 'Reset filters' }));
    await waitFor(() => expect(rowNames()).toHaveLength(3));

    fireEvent.change(screen.getByRole('combobox', { name: 'Workflow' }), {
      target: { value: good.id },
    });
    await waitFor(() => expect(rowNames()).toHaveLength(2));
    expect(window.location.hash).toBe(`#/history?workflow=${good.id}`);

    fireEvent.change(screen.getByRole('searchbox', { name: 'Search history' }), {
      target: { value: 'refused' },
    });
    expect(
      await screen.findByRole('heading', { name: 'No runs match these filters' }),
    ).toBeVisible();
  });

  it('searches step names and errors', async () => {
    const bad = await seedWorkflow(backend, 'Sync notes', { fail: true });
    const good = await seedWorkflow(backend, 'Backup photos');
    await runToEnd(backend, bad.id);
    await runToEnd(backend, good.id);
    await openHistory();
    await waitFor(() => expect(rowNames()).toHaveLength(2));

    fireEvent.change(screen.getByRole('searchbox', { name: 'Search history' }), {
      target: { value: 'connection ref' },
    });
    await waitFor(() => expect(rowNames()).toEqual(['Sync notes, Failed']));
  });

  it('shows a run with its steps, outputs, error and log', async () => {
    const bad = await seedWorkflow(backend, 'Sync notes', { fail: true });
    const executionId = await runToEnd(backend, bad.id);
    await openHistory();
    // jsdom does not follow links: check where the row points, then go there.
    const row = await within(runs()).findByRole('link');
    expect(row).toHaveAttribute('href', `#/history/${executionId}`);
    act(() => {
      window.location.hash = row.getAttribute('href')!;
    });

    const detail = await screen.findByRole('complementary', { name: 'Run details' });
    expect(await within(detail).findByRole('heading', { name: 'Sync notes' })).toBeVisible();
    expect(within(detail).getAllByText('Failed').length).toBeGreaterThan(0);
    expect(within(detail).getByText('Manual')).toBeVisible();
    expect(within(detail).getByRole('link', { name: 'Open workflow' })).toHaveAttribute(
      'href',
      `#/workflows/${bad.id}`,
    );

    const steps = within(detail).getByRole('list', { name: 'Step results' });
    expect(within(steps).getAllByRole('button')).toHaveLength(2);
    // The failed step is open from the start and shows its error.
    const failed = within(steps).getByRole('button', { name: /Upload/ });
    expect(failed).toHaveAttribute('aria-expanded', 'true');
    expect(within(steps).getAllByText(/connection refused/).length).toBeGreaterThan(0);
    expect(steps).toHaveTextContent(/upload · network\.http_request · started/);

    fireEvent.click(within(steps).getByRole('button', { name: /Manual trigger/ }));
    expect(within(steps).getByLabelText('Output of Manual trigger')).toHaveTextContent('null');

    fireEvent.click(within(detail).getByRole('tab', { name: 'Logs (1)' }));
    expect(within(detail).getByRole('list', { name: 'Run log' })).toHaveTextContent(
      /error\s*Upload.*connection refused/,
    );

    fireEvent.click(within(detail).getByRole('button', { name: 'Close run details' }));
    await waitFor(() => expect(screen.queryByRole('complementary')).toBeNull());
    expect(window.location.hash).toBe('#/history');
  });

  it('marks an output that history cut short', async () => {
    const workflow = await seedWorkflow(backend, 'Big output');
    const executionId = await runToEnd(backend, workflow.id);
    const real = backend.getExecution.bind(backend);
    setBackend({
      ...backend,
      getExecution: async (id) => {
        const detail = await real(id);
        detail.nodes[1]!.output = { truncated: true, size: 150_000, preview: '{"text":"aaaaaaa' };
        return detail;
      },
    });
    window.location.hash = `#/history/${executionId}`;
    await openHistory();

    const steps = await screen.findByRole('list', { name: 'Step results' });
    fireEvent.click(within(steps).getByRole('button', { name: /Log/ }));
    expect(within(steps).getByText(/Output truncated: it was 146 KB/)).toBeVisible();
    expect(within(steps).getByLabelText('Output of Log')).toHaveTextContent('{"text":"aaaaaaa');
  });

  it('says so when the run or its workflow is gone', async () => {
    const workflow = await seedWorkflow(backend, 'Short lived');
    const executionId = await runToEnd(backend, workflow.id);
    const real = backend.listWorkflows.bind(backend);
    setBackend({ ...backend, listWorkflows: async () => (await real()).slice(1) });
    window.location.hash = `#/history/${executionId}`;
    await openHistory();
    expect(await screen.findByText('The workflow was deleted.')).toBeVisible();
    expect(screen.queryByRole('link', { name: 'Open workflow' })).toBeNull();

    act(() => {
      window.location.hash = '#/history/not-a-run';
    });
    const detail = await screen.findByRole('complementary', { name: 'Run details' });
    expect(await within(detail).findByRole('alert')).toHaveTextContent('not-a-run');
  });

  it('deletes one run after confirmation', async () => {
    const workflow = await seedWorkflow(backend, 'Backup photos');
    const kept = await runToEnd(backend, workflow.id);
    const removed = await runToEnd(backend, workflow.id);
    window.location.hash = `#/history/${removed}`;
    await openHistory();

    fireEvent.click(await screen.findByRole('button', { name: 'Delete run' }));
    const dialog = screen.getByRole('dialog', { name: 'Delete this run?' });
    fireEvent.click(within(dialog).getByRole('button', { name: 'Cancel' }));
    expect(await backend.listExecutions()).toHaveLength(2);

    fireEvent.click(screen.getByRole('button', { name: 'Delete run' }));
    fireEvent.click(
      within(screen.getByRole('dialog', { name: 'Delete this run?' })).getByRole('button', {
        name: 'Delete',
      }),
    );
    await waitFor(() => expect(within(runs()).getAllByRole('link')).toHaveLength(1));
    expect((await backend.listExecutions()).map((item) => item.id)).toEqual([kept]);
    expect(window.location.hash).toBe('#/history');
  });

  it('clears the history of one workflow, or all of it, after confirmation', async () => {
    const one = await seedWorkflow(backend, 'One');
    const two = await seedWorkflow(backend, 'Two');
    await runToEnd(backend, one.id);
    await runToEnd(backend, two.id);
    await runToEnd(backend, two.id);
    window.location.hash = `#/history?workflow=${two.id}`;
    await openHistory();
    await waitFor(() => expect(rowNames()).toHaveLength(2));

    fireEvent.click(screen.getByRole('button', { name: 'Clear history' }));
    let dialog = screen.getByRole('dialog', { name: 'Clear history?' });
    expect(dialog).toHaveTextContent('the finished runs of “Two”');
    fireEvent.click(within(dialog).getByRole('button', { name: 'Clear history' }));
    expect(await screen.findByText('Removed 2 runs from history.')).toBeVisible();
    expect(await backend.listExecutions()).toHaveLength(1);

    fireEvent.change(screen.getByRole('combobox', { name: 'Workflow' }), {
      target: { value: '' },
    });
    await waitFor(() => expect(rowNames()).toEqual(['One, Succeeded']));
    fireEvent.click(screen.getByRole('button', { name: 'Clear history' }));
    dialog = screen.getByRole('dialog', { name: 'Clear history?' });
    expect(dialog).toHaveTextContent('every finished run of every workflow');
    fireEvent.click(within(dialog).getByRole('button', { name: 'Clear history' }));
    expect(await screen.findByText('Removed 1 run from history.')).toBeVisible();
    expect(await screen.findByRole('heading', { name: 'No runs yet' })).toBeVisible();
  });

  it('follows runs that happen while the page is open', async () => {
    const workflow = await seedWorkflow(backend, 'Live');
    await openHistory();
    await screen.findByRole('heading', { name: 'No runs yet' });

    await act(async () => {
      await runToEnd(backend, workflow.id);
    });
    await waitFor(() => expect(rowNames()).toEqual(['Live, Succeeded']));
  });
});

describe('per-workflow history entry point', () => {
  it('opens the history of one workflow from the workflow list', async () => {
    const workflow = await seedWorkflow(backend, 'Backup photos');
    const other = await seedWorkflow(backend, 'Other');
    await runToEnd(backend, workflow.id);
    await runToEnd(backend, other.id);
    window.location.hash = '';
    render(<App />);

    fireEvent.click(await screen.findByRole('button', { name: 'History of Backup photos' }));
    await screen.findByRole('heading', { level: 1, name: 'History' });
    expect(window.location.hash).toBe(`#/history?workflow=${workflow.id}`);
    await waitFor(() => expect(rowNames()).toEqual(['Backup photos, Succeeded']));
    expect(screen.getByRole('combobox', { name: 'Workflow' })).toHaveValue(workflow.id);
  });
});
