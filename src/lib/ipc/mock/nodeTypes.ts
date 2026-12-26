import type {
  ConfigField,
  JsonValue,
  LogLevel,
  NodeMeta,
  PortMeta,
} from '../../../bindings/index.ts';
import { display } from './expr.ts';
import { MOCK_TRIGGER_TYPES } from './triggerTypes.ts';

type FieldBase = Pick<ConfigField, 'key' | 'label'> &
  Partial<Pick<ConfigField, 'description' | 'required' | 'default' | 'placeholder' | 'show_when'>>;

function field<T extends object>(base: FieldBase, kind: T): ConfigField {
  return {
    description: '',
    required: false,
    default: null,
    placeholder: '',
    show_when: null,
    ...base,
    ...kind,
  } as unknown as ConfigField;
}

const port = (id: string, label = ''): PortMeta => ({ id, label });

function meta(
  base: Pick<NodeMeta, 'id' | 'name' | 'category' | 'description' | 'icon'> & Partial<NodeMeta>,
): NodeMeta {
  return {
    behavior: 'action',
    inputs: [port('in')],
    outputs: [port('out')],
    config: [],
    output_fields: [],
    ...base,
  };
}

const passthrough = [
  { name: '', kind: 'any', description: 'The input, passed through unchanged.' },
];

/**
 * Node types served by the mock backend. The first seven mirror the engine's built-ins exactly
 * (`crates/core/src/builtin.rs`) and the triggers mirror `das-triggers`; the rest are stand-ins for the action nodes of later phases so
 * that every field type and category can be exercised in a browser.
 */
