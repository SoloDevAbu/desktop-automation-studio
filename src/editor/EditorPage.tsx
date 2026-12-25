import { ReactFlowProvider, useReactFlow } from '@xyflow/react';
import { useCallback, useEffect, useRef, useState } from 'react';
import { ConfirmDialog } from '../components/Dialog.tsx';
import { ipc } from '../lib/ipc/index.ts';
import type { Unlisten } from '../lib/ipc/index.ts';
import { navigate, setNavigationGuard } from '../lib/router.ts';
import { selectDirty, useEditor } from '../stores/editor.ts';
import { useRun } from '../stores/run.ts';
import { Canvas } from './Canvas.tsx';
import { ConfigPanel } from './ConfigPanel.tsx';
import { Palette } from './Palette.tsx';
import { RunPanel } from './RunPanel.tsx';
import { Toolbar } from './Toolbar.tsx';

/** Draft validation waits for a pause in editing. */
const VALIDATE_DELAY_MS = 400;

function isEditable(target: EventTarget | null): boolean {
  return (
    target instanceof HTMLElement &&
    (target.isContentEditable || ['INPUT', 'TEXTAREA', 'SELECT'].includes(target.tagName))
  );
}

/** Editor shortcuts. Save works everywhere; the rest stay out of the way of text fields. */
function onKeyDown(event: KeyboardEvent): void {
  if (!(event.ctrlKey || event.metaKey) || event.altKey) return;
  const editor = useEditor.getState();
  const key = event.key.toLowerCase();
  if (key === 's') {
    event.preventDefault();
    void editor.save();
    return;
  }
  if (isEditable(event.target)) return;
  if (key === 'z' && !event.shiftKey) editor.undo();
  else if (key === 'y' || (key === 'z' && event.shiftKey)) editor.redo();
  else if (key === 'a') editor.selectAll();
  else if (key === 'v') editor.paste();
  else if (key === 'c' && !window.getSelection()?.toString()) editor.copySelection();
  else return;
  event.preventDefault();
}

function EditorLayout() {
  const notice = useEditor((state) => state.notice);
  const revision = useEditor((state) => state.revision);
  const armed = useEditor((state) => state.validationArmed);
  const canvas = useRef<HTMLDivElement>(null);
  const added = useRef(0);
  const { screenToFlowPosition } = useReactFlow();
  const [leave, setLeave] = useState<(() => void) | null>(null);

  useEffect(() => {
    window.addEventListener('keydown', onKeyDown);
    setNavigationGuard((proceed) => {
      if (!selectDirty(useEditor.getState())) return false;
      setLeave(() => proceed);
      return true;
    });
    return () => {
      window.removeEventListener('keydown', onKeyDown);
      setNavigationGuard(null);
    };
  }, []);

  useEffect(() => {
    if (!armed) return;
    const timer = setTimeout(() => void useEditor.getState().validate(), VALIDATE_DELAY_MS);
    return () => clearTimeout(timer);
  }, [armed, revision]);

  // Clicking a palette entry puts the node in the middle of what is visible, stepping each new
  // one down a little so they do not pile up.
  const addAtCentre = useCallback(
    (typeId: string) => {
      const box = canvas.current?.getBoundingClientRect();
      if (!box) return;
      const offset = (added.current % 6) * 24;
      added.current += 1;
      const centre = screenToFlowPosition({
        x: box.left + box.width / 2,
        y: box.top + box.height / 2,
      });
      useEditor
        .getState()
        .addNode(typeId, { x: centre.x - 104 + offset, y: centre.y - 40 + offset });
    },
    [screenToFlowPosition],
  );

  return (
    <div className="flex h-full flex-col">
      <Toolbar />
      <div className="flex min-h-0 flex-1">
        <Palette onAdd={addAtCentre} />
        <div className="flex min-w-0 flex-1 flex-col">
          <div ref={canvas} className="@container relative min-h-0 flex-1">
            <Canvas />
            {notice && (
              <p
                role="alert"
                className="absolute top-2 left-1/2 z-10 flex max-w-[80%] -translate-x-1/2 items-center gap-2 rounded-md border border-line bg-panel px-3 py-1.5 shadow"
              >
                {notice}
                <button
                  type="button"
                  className="cursor-pointer text-muted hover:text-fg"
                  aria-label="Dismiss"
                  onClick={() => useEditor.getState().setNotice(null)}
                >
                  ×
                </button>
              </p>
            )}
          </div>
          <RunPanel />
        </div>
        <ConfigPanel />
      </div>
      {leave && (
        <ConfirmDialog
          title="Discard unsaved changes?"
          message="This workflow has changes that are not saved yet."
          confirmLabel="Discard"
          danger
          onCancel={() => setLeave(null)}
          onConfirm={() => {
            setLeave(null);
            leave();
          }}
        />
      )}
    </div>
  );
}

/** The workflow editor: palette, canvas, step settings and the run panel. */
export default function EditorPage({ workflowId }: { workflowId: string }) {
  const status = useEditor((state) => state.status);
  const error = useEditor((state) => state.error);

  useEffect(() => {
    let disposed = false;
    let unlisten: Unlisten | null = null;
    void ipc
      .onExecutionEvent((event) => useRun.getState().handleEvent(event))
      .then((stop) => {
        if (disposed) stop();
        else unlisten = stop;
      });
    void useEditor.getState().load(workflowId);
    void useRun.getState().follow(workflowId);
    return () => {
      disposed = true;
      unlisten?.();
      useEditor.getState().reset();
      void useRun.getState().follow(null);
    };
  }, [workflowId]);

  if (status === 'error') {
    return (
      <div className="flex h-full flex-col items-center justify-center gap-3 p-6 text-center">
        <p role="alert" className="text-danger">
          {error}
        </p>
        <button type="button" className="btn" onClick={() => navigate({ page: 'workflows' })}>
          Back to workflows
        </button>
      </div>
    );
  }
  if (status !== 'ready') {
    return (
      <div role="status" className="flex h-full items-center justify-center text-muted">
        Loading workflow…
      </div>
    );
  }
  return (
    <ReactFlowProvider>
      <EditorLayout />
    </ReactFlowProvider>
  );
}
