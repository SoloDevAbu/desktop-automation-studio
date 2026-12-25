export const APP_NAME = 'Desktop Automation Studio';

/** Placeholder shell. The real editor, history and templates views arrive in Phase 2. */
export function App() {
  return (
    <div className="flex h-full flex-col bg-neutral-950 text-neutral-100">
      <header className="flex h-12 shrink-0 items-center border-b border-neutral-800 px-4">
        <h1 className="text-sm font-semibold tracking-wide">{APP_NAME}</h1>
      </header>
      <main className="flex flex-1 items-center justify-center p-6">
        <section aria-label="Workflows" className="max-w-sm text-center">
          <h2 className="text-lg font-medium">No workflows yet</h2>
          <p className="mt-2 text-sm text-neutral-400">
            Workflows you build will appear here. The visual builder is coming soon.
          </p>
        </section>
      </main>
    </div>
  );
}
