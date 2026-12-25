import { fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import type { NodeMeta } from '../bindings/index.ts';
import { ConfigForm } from '../editor/ConfigForm.tsx';
import { setBackend } from '../lib/ipc/index.ts';
import { MOCK_NODE_TYPES, createMockBackend } from '../lib/ipc/mock/index.ts';

const COPY: NodeMeta = MOCK_NODE_TYPES.find((meta) => meta.id === 'files.copy')!;

/** Makes the app believe it runs inside the Tauri webview. */
function inDesktopApp(): void {
  (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__ = {};
}

afterEach(() => {
  delete (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__;
  setBackend(null);
});

describe('Browse button of path fields', () => {
  it('is not offered in a browser, where there is no native dialog', () => {
    render(<ConfigForm meta={COPY} config={{}} onChange={vi.fn()} />);
    expect(screen.getByRole('textbox', { name: /Destination/ })).toBeVisible();
    expect(screen.queryByRole('button', { name: /Browse/ })).toBeNull();
  });

  it('puts the chosen path into the field, asking for the right kind of dialog', async () => {
    inDesktopApp();
    const pickPath = vi.fn(async () => 'C:\\Users\\me\\Pictures\\cat.png');
    setBackend({ ...createMockBackend(), pickPath });
    const onChange = vi.fn();
    render(<ConfigForm meta={COPY} config={{ source: 'C:\\old.png' }} onChange={onChange} />);

    // Only path fields get the button.
    expect(screen.getAllByRole('button', { name: /Browse/ })).toHaveLength(2);
    fireEvent.click(screen.getByRole('button', { name: 'Browse for Source' }));
    await waitFor(() =>
      expect(onChange).toHaveBeenCalledWith('source', 'C:\\Users\\me\\Pictures\\cat.png'),
    );
    expect(pickPath).toHaveBeenCalledWith('file', 'C:\\old.png');

    fireEvent.click(screen.getByRole('button', { name: 'Browse for Destination' }));
    await waitFor(() => expect(pickPath).toHaveBeenCalledTimes(2));
    expect(pickPath).toHaveBeenLastCalledWith('any', undefined);
  });

  it('leaves the field alone when the dialog is cancelled or fails', async () => {
    inDesktopApp();
    const pickPath = vi
      .fn<(mode: string) => Promise<string | null>>()
      .mockResolvedValueOnce(null)
      .mockRejectedValueOnce(new Error('no window'));
    setBackend({ ...createMockBackend(), pickPath });
    const onChange = vi.fn();
    render(<ConfigForm meta={COPY} config={{}} onChange={onChange} />);

    fireEvent.click(screen.getByRole('button', { name: 'Browse for Source' }));
    fireEvent.click(screen.getByRole('button', { name: 'Browse for Source' }));
    await waitFor(() => expect(pickPath).toHaveBeenCalledTimes(2));
    await Promise.resolve();
    expect(onChange).not.toHaveBeenCalled();
  });
});
