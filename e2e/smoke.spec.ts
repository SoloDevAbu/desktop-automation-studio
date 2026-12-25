import { expect, test } from '@playwright/test';

// Runs in a plain browser against Vite: nothing here may depend on the Tauri runtime.
test('app shell renders without the Tauri runtime', async ({ page }) => {
  const errors: string[] = [];
  page.on('pageerror', (error) => errors.push(error.message));

  await page.goto('/');

  await expect(page).toHaveTitle('Desktop Automation Studio');
  await expect(
    page.getByRole('heading', { level: 1, name: 'Desktop Automation Studio' }),
  ).toBeVisible();
  await expect(page.getByRole('heading', { name: 'No workflows yet' })).toBeVisible();
  expect(errors).toEqual([]);
});
