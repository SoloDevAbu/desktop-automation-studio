import { fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import type { Backend } from '../lib/ipc/index.ts';
import { setBackend } from '../lib/ipc/index.ts';
import { createMockBackend } from '../lib/ipc/mock/index.ts';
import { useSettings } from '../stores/settings.ts';
import { runToEnd, seedWorkflow } from '../test/history.ts';
import SettingsPage from './SettingsPage.tsx';

let backend: Backend;

beforeEach(() => {
  backend = createMockBackend({ stepMs: 0 });
  setBackend(backend);
  useSettings.setState({
    status: 'idle',
    error: null,
    retention: null,
    background: null,
    storage: null,
    info: null,
  });
});

async function openSettings(): Promise<HTMLElement> {
  render(<SettingsPage />);
  return screen.findByRole('region', { name: 'History' });
}

const days = () => screen.getByRole('textbox', { name: 'Delete runs older than' });
const perWorkflow = () => screen.getByRole('textbox', { name: 'Keep at most, per workflow' });
const save = () => screen.getByRole('button', { name: 'Save' });

describe('Settings page', () => {
  it('shows the retention in use, the data folder and the versions', async () => {
    const history = await openSettings();
    expect(days()).toHaveValue('30');
    expect(perWorkflow()).toHaveValue('200');
    expect(screen.getByRole('textbox', { name: 'Keep at most, in total' })).toHaveValue('5000');
    expect(save()).toBeDisabled();
    expect(within(history).getByLabelText('History size')).toHaveTextContent('0 runs stored');

    expect(screen.getByLabelText('Data folder')).toHaveTextContent('Browser storage (preview)');
    const about = screen.getByRole('region', { name: 'About' });
    expect(about).toHaveTextContent('App version0.1.0-mock');
    expect(about).toHaveTextContent('Engine versionmock');
    expect(about).toHaveTextContent('Workflow format1');
  });

  it('shows the background switches and stores a change', async () => {
    await openSettings();
    const section = screen.getByRole('region', { name: 'Startup and background' });
    const launch = within(section).getByRole('switch', { name: 'Launch at login' });
    const tray = within(section).getByRole('switch', {
      name: 'Keep running in the tray when the window is closed',
    });
    const paused = within(section).getByRole('switch', { name: 'Pause all automations' });
    expect(launch).not.toBeChecked();
    expect(tray).toBeChecked();
    expect(paused).not.toBeChecked();

    fireEvent.click(launch);
    await waitFor(() => expect(launch).toBeChecked());
    fireEvent.click(tray);
    await waitFor(() => expect(tray).not.toBeChecked());
    expect(await backend.getBackgroundSettings()).toEqual({
      launch_at_login: true,
      close_to_tray: false,
      automations_paused: false,
    });
  });

  it('follows a pause made elsewhere, such as from the tray', async () => {
    await openSettings();
    const paused = screen.getByRole('switch', { name: 'Pause all automations' });
    await backend.setBackgroundSettings({ automations_paused: true });
    await waitFor(() => expect(paused).toBeChecked());
  });

  it('keeps a switch as it was and says why when a change is refused', async () => {
    setBackend({
      ...backend,
      setBackgroundSettings: () => Promise.reject(new Error('Could not change launch at login')),
    });
    await openSettings();
    const launch = screen.getByRole('switch', { name: 'Launch at login' });
    fireEvent.click(launch);
    expect(await screen.findByRole('alert')).toHaveTextContent('Could not change launch at login');
    expect(launch).not.toBeChecked();
  });

  it('saves a changed retention and reports what was pruned', async () => {
    const workflow = await seedWorkflow(backend, 'Busy');
    for (let i = 0; i < 3; i += 1) await runToEnd(backend, workflow.id);
    const history = await openSettings();
    expect(within(history).getByLabelText('History size')).toHaveTextContent('3 runs stored');

    fireEvent.change(perWorkflow(), { target: { value: '1' } });
    fireEvent.click(screen.getByRole('switch', { name: 'Limit: Delete runs older than' }));
    expect(days()).toBeDisabled();
    expect(days()).toHaveAttribute('placeholder', 'no limit');
    fireEvent.click(save());

    expect(await screen.findByText('Saved. 2 old runs were removed.')).toBeVisible();
    expect((await backend.getSettings()).retention).toEqual({
      max_age_days: null,
      max_per_workflow: 1,
      max_total: 5000,
    });
    await waitFor(() =>
      expect(within(history).getByLabelText('History size')).toHaveTextContent('1 run stored'),
    );
    expect(save()).toBeDisabled();
  });

  it('refuses limits that are not whole numbers of at least 1', async () => {
    await openSettings();
    for (const value of ['0', '2.5', 'lots', '']) {
      fireEvent.change(days(), { target: { value } });
      expect(days()).toHaveAttribute('aria-invalid', 'true');
      expect(screen.getByText('Enter a whole number of at least 1.')).toBeVisible();
      expect(save()).toBeDisabled();
    }
    fireEvent.change(days(), { target: { value: '14' } });
    expect(days()).not.toHaveAttribute('aria-invalid');
    expect(save()).toBeEnabled();

    // Typing the stored value again leaves nothing to save.
    fireEvent.change(days(), { target: { value: '30' } });
    expect(save()).toBeDisabled();
  });

  it('shows the backend error when saving fails', async () => {
    setBackend({ ...backend, setRetention: () => Promise.reject(new Error('database is locked')) });
    await openSettings();
    fireEvent.change(days(), { target: { value: '7' } });
    fireEvent.click(save());
    expect(await screen.findByRole('alert')).toBeVisible();
    expect(days()).toHaveValue('7');
    expect(save()).toBeEnabled();
  });

  it('opens the data folder, or says why it cannot', async () => {
    const openDataFolder = vi.fn(() => Promise.resolve());
    setBackend({ ...backend, openDataFolder });
    await openSettings();
    fireEvent.click(screen.getByRole('button', { name: 'Open folder' }));
    await waitFor(() => expect(openDataFolder).toHaveBeenCalledTimes(1));

    setBackend(backend);
    fireEvent.click(screen.getByRole('button', { name: 'Open folder' }));
    expect(await screen.findByRole('alert')).toHaveTextContent('only be opened in the desktop app');
  });

  it('reports a failing backend instead of an empty page', async () => {
    setBackend({ ...backend, storageInfo: () => Promise.reject(new Error('boom')) });
    render(<SettingsPage />);
    expect(await screen.findByRole('alert')).toBeVisible();
    expect(screen.queryByRole('region', { name: 'History' })).toBeNull();
  });
});
