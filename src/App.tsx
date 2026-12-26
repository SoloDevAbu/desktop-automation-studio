import { Suspense, lazy } from 'react';
import type { MouseEvent } from 'react';
import { Icon } from './components/Icon.tsx';
import { navigate, routePath, sectionOf, useRoute } from './lib/router.ts';
import type { Section } from './lib/router.ts';
import { WorkflowsPage } from './pages/WorkflowsPage.tsx';

export const APP_NAME = 'Desktop Automation Studio';

// Everything but the landing page is loaded when it is first opened.
const EditorPage = lazy(() => import('./editor/EditorPage.tsx'));
const HistoryPage = lazy(() => import('./pages/HistoryPage.tsx'));
const TemplatesPage = lazy(() => import('./pages/TemplatesPage.tsx'));
const SettingsPage = lazy(() => import('./pages/SettingsPage.tsx'));

const SECTIONS: { id: Section; label: string; icon: string }[] = [
  { id: 'workflows', label: 'Workflows', icon: 'workflow' },
  { id: 'history', label: 'History', icon: 'history' },
  { id: 'templates', label: 'Templates', icon: 'template' },
  { id: 'settings', label: 'Settings', icon: 'settings' },
];

function Sidebar({ current }: { current: Section }) {
  function open(event: MouseEvent, section: Section): void {
    // Let the browser handle "open in new tab" and friends.
    if (event.metaKey || event.ctrlKey || event.shiftKey || event.button !== 0) return;
    event.preventDefault();
    navigate({ page: section });
  }

  return (
    <nav
      aria-label="Main"
      className="flex w-14 shrink-0 flex-col items-center gap-1 border-r border-line bg-panel py-2"
    >
      {SECTIONS.map((section) => {
        const active = section.id === current;
        return (
          <a
            key={section.id}
            href={routePath({ page: section.id })}
            onClick={(event) => open(event, section.id)}
            aria-current={active ? 'page' : undefined}
            title={section.label}
            className={`flex w-12 flex-col items-center gap-0.5 rounded-md py-1.5 text-[10px] leading-tight ${
              active ? 'bg-raised text-accent' : 'text-muted hover:bg-raised hover:text-fg'
            }`}
          >
            <Icon name={section.icon} size={18} />
            {section.label}
          </a>
        );
      })}
    </nav>
  );
}

function Loading() {
  return (
    <div role="status" className="flex h-full items-center justify-center text-muted">
      Loading…
    </div>
  );
}

export function App() {
  const route = useRoute();
  return (
    <div className="flex h-full bg-bg text-fg">
      <Sidebar current={sectionOf(route)} />
      <main className="min-w-0 flex-1">
        <Suspense fallback={<Loading />}>
          {route.page === 'workflows' && <WorkflowsPage />}
          {route.page === 'editor' && (
            <EditorPage key={route.workflowId} workflowId={route.workflowId} />
          )}
          {route.page === 'history' && (
            <HistoryPage executionId={route.executionId} workflowId={route.workflowId} />
          )}
          {route.page === 'templates' && <TemplatesPage />}
          {route.page === 'settings' && <SettingsPage />}
        </Suspense>
      </main>
    </div>
  );
}
