import type { ConfigField, NodeMeta } from '../../../bindings/index.ts';

type Extra = Partial<
  Pick<ConfigField, 'description' | 'required' | 'default' | 'placeholder' | 'show_when'>
>;

function field(key: string, label: string, kind: object, extra: Extra = {}): ConfigField {
  return {
    key,
    label,
    description: '',
    required: false,
    default: null,
    placeholder: '',
    show_when: null,
    ...extra,
    ...kind,
  } as unknown as ConfigField;
}

const text = { type: 'text', multiline: false };
const boolean = { type: 'boolean' };
const integer = (min: number, max: number) => ({ type: 'number', min, max, integer: true });
const select = (...options: [value: string, label: string][]) => ({
  type: 'select',
  options: options.map(([value, label]) => ({ value, label })),
});
const out = (name: string, kind: string, description: string) => ({ name, kind, description });
const whenMode = (mode: string) => ({ field: 'mode', equals: [mode] });

/** What the safety limit of a trigger does when it is reached; `null` for no limit. */
type Safety = { slows: number } | { switchesOff: number } | null;

/** The guard-rail fields every trigger has, after its own fields. */
function guarded(overlap: string, safety: Safety): ConfigField[] {
  const fields = [
    field(
      'overlap',
      'If the previous run is still going',
      select(
        ['skip', 'Skip this run'],
        ['queue', 'Run once afterwards'],
        ['parallel', 'Run in parallel'],
      ),
      {
        default: overlap,
        description: 'What happens when this trigger fires again before its last run has finished.',
      },
    ),
  ];
  if (safety === null) return fields;
  fields.push(
    'slows' in safety
      ? field('rate_limit', 'Most runs per minute', integer(0, 100_000), {
          default: safety.slows,
          description:
            'When more files than this arrive within a minute, the rest wait their turn; none is lost and the trigger stays on. This keeps a flood of files, or a workflow that keeps making files for itself, from taking over the computer. 0 means no limit.',
        })
      : field('rate_limit', 'Safety limit (runs per minute)', integer(0, 100_000), {
          default: safety.switchesOff,
          description:
            'If the trigger fires more often than this it is switched off with an error, which stops a workflow that keeps triggering itself. 0 turns this protection off.',
        }),
  );
  return fields;
}

function trigger(
  base: Pick<NodeMeta, 'id' | 'name' | 'description' | 'icon' | 'config' | 'output_fields'>,
): NodeMeta {
  return {
    category: 'trigger',
    behavior: 'trigger',
    inputs: [],
    outputs: [{ id: 'out', label: '' }],
    ...base,
  };
}

/**
 * The trigger nodes of `crates/triggers/src/nodes.rs`, mirrored so the editor can configure
 * them in a browser. The mock never fires them: they only run through "Run".
 */
