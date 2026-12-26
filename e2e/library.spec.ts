import { readFile } from 'node:fs/promises';
import { expect, test } from '@playwright/test';
import type { Page } from '@playwright/test';
import { runStatus, steps } from './helpers.ts';

const FORMAT = 'desktop-automation-studio/workflow';

/** A workflow file whose second step fails in the mock backend. */
const FAILING = JSON.stringify({
  format: FORMAT,
  schema_version: 1,
  app_version: '0.1.0',
  workflow: {
    name: 'Sync notes',
    nodes: [
      { id: 'start', type: 'trigger.manual', position: { x: 0, y: 0 } },
      {
        id: 'upload',
        type: 'network.http_request',
        name: 'Upload',
        config: { url: 'https://fail.example/notes' },
        position: { x: 260, y: 0 },
      },
    ],
    edges: [{ id: 'start:out->upload:in', source: 'start', target: 'upload' }],
  },
});

// The preview backend keeps runs in memory, so these tests move between pages by hash only:
// a full page load would start with an empty history.

/** Imports a workflow file through the Import button of the workflow list. */
async function importFile(page: Page, name: string, text: string): Promise<void> {
  await page.goto('/#/');
  const chooser = page.waitForEvent('filechooser');
  await page.getByRole('button', { name: 'Import' }).click();
  await (await chooser).setFiles({ name, mimeType: 'application/json', buffer: Buffer.from(text) });
}

/** Creates a workflow from a template; ends in its editor. */
async function useTemplate(page: Page, name: string): Promise<void> {
  await page.goto('/#/templates');
  await page
    .getByRole('list', { name: 'Template list' })
    .getByRole('button', { name: new RegExp(`^${name}`) })
    .click();
  const preview = page.getByRole('complementary', { name: 'Template preview' });
  await expect(preview.getByRole('heading', { name })).toBeVisible();
  await preview.getByRole('button', { name: 'Use template' }).click();
  await expect(page.getByRole('textbox', { name: 'Workflow name' })).toHaveValue(name);
}

async function run(page: Page, outcome: string): Promise<void> {
  await page.getByRole('button', { name: 'Run', exact: true }).click();
  await expect(runStatus(page)).toContainText(outcome);
}

const runs = (page: Page) => page.getByRole('list', { name: 'Runs' }).getByRole('link');

test('use a template: preview it, create the workflow and run it', async ({ page }) => {
  const errors: string[] = [];
  page.on('pageerror', (error) => errors.push(error.message));

  await page.goto('/#/templates');
  const list = page.getByRole('list', { name: 'Template list' });
  await expect(list.getByRole('button').first()).toBeVisible();
  expect(await list.getByRole('button').count()).toBeGreaterThanOrEqual(8);

  // Search narrows the list; the preview follows.
  await page.getByRole('searchbox', { name: 'Search templates' }).fill('count');
  await expect(list.getByRole('button')).toHaveCount(1);
  const preview = page.getByRole('complementary', { name: 'Template preview' });
  await expect(preview.getByRole('heading', { name: 'Filter a list and count' })).toBeVisible();
  await expect(preview.getByRole('list', { name: 'Steps' }).getByRole('listitem')).toHaveCount(4);

  await preview.getByRole('button', { name: 'Use template' }).click();
  await expect(page.getByRole('textbox', { name: 'Workflow name' })).toHaveValue(
    'Filter a list and count',
  );
  await expect(steps(page)).toHaveCount(4);
  await run(page, 'Succeeded');
  await page.getByRole('tab', { name: /Logs/ }).click();
  await expect(page.getByRole('list', { name: 'Run log' })).toContainText('2 tasks are still open');

  // The new workflow is in the list, switched off.
  await page
    .getByRole('navigation', { name: 'Main' })
    .getByRole('link', { name: 'Workflows' })
    .click();
  const row = page.getByRole('list', { name: 'Workflow list' }).getByRole('listitem');
  await expect(row).toHaveCount(1);
  await expect(row.getByRole('switch')).not.toBeChecked();
  expect(errors).toEqual([]);
});

