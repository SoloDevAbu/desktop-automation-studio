import { useId, useRef, useState } from 'react';
import type { ConfigField, JsonValue, NodeMeta } from '../bindings/index.ts';
import { Icon } from '../components/Icon.tsx';
import { Switch } from '../components/Switch.tsx';
import { effectiveValue, hasTemplate, isFieldVisible } from '../lib/config.ts';
import { ipc, isTauri } from '../lib/ipc/index.ts';
import { pathPicks } from '../lib/pathPicks.ts';
import type { NodeConfig } from '../lib/config.ts';
import { ExpressionPicker } from './ExpressionPicker.tsx';
import type { Suggestion } from './suggestions.ts';

/** `undefined` removes the key, so the field falls back to its default. */
type Commit = (value: JsonValue | undefined) => void;

const NO_SUGGESTIONS: readonly Suggestion[] = [];

function toText(value: JsonValue | undefined): string {
  if (value === null || value === undefined) return '';
  return typeof value === 'string' ? value : JSON.stringify(value, null, 2);
}

/** Text typed into an "any JSON value" field: JSON when it parses, otherwise the text itself. */
function parseJsonText(text: string): JsonValue | undefined {
  if (text.trim() === '') return undefined;
  try {
    return JSON.parse(text) as JsonValue;
  } catch {
    return text;
  }
}

function parseNumberText(text: string): JsonValue | undefined {
  const trimmed = text.trim();
  if (trimmed === '') return undefined;
  const number = Number(trimmed);
  return Number.isFinite(number) ? number : text;
}

function numberProblem(
  field: Extract<ConfigField, { type: 'number' }>,
  value: JsonValue | undefined,
): string | null {
  if (value === null || value === undefined || hasTemplate(value)) return null;
  if (typeof value !== 'number') return 'Enter a number or a {{ }} value.';
  if (field.integer && !Number.isInteger(value)) return 'Enter a whole number.';
  if (field.min !== null && value < field.min) return `Must be at least ${field.min}.`;
  if (field.max !== null && value > field.max) return `Must be at most ${field.max}.`;
  return null;
}

interface TemplateInputProps {
  id?: string;
  label: string;
  value: string;
  onChange: (text: string) => void;
  onBlur?: () => void;
  multiline?: boolean;
  rows?: number;
  mono?: boolean;
  placeholder?: string;
  invalid?: boolean;
  describedBy?: string;
  inputMode?: 'decimal';
  suggestions: readonly Suggestion[];
  /** Expression fields take the bare expression; everything else gets `{{ }}` around it. */
  bare?: boolean;
}

/** A text input that can have values from earlier steps inserted at the caret. */
function TemplateInput(props: TemplateInputProps) {
  const element = useRef<HTMLInputElement | HTMLTextAreaElement | null>(null);
  const { value, onChange, suggestions } = props;

  function insert({ expression }: Suggestion): void {
    const text = props.bare ? expression : `{{ ${expression} }}`;
    const start = element.current?.selectionStart ?? value.length;
    const end = element.current?.selectionEnd ?? value.length;
    onChange(value.slice(0, start) + text + value.slice(end));
    requestAnimationFrame(() => {
      element.current?.focus();
      element.current?.setSelectionRange(start + text.length, start + text.length);
    });
  }

  const shared = {
    id: props.id,
    value,
    placeholder: props.placeholder,
    'aria-label': props.id ? undefined : props.label,
    'aria-invalid': props.invalid || undefined,
    'aria-describedby': props.describedBy,
    className: `input ${props.mono ? 'mono' : ''}`,
    spellCheck: false,
    autoComplete: 'off',
    onBlur: props.onBlur,
  };
  const picker =
    suggestions.length > 0 ? (
      <ExpressionPicker fieldLabel={props.label} suggestions={suggestions} onPick={insert} />
    ) : null;

  return (
    <div className="flex items-start gap-1">
      {props.multiline ? (
        <textarea
          {...shared}
          rows={props.rows ?? 3}
          ref={(node) => {
            element.current = node;
          }}
          onChange={(event) => onChange(event.target.value)}
        />
      ) : (
        <input
          {...shared}
          type="text"
          inputMode={props.inputMode}
          ref={(node) => {
            element.current = node;
          }}
          onChange={(event) => onChange(event.target.value)}
        />
      )}
      {picker && <div className="pt-1.5">{picker}</div>}
    </div>
  );
}

