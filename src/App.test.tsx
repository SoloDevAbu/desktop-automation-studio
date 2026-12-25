import { fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { beforeEach, describe, expect, it } from 'vitest';
import { App } from './App.tsx';
import type { Backend } from './lib/ipc/index.ts';
import { setBackend } from './lib/ipc/index.ts';
import { createMockBackend } from './lib/ipc/mock/index.ts';
import { parseRoute, routePath } from './lib/router.ts';
import { useWorkflows } from './stores/workflows.ts';

let backend: Backend;

beforeEach(() => {
  backend = createMockBackend({ stepMs: 0 });
  setBackend(backend);
  useWorkflows.setState({ status: 'idle', list: [], error: null });
  window.location.hash = '';
});

const list = () => screen.getByRole('list', { name: 'Workflow list' });

describe('router', () => {
  it('maps hashes to pages and back', () => {
    expect(parseRoute('')).toEqual({ page: 'workflows' });
    expect(parseRoute('#/history')).toEqual({ page: 'history' });
    expect(parseRoute('#/workflows/wf%201')).toEqual({ page: 'editor', workflowId: 'wf 1' });
    expect(parseRoute('#/nonsense')).toEqual({ page: 'workflows' });
    expect(routePath({ page: 'editor', workflowId: 'wf 1' })).toBe('#/workflows/wf%201');
  });
});

describe('App shell', () => {
  it('shows the navigation and the empty state', async () => {
    render(<App />);
    const nav = screen.getByRole('navigation', { name: 'Main' });
    expect(
      within(nav)
        .getAllByRole('link')
        .map((link) => link.textContent),
    ).toEqual(['Workflows', 'History', 'Templates', 'Settings']);
    expect(within(nav).getByRole('link', { name: 'Workflows' })).toHaveAttribute(
      'aria-current',
      'page',
    );
    expect(
      await screen.findByRole('heading', { level: 2, name: 'No workflows yet' }),
    ).toBeVisible();
  });

  it('opens the placeholder pages from the sidebar', async () => {
    render(<App />);
    fireEvent.click(screen.getByRole('link', { name: 'History' }));
    expect(await screen.findByRole('heading', { level: 1, name: 'History' })).toBeVisible();
    expect(screen.getByRole('link', { name: 'History' })).toHaveAttribute('aria-current', 'page');

    fireEvent.click(screen.getByRole('link', { name: 'Settings' }));
    expect(await screen.findByRole('heading', { level: 1, name: 'Settings' })).toBeVisible();
  });
});

describe('Workflows page', () => {
  it('creates a workflow and opens it in the editor', async () => {
    render(<App />);
    fireEvent.click(await screen.findByRole('button', { name: 'New workflow' }));
    const dialog = screen.getByRole('dialog', { name: 'New workflow' });
    fireEvent.change(within(dialog).getByRole('textbox', { name: 'Name' }), {
      target: { value: 'Sort downloads' },
    });
    fireEvent.click(within(dialog).getByRole('button', { name: 'Create' }));

    await waitFor(() => expect(window.location.hash).toMatch(/^#\/workflows\/.+/));
    expect((await backend.listWorkflows()).map((item) => item.name)).toEqual(['Sort downloads']);
  });

  it('lists, searches, renames, duplicates, toggles and deletes', async () => {
    await backend.createWorkflow('Resize photos');
    await backend.createWorkflow('Backup documents');
    render(<App />);
    expect(await within(list()).findAllByRole('listitem')).toHaveLength(2);

    // search
    fireEvent.change(screen.getByRole('searchbox', { name: 'Search workflows' }), {
      target: { value: 'photo' },
    });
    expect(
      within(list())
        .getAllByRole('link')
        .map((link) => link.textContent),
    ).toEqual(['Resize photos']);
    fireEvent.change(screen.getByRole('searchbox', { name: 'Search workflows' }), {
      target: { value: 'zzz' },
    });
    expect(within(list()).getByText(/No workflow matches/)).toBeVisible();
    fireEvent.change(screen.getByRole('searchbox', { name: 'Search workflows' }), {
      target: { value: '' },
    });

    // rename
    fireEvent.click(screen.getByRole('button', { name: 'Rename Resize photos' }));
    const rename = screen.getByRole('dialog', { name: 'Rename workflow' });
    fireEvent.change(within(rename).getByRole('textbox', { name: 'Name' }), {
      target: { value: 'Shrink photos' },
    });
    fireEvent.click(within(rename).getByRole('button', { name: 'Rename' }));
    expect(await within(list()).findByRole('link', { name: 'Shrink photos' })).toBeVisible();

    // enable
    const toggle = screen.getByRole('switch', { name: 'Enable Shrink photos' });
    expect(toggle).not.toBeChecked();
    fireEvent.click(toggle);
    await waitFor(() =>
      expect(screen.getByRole('switch', { name: 'Enable Shrink photos' })).toBeChecked(),
    );

    // duplicate
    fireEvent.click(screen.getByRole('button', { name: 'Duplicate Shrink photos' }));
    expect(await within(list()).findByRole('link', { name: 'Shrink photos (copy)' })).toBeVisible();

    // delete, with confirmation
    fireEvent.click(screen.getByRole('button', { name: 'Delete Backup documents' }));
    const confirm = screen.getByRole('dialog', { name: 'Delete workflow?' });
    fireEvent.click(within(confirm).getByRole('button', { name: 'Cancel' }));
    expect(within(list()).getByRole('link', { name: 'Backup documents' })).toBeVisible();

    fireEvent.click(screen.getByRole('button', { name: 'Delete Backup documents' }));
    fireEvent.click(
      within(screen.getByRole('dialog', { name: 'Delete workflow?' })).getByRole('button', {
        name: 'Delete',
      }),
    );
    await waitFor(() =>
      expect(
        within(list()).queryByRole('link', { name: 'Backup documents' }),
      ).not.toBeInTheDocument(),
    );
    expect((await backend.listWorkflows()).map((item) => item.name).sort()).toEqual([
      'Shrink photos',
      'Shrink photos (copy)',
    ]);
  });

  it('refuses a blank name', async () => {
    render(<App />);
    fireEvent.click(await screen.findByRole('button', { name: 'New workflow' }));
    const dialog = screen.getByRole('dialog', { name: 'New workflow' });
    fireEvent.change(within(dialog).getByRole('textbox', { name: 'Name' }), {
      target: { value: '  ' },
    });
    expect(within(dialog).getByRole('button', { name: 'Create' })).toBeDisabled();
  });
});