export const MOCK_TRIGGER_TYPES: NodeMeta[] = [
  trigger({
    id: 'trigger.file_watch',
    name: 'Folder watch',
    description: 'Starts the workflow when a file appears, changes or disappears in a folder.',
    icon: 'folder-search',
    config: [
      field(
        'path',
        'Folder',
        { type: 'path', mode: 'directory' },
        {
          required: true,
          description: 'The folder to watch. Expressions are not available here.',
        },
      ),
      field('recursive', 'Include subfolders', boolean, { default: false }),
      field('on_created', 'When a file is created', boolean, { default: true }),
      field('on_renamed', 'When a file is renamed', boolean, {
        default: true,
        description: 'Includes downloads, which are renamed to their final name when complete.',
      }),
      field('on_modified', 'When a file is modified', boolean, { default: false }),
      field('on_removed', 'When a file is removed', boolean, { default: false }),
      field('pattern', 'File name pattern', text, {
        placeholder: '*.jpg;*.png',
        description: 'Only files whose name matches one of these patterns. Empty means every file.',
      }),
      field('debounce_ms', 'Quiet time (ms)', integer(0, 600_000), {
        default: 500,
        description: 'Several changes to one file within this time count as a single event.',
      }),
      field('wait_stable', 'Wait until the file is complete', boolean, {
        default: true,
        description:
          'Waits until the file has stopped growing and is no longer locked, so half-written downloads and copies do not start the workflow early.',
      }),
      ...guarded('parallel', { slows: 600 }),
    ],
    output_fields: [
      out('path', 'string', 'Full path of the file.'),
      out('name', 'string', 'File name with extension.'),
      out('stem', 'string', 'File name without extension.'),
      out('extension', 'string', 'Extension in lower case, without the dot.'),
      out('parent', 'string', 'Folder that contains the file.'),
      out('event', 'string', 'created, renamed, modified or removed.'),
      out('old_path', 'string', 'Previous path of a renamed file, when known; otherwise null.'),
      out('folder', 'string', 'The watched folder.'),
      out('size', 'number', 'Size of the file in bytes; null for a removed file.'),
    ],
  }),
  trigger({
    id: 'trigger.schedule',
    name: 'Schedule',
    description: 'Starts the workflow on a fixed interval or at times given by a cron expression.',
    icon: 'clock',
    config: [
      field('mode', 'Repeat', select(['interval', 'Every ...'], ['cron', 'Cron expression']), {
        default: 'interval',
      }),
      field('every', 'Every', integer(1, 100_000), { default: 5, show_when: whenMode('interval') }),
      field(
        'unit',
        'Unit',
        select(['seconds', 'Seconds'], ['minutes', 'Minutes'], ['hours', 'Hours']),
        { default: 'minutes', show_when: whenMode('interval') },
      ),
      field('cron', 'Cron expression', text, {
        required: true,
        placeholder: '0 9 * * 1-5',
        description:
          "minute hour day-of-month month day-of-week, in this computer's local time. An optional sixth field in front gives seconds.",
        show_when: whenMode('cron'),
      }),
      field('catch_up', 'Run once after a missed time', boolean, {
        default: true,
        description:
          'When a run was missed because the computer was off or asleep, or the application was not running, run once as soon as possible. However many runs were missed, only one is made up for. Off: missed runs are skipped.',
      }),
      ...guarded('skip', null),
    ],
    output_fields: [
      out('scheduled_at', 'number', 'When the run was due (ms since 1970).'),
      out('fired_at', 'number', 'When it actually started (ms since 1970).'),
      out('scheduled_time', 'string', 'Due time as local ISO 8601 text.'),
      out('fired_time', 'string', 'Start time as local ISO 8601 text.'),
    ],
  }),
  trigger({
    id: 'trigger.hotkey',
    name: 'Hotkey',
    description: 'Starts the workflow when a keyboard shortcut is pressed, in any application.',
    icon: 'keyboard',
    config: [
      field('shortcut', 'Shortcut', text, {
        required: true,
        placeholder: 'Ctrl+Alt+K',
        description:
          'Modifiers (Ctrl, Alt, Shift, Super, CmdOrCtrl) and one key, joined with +. A shortcut another application already owns cannot be registered.',
      }),
      ...guarded('skip', { switchesOff: 60 }),
    ],
    output_fields: [
      out('shortcut', 'string', 'The shortcut that was pressed.'),
      out('pressed_at', 'number', 'When it was pressed (ms since 1970).'),
      out('pressed_time', 'string', 'When it was pressed, as local ISO 8601 text.'),
    ],
  }),
  trigger({
    id: 'trigger.app_launched',
    name: 'App started or closed',
    description: 'Starts the workflow when a program starts running or when it exits.',
    icon: 'app-window',
    config: [
      field('process', 'Program name', text, {
        required: true,
        placeholder: 'notepad.exe',
        description:
          "Name of the program's process, without a path. Case and a trailing .exe are ignored. The process list is checked every few seconds.",
      }),
      field('event', 'When it', select(['started', 'Starts'], ['exited', 'Exits']), {
        default: 'started',
        description:
          'Starts: the first process with this name appears. Exits: the last one is gone.',
      }),
      ...guarded('skip', { switchesOff: 60 }),
    ],
    output_fields: [
      out('name', 'string', 'The program name that was configured.'),
      out('event', 'string', 'started or exited.'),
      out('count', 'number', 'Processes with this name that are running now.'),
      out('detected_at', 'number', 'When the change was noticed (ms since 1970).'),
      out('detected_time', 'string', 'When the change was noticed, as local ISO 8601 text.'),
    ],
  }),
];