/**
 * Keeps what the user is typing while the field has focus, so that normalising the stored value
 * (`1.` → `1`, `"a"` → `a`) does not rewrite the text under the caret.
 */
function useDraft(stored: string): [string, (text: string) => void, () => void] {
  const [draft, setDraft] = useState<string | null>(null);
  return [draft ?? stored, setDraft, () => setDraft(null)];
}

interface ControlProps<F extends ConfigField = ConfigField> {
  id: string;
  field: F;
  /** The instance's own value (not the default). */
  value: JsonValue | undefined;
  commit: Commit;
  invalid: boolean;
  describedBy: string | undefined;
  suggestions: readonly Suggestion[];
}

function placeholderOf(field: ConfigField): string {
  return field.placeholder || toText(field.default);
}

function TextControl({ id, field, value, commit, ...rest }: ControlProps) {
  const multiline = (field.type === 'text' && field.multiline) || field.type === 'code';
  const input = (
    <TemplateInput
      {...rest}
      id={id}
      label={field.label}
      value={toText(value)}
      onChange={(text) => commit(text === '' ? undefined : text)}
      multiline={multiline}
      rows={field.type === 'code' ? 6 : 3}
      mono={field.type === 'code' || field.type === 'expression'}
      bare={field.type === 'expression'}
      placeholder={
        field.type === 'path' && !placeholderOf(field)
          ? field.mode === 'directory'
            ? 'Path to a folder'
            : 'Path to a file'
          : placeholderOf(field)
      }
    />
  );
  // Native file dialogs exist only in the desktop app; in a browser the path is typed.
  if (field.type !== 'path' || !isTauri()) return input;
  return (
    <div className="flex items-start gap-1">
      <div className="min-w-0 flex-1">{input}</div>
      {pathPicks(field.mode, field.for_writing, field.label).map((option) => (
        <button
          key={option.pick}
          type="button"
          className="btn"
          aria-label={option.label}
          onClick={() => {
            void ipc
              .pickPath(option.pick, typeof value === 'string' ? value : undefined)
              .then((path) => {
                if (path) commit(path);
              })
              // A dialog that fails to open leaves the field as it was.
              .catch(() => undefined);
          }}
        >
          {option.text}
        </button>
      ))}
    </div>
  );
}

function JsonControl({ id, field, value, commit, ...rest }: ControlProps) {
  const [text, setDraft, endDraft] = useDraft(toText(value));
  return (
    <TemplateInput
      {...rest}
      id={id}
      label={field.label}
      value={text}
      onChange={(next) => {
        setDraft(next);
        commit(parseJsonText(next));
      }}
      onBlur={endDraft}
      multiline
      rows={2}
      mono
      placeholder={placeholderOf(field)}
    />
  );
}

function NumberControl({
  id,
  field,
  value,
  commit,
  ...rest
}: ControlProps<Extract<ConfigField, { type: 'number' }>>) {
  const [text, setDraft, endDraft] = useDraft(toText(value));
  return (
    <TemplateInput
      {...rest}
      id={id}
      label={field.label}
      value={text}
      onChange={(next) => {
        setDraft(next);
        commit(parseNumberText(next));
      }}
      onBlur={endDraft}
      inputMode="decimal"
      placeholder={placeholderOf(field)}
    />
  );
}

