import { useSyncExternalStore } from 'react';

/** The app's pages. Routes live in the URL hash, which works the same in Tauri and a browser. */
export type Route =
  | { page: 'workflows' }
  | { page: 'editor'; workflowId: string }
  | { page: 'history' }
  | { page: 'templates' }
  | { page: 'settings' };

export type Section = 'workflows' | 'history' | 'templates' | 'settings';

export function parseRoute(hash: string): Route {
  const [first = '', second] = hash.replace(/^#\/?/, '').split('/');
  if (first === 'workflows' && second) {
    return { page: 'editor', workflowId: decodeURIComponent(second) };
  }
  if (first === 'history' || first === 'templates' || first === 'settings') return { page: first };
  return { page: 'workflows' };
}

export function routePath(route: Route): string {
  return route.page === 'editor'
    ? `#/workflows/${encodeURIComponent(route.workflowId)}`
    : `#/${route.page}`;
}

export function sectionOf(route: Route): Section {
  return route.page === 'editor' ? 'workflows' : route.page;
}

/**
 * A guard can hold back a navigation (unsaved changes). It receives `proceed` to call once the
 * user agrees, and returns true when it took over.
 */
type Guard = (proceed: () => void) => boolean;
let guard: Guard | null = null;

export function setNavigationGuard(next: Guard | null): void {
  guard = next;
}

export function navigate(route: Route): void {
  const go = (): void => {
    window.location.hash = routePath(route);
  };
  if (!guard?.(go)) go();
}

function subscribe(onChange: () => void): () => void {
  window.addEventListener('hashchange', onChange);
  return () => window.removeEventListener('hashchange', onChange);
}

const getHash = (): string => window.location.hash;

export function useRoute(): Route {
  const hash = useSyncExternalStore(subscribe, getHash);
  return parseRoute(hash);
}