export const MOCK_NODE_TYPES: NodeMeta[] = [
  ...MOCK_TRIGGER_TYPES,
  meta({
    id: 'trigger.manual',
    name: 'Manual trigger',
    category: 'trigger',
    description: 'Starts the workflow when you press Run.',
    icon: 'play',
    behavior: 'trigger',
    inputs: [],
    config: [
      field(
        {
          key: 'payload',
          label: 'Test data',
          description: 'Used as the trigger data when the run supplies none.',
        },
        { type: 'json' },
      ),
    ],
  }),
  meta({
    id: 'logic.if',
    name: 'If / else',
    category: 'logic',
    description: 'Continues on one of two branches depending on a condition.',
    icon: 'split',
    outputs: [port('true', 'True'), port('false', 'False')],
    config: [
      field(
        {
          key: 'condition',
          label: 'Condition',
          required: true,
          placeholder: 'input.size > 1024',
          description: 'The true branch runs when this is truthy.',
        },
        { type: 'expression' },
      ),
    ],
    output_fields: passthrough,
  }),
  meta({
    id: 'logic.filter',
    name: 'Filter',
    category: 'logic',
    description:
      'Keeps the items of a list that match a condition. A single value passes through only if it matches.',
    icon: 'filter',
    config: [
      field(
        {
          key: 'items',
          label: 'Items',
          default: '{{ input }}',
          description: 'The list (or single value) to filter.',
        },
        { type: 'json' },
      ),
      field(
        {
          key: 'condition',
          label: 'Condition',
          required: true,
          placeholder: 'item.size > 1024',
          description: 'Evaluated per item, with `item` and `index` available.',
        },
        { type: 'expression' },
      ),
    ],
    output_fields: [
      {
        name: '',
        kind: 'array',
        description: 'The matching items (or the value itself for a single value).',
      },
    ],
  }),
  meta({
    id: 'logic.loop',
    name: 'Loop',
    category: 'logic',
    description:
      'Runs the steps connected to "Each item" once per list item, then continues from "Done".',
    icon: 'repeat',
    behavior: 'loop',
    outputs: [port('item', 'Each item'), port('done', 'Done')],
    config: [
      field(
        {
          key: 'items',
          label: 'Items',
          default: '{{ input }}',
          description: 'The list to go through. Inside the loop use `item` and `index`.',
        },
        { type: 'json' },
      ),
    ],
    output_fields: [
      { name: 'count', kind: 'number', description: 'How many items were processed.' },
      { name: 'results', kind: 'array', description: 'Output of the last step of each iteration.' },
    ],
  }),
  meta({
    id: 'logic.delay',
    name: 'Delay',
    category: 'logic',
    description: 'Waits before continuing.',
    icon: 'timer',
    config: [
      field(
        { key: 'duration', label: 'Duration', required: true, default: 1 },
        { type: 'number', min: 0, max: 86_400_000, integer: false },
      ),
      field(
        { key: 'unit', label: 'Unit', default: 'seconds' },
        {
          type: 'select',
          options: [
            { value: 'milliseconds', label: 'Milliseconds' },
            { value: 'seconds', label: 'Seconds' },
            { value: 'minutes', label: 'Minutes' },
            { value: 'hours', label: 'Hours' },
          ],
        },
      ),
    ],
    output_fields: passthrough,
  }),
  meta({
    id: 'logic.set_variable',
    name: 'Set variable',
    category: 'logic',
    description: 'Stores a value that later steps read as {{ vars.name }}.',
    icon: 'variable',
    config: [
      field(
        { key: 'name', label: 'Name', required: true, placeholder: 'counter' },
        { type: 'text', multiline: false },
      ),
      field(
        {
          key: 'value',
          label: 'Value',
          placeholder: '{{ vars.counter + 1 }}',
          description: 'Any value. A single {{ }} placeholder keeps its type.',
        },
        { type: 'json' },
      ),
    ],
    output_fields: passthrough,
  }),
  meta({
    id: 'util.log',
    name: 'Log',
    category: 'utility',
    description: 'Writes a message to the run log and passes its input through.',
    icon: 'scroll-text',
    config: [
      field(
        { key: 'message', label: 'Message', placeholder: 'Processing {{ input.path }}' },
        { type: 'text', multiline: true },
      ),
      field(
        { key: 'level', label: 'Level', default: 'info' },
        {
          type: 'select',
          options: [
            { value: 'debug', label: 'Debug' },
            { value: 'info', label: 'Info' },
            { value: 'warn', label: 'Warning' },
            { value: 'error', label: 'Error' },
          ],
        },
      ),
    ],
    output_fields: passthrough,
  }),

  // --- stand-ins for later phases ---------------------------------------------------------------
  meta({
    id: 'files.copy',
    name: 'Copy file',
    category: 'files',
    description: 'Copies a file to another location.',
    icon: 'copy',
    config: [
      field(
        { key: 'source', label: 'Source', required: true, default: '{{ input.path }}' },
        { type: 'path', mode: 'file', for_writing: false },
      ),
      field(
        { key: 'destination', label: 'Destination', required: true },
        { type: 'path', mode: 'any', for_writing: true },
      ),
      field(
        { key: 'overwrite', label: 'Overwrite existing file', default: false },
        { type: 'boolean' },
      ),
    ],
    output_fields: [
      { name: 'path', kind: 'string', description: 'Path of the copy.' },
      { name: 'size', kind: 'number', description: 'Bytes copied.' },
    ],
  }),
  meta({
    id: 'network.http_request',
    name: 'HTTP request',
    category: 'network',
    description: 'Calls a URL and returns the response.',
    icon: 'globe',
    config: [
      field(
        { key: 'method', label: 'Method', default: 'GET' },
        {
          type: 'select',
          options: ['GET', 'POST', 'PUT', 'DELETE'].map((value) => ({ value, label: value })),
        },
      ),
      field(
        { key: 'url', label: 'URL', required: true, placeholder: 'https://example.com/hook' },
        { type: 'text', multiline: false },
      ),
      field({ key: 'headers', label: 'Headers' }, { type: 'key_value' }),
      field(
        {
          key: 'body',
          label: 'Body',
          required: true,
          show_when: { field: 'method', equals: ['POST', 'PUT'] },
        },
        { type: 'code', language: 'json' },
      ),
      field(
        { key: 'timeout', label: 'Timeout (seconds)', default: 30 },
        { type: 'number', min: 1, max: 600, integer: true },
      ),
    ],
    output_fields: [
      { name: 'status', kind: 'number', description: 'HTTP status code.' },
      { name: 'body', kind: 'any', description: 'Response body, parsed when it is JSON.' },
    ],
  }),
  meta({
    id: 'script.shell',
    name: 'Run command',
    category: 'script',
    description: 'Runs a command and captures its output.',
    icon: 'terminal',
    config: [
      field(
        { key: 'command', label: 'Command', required: true, placeholder: 'git' },
        { type: 'text', multiline: false },
      ),
      field({ key: 'args', label: 'Arguments' }, { type: 'list' }),
      field(
        { key: 'cwd', label: 'Working folder' },
        { type: 'path', mode: 'directory', for_writing: false },
      ),
    ],
    output_fields: [
      { name: 'exit_code', kind: 'number', description: 'Exit code of the command.' },
      { name: 'stdout', kind: 'string', description: 'What the command printed.' },
    ],
  }),
];