test('history: filter, search, open a run and delete it', async ({ page }) => {
  const errors: string[] = [];
  page.on('pageerror', (error) => errors.push(error.message));

  // Two workflows, three runs: failed, succeeded, succeeded.
  await importFile(page, 'sync-notes.json', FAILING);
  await page.getByRole('status').getByRole('link', { name: 'Sync notes' }).click();
  await run(page, 'Failed');
  await useTemplate(page, 'Loop over a list');
  await run(page, 'Succeeded');
  await run(page, 'Succeeded');

  await page
    .getByRole('navigation', { name: 'Main' })
    .getByRole('link', { name: 'History' })
    .click();
  await expect(runs(page)).toHaveCount(3);
  await expect(runs(page).first()).toHaveAccessibleName(/^Loop over a list, Succeeded/);
  await expect(runs(page).last()).toHaveAccessibleName(/^Sync notes, Failed/);

  // --- filters ----------------------------------------------------------------------------------
  await page.getByRole('combobox', { name: 'Status' }).selectOption({ label: 'Failed' });
  await expect(runs(page)).toHaveCount(1);
  await expect(runs(page).first()).toHaveAccessibleName(/^Sync notes, Failed/);
  await page.getByRole('button', { name: 'Reset filters' }).click();
  await expect(runs(page)).toHaveCount(3);

  await page
    .getByRole('combobox', { name: 'Workflow' })
    .selectOption({ label: 'Loop over a list' });
  await expect(runs(page)).toHaveCount(2);
  await expect(page).toHaveURL(/#\/history\?workflow=/);
  await page.getByRole('button', { name: 'Reset filters' }).click();

  // --- full-text search over step names, errors and logs -----------------------------------------
  const search = page.getByRole('searchbox', { name: 'Search history' });
  await search.fill('connection refused');
  await expect(runs(page)).toHaveCount(1);
  await expect(runs(page).first()).toHaveAccessibleName(/^Sync notes/);
  await search.fill('no such words anywhere');
  await expect(page.getByRole('heading', { name: 'No runs match these filters' })).toBeVisible();
  await search.fill('');
  await expect(runs(page)).toHaveCount(3);

  // --- detail -----------------------------------------------------------------------------------
  await runs(page).last().click();
  const detail = page.getByRole('complementary', { name: 'Run details' });
  await expect(detail.getByRole('heading', { name: 'Sync notes' })).toBeVisible();
  await expect(page).toHaveURL(/#\/history\/.+/);
  const results = detail.getByRole('list', { name: 'Step results' });
  await expect(results.getByRole('button')).toHaveCount(2);
  await expect(results.getByRole('alert')).toContainText('connection refused');
  await results.getByRole('button', { name: /Manual trigger/ }).click();
  await expect(detail.getByLabel('Output of Manual trigger')).toBeVisible();
  await detail.getByRole('tab', { name: /Logs/ }).click();
  await expect(detail.getByRole('list', { name: 'Run log' })).toContainText('connection refused');

  // The address of a run opens that run again.
  const address = page.url();
  await detail.getByRole('button', { name: 'Close run details' }).click();
  await expect(detail).toHaveCount(0);
  await page.goto(address);
  await expect(detail.getByRole('heading', { name: 'Sync notes' })).toBeVisible();
  await expect(detail.getByRole('link', { name: 'Open workflow' })).toHaveAttribute(
    'href',
    /#\/workflows\/.+/,
  );

  // --- delete one run, then clear the rest --------------------------------------------------------
  await detail.getByRole('button', { name: 'Delete run' }).click();
  await page
    .getByRole('dialog', { name: 'Delete this run?' })
    .getByRole('button', { name: 'Delete' })
    .click();
  await expect(runs(page)).toHaveCount(2);
  await expect(detail).toHaveCount(0);

  await page.getByRole('button', { name: 'Clear history' }).click();
  await page
    .getByRole('dialog', { name: 'Clear history?' })
    .getByRole('button', { name: 'Clear history' })
    .click();
  await expect(page.getByRole('heading', { name: 'No runs yet' })).toBeVisible();
  expect(errors).toEqual([]);
});

test('the history of one workflow opens from the workflow list', async ({ page }) => {
  await useTemplate(page, 'Loop over a list');
  await run(page, 'Succeeded');
  await useTemplate(page, 'Filter a list and count');
  await run(page, 'Succeeded');

  await page.goto('/#/');
  await page.getByRole('button', { name: 'History of Loop over a list' }).click();
  await expect(page.getByRole('heading', { level: 1, name: 'History' })).toBeVisible();
  await expect(runs(page)).toHaveCount(1);
  await expect(runs(page).first()).toHaveAccessibleName(/^Loop over a list/);
});

test('export a workflow and import the file as a new one', async ({ page }) => {
  await useTemplate(page, 'Reminder after a delay');
  await page.goto('/#/');

  const download = page.waitForEvent('download');
  await page.getByRole('button', { name: 'Export Reminder after a delay' }).click();
  const file = await download;
  expect(file.suggestedFilename()).toBe('Reminder after a delay.json');
  await expect(page.getByRole('status')).toContainText('Exported “Reminder after a delay”');
  await expect(page.getByRole('status')).toContainText(
    'including any passwords, tokens or keys typed into them',
  );

  const text = await readFile(await file.path(), 'utf8');
  const envelope = JSON.parse(text) as {
    format: string;
    schema_version: number;
    workflow: Record<string, unknown> & { nodes: unknown[] };
  };
  expect(envelope.format).toBe(FORMAT);
  expect(envelope.schema_version).toBe(1);
  expect(envelope.workflow.nodes).toHaveLength(3);
  // No ids and no state travel with the file.
  expect(Object.keys(envelope.workflow)).not.toContain('id');
  expect(Object.keys(envelope.workflow)).not.toContain('enabled');

  await importFile(page, file.suggestedFilename(), text);
  await expect(page.getByText(/as a new workflow\. It is switched off\./)).toBeVisible();
  const rows = page.getByRole('list', { name: 'Workflow list' }).getByRole('listitem');
  await expect(rows).toHaveCount(2);

  // The copy opens with the same steps and runs.
  await page.getByRole('status').getByRole('link', { name: 'Reminder after a delay' }).click();
  await expect(steps(page)).toHaveCount(3);
  await expect(page.getByRole('textbox', { name: 'Workflow name' })).toHaveValue(
    'Reminder after a delay',
  );
});

test('import explains what is wrong with a file', async ({ page }) => {
  await importFile(page, 'notes.json', 'holiday notes');
  await expect(page.getByRole('alert')).toContainText('this is not a workflow file');

  await importFile(
    page,
    'newer.json',
    JSON.stringify({ format: FORMAT, schema_version: 99, workflow: { name: 'x', nodes: [] } }),
  );
  await expect(page.getByRole('alert')).toContainText('exported by a newer version of the app');
  await expect(page.getByRole('heading', { name: 'No workflows yet' })).toBeVisible();

  // Unknown step types still import, as a draft that says what is missing.
  const draft = JSON.parse(FAILING) as { workflow: { nodes: { type: string }[] } };
  draft.workflow.nodes[1]!.type = 'teleport.send';
  await importFile(page, 'draft.json', JSON.stringify(draft));
  await expect(page.getByRole('status')).toContainText('teleport.send');
  await expect(page.getByRole('list', { name: 'Workflow list' }).getByRole('listitem')).toHaveCount(
    1,
  );
});

test('settings: change how long history is kept', async ({ page }) => {
  await useTemplate(page, 'Loop over a list');
  for (let i = 0; i < 3; i += 1) await run(page, 'Succeeded');

  await page
    .getByRole('navigation', { name: 'Main' })
    .getByRole('link', { name: 'Settings' })
    .click();
  const history = page.getByRole('region', { name: 'History' });
  await expect(history.getByLabel('History size')).toContainText('3 runs stored');

  const perWorkflow = page.getByRole('textbox', { name: 'Keep at most, per workflow' });
  await expect(perWorkflow).toHaveValue('200');
  await perWorkflow.fill('0');
  await expect(page.getByRole('button', { name: 'Save' })).toBeDisabled();
  await perWorkflow.fill('1');
  await page.getByRole('button', { name: 'Save' }).click();
  await expect(page.getByText('Saved. 2 old runs were removed.')).toBeVisible();
  await expect(history.getByLabel('History size')).toContainText('1 run stored');

  // History shows what is left, and the limit is still there after a reload.
  await page
    .getByRole('navigation', { name: 'Main' })
    .getByRole('link', { name: 'History' })
    .click();
  await expect(runs(page)).toHaveCount(1);
  await page.goto('/#/settings');
  await page.reload();
  await expect(page.getByRole('textbox', { name: 'Keep at most, per workflow' })).toHaveValue('1');
});
