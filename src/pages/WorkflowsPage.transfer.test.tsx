import { fireEvent, render, screen, within } from '@testing-library/react';
import { beforeEach, describe, expect, it } from 'vitest';
import type { Backend } from '../lib/ipc/index.ts';
import { setBackend } from '../lib/ipc/index.ts';
import { EXPORT_FORMAT, createMockBackend } from '../lib/ipc/mock/index.ts';
import type { FileAccess } from '../lib/ipc/mock/index.ts';
import { useWorkflows } from '../stores/workflows.ts';
import { seedWorkflow } from '../test/history.ts';
import { WorkflowsPage } from './WorkflowsPage.tsx';

let backend: Backend;
let saved: { name: string; text: string }[];
let picked: string | null;

const files: FileAccess = {
  async save(name, content) {
    saved.push({ name, text: content });
    return name;
  },
  async open() {
    return picked === null ? null : { name: 'picked.json', text: picked };
  },
};

beforeEach(() => {
  saved = [];
  picked = null;
  backend = createMockBackend({ stepMs: 0, files });
  setBackend(backend);
  useWorkflows.setState({ status: 'idle', list: [], error: null });
  window.location.hash = '';
});

const list = () => screen.getByRole('list', { name: 'Workflow list' });
const names = () =>
  within(list())
    .getAllByRole('link')
    .map((link) => link.textContent);

describe('Workflows page: export and import', () => {
  it('exports a workflow to a file and imports it back as a new one', async () => {
    const original = await seedWorkflow(backend, 'Backup photos');
    render(<WorkflowsPage />);

    fireEvent.click(await screen.findByRole('button', { name: 'Export Backup photos' }));
    expect(await screen.findByRole('status')).toHaveTextContent(
      'Exported “Backup photos” to Backup photos.json',
    );
    // The file holds whatever was typed into the steps, secrets included: the notice says so.
    expect(screen.getByRole('status')).toHaveTextContent(
      'contains every step’s settings as plain text, including any passwords, tokens or keys',
    );
    expect(screen.getByRole('status')).toHaveTextContent('Check it before you share it.');
    expect(saved).toHaveLength(1);
    expect(JSON.parse(saved[0]!.text)).toMatchObject({ format: EXPORT_FORMAT, schema_version: 1 });
    expect(saved[0]!.text).not.toContain(original.id);

    picked = saved[0]!.text;
    fireEvent.click(screen.getByRole('button', { name: 'Import' }));
    const notice = await screen.findByText(/as a new workflow\. It is switched off\./);
    expect(notice).toBeVisible();
    expect(names()).toEqual(['Backup photos', 'Backup photos']);
    const imported = (await backend.listWorkflows()).find((item) => item.id !== original.id)!;
    expect(imported.enabled).toBe(false);
    expect(within(notice).getByRole('link', { name: 'Backup photos' })).toHaveAttribute(
      'href',
      `#/workflows/${imported.id}`,
    );

    fireEvent.click(screen.getByRole('button', { name: 'Dismiss' }));
    expect(screen.queryByRole('status')).toBeNull();
  });

  it('explains why an import with unknown step types cannot run', async () => {
    picked = JSON.stringify({
      format: EXPORT_FORMAT,
      schema_version: 1,
      app_version: '9.9.9',
      workflow: {
        name: 'From a newer build',
        nodes: [
          { id: 'start', type: 'trigger.manual' },
          { id: 'beam', type: 'teleport.send' },
        ],
        edges: [{ id: 'start:out->beam:in', source: 'start', target: 'beam' }],
      },
    });
    render(<WorkflowsPage />);
    fireEvent.click(await screen.findByRole('button', { name: 'Import' }));

    expect(await screen.findByText(/It is a draft that cannot run yet/)).toHaveTextContent(
      'does not have the step type teleport.send',
    );
    expect(names()).toEqual(['From a newer build']);
  });

  it('shows why a file was rejected and imports nothing', async () => {
    render(<WorkflowsPage />);
    await screen.findByRole('heading', { name: 'No workflows yet' });

    picked = 'holiday notes';
    fireEvent.click(screen.getByRole('button', { name: 'Import' }));
    expect(await screen.findByRole('alert')).toHaveTextContent('this is not a workflow file');

    picked = JSON.stringify({ format: EXPORT_FORMAT, schema_version: 5, workflow: { name: 'x' } });
    fireEvent.click(screen.getByRole('button', { name: 'Import' }));
    expect(await screen.findByText(/exported by a newer version of the app/)).toBeVisible();
    expect(await backend.listWorkflows()).toEqual([]);
  });

  it('does nothing when the file dialog is cancelled', async () => {
    await seedWorkflow(backend, 'Backup photos');
    render(<WorkflowsPage />);
    fireEvent.click(await screen.findByRole('button', { name: 'Import' }));
    await screen.findByRole('link', { name: 'Backup photos' });
    expect(screen.queryByRole('status')).toBeNull();
    expect(screen.queryByRole('alert')).toBeNull();
    expect(names()).toEqual(['Backup photos']);
  });
});
