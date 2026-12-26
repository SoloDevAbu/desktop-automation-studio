import type { Backend } from './backend.ts';
import { createTauriBackend } from './tauri.ts';

export type { Backend, ExecutionEventHandler, TriggerStatusHandler, Unlisten } from './backend.ts';
export { IpcError, errorMessage, toIpcError } from './errors.ts';

let backend: Promise<Backend> | null = null;

/** True inside the Tauri webview, false in a plain browser (Vite dev server, Playwright). */
export function isTauri(): boolean {
  return typeof window !== 'undefined' && '__TAURI_INTERNALS__' in window;
}

function safeLocalStorage(): Storage | null {
  try {
    return window.localStorage;
  } catch {
    return null;
  }
}

/**
 * The backend in use. Outside Tauri this is the in-memory mock, loaded on demand so it never
 * weighs on the desktop app's startup.
 */
export function getBackend(): Promise<Backend> {
  backend ??= isTauri()
    ? Promise.resolve(createTauriBackend())
    : import('./mock/index.ts').then((mock) =>
        mock.createMockBackend({ storage: safeLocalStorage() }),
      );
  return backend;
}

/** Replaces the backend (tests). Pass `null` to go back to automatic detection. */
export function setBackend(next: Backend | null): void {
  backend = next ? Promise.resolve(next) : null;
}

type AnyMethod = (...args: unknown[]) => Promise<unknown>;

/** The backend as a plain object: `await ipc.listWorkflows()`. */
export const ipc: Backend = new Proxy({} as Backend, {
  get:
    (_target, method: string) =>
    (...args: unknown[]) =>
      getBackend().then((current) =>
        (current as unknown as Record<string, AnyMethod>)[method]!(...args),
      ),
});
