import { fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { beforeEach, describe, expect, it } from 'vitest';
import type { Backend } from '../lib/ipc/index.ts';
import { setBackend } from '../lib/ipc/index.ts';
import { createMockBackend } from '../lib/ipc/mock/index.ts';
import { useNodeTypes } from '../stores/nodeTypes.ts';
import { useTemplates } from '../stores/templates.ts';
import { useWorkflows } from '../stores/workflows.ts';
import TemplatesPage from './TemplatesPage.tsx';

let backend: Backend;

beforeEach(() => {
  backend = createMockBackend({ stepMs: 0 });
  setBackend(backend);
  useTemplates.setState({ status: 'idle', error: null, list: [] });
  useNodeTypes.setState({ status: 'idle', error: null, list: [], byId: {} });
  useWorkflows.setState({ status: 'idle', list: [], error: null });
  window.location.hash = '#/templates';
});

const cards = () =>
  within(screen.getByRole('list', { name: 'Template list' }))
    .getAllByRole('button')
    .map((card) => card.querySelector('span')!.textContent);

async function openTemplates(): Promise<HTMLElement> {
  render(<TemplatesPage />);
  return screen.findByRole('complementary', { name: 'Template preview' });
}

describe('Templates page', () => {
  it('lists the templates with categories and previews the first one', async () => {
    const preview = await openTemplates();
    expect(cards().length).toBeGreaterThanOrEqual(8);
    expect(cards()).toContain('Filter a list and count');

    const categories = screen.getByRole('navigation', { name: 'Template categories' });
    expect(within(categories).getByRole('button', { name: /All templates/ })).toHaveAttribute(
      'aria-pressed',
      'true',
    );
    for (const category of ['Getting started', 'Files', 'Images', 'Backup', 'Network', 'Scripts']) {
      expect(within(categories).getByRole('button', { name: new RegExp(category) })).toBeVisible();
    }
    expect(within(preview).getByRole('heading', { level: 2 })).toHaveTextContent(cards()[0]!);
  });

  it('previews the steps of the selected template in running order', async () => {
    const preview = await openTemplates();
    fireEvent.click(screen.getByRole('button', { name: /^Loop over a list/ }));
    expect(within(preview).getByRole('heading', { name: 'Loop over a list' })).toBeVisible();
    const steps = within(within(preview).getByRole('list', { name: 'Steps' })).getAllByRole(
      'listitem',
    );
    expect(steps).toHaveLength(6);
    expect(steps[0]).toHaveTextContent('Manual trigger');
    // Named steps show their name and, next to it, what kind of step they are.
    expect(steps[1]).toHaveTextContent('For each file');
    expect(steps[1]).toHaveTextContent('Loop');
    expect(within(preview).getByText(/Trigger: manual/)).toBeVisible();
  });

  it('filters by category and by search text', async () => {
    await openTemplates();
    const all = cards().length;
    const categories = screen.getByRole('navigation', { name: 'Template categories' });
    fireEvent.click(within(categories).getByRole('button', { name: /Getting started/ }));
    expect(cards().length).toBeGreaterThan(0);
    expect(cards().length).toBeLessThan(all);

    fireEvent.click(within(categories).getByRole('button', { name: /All templates/ }));
    fireEvent.change(screen.getByRole('searchbox', { name: 'Search templates' }), {
      target: { value: 'reminder delay' },
    });
    expect(cards()).toEqual(['Reminder after a delay']);
    expect(screen.getByRole('complementary')).toHaveTextContent('Wait 25 minutes');

    fireEvent.change(screen.getByRole('searchbox', { name: 'Search templates' }), {
      target: { value: 'no such template' },
    });
    expect(screen.getByText('No template matches.')).toBeVisible();
    expect(screen.queryByRole('complementary')).toBeNull();
  });

  it('creates a disabled workflow from the template and opens it', async () => {
    const preview = await openTemplates();
    fireEvent.click(screen.getByRole('button', { name: /^Filter a list and count/ }));
    fireEvent.click(within(preview).getByRole('button', { name: 'Use template' }));

    await waitFor(() => expect(window.location.hash).toMatch(/^#\/workflows\/.+/));
    const [created] = await backend.listWorkflows();
    expect(created).toMatchObject({
      name: 'Filter a list and count',
      enabled: false,
      node_count: 4,
    });
    expect(window.location.hash).toBe(`#/workflows/${created!.id}`);
  });

  it('shows why a template could not be used', async () => {
    setBackend({
      ...backend,
      createFromTemplate: () => Promise.reject(new Error('disk is full')),
    });
    const preview = await openTemplates();
    fireEvent.click(within(preview).getByRole('button', { name: 'Use template' }));
    expect(await screen.findByRole('alert')).toBeVisible();
    expect(within(preview).getByRole('button', { name: 'Use template' })).toBeEnabled();
  });
});
