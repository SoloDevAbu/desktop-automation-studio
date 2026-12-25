import { expect, test } from '@playwright/test';

// Runs in a plain browser against Vite: nothing here may depend on the Tauri runtime.
test('app shell renders without the Tauri runtime', async ({ page }) => {
  const errors: string[] = [];
  page.on('pageerror', (error) => errors.push(error.message));
  page.on('console', (message) => {
    if (message.type() === 'error') errors.push(message.text());
  });

  await page.goto('/');

  await expect(page).toHaveTitle('Desktop Automation Studio');
  await expect(page.getByRole('heading', { level: 1, name: 'Workflows' })).toBeVisible();
  await expect(page.getByRole('heading', { name: 'No workflows yet' })).toBeVisible();

  const nav = page.getByRole('navigation', { name: 'Main' });
  for (const section of ['History', 'Templates', 'Settings']) {
    await nav.getByRole('link', { name: section }).click();
    await expect(page.getByRole('heading', { level: 1, name: section })).toBeVisible();
  }
  await nav.getByRole('link', { name: 'Workflows' }).click();
  await expect(page.getByRole('heading', { level: 1, name: 'Workflows' })).toBeVisible();
  expect(errors).toEqual([]);
});

test('the sidebar works from the keyboard', async ({ page }) => {
  await page.goto('/');
  const history = page.getByRole('link', { name: 'History' });
  await history.focus();
  await page.keyboard.press('Enter');
  await expect(page.getByRole('heading', { level: 1, name: 'History' })).toBeVisible();
  await expect(history).toHaveAttribute('aria-current', 'page');
});
