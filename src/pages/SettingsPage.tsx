import { useEffect, useState } from 'react';
import type { FormEvent, ReactNode } from 'react';
import { Icon } from '../components/Icon.tsx';
import { Switch } from '../components/Switch.tsx';
import { formatBytes, formatDateTime } from '../lib/format.ts';
import { errorMessage, ipc } from '../lib/ipc/index.ts';
import { fromDraft, toDraft, useSettings } from '../stores/settings.ts';
import type { RetentionDraft, RetentionField } from '../stores/settings.ts';

const RETENTION_ROWS: { key: RetentionField; label: string; unit: string; help: string }[] = [
  {
    key: 'max_age_days',
    label: 'Delete runs older than',
    unit: 'days',
    help: 'Checked when the app starts and a few times a day.',
  },
  {
    key: 'max_per_workflow',
    label: 'Keep at most, per workflow',
    unit: 'runs',
    help: 'Applied every time a run finishes.',
  },
  {
    key: 'max_total',
    label: 'Keep at most, in total',
    unit: 'runs',
    help: 'Across all workflows; the oldest runs go first.',
  },
];

function Section({ title, children }: { title: string; children: ReactNode }) {
  return (
    <section aria-label={title} className="rounded-lg border border-line bg-panel p-4">
      <h2 className="text-sm font-semibold">{title}</h2>
      {children}
    </section>
  );
}

const BACKGROUND_ROWS: {
  key: 'launch_at_login' | 'close_to_tray' | 'automations_paused';
  label: string;
  help: string;
}[] = [
  {
    key: 'launch_at_login',
    label: 'Launch at login',
    help: 'Starts with the computer, in the tray and without a window, so triggers work right away.',
  },
  {
    key: 'close_to_tray',
    label: 'Keep running in the tray when the window is closed',
    help: 'Triggers keep working without a window. When off, closing the window quits the app.',
  },
  {
    key: 'automations_paused',
    label: 'Pause all automations',
    help: 'No trigger starts a workflow while this is on. Running a workflow by hand still works.',
  },
];

function BackgroundSwitches() {
  const background = useSettings((state) => state.background);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  // The tray menu can pause and resume too: follow it while this page is open.
  useEffect(() => {
    let stop: (() => void) | null = null;
    let closed = false;
    void ipc
      .onTriggerStatus(({ paused }) => {
        const current = useSettings.getState().background;
        if (current && current.automations_paused !== paused) {
          useSettings.setState({ background: { ...current, automations_paused: paused } });
        }
      })
      .then((unlisten) => {
        if (closed) unlisten();
        else stop = unlisten;
      });
    return () => {
      closed = true;
      stop?.();
    };
  }, []);

  if (!background) return null;

  async function change(key: (typeof BACKGROUND_ROWS)[number]['key'], on: boolean): Promise<void> {
    setBusy(true);
    setError(null);
    try {
      await useSettings.getState().setBackground({ [key]: on });
    } catch (caught) {
      setError(errorMessage(caught));
    } finally {
      setBusy(false);
    }
  }

  return (
    <div className="mt-3 flex flex-col gap-3">
      {BACKGROUND_ROWS.map(({ key, label, help }) => (
        <div key={key} className="flex items-start gap-3">
          <div className="pt-0.5">
            <Switch
              checked={background[key]}
              onChange={(on) => void change(key, on)}
              label={label}
              disabled={busy}
            />
          </div>
          <div className="min-w-0 flex-1">
            <div>{label}</div>
            <p className="text-xs text-muted">{help}</p>
          </div>
        </div>
      ))}
      {error && (
        <p role="alert" className="text-danger">
          {error}
        </p>
      )}
    </div>
  );
}

