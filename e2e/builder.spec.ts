import { expect, test } from '@playwright/test';
import {
  connect,
  createWorkflow,
  dropStep,
  edges,
  openSettings,
  runStatus,
  saveState,
  settings,
  step,
  steps,
} from './helpers.ts';

test('build, configure, save and run a workflow', async ({ page }) => {
  const errors: string[] = [];
  page.on('pageerror', (error) => errors.push(error.message));

  await createWorkflow(page, 'Sort big files');
  await expect(saveState(page)).toHaveText('Saved');

  // --- add steps by dragging them from the palette ----------------------------------------------
  await dropStep(page, 'Manual trigger', 130, 70);
  await dropStep(page, 'Set variable', 400, 70);
  await dropStep(page, 'If / else', 130, 230);
  await dropStep(page, 'Log', 420, 200);
  await page.getByRole('button', { name: 'Add Log', exact: true }).click(); // click adds too
  await expect(steps(page)).toHaveCount(5);
  await step(page, 'log_2').dragTo(page.locator('.react-flow'), {
    sourcePosition: { x: 100, y: 12 },
    targetPosition: { x: 520, y: 330 },
  });
  await expect(saveState(page)).toHaveText('Unsaved changes');

  // Multi-output nodes show one labelled port per output.
  await expect(step(page, 'if')).toContainText('True');
  await expect(step(page, 'if')).toContainText('False');

  // --- connect ----------------------------------------------------------------------------------
  await connect(page, 'manual', 'out', 'set_variable');
  await connect(page, 'set_variable', 'out', 'if');
  await connect(page, 'if', 'true', 'log');
  await connect(page, 'if', 'false', 'log_2');
  await expect(edges(page)).toHaveCount(4);

  // A connection that would close a loop is refused.
  await connect(page, 'log', 'out', 'set_variable');
  await expect(edges(page)).toHaveCount(4);

  // --- configure from the schema-driven panel ---------------------------------------------------
  let panel = await openSettings(page, 'manual');
  await panel.getByRole('textbox', { name: 'Test data' }).fill('{"size": 2048}');

  panel = await openSettings(page, 'set_variable');
  await panel.getByRole('textbox', { name: /^Name/ }).last().fill('limit');
  await panel.getByRole('textbox', { name: 'Value' }).fill('1024');

  panel = await openSettings(page, 'if');
  await panel.getByRole('textbox', { name: /^Condition/ }).fill('input.size > vars.limit');

  panel = await openSettings(page, 'log');
  const message = panel.getByRole('textbox', { name: 'Message' });
  await message.fill('Big file: ');
  await panel.getByRole('button', { name: 'Insert a value into Message' }).click();
  const menu = page.getByRole('menu', { name: 'Values for Message' });
  await menu.getByRole('group', { name: 'Manual trigger' }).getByRole('menuitem').first().click();
  await expect(message).toHaveValue('Big file: {{ nodes.manual.output }}');

  // --- save with the keyboard -------------------------------------------------------------------
  await page.keyboard.press('ControlOrMeta+s');
  await expect(saveState(page)).toHaveText('Saved');

  // --- run and watch the statuses ---------------------------------------------------------------
  await page.getByRole('button', { name: 'Run', exact: true }).click();
  await expect(runStatus(page)).toContainText('Succeeded');
  for (const id of ['manual', 'set_variable', 'if', 'log']) {
    await expect(step(page, id)).toHaveAttribute('data-status', 'success');
  }
  await expect(step(page, 'log_2')).toHaveAttribute('data-status', 'skipped');
  await expect(step(page, 'log')).toContainText(/Succeeded · \d/);

  // --- the run panel shows per-step output and the log ------------------------------------------
  const results = page.getByRole('list', { name: 'Step results' });
  await expect(results.getByRole('listitem')).toHaveCount(5);
  await results.getByRole('button', { name: /Manual trigger/ }).click();
  await expect(page.getByLabel('Output of Manual trigger')).toContainText('"size": 2048');

  await page.getByRole('tab', { name: /Logs/ }).click();
  await expect(page.getByRole('list', { name: 'Run log' })).toContainText(
    'Big file: {"size":2048}',
  );

  // --- it is all still there after a reload -----------------------------------------------------
  await page.reload();
  await expect(steps(page)).toHaveCount(5);
  await expect(edges(page)).toHaveCount(4);
  await expect(saveState(page)).toHaveText('Saved');
  expect(errors).toEqual([]);
});