function SelectControl({
  id,
  field,
  value,
  commit,
  invalid,
  describedBy,
}: ControlProps<Extract<ConfigField, { type: 'select' }>>) {
  const current = toText(value ?? field.default);
  const known = field.options.some((option) => option.value === current);
  return (
    <select
      id={id}
      className="input"
      value={current}
      aria-invalid={invalid || undefined}
      aria-describedby={describedBy}
      onChange={(event) => commit(event.target.value === '' ? undefined : event.target.value)}
    >
      {(!known || !field.required) && <option value="">{known || !current ? '—' : current}</option>}
      {field.options.map((option) => (
        <option key={option.value} value={option.value}>
          {option.label}
        </option>
      ))}
    </select>
  );
}

function ListControl({ field, value, commit, suggestions }: ControlProps) {
  const items = Array.isArray(value) ? value.map(toText) : [];
  const update = (next: string[]): void => commit(next.length > 0 ? next : undefined);
  return (
    <div className="space-y-1">
      {items.map((item, index) => (
        // Rows have no identity of their own; their position is the key.
        <div key={index} className="flex items-start gap-1">
          <div className="min-w-0 flex-1">
            <TemplateInput
              label={`${field.label} ${index + 1}`}
              value={item}
              onChange={(text) => update(items.map((old, i) => (i === index ? text : old)))}
              suggestions={suggestions}
            />
          </div>
          <button
            type="button"
            className="btn btn-ghost btn-icon"
            aria-label={`Remove ${field.label} ${index + 1}`}
            onClick={() => update(items.filter((_, i) => i !== index))}
          >
            <Icon name="x" size={14} />
          </button>
        </div>
      ))}
      <button type="button" className="btn" onClick={() => update([...items, ''])}>
        <Icon name="plus" size={14} />
        Add item
      </button>
    </div>
  );
}

type Pair = [key: string, value: string];

function toPairs(value: JsonValue | undefined): Pair[] {
  if (!value || typeof value !== 'object' || Array.isArray(value)) return [];
  return Object.entries(value).map(([key, item]) => [key, toText(item)]);
}

function fromPairs(pairs: Pair[]): Record<string, string> {
  return Object.fromEntries(pairs.filter(([key]) => key !== ''));
}

function KeyValueControl({ field, value, commit, suggestions }: ControlProps) {
  // Rows being typed (an empty or repeated key) cannot live in the stored object, so they are
  // kept here. When the stored value changes from elsewhere (undo), the rows follow it.
  const [rows, setRows] = useState<Pair[]>(() => toPairs(value));
  const inSync = JSON.stringify(fromPairs(rows)) === JSON.stringify(fromPairs(toPairs(value)));
  const pairs = inSync ? rows : toPairs(value);

  function update(next: Pair[]): void {
    setRows(next);
    const object = fromPairs(next);
    commit(Object.keys(object).length > 0 ? object : undefined);
  }

  return (
    <div className="space-y-1">
      {pairs.map(([key, item], index) => (
        <div key={index} className="flex items-start gap-1">
          <input
            className="input w-2/5"
            aria-label={`${field.label} name ${index + 1}`}
            placeholder="Name"
            value={key}
            spellCheck={false}
            onChange={(event) =>
              update(pairs.map((pair, i) => (i === index ? [event.target.value, pair[1]] : pair)))
            }
          />
          <div className="min-w-0 flex-1">
            <TemplateInput
              label={`${field.label} value ${index + 1}`}
              placeholder="Value"
              value={item}
              onChange={(text) =>
                update(pairs.map((pair, i) => (i === index ? [pair[0], text] : pair)))
              }
              suggestions={suggestions}
            />
          </div>
          <button
            type="button"
            className="btn btn-ghost btn-icon"
            aria-label={`Remove ${field.label} ${index + 1}`}
            onClick={() => update(pairs.filter((_, i) => i !== index))}
          >
            <Icon name="x" size={14} />
          </button>
        </div>
      ))}
      <button type="button" className="btn" onClick={() => update([...pairs, ['', '']])}>
        <Icon name="plus" size={14} />
        Add pair
      </button>
    </div>
  );
}

interface FieldProps {
  field: ConfigField;
  config: NodeConfig;
  issue: string | undefined;
  onChange: (key: string, value: JsonValue | undefined) => void;
  suggestions: readonly Suggestion[];
}

