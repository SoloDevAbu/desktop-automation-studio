import { expect } from '@playwright/test';
import type { Locator, Page } from '@playwright/test';

/** Creates a workflow from the list page and waits for its editor. */
export async function createWorkflow(page: Page, name: string): Promise<void> {
  await page.goto('/');
  await page.getByRole('button', { name: 'New workflow' }).click();
  const dialog = page.getByRole('dialog', { name: 'New workflow' });
  await dialog.getByRole('textbox', { name: 'Name' }).fill(name);
  await dialog.getByRole('button', { name: 'Create' }).click();
  await expect(page.getByRole('textbox', { name: 'Workflow name' })).toHaveValue(name);
}

export const canvas = (page: Page): Locator => page.locator('.react-flow');
export const step = (page: Page, id: string): Locator => page.getByTestId(`step-${id}`);
export const steps = (page: Page): Locator => page.locator('.react-flow__node');
export const edges = (page: Page): Locator => page.locator('.react-flow__edge');

/** Drags a node type from the palette to a position on the canvas. */
export async function dropStep(page: Page, name: string, x: number, y: number): Promise<void> {
  const count = await steps(page).count();
  await page
    .getByRole('button', { name: `Add ${name}`, exact: true })
    .dragTo(canvas(page), { targetPosition: { x, y } });
  await expect(steps(page)).toHaveCount(count + 1);
}

function port(page: Page, nodeId: string, portId: string): Locator {
  return page.locator(`.react-flow__handle[data-nodeid="${nodeId}"][data-handleid="${portId}"]`);
}

/** Draws an edge by dragging from an output port to an input port, like a user would. */
export async function connect(
  page: Page,
  from: string,
  fromPort: string,
  to: string,
  toPort = 'in',
): Promise<void> {
  const source = await port(page, from, fromPort).boundingBox();
  const target = await port(page, to, toPort).boundingBox();
  if (!source || !target) throw new Error(`port not found: ${from}.${fromPort} → ${to}.${toPort}`);
  await page.mouse.move(source.x + source.width / 2, source.y + source.height / 2);
  await page.mouse.down();
  await page.mouse.move(target.x + target.width / 2, target.y + target.height / 2, { steps: 8 });
  await page.mouse.up();
}

export const settings = (page: Page): Locator =>
  page.getByRole('complementary', { name: 'Step settings' });

/** Selects a step and returns its settings panel. */
export async function openSettings(page: Page, nodeId: string): Promise<Locator> {
  await step(page, nodeId).click();
  await expect(settings(page).getByText(`nodes.${nodeId}.output`)).toBeVisible();
  return settings(page);
}

export const saveState = (page: Page): Locator => page.getByRole('status', { name: 'Save state' });
export const runStatus = (page: Page): Locator => page.getByRole('status', { name: 'Run status' });
