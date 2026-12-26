import { expect, test } from '@playwright/test';
import { createWorkflow, dropStep, openSettings, saveState } from './helpers.ts';

// The preview backend arms triggers without ever firing them: enough to show their state.
test('trigger state shows in the workflow list and on the trigger, and follows a pause', async ({
  page,
}) => {
  await createWorkflow(page, 'Hourly report');
  await dropStep(page, 'Schedule', 200, 120);
  await page.keyboard.press('Control+s');
  await expect(saveState(page)).toHaveText('Saved');

  // Switched off: the trigger says why it is not watching.
  let panel = await openSettings(page, 'schedule');
  const state = panel.getByRole('region', { name: 'Trigger status' });
  await expect(state).toContainText('Not watching');

  // Switched on from the list: the row shows that it is waiting, and for when.
  await page.goto('/#/');
  const row = page
    .getByRole('list', { name: 'Workflow list' })
    .getByRole('listitem')
    .filter({ hasText: 'Hourly report' });
  await expect(row.getByLabel('Trigger status')).toHaveCount(0);
  await row.getByRole('switch', { name: 'Enable Hourly report' }).click();
  await expect(row.getByLabel('Trigger status')).toHaveText(
    /^Trigger active · next run \d\d[:.]\d\d$/,
  );

  // Paused in Settings: the list follows.
  await page.goto('/#/settings');
  await page.getByRole('switch', { name: 'Pause all automations' }).click();
  await page.goto('/#/');
  await expect(row.getByLabel('Trigger status')).toHaveText('Trigger paused');

  // And so does the trigger's own settings panel in the editor.
  await row.getByRole('link', { name: 'Hourly report' }).click();
  panel = await openSettings(page, 'schedule');
  await expect(panel.getByRole('region', { name: 'Trigger status' })).toContainText('Paused');
});