function Field({ field, config, issue, onChange, suggestions }: FieldProps) {
  const id = useId();
  const stored = config[field.key];
  const value = stored === null ? undefined : stored;
  const commit: Commit = (next) => onChange(field.key, next);
  const problem = issue ?? (field.type === 'number' ? numberProblem(field, value) : null);
  const describedBy =
    [field.description && `${id}-help`, problem && `${id}-problem`].filter(Boolean).join(' ') ||
    undefined;

  if (field.type === 'boolean') {
    return (
      <div>
        <div className="flex items-center justify-between gap-2">
          <label htmlFor={id} className="font-medium">
            {field.label}
          </label>
          <Switch
            id={id}
            label={field.label}
            checked={effectiveValue(field, config) === true}
            onChange={commit}
          />
        </div>
        {field.description && <p className="mt-1 text-xs text-muted">{field.description}</p>}
      </div>
    );
  }

  const control: ControlProps = {
    id,
    field,
    value,
    commit,
    invalid: Boolean(problem),
    describedBy,
    suggestions,
  };
  // Lists and pairs label their own inputs; the heading is then a caption, not a label.
  const grouped = field.type === 'list' || field.type === 'key_value';
  const body =
    field.type === 'select' ? (
      <SelectControl {...control} field={field} />
    ) : field.type === 'number' ? (
      <NumberControl {...control} field={field} />
    ) : field.type === 'json' ? (
      <JsonControl {...control} />
    ) : field.type === 'list' ? (
      <ListControl {...control} />
    ) : field.type === 'key_value' ? (
      <KeyValueControl {...control} />
    ) : (
      <TextControl {...control} />
    );

  return (
    <div role={grouped ? 'group' : undefined} aria-label={grouped ? field.label : undefined}>
      <FieldHeading id={id} field={field} grouped={grouped} />
      {body}
      {field.description && (
        <p id={`${id}-help`} className="mt-1 text-xs text-muted">
          {field.description}
        </p>
      )}
      {problem && (
        <p id={`${id}-problem`} className="mt-1 text-xs text-danger">
          {problem}
        </p>
      )}
    </div>
  );
}

function FieldHeading({
  id,
  field,
  grouped,
}: {
  id: string;
  field: ConfigField;
  grouped: boolean;
}) {
  const text = (
    <>
      {field.label}
      {field.required && (
        <span className="text-danger" title="Required">
          {' '}
          *
        </span>
      )}
      {field.type === 'code' && field.language && (
        <span className="ml-1 font-normal text-muted">({field.language})</span>
      )}
    </>
  );
  return (
    <div className="mb-1">
      {grouped ? (
        <span className="font-medium">{text}</span>
      ) : (
        <label htmlFor={id} className="font-medium">
          {text}
        </label>
      )}
    </div>
  );
}

export interface ConfigFormProps {
  meta: NodeMeta;
  config: NodeConfig;
  onChange: (key: string, value: JsonValue | undefined) => void;
  /** Problem text per config key, from validation. */
  issues?: Readonly<Record<string, string>>;
  /** Values from earlier steps that can be inserted into fields. */
  suggestions?: readonly Suggestion[];
}

/**
 * The config form of a node, rendered purely from its `ConfigField` list: one control per field
 * type, `show_when` visibility, required markers and defaults shown as placeholders. An empty
 * field stores nothing, so the engine applies the field's default.
 */
export function ConfigForm({
  meta,
  config,
  onChange,
  issues = {},
  suggestions = NO_SUGGESTIONS,
}: ConfigFormProps) {
  const visible = meta.config.filter((field) => isFieldVisible(field, meta, config));
  if (visible.length === 0) return <p className="text-muted">This step has no settings.</p>;
  return (
    <div className="space-y-3.5">
      {visible.map((field) => (
        <Field
          key={field.key}
          field={field}
          config={config}
          issue={issues[field.key]}
          onChange={onChange}
          suggestions={suggestions}
        />
      ))}
    </div>
  );
}