function RetentionForm() {
  const retention = useSettings((state) => state.retention);
  const storage = useSettings((state) => state.storage);
  // What the user is editing; `null` until they change something.
  const [edited, setEdited] = useState<RetentionDraft | null>(null);
  const [busy, setBusy] = useState(false);
  const [message, setMessage] = useState<{ text: string; error: boolean } | null>(null);

  if (!retention) return null;
  const draft = edited ?? toDraft(retention);
  const parsed = fromDraft(draft);
  const invalid = 'invalid' in parsed ? parsed.invalid : null;
  const dirty = edited !== null && JSON.stringify(edited) !== JSON.stringify(toDraft(retention));

  function change(key: RetentionField, patch: Partial<RetentionDraft[RetentionField]>): void {
    setMessage(null);
    setEdited({ ...draft, [key]: { ...draft[key], ...patch } });
  }

  async function save(event: FormEvent): Promise<void> {
    event.preventDefault();
    if (!('policy' in parsed)) return;
    setBusy(true);
    try {
      const removed = await useSettings.getState().saveRetention(parsed.policy);
      setEdited(null);
      setMessage({
        text:
          removed === 0
            ? 'Saved.'
            : `Saved. ${removed} old ${removed === 1 ? 'run was' : 'runs were'} removed.`,
        error: false,
      });
    } catch (error) {
      setMessage({ text: errorMessage(error), error: true });
    } finally {
      setBusy(false);
    }
  }

  const history = storage?.history;
  return (
    <form onSubmit={(event) => void save(event)} className="mt-1">
      <p className="text-muted">
        Every run is recorded with the output of each step. Old runs are removed automatically so
        the history stays small.
      </p>
      <div className="mt-3 flex flex-col gap-3">
        {RETENTION_ROWS.map(({ key, label, unit, help }) => {
          const { enabled, text } = draft[key];
          const id = `retention-${key}`;
          return (
            <div key={key} className="flex items-start gap-3">
              <div className="pt-1">
                <Switch
                  checked={enabled}
                  onChange={(checked) => change(key, { enabled: checked })}
                  label={`Limit: ${label}`}
                />
              </div>
              <div className="min-w-0 flex-1">
                <div className="flex items-center gap-2">
                  <label htmlFor={id} className={enabled ? '' : 'text-muted'}>
                    {label}
                  </label>
                  <input
                    id={id}
                    className="input w-24"
                    inputMode="numeric"
                    autoComplete="off"
                    value={enabled ? text : ''}
                    placeholder={enabled ? '' : 'no limit'}
                    disabled={!enabled}
                    aria-invalid={invalid === key || undefined}
                    aria-describedby={`${id}-help`}
                    onChange={(event) => change(key, { text: event.target.value })}
                  />
                  <span className="text-muted">{unit}</span>
                </div>
                <p id={`${id}-help`} className="mt-0.5 text-xs text-muted">
                  {invalid === key ? (
                    <span className="text-danger">Enter a whole number of at least 1.</span>
                  ) : (
                    help
                  )}
                </p>
              </div>
            </div>
          );
        })}
      </div>
      <div className="mt-4 flex items-center gap-3">
        <button
          type="submit"
          className="btn btn-primary"
          disabled={!dirty || invalid !== null || busy}
        >
          Save
        </button>
        {message && (
          <p
            role={message.error ? 'alert' : 'status'}
            className={message.error ? 'text-danger' : ''}
          >
            {message.text}
          </p>
        )}
      </div>
      {history && (
        <p aria-label="History size" className="mt-3 border-t border-line pt-3 text-xs text-muted">
          {history.execution_count} {history.execution_count === 1 ? 'run' : 'runs'} stored
          {history.oldest_started_at !== null &&
            ` · oldest from ${formatDateTime(history.oldest_started_at)}`}
          {` · database ${formatBytes(history.database_bytes)}`}
        </p>
      )}
    </form>
  );
}

function DataFolder() {
  const storage = useSettings((state) => state.storage);
  const [error, setError] = useState<string | null>(null);
  if (!storage) return null;
  return (
    <>
      <p className="mt-1 text-muted">
        Workflows, history and settings are kept in one database file in this folder. Nothing leaves
        this computer.
      </p>
      <div className="mt-2 flex items-center gap-2">
        <code
          aria-label="Data folder"
          className="mono min-w-0 flex-1 rounded-md bg-bg px-2 py-1.5 break-all select-all"
        >
          {storage.data_dir}
        </code>
        <button
          type="button"
          className="btn"
          onClick={() => {
            setError(null);
            ipc.openDataFolder().catch((caught: unknown) => setError(errorMessage(caught)));
          }}
        >
          <Icon name="folder" size={14} />
          Open folder
        </button>
      </div>
      {error && (
        <p role="alert" className="mt-2 text-danger">
          {error}
        </p>
      )}
    </>
  );
}

function About() {
  const info = useSettings((state) => state.info);
  if (!info) return null;
  const rows: [string, string][] = [
    ['App version', info.version],
    ['Engine version', info.engine_version],
    ['Workflow format', String(info.schema_version)],
    ['Step types', String(info.node_type_count)],
  ];
  return (
    <dl className="mt-2 grid grid-cols-[9rem_1fr] gap-x-2 gap-y-1">
      {rows.map(([label, value]) => (
        <div key={label} className="contents">
          <dt className="text-muted">{label}</dt>
          <dd className="mono">{value}</dd>
        </div>
      ))}
    </dl>
  );
}

/** Preferences: history retention, where the data lives, and build information. */
export default function SettingsPage() {
  const status = useSettings((state) => state.status);
  const error = useSettings((state) => state.error);

  useEffect(() => {
    void useSettings.getState().load();
  }, []);

  return (
    <section aria-label="Settings" className="flex h-full flex-col">
      <header className="flex h-12 shrink-0 items-center border-b border-line px-4">
        <h1 className="text-sm font-semibold">Settings</h1>
      </header>
      <div className="min-h-0 flex-1 overflow-y-auto p-4">
        <div className="mx-auto flex max-w-2xl flex-col gap-4">
          {error && (
            <p role="alert" className="text-danger">
              {error}
            </p>
          )}
          {status === 'loading' && (
            <p role="status" className="text-muted">
              Loading…
            </p>
          )}
          {status === 'ready' && (
            <>
              <Section title="History">
                <RetentionForm />
              </Section>

              <Section title="Startup and background">
                <BackgroundSwitches />
              </Section>

              <Section title="Data">
                <DataFolder />
              </Section>
              <Section title="About">
                <About />
              </Section>
            </>
          )}
        </div>
      </div>
    </section>
  );
}
