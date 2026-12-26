import { describe, expect, it } from 'vitest';
import type { Template } from '../../../bindings/index.ts';
import { runToEnd, seedWorkflow } from '../../../test/history.ts';
import { edge, node, workflow } from '../../../test/workflows.ts';
import type { Backend } from '../backend.ts';
import { EXPORT_FORMAT, createMockBackend } from './index.ts';
import type { FileAccess } from './index.ts';
import { exportFileName, exportText, loadTemplates, parseImport } from './library.ts';

/** A stand-in for the download / file-input pair: what was saved can be opened again. */
function memoryFiles(): FileAccess & {
  saved: { name: string; text: string }[];
  next: string | null;
} {
  const files = {
    saved: [] as { name: string; text: string }[],
    next: null as string | null,
    async save(name: string, content: string) {
      files.saved.push({ name, text: content });
      return name;
    },
    async open() {
      return files.next === null ? null : { name: 'picked.json', text: files.next };
    },
  };
  return files;
}

describe('mock templates', () => {
  it('serves the files in templates/ as complete workflow documents', () => {
    const templates = loadTemplates();
    expect(templates.length).toBeGreaterThanOrEqual(3);
    for (const template of templates) {
      expect(template.id).toMatch(/^[a-z0-9-]+$/);
      expect(template.description).toContain('Trigger: ');
      expect(template.category).not.toBe('');
      expect(template.workflow).toMatchObject({ id: '', enabled: false, schema_version: 1 });
      // The first node is the trigger: manual for most, a real one for the trigger templates.
      expect(template.workflow.nodes[0]).toMatchObject({ disabled: false });
      expect(template.workflow.nodes[0]?.type).toMatch(/^trigger\./);
      for (const link of template.workflow.edges) {
        expect(link.id).toBe(
          `${link.source}:${link.source_port}->${link.target}:${link.target_port}`,
        );
      }
    }
  });

  it('creates a runnable workflow from a template', async () => {
    const backend = createMockBackend({ stepMs: 0 });
    const templates: Template[] = await backend.listTemplates();
    expect(templates.map((template) => template.id)).toContain('loop-over-a-list');

    const created = await backend.createFromTemplate('filter-and-count');
    expect(created).toMatchObject({ name: 'Filter a list and count', enabled: false });
    expect(await backend.validateWorkflow(created)).toEqual([]);
    const executionId = await runToEnd(backend, created.id);
    const detail = await backend.getExecution(executionId);
    expect(detail.execution.status).toBe('success');
    expect(detail.logs.map((entry) => entry.message)).toEqual(['2 tasks are still open']);

    const looped = await backend.createFromTemplate('loop-over-a-list', '  My loop ');
    expect(looped.name).toBe('My loop');
    const loopRun = await backend.getExecution(await runToEnd(backend, looped.id));
    expect(loopRun.logs.map((entry) => entry.message)).toEqual([
      'holiday.mp4 is large (700 MB)',
      'notes.txt is small',
      'backup.zip is large (50 MB)',
      'Checked 3 files',
    ]);

    await expect(backend.createFromTemplate('nope')).rejects.toMatchObject({ code: 'not_found' });
  });
});