/** What a simulated node can do. */
export interface SimContext {
  config: Record<string, JsonValue>;
  input: JsonValue;
  setVar(name: string, value: JsonValue): void;
  log(level: LogLevel, message: string): void;
  /** Waits; rejects when the execution is cancelled. */
  sleep(ms: number): Promise<void>;
  evalCondition(expression: string, extra?: Record<string, JsonValue>): boolean;
}

/** `port` limits which outputs fire (`null` fires none); omitted fires all of them. */
export interface SimResult {
  output: JsonValue;
  port?: string | null;
}

const UNIT_MS: Record<string, number> = {
  milliseconds: 1,
  seconds: 1000,
  minutes: 60_000,
  hours: 3_600_000,
};

/** The longest a simulated delay really waits, so demos and tests stay quick. */
const MAX_SIMULATED_DELAY_MS = 3000;

export const SIMULATORS: Record<string, (ctx: SimContext) => Promise<SimResult> | SimResult> = {
  'logic.if': (ctx) => ({
    output: ctx.input,
    port: ctx.evalCondition(String(ctx.config.condition)) ? 'true' : 'false',
  }),
  'logic.filter': (ctx) => {
    const { items } = ctx.config;
    const condition = String(ctx.config.condition);
    if (Array.isArray(items)) {
      return {
        output: items.filter((item, index) => ctx.evalCondition(condition, { item, index })),
      };
    }
    const value = items ?? null;
    return ctx.evalCondition(condition, { item: value, index: 0 })
      ? { output: value }
      : { output: null, port: null };
  },
  'logic.delay': async (ctx) => {
    const ms = Number(ctx.config.duration) * (UNIT_MS[String(ctx.config.unit)] ?? 1000);
    await ctx.sleep(Math.min(Math.max(ms, 0), MAX_SIMULATED_DELAY_MS));
    return { output: ctx.input };
  },
  'logic.set_variable': (ctx) => {
    ctx.setVar(String(ctx.config.name), ctx.config.value ?? null);
    return { output: ctx.input };
  },
  'util.log': (ctx) => {
    const message = display(ctx.config.message);
    if (message) ctx.log((ctx.config.level as LogLevel | null) ?? 'info', message);
    return { output: ctx.input ?? { message } };
  },
  'files.copy': (ctx) => {
    ctx.log('info', 'copied 2048 bytes');
    return { output: { path: ctx.config.destination ?? null, size: 2048 } };
  },
  'network.http_request': (ctx) => {
    const url = String(ctx.config.url);
    if (url.includes('fail')) throw new Error(`request to ${url} failed: connection refused`);
    return { output: { status: 200, body: { ok: true } } };
  },
  'script.shell': (ctx) => ({
    output: { exit_code: 0, stdout: `ran ${display(ctx.config.command)}` },
  }),
};