test('validation problems show on the offending step', async ({ page }) => {
  await createWorkflow(page, 'Needs fixing');
  await dropStep(page, 'Manual trigger', 130, 70);
  await dropStep(page, 'Set variable', 400, 70);
  await connect(page, 'manual', 'out', 'set_variable');

  await page.getByRole('button', { name: 'Run', exact: true }).click();

  await expect(
    page.getByRole('alert').filter({ hasText: 'Fix the highlighted problems' }),
  ).toBeVisible();
  await expect(
    step(page, 'set_variable').getByRole('img', { name: /Name is required/ }),
  ).toBeVisible();
  await expect(page.getByRole('list', { name: 'Problems' })).toContainText('Name is required');
  await expect(runStatus(page)).toHaveText('No run yet');

  // Clicking the problem selects the step; its field carries the message.
  await page.getByRole('list', { name: 'Problems' }).getByRole('button').click();
  const name = settings(page).getByRole('textbox', { name: /^Name/ }).last();
  await expect(name).toHaveAttribute('aria-invalid', 'true');

  // Fixing it clears the problem without saving, and the run goes through.
  await name.fill('counter');
  await expect(page.getByRole('tab', { name: 'Problems', exact: true })).toBeVisible();
  await expect(step(page, 'set_variable').getByRole('img', { name: /Problem/ })).toHaveCount(0);
  await page.getByRole('button', { name: 'Run', exact: true }).click();
  await expect(runStatus(page)).toContainText('Succeeded');
});

test('undo, redo, copy, paste and delete', async ({ page }) => {
  await createWorkflow(page, 'Editing');
  await dropStep(page, 'Manual trigger', 130, 70);
  await dropStep(page, 'Log', 400, 70);
  await connect(page, 'manual', 'out', 'log');
  await expect(edges(page)).toHaveCount(1);

  const undo = page.getByRole('button', { name: 'Undo' });
  const redo = page.getByRole('button', { name: 'Redo' });
  await expect(redo).toBeDisabled();

  await undo.click();
  await expect(edges(page)).toHaveCount(0);
  await undo.click();
  await expect(steps(page)).toHaveCount(1);
  await redo.click();
  await redo.click();
  await expect(steps(page)).toHaveCount(2);
  await expect(edges(page)).toHaveCount(1);

  // Keyboard: copy and paste the selected step, undo the paste.
  await step(page, 'log').click();
  await page.keyboard.press('ControlOrMeta+c');
  await page.keyboard.press('ControlOrMeta+v');
  await expect(steps(page)).toHaveCount(3);
  await expect(step(page, 'log_2')).toBeVisible();
  await page.keyboard.press('ControlOrMeta+z');
  await expect(steps(page)).toHaveCount(2);

  // Delete removes the selected step together with its edge, in one undo step.
  await step(page, 'log').click();
  await page.keyboard.press('Delete');
  await expect(steps(page)).toHaveCount(1);
  await expect(edges(page)).toHaveCount(0);
  await page.keyboard.press('ControlOrMeta+z');
  await expect(steps(page)).toHaveCount(2);
  await expect(edges(page)).toHaveCount(1);

  // Shortcuts leave text fields alone.
  const panel = await openSettings(page, 'log');
  await panel.getByRole('textbox', { name: 'Message' }).fill('hello');
  await page.keyboard.press('Backspace');
  await expect(panel.getByRole('textbox', { name: 'Message' })).toHaveValue('hell');
  await expect(steps(page)).toHaveCount(2);
});

test('cancel a run', async ({ page }) => {
  await createWorkflow(page, 'Slow one');
  await dropStep(page, 'Manual trigger', 130, 70);
  await dropStep(page, 'Delay', 400, 70);
  await connect(page, 'manual', 'out', 'delay');
  const panel = await openSettings(page, 'delay');
  await panel.getByRole('textbox', { name: /^Duration/ }).fill('3');

  await page.getByRole('button', { name: 'Run', exact: true }).click();
  await expect(step(page, 'delay')).toHaveAttribute('data-status', 'running');
  await page.getByRole('button', { name: 'Cancel' }).click();

  await expect(runStatus(page)).toContainText('Cancelled');
  await expect(step(page, 'delay')).toHaveAttribute('data-status', 'cancelled');
  await expect(page.getByRole('button', { name: 'Run', exact: true })).toBeEnabled();
});

test('leaving with unsaved changes asks first; the list reflects saved work', async ({ page }) => {
  await createWorkflow(page, 'Kept');
  await dropStep(page, 'Manual trigger', 130, 70);

  await page.getByRole('button', { name: 'Back to workflows' }).click();
  const dialog = page.getByRole('dialog', { name: 'Discard unsaved changes?' });
  await dialog.getByRole('button', { name: 'Cancel' }).click();
  await expect(steps(page)).toHaveCount(1);

  await page.getByRole('button', { name: 'Save' }).click();
  await expect(saveState(page)).toHaveText('Saved');
  await page.getByRole('button', { name: 'Back to workflows' }).click();

  const list = page.getByRole('list', { name: 'Workflow list' });
  await expect(list.getByRole('listitem')).toContainText('1 step');

  // Search, then delete with confirmation.
  await page.getByRole('searchbox', { name: 'Search workflows' }).fill('nothing like it');
  await expect(list).toContainText('No workflow matches');
  await page.getByRole('searchbox', { name: 'Search workflows' }).fill('kep');
  await page.getByRole('button', { name: 'Delete Kept' }).click();
  await page
    .getByRole('dialog', { name: 'Delete workflow?' })
    .getByRole('button', { name: 'Delete' })
    .click();
  await expect(page.getByRole('heading', { name: 'No workflows yet' })).toBeVisible();
});
