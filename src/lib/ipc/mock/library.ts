import type { Edge, JsonValue, NodeInstance, Template, Workflow } from '../../../bindings/index.ts';
import { IpcError } from '../errors.ts';

export const SCHEMA_VERSION = 1;
export const MOCK_VERSION = '0.1.0-mock';
/** Marks a file as an exported workflow; the same marker as `src-tauri/src/library/transfer.rs`. */
export const EXPORT_FORMAT = 'desktop-automation-studio/workflow';

type Json = Record<string, unknown>;

const isObject = (value: unknown): value is Json =>
  typeof value === 'object' && value !== null && !Array.isArray(value);

class Malformed extends Error {}

function text(value: unknown, what: string, fallback?: string): string {
  if (typeof value === 'string') return value;
  if (value === undefined && fallback !== undefined) return fallback;
  throw new Malformed(`${what} must be text`);
}

function list(value: unknown, what: string): unknown[] {
  if (value === undefined) return [];
  if (Array.isArray(value)) return value;
  throw new Malformed(`${what} must be a list`);
}

/** Fills in what a workflow document may leave out, the way the engine's parser does. */
function normalize(raw: Json): Workflow {
  const nodes = list(raw.nodes, 'nodes').map((entry): NodeInstance => {
    if (!isObject(entry)) throw new Malformed('a node must be an object');
    const position = isObject(entry.position) ? entry.position : {};
    return {
      id: text(entry.id, 'a node id'),
      type: text(entry.type, 'a node type'),
      name: text(entry.name, 'a node name', ''),
      config: isObject(entry.config) ? (entry.config as Record<string, JsonValue>) : {},
      position: { x: Number(position.x ?? 0), y: Number(position.y ?? 0) },
      continue_on_error: entry.continue_on_error === true,
      disabled: entry.disabled === true,
    };
  });
  const edges = list(raw.edges, 'edges').map((entry): Edge => {
    if (!isObject(entry)) throw new Malformed('an edge must be an object');
    return {
      id: text(entry.id, 'an edge id'),
      source: text(entry.source, 'an edge source'),
      source_port: text(entry.source_port, 'an edge port', 'out'),
      target: text(entry.target, 'an edge target'),
      target_port: text(entry.target_port, 'an edge port', 'in'),
    };
  });
  return {
    schema_version: SCHEMA_VERSION,
    id: '',
    name: text(raw.name, 'the workflow name'),
    description: text(raw.description, 'the description', ''),
    enabled: false,
    nodes,
    edges,
    variables: isObject(raw.variables) ? (raw.variables as Record<string, JsonValue>) : {},
  };
}

// The same files the Rust side compiles in. They only ever load with the mock backend.
const TEMPLATE_FILES = import.meta.glob<Json>('../../../../templates/*.json', {
  eager: true,
  import: 'default',
});

export function loadTemplates(): Template[] {
  return Object.entries(TEMPLATE_FILES).map(([path, file]) => {
    const workflow = normalize(file);
    return {
      id: path.slice(path.lastIndexOf('/') + 1, -'.json'.length),
      name: workflow.name,
      description: workflow.description,
      category: text(file.category, 'the category'),
      workflow,
    };
  });
}

/** The text of the export file: the workflow, and nothing local (no id, no enabled flag). */
export function exportText(workflow: Workflow): string {
  const { name, description, nodes, edges, variables } = workflow;
  const file = {
    format: EXPORT_FORMAT,
    schema_version: SCHEMA_VERSION,
    app_version: MOCK_VERSION,
    workflow: { name, description, nodes, edges, variables },
  };
  return `${JSON.stringify(file, null, 2)}\n`;
}

export function exportFileName(name: string): string {
  const stem = name
    .replace(/[<>:"/\\|?*]/g, '-')
    // eslint-disable-next-line no-control-regex
    .replace(/[\u0000-\u001f]/g, ' ')
    .trim()
    .replace(/^\.+|\.+$/g, '')
    .trim()
    .slice(0, 80);
  return `${stem || 'workflow'}.json`;
}

const invalid = (message: string): IpcError => new IpcError('invalid', message);

/** Reads the text of an export file. Rejects like the Rust side, with the same messages. */
export function parseImport(source: string): Workflow {
  let document: unknown;
  try {
    document = JSON.parse(source.replace(/^\ufeff/, ''));
  } catch (error) {
    throw invalid(`this is not a workflow file: ${error instanceof Error ? error.message : error}`);
  }
  const unknownFormat = invalid(
    'this is not a workflow file: it was not exported by Desktop Automation Studio',
  );
  if (!isObject(document)) throw unknownFormat;

  let inner: Json;
  if ('format' in document) {
    if (document.format !== EXPORT_FORMAT) throw unknownFormat;
    if (!isObject(document.workflow)) {
      throw invalid('the workflow file is damaged: it contains no workflow');
    }
    inner = { ...document.workflow, schema_version: document.schema_version };
  } else if (typeof document.name === 'string' && Array.isArray(document.nodes)) {
    inner = document;
  } else {
    throw unknownFormat;
  }

  const version = inner.schema_version;
  if (typeof version === 'number' && version > SCHEMA_VERSION) {
    throw invalid(
      `this workflow was exported by a newer version of the app (format ${version}, this version reads up to ${SCHEMA_VERSION}). Update the app to import it`,
    );
  }
  try {
    const workflow = normalize(inner);
    if (!workflow.name.trim()) throw new Malformed('the workflow has no name');
    return workflow;
  } catch (error) {
    if (error instanceof Malformed) {
      throw invalid(`the workflow file is damaged: ${error.message}`);
    }
    throw error;
  }
}

/** How the mock reaches files. The browser has no native dialogs, so tests can swap this out. */
export interface FileAccess {
  /** Offers `content` as a file called `name`. Resolves with where it went, `null` if cancelled. */
  save(name: string, content: string): Promise<string | null>;
  /** Lets the user choose a file. Resolves with `null` if cancelled. */
  open(): Promise<{ name: string; text: string } | null>;
}

/** Download for saving, a file input for opening. */
export const browserFiles: FileAccess = {
  async save(name, content) {
    const url = URL.createObjectURL(new Blob([content], { type: 'application/json' }));
    const link = document.createElement('a');
    link.href = url;
    link.download = name;
    document.body.append(link);
    link.click();
    link.remove();
    setTimeout(() => URL.revokeObjectURL(url), 10_000);
    return name;
  },
  open() {
    return new Promise((resolve) => {
      const input = document.createElement('input');
      input.type = 'file';
      input.accept = '.json,application/json';
      input.hidden = true;
      input.addEventListener('change', () => {
        const file = input.files?.[0];
        input.remove();
        if (!file) resolve(null);
        else void file.text().then((content) => resolve({ name: file.name, text: content }));
      });
      input.addEventListener('cancel', () => {
        input.remove();
        resolve(null);
      });
      document.body.append(input);
      input.click();
    });
  },
};