describe('mock import / export', () => {
  const sample = {
    ...workflow(
      [node('start', 'trigger.manual'), node('greet', 'util.log')],
      [edge('start', 'greet')],
    ),
    id: 'local-id',
    name: 'Greeter',
    enabled: true,
    variables: { greeting: 'hi' },
  };

  it('writes the versioned envelope without anything local', () => {
    const file = JSON.parse(exportText(sample)) as Record<string, unknown>;
    expect(Object.keys(file)).toEqual(['format', 'schema_version', 'app_version', 'workflow']);
    expect(file.format).toBe(EXPORT_FORMAT);
    expect(file.schema_version).toBe(1);
    expect(Object.keys(file.workflow as object)).toEqual([
      'name',
      'description',
      'nodes',
      'edges',
      'variables',
    ]);
    expect(exportText(sample)).not.toContain('local-id');
  });

  it('names export files safely', () => {
    expect(exportFileName('Resize photos')).toBe('Resize photos.json');
    expect(exportFileName('a/b\\c:d*e?f"g<h>i|j')).toBe('a-b-c-d-e-f-g-h-i-j.json');
    expect(exportFileName('  .. ')).toBe('workflow.json');
  });

  it('round-trips a workflow through a file as a new, disabled workflow', async () => {
    const files = memoryFiles();
    const backend = createMockBackend({ stepMs: 0, files });
    const { id } = await backend.saveWorkflow(sample);
    await runToEnd(backend, id);

    expect(await backend.exportWorkflow(id)).toBe('Greeter.json');
    expect(files.saved).toHaveLength(1);

    files.next = files.saved[0]!.text;
    const result = await backend.importWorkflow();
    expect(result).toMatchObject({ missing_node_types: [], issues: [] });
    expect(result!.workflow).toMatchObject({ name: 'Greeter', enabled: false, last_run_at: null });
    expect(result!.workflow.id).not.toBe(id);

    const copy = await backend.getWorkflow(result!.workflow.id);
    const original = await backend.getWorkflow(id);
    expect(copy.nodes).toEqual(original.nodes);
    expect(copy.edges).toEqual(original.edges);
    expect(copy.variables).toEqual(original.variables);
    expect(await backend.listWorkflows()).toHaveLength(2);
  });

  it('resolves with null when a dialog is cancelled', async () => {
    const files = memoryFiles();
    const backend = createMockBackend({
      files: { ...files, save: async () => null },
    });
    const { id } = await backend.saveWorkflow(sample);
    expect(await backend.exportWorkflow(id)).toBeNull();
    expect(await backend.importWorkflow()).toBeNull();
    await expect(backend.exportWorkflow('missing')).rejects.toMatchObject({ code: 'not_found' });
  });

  it('imports unknown node types as a draft that cannot run', async () => {
    const files = memoryFiles();
    const backend = createMockBackend({ stepMs: 0, files });
    files.next = exportText({
      ...sample,
      nodes: [...sample.nodes, node('beam', 'teleport.send'), node('mail', 'email.send')],
    });
    const result = await backend.importWorkflow();
    expect(result!.missing_node_types).toEqual(['email.send', 'teleport.send']);
    expect(result!.issues.map((issue) => issue.code)).toEqual([
      'unknown_node_type',
      'unknown_node_type',
    ]);
    expect(result!.workflow.node_count).toBe(4);
    await expect(backend.runWorkflow(result!.workflow.id)).rejects.toMatchObject({
      code: 'validation',
    });
  });

  it('rejects files it cannot read, saying why', () => {
    const message = (text: string): string => {
      try {
        parseImport(text);
      } catch (error) {
        expect(error).toMatchObject({ code: 'invalid' });
        return (error as Error).message;
      }
      throw new Error('expected a rejection');
    };
    expect(message('not json')).toMatch(/^this is not a workflow file/);
    expect(message('[1]')).toContain('not exported by Desktop Automation Studio');
    expect(message('{"format":"n8n"}')).toContain('not exported by');
    expect(message('{"name":"only a name"}')).toContain('not exported by');
    expect(
      message(JSON.stringify({ format: EXPORT_FORMAT, schema_version: 2, workflow: sample })),
    ).toContain('newer version of the app');
    expect(message(JSON.stringify({ format: EXPORT_FORMAT }))).toContain('contains no workflow');
    expect(
      message(JSON.stringify({ format: EXPORT_FORMAT, workflow: { name: ' ', nodes: [] } })),
    ).toContain('has no name');
    expect(
      message(JSON.stringify({ format: EXPORT_FORMAT, workflow: { name: 'x', nodes: 'oops' } })),
    ).toMatch(/^the workflow file is damaged/);
  });

  it('accepts a bare workflow document and a byte order mark', () => {
    const bare = parseImport('\ufeff{"id":"theirs","enabled":true,"name":"Bare","nodes":[]}');
    expect(bare).toMatchObject({ id: '', enabled: false, name: 'Bare', schema_version: 1 });
  });
});

