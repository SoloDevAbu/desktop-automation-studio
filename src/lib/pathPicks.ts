import type { PathMode, PathPick } from '../bindings/index.ts';

/** One dialog a `path` field offers. */
export interface PathPickOption {
  pick: PathPick;
  /** Button text. */
  text: string;
  /** Accessible name of the button. */
  label: string;
}

/**
 * The dialogs a `path` field offers, in button order. A field the node writes to asks for its
 * file with a save dialog, so the file does not have to exist yet; a field that accepts any path
 * lets the user choose between a file and a folder.
 */
export function pathPicks(mode: PathMode, forWriting: boolean, label: string): PathPickOption[] {
  const file: PathPick = forWriting ? 'new_file' : 'file';
  if (mode === 'directory')
    return [{ pick: 'folder', text: 'Browse', label: `Browse for ${label}` }];
  if (mode === 'file') return [{ pick: file, text: 'Browse', label: `Browse for ${label}` }];
  return [
    { pick: file, text: 'File…', label: `Choose a file for ${label}` },
    { pick: 'folder', text: 'Folder…', label: `Choose a folder for ${label}` },
  ];
}
