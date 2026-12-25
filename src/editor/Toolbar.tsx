import { memo } from 'react';
import { Icon } from '../components/Icon.tsx';
import { navigate } from '../lib/router.ts';
import { selectDirty, useEditor } from '../stores/editor.ts';
import { selectIsRunning, useRun } from '../stores/run.ts';

const isMac = typeof navigator !== 'undefined' && /Mac|iPhone|iPad/.test(navigator.platform);
const MOD = isMac ? '⌘' : 'Ctrl+';

/** The editor's top bar: name, save state, undo/redo, save and run. */
export const Toolbar = memo(function Toolbar() {
  const name = useEditor((state) => state.name);
  const dirty = useEditor(selectDirty);
  const saving = useEditor((state) => state.saving);
  const canUndo = useEditor((state) => state.past.length > 0);
  const canRedo = useEditor((state) => state.future.length > 0);
  const empty = useEditor((state) => state.nodes.length === 0);
  const running = useRun(selectIsRunning);
  const cancellable = useRun((state) => state.status === 'running');
  const editor = useEditor.getState();

  return (
    <header className="flex h-12 shrink-0 items-center gap-2 border-b border-line bg-panel px-2">
      <button
        type="button"
        className="btn btn-ghost btn-icon"
        aria-label="Back to workflows"
        title="Back to workflows"
        onClick={() => navigate({ page: 'workflows' })}
      >
        <Icon name="arrow-left" />
      </button>
      <h1 className="sr-only">Workflow editor</h1>
      <input
        className="input max-w-72 border-transparent bg-transparent font-semibold hover:border-line"
        aria-label="Workflow name"
        value={name}
        autoComplete="off"
        onChange={(event) => editor.rename(event.target.value)}
      />
      <span role="status" aria-label="Save state" className="text-xs whitespace-nowrap text-muted">
        {saving ? 'Saving…' : dirty ? 'Unsaved changes' : 'Saved'}
      </span>

      <div className="ml-auto flex items-center gap-1">
        <button
          type="button"
          className="btn btn-ghost btn-icon"
          aria-label="Undo"
          title={`Undo (${MOD}Z)`}
          disabled={!canUndo}
          onClick={editor.undo}
        >
          <Icon name="undo" />
        </button>
        <button
          type="button"
          className="btn btn-ghost btn-icon"
          aria-label="Redo"
          title={`Redo (${MOD}${isMac ? '⇧Z' : 'Y'})`}
          disabled={!canRedo}
          onClick={editor.redo}
        >
          <Icon name="redo" />
        </button>
        <button
          type="button"
          className="btn"
          title={`Save (${MOD}S)`}
          disabled={!dirty || saving}
          onClick={() => void editor.save()}
        >
          <Icon name="save" />
          Save
        </button>
        {running ? (
          <button
            type="button"
            className="btn btn-danger"
            disabled={!cancellable}
            onClick={() => void useRun.getState().cancel()}
          >
            <Icon name="stop" />
            Cancel
          </button>
        ) : (
          <button
            type="button"
            className="btn btn-primary"
            disabled={empty}
            title="Save and run this workflow now"
            onClick={() => void useRun.getState().run()}
          >
            <Icon name="play" />
            Run
          </button>
        )}
      </div>
    </header>
  );
});