describe('mock history filters and retention', () => {
  async function seeded(): Promise<{
    backend: Backend;
    good: string;
    bad: string;
    clock: { now: number };
  }> {
    const clock = { now: Date.UTC(2026, 2, 10, 12) };
    const backend = createMockBackend({ stepMs: 0, now: () => clock.now });
    const good = (await seedWorkflow(backend, 'Backup photos')).id;
    const bad = (await seedWorkflow(backend, 'Sync notes', { fail: true })).id;
    return { backend, good, bad, clock };
  }
  const DAY = 86_400_000;

  it('filters by text and by start time', async () => {
    const { backend, good, bad, clock } = await seeded();
    const first = await runToEnd(backend, good);
    clock.now += DAY;
    const second = await runToEnd(backend, bad);
    clock.now += DAY;
    const third = await runToEnd(backend, good);
    const idsOf = async (query: Parameters<Backend['listExecutions']>[0]) =>
      (await backend.listExecutions(query)).map((item) => item.id);

    expect(await idsOf({ search: 'backup' })).toEqual([third, first]);
    expect(await idsOf({ search: 'refused' })).toEqual([second]);
    expect(await idsOf({ search: 'upl' })).toEqual([second]);
    expect(await idsOf({ search: '   ' })).toEqual([third, second, first]);
    const start = Date.UTC(2026, 2, 10, 12);
    expect(await idsOf({ started_after: start + DAY })).toEqual([third, second]);
    expect(await idsOf({ started_before: start + DAY })).toEqual([first]);
    expect(
      await idsOf({ started_after: start, started_before: start + 2 * DAY, status: 'failed' }),
    ).toEqual([second]);
  });

  it('prunes by age, per workflow and in total, and keeps the policy', async () => {
    const { backend, good, bad, clock } = await seeded();
    await runToEnd(backend, good);
    clock.now += 10 * DAY;
    for (let i = 0; i < 3; i += 1) await runToEnd(backend, good);
    await runToEnd(backend, bad);
    expect((await backend.storageInfo()).history.execution_count).toBe(5);
    expect((await backend.getSettings()).retention.max_age_days).toBe(30);

    const keepAll = { max_age_days: null, max_per_workflow: null, max_total: null };
    expect(await backend.setRetention({ ...keepAll, max_age_days: 5 })).toBe(1);
    expect(await backend.setRetention({ ...keepAll, max_per_workflow: 2 })).toBe(1);
    expect(await backend.setRetention({ ...keepAll, max_total: 1 })).toBe(2);
    expect((await backend.getSettings()).retention).toEqual({ ...keepAll, max_total: 1 });

    // The limit also applies to runs that finish later.
    await runToEnd(backend, good);
    const info = await backend.storageInfo();
    expect(info.history.execution_count).toBe(1);
    expect(info.history.oldest_started_at).toBe(clock.now);
    expect(info.history.database_bytes).toBeGreaterThan(0);

    await expect(backend.setRetention({ ...keepAll, max_total: 0 })).rejects.toMatchObject({
      code: 'invalid',
    });
  });

  it('remembers the retention between page loads', async () => {
    const data = new Map<string, string>();
    const storage = {
      getItem: (key: string) => data.get(key) ?? null,
      setItem: (key: string, value: string) => void data.set(key, value),
    };
    const policy = { max_age_days: 3, max_per_workflow: null, max_total: 10 };
    await createMockBackend({ storage }).setRetention(policy);
    expect((await createMockBackend({ storage }).getSettings()).retention).toEqual(policy);
  });

  it('has no native dialogs or folders of its own', async () => {
    const backend = createMockBackend();
    expect(await backend.pickPath('file')).toBeNull();
    await expect(backend.openDataFolder()).rejects.toMatchObject({ code: 'invalid' });
    const picking = createMockBackend({ pickPath: async (pick) => `/picked/${pick}` });
    expect(await picking.pickPath('folder', '/tmp')).toBe('/picked/folder');
  });
});
