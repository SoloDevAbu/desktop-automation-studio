import { fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import type { ConfigField, NodeMeta, PathPick } from '../bindings/index.ts';
import { ConfigForm } from '../editor/ConfigForm.tsx';
import { setBackend } from '../lib/ipc/index.ts';
import { MOCK_NODE_TYPES, createMockBackend } from '../lib/ipc/mock/index.ts';
import { pathPicks } from '../lib/pathPicks.ts';

const COPY: NodeMeta = MOCK_NODE_TYPES.find((meta) => meta.id === 'files.copy')!;

/** Makes the app believe it runs inside the Tauri webview. */
function inDesktopApp(): void {
  (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__ = {};
}

afterEach(() => {
  delete (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__;
  setBackend(null);
});

/** A node with one path field of every kind. */
const SOURCE = COPY.config.find((field) => field.key === 'source')!;
const pathField = (
  key: string,
  label: string,
  mode: 'file' | 'directory' | 'any',
  forWriting: boolean,
): ConfigField => ({
  ...SOURCE,
  key,
  label,
  required: false,
  default: null,
  type: 'path',
  mode,
  for_writing: forWriting,
});
const PATHS: NodeMeta = {
  ...COPY,
  config: [
    pathField('read', 'Text file', 'file', false),
    pathField('write', 'Report file', 'file', true),
    pathField('folder', 'Folder', 'directory', false),
    pathField('item', 'File or folder', 'any', false),
    pathField('target', 'Save as', 'any', true),
    {
      ...SOURCE,
      key: 'note',
      label: 'Note',
      required: false,
      default: null,
      type: 'text',
      multiline: false,
    },
  ],
};

describe('path dialogs offered for a field', () => {
  it('asks for an existing file, a new file or a folder, as the field needs', () => {
    const picks = (mode: 'file' | 'directory' | 'any', forWriting: boolean) =>
      pathPicks(mode, forWriting, 'X').map((option) => option.pick);
    expect(picks('file', false)).toEqual(['file']);
    // A file the node writes need not exist: a save dialog, not an open dialog.
    expect(picks('file', true)).toEqual(['new_file']);
    expect(picks('directory', false)).toEqual(['folder']);
    expect(picks('directory', true)).toEqual(['folder']);
    // "File or folder" fields let the user say which, so a folder can be chosen.
    expect(picks('any', false)).toEqual(['file', 'folder']);
    expect(picks('any', true)).toEqual(['new_file', 'folder']);
    expect(pathPicks('any', true, 'Save as').map((option) => option.label)).toEqual([
      'Choose a file for Save as',
      'Choose a folder for Save as',
    ]);
  });
});

describe('Browse buttons of path fields', () => {
  it('are not offered in a browser, where there is no native dialog', () => {
    render(<ConfigForm meta={PATHS} config={{}} onChange={vi.fn()} />);
    expect(screen.getByRole('textbox', { name: /Report file/ })).toBeVisible();
    expect(screen.queryByRole('button', { name: /Browse|Choose/ })).toBeNull();
  });

  it('open the dialog the field needs and put the chosen path into the field', async () => {
    inDesktopApp();
    const pickPath = vi.fn(async (pick: PathPick) => `C:\\picked\\${pick}`);
    setBackend({ ...createMockBackend(), pickPath });
    const onChange = vi.fn();
    render(<ConfigForm meta={PATHS} config={{ read: 'C:\\old.txt' }} onChange={onChange} />);

    // Only path fields get buttons: one each, two for "file or folder" fields.
    expect(
      screen
        .getAllByRole('button', { name: /^(Browse|Choose a) / })
        .map((button) => button.getAttribute('aria-label')),
    ).toEqual([
      'Browse for Text file',
      'Browse for Report file',
      'Browse for Folder',
      'Choose a file for File or folder',
      'Choose a folder for File or folder',
      'Choose a file for Save as',
      'Choose a folder for Save as',
    ]);

    const cases: [string, string, PathPick, string | undefined][] = [
      ['Browse for Text file', 'read', 'file', 'C:\\old.txt'],
      // A file to write: a save dialog, so a name that does not exist yet can be given.
      ['Browse for Report file', 'write', 'new_file', undefined],
      ['Browse for Folder', 'folder', 'folder', undefined],
      // A "file or folder" field can be given a folder as well as a file.
      ['Choose a file for File or folder', 'item', 'file', undefined],
      ['Choose a folder for File or folder', 'item', 'folder', undefined],
      ['Choose a file for Save as', 'target', 'new_file', undefined],
      ['Choose a folder for Save as', 'target', 'folder', undefined],
    ];
    for (const [button, key, pick, current] of cases) {
      fireEvent.click(screen.getByRole('button', { name: button }));
      await waitFor(() => expect(onChange).toHaveBeenLastCalledWith(key, `C:\\picked\\${pick}`));
      expect(pickPath).toHaveBeenLastCalledWith(pick, current);
    }
    expect(pickPath).toHaveBeenCalledTimes(cases.length);
  });

  it('match the real fields of the copy step', () => {
    inDesktopApp();
    setBackend(createMockBackend());
    render(<ConfigForm meta={COPY} config={{}} onChange={vi.fn()} />);
    expect(screen.getByRole('button', { name: 'Browse for Source' })).toBeVisible();
    expect(screen.getByRole('button', { name: 'Choose a file for Destination' })).toBeVisible();
    expect(screen.getByRole('button', { name: 'Choose a folder for Destination' })).toBeVisible();
  });

  it('leave the field alone when the dialog is cancelled or fails', async () => {
    inDesktopApp();
    const pickPath = vi
      .fn<(pick: PathPick) => Promise<string | null>>()
      .mockResolvedValueOnce(null)
      .mockRejectedValueOnce(new Error('no window'));
    setBackend({ ...createMockBackend(), pickPath });
    const onChange = vi.fn();
    render(<ConfigForm meta={PATHS} config={{}} onChange={onChange} />);

    fireEvent.click(screen.getByRole('button', { name: 'Browse for Text file' }));
    fireEvent.click(screen.getByRole('button', { name: 'Browse for Text file' }));
    await waitFor(() => expect(pickPath).toHaveBeenCalledTimes(2));
    await Promise.resolve();
    expect(onChange).not.toHaveBeenCalled();
  });
});
