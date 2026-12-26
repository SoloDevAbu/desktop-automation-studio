import { beforeEach, describe, expect, it, vi } from 'vitest';
import type { Template } from '../bindings/index.ts';
import { setBackend } from '../lib/ipc/index.ts';
import { createMockBackend } from '../lib/ipc/mock/index.ts';
import { node, workflow } from '../test/workflows.ts';
import { filterTemplates, templateCategories, useTemplates } from './templates.ts';

function template(id: string, category: string, description: string, type: string): Template {
  return {
    id,
    name: id.replace(/-/g, ' '),
    description,
    category,
    workflow: workflow([
      node('start', 'trigger.manual'),
      node('step', type, {}, { name: 'Do it' }),
    ]),
  };
}

const LIST = [
  template('sort-downloads', 'Files', 'Moves files into folders by type.', 'files.organize'),
  template('shrink-photos', 'Media', 'Makes images smaller.', 'image.resize'),
  template('zip-folder', 'Files', 'Compresses a folder into an archive.', 'archive.compress'),
];

describe('template helpers', () => {
  it('lists categories in first-seen order with counts', () => {
    expect(templateCategories(LIST)).toEqual([
      { name: 'Files', count: 2 },
      { name: 'Media', count: 1 },
    ]);
    expect(templateCategories([])).toEqual([]);
  });

  it('filters by category and by every search word, step types included', () => {
    const idsOf = (list: Template[]) => list.map((item) => item.id);
    expect(idsOf(filterTemplates(LIST, null, ''))).toEqual([
      'sort-downloads',
      'shrink-photos',
      'zip-folder',
    ]);
    expect(idsOf(filterTemplates(LIST, 'Files', ''))).toEqual(['sort-downloads', 'zip-folder']);
    expect(idsOf(filterTemplates(LIST, null, 'FOLDER archive'))).toEqual(['zip-folder']);
    expect(idsOf(filterTemplates(LIST, null, 'image.resize'))).toEqual(['shrink-photos']);
    expect(idsOf(filterTemplates(LIST, 'Media', 'folder'))).toEqual([]);
  });
});

describe('templates store', () => {
  beforeEach(() => {
    useTemplates.setState({ status: 'idle', error: null, list: [] });
  });

  it('loads the built-in templates once and creates workflows from them', async () => {
    const backend = createMockBackend({ stepMs: 0 });
    const listTemplates = vi.fn(backend.listTemplates);
    setBackend({ ...backend, listTemplates });

    await Promise.all([useTemplates.getState().load(), useTemplates.getState().load()]);
    await useTemplates.getState().load();
    expect(listTemplates).toHaveBeenCalledTimes(1);
    const { list } = useTemplates.getState();
    expect(list.length).toBeGreaterThanOrEqual(3);
    expect(list.map((item) => item.id)).toContain('filter-and-count');

    const created = await useTemplates.getState().create('filter-and-count');
    expect(created.id).not.toBe('');
    expect(created.enabled).toBe(false);
    expect((await backend.listWorkflows()).map((item) => item.id)).toEqual([created.id]);
  });

  it('reports a failing backend and can be retried', async () => {
    const backend = createMockBackend();
    setBackend({ ...backend, listTemplates: () => Promise.reject(new Error('boom')) });
    await useTemplates.getState().load();
    expect(useTemplates.getState().status).toBe('error');

    setBackend(backend);
    await useTemplates.getState().load();
    expect(useTemplates.getState().status).toBe('ready');
  });
});
