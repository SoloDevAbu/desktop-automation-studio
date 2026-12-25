import type {
  Connection,
  Edge as FlowEdge,
  EdgeChangeset,
  Node,
  NodeChangeset,
} from '@xyflow/react';
import { create } from 'zustand';
import type { JsonValue, Position, ValidationIssue, Workflow } from '../bindings/index.ts';
import type { NodeConfig } from '../lib/config.ts';
import { CONNECTION_PROBLEM_TEXT, checkConnection, uniqueNodeId } from '../lib/graph.ts';
import type { PortLink } from '../lib/graph.ts';
import { errorMessage, ipc } from '../lib/ipc/index.ts';
import { useNodeTypes } from './nodeTypes.ts';

/** What a canvas node carries: a `NodeInstance` minus its id and position. */
export type StepData = {
  type: string;
  name: string;
  config: NodeConfig;
  continue_on_error: boolean;
  disabled: boolean;
};
export type StepNode = Node<StepData, 'step'>;
export type StepEdge = FlowEdge;

/** The part of the editor state that undo and redo restore. */
interface Snapshot {
  name: string;
  nodes: StepNode[];
  edges: StepEdge[];
  revision: number;
}

interface Clipboard {
  nodes: StepNode[];
  edges: StepEdge[];
}

export interface EditorState extends Snapshot {
  status: 'idle' | 'loading' | 'ready' | 'error';
  error: string | null;
  /** The workflow as loaded; the source of everything the canvas does not edit. */
  base: Workflow | null;
  /** The revision that is stored. The document is dirty while `revision` differs. */
  savedRevision: number;
  past: Snapshot[];
  future: Snapshot[];
  saving: boolean;
  issues: ValidationIssue[];
  /** Set once the user saved or ran: from then on the draft is validated as it changes. */
  validationArmed: boolean;
  clipboard: Clipboard | null;
  /** A short message for the status line (a rejected connection, a failed save). */
  notice: string | null;

  load(workflowId: string): Promise<void>;
  reset(): void;
  onNodesChange(changes: NodeChangeset<StepNode>): void;
  onEdgesChange(changes: EdgeChangeset<StepEdge>): void;
  isValidConnection(connection: Connection | StepEdge): boolean;
  connect(connection: Connection): boolean;
  addNode(typeId: string, position: Position): string | null;
  updateNode(nodeId: string, patch: Partial<StepData>, coalesceKey?: string): void;
  setConfigValue(nodeId: string, key: string, value: JsonValue | undefined): void;
  rename(name: string): void;
  selectOnly(nodeId: string | null): void;
  selectAll(): void;
  deleteSelection(): void;
  copySelection(): void;
  paste(): void;
  undo(): void;
  redo(): void;
  save(): Promise<boolean>;
  validate(): Promise<void>;
  setIssues(issues: ValidationIssue[]): void;
  setNotice(notice: string | null): void;
}

const HISTORY_LIMIT = 100;
/** Edits of the same field within this window share one undo step. */
const COALESCE_MS = 1000;
const PASTE_OFFSET = 40;

export function toFlow(workflow: Workflow): Pick<Snapshot, 'nodes' | 'edges'> {
  return {
    nodes: workflow.nodes.map((node) => ({
      id: node.id,
      type: 'step',
      position: { ...node.position },
      data: {
        type: node.type,
        name: node.name,
        config: node.config,
        continue_on_error: node.continue_on_error,
        disabled: node.disabled,
      },
    })),
    edges: workflow.edges.map((edge) => ({
      id: edge.id,
      source: edge.source,
      target: edge.target,
      sourceHandle: edge.source_port,
      targetHandle: edge.target_port,
    })),
  };
}

export function toWorkflow(
  base: Workflow,
  doc: Pick<Snapshot, 'name' | 'nodes' | 'edges'>,
): Workflow {
  return {
    ...base,
    name: doc.name,
    nodes: doc.nodes.map((node) => ({
      id: node.id,
      type: node.data.type,
      name: node.data.name,
      config: node.data.config,
      position: { x: Math.round(node.position.x), y: Math.round(node.position.y) },
      continue_on_error: node.data.continue_on_error,
      disabled: node.data.disabled,
    })),
    edges: doc.edges.map((edge) => ({
      id: edge.id,
      source: edge.source,
      source_port: edge.sourceHandle ?? '',
      target: edge.target,
      target_port: edge.targetHandle ?? '',
    })),
  };
}

function toPortLink(edge: Connection | StepEdge): PortLink {
  return {
    source: edge.source,
    target: edge.target,
    sourcePort: edge.sourceHandle ?? '',
    targetPort: edge.targetHandle ?? '',
  };
}

function edgeId(link: PortLink): string {
  return `${link.source}:${link.sourcePort}->${link.target}:${link.targetPort}`;
}

const EMPTY: Pick<
  EditorState,
  | 'status'
  | 'error'
  | 'base'
  | 'name'
  | 'nodes'
  | 'edges'
  | 'revision'
  | 'savedRevision'
  | 'past'
  | 'future'
  | 'saving'
  | 'issues'
  | 'validationArmed'
  | 'notice'
> = {
  status: 'idle',
  error: null,
  base: null,
  name: '',
  nodes: [],
  edges: [],
  revision: 0,
  savedRevision: 0,
  past: [],
  future: [],
  saving: false,
  issues: [],
  validationArmed: false,
  notice: null,
};

export const useEditor = create<EditorState>((set, get) => {
  let revisions = 0;
  let lastKey: string | null = null;
  let lastAt = 0;
  let dragging = false;
  let loadToken = 0;

  const snapshot = ({ name, nodes, edges, revision }: Snapshot): Snapshot => ({
    name,
    nodes,
    edges,
    revision,
  });

  /**
   * Applies a document change as one undo step. Changes with the same `key` that follow each
   * other closely (typing in a field) or that are flagged `merge` (a drag in progress) join the
   * previous step instead of adding one.
   */
  function change(
    patch: Partial<Pick<Snapshot, 'name' | 'nodes' | 'edges'>>,
    {
      key = null,
      merge = false,
      window = COALESCE_MS,
    }: { key?: string | null; merge?: boolean; window?: number } = {},
  ): void {
    const state = get();
    const at = Date.now();
    const joins =
      state.past.length > 0 && (merge || (key !== null && key === lastKey && at - lastAt < window));
    lastKey = key;
    lastAt = at;
    revisions += 1;
    set({
      ...patch,
      revision: revisions,
      past: joins ? state.past : [...state.past, snapshot(state)].slice(-HISTORY_LIMIT),
      future: [],
    });
  }

  function metaOf(nodeId: string) {
    const node = get().nodes.find((candidate) => candidate.id === nodeId);
    return node ? useNodeTypes.getState().byId[node.data.type] : undefined;
  }

  function problemOf(connection: Connection | StepEdge) {
    return checkConnection(toPortLink(connection), get().edges.map(toPortLink), metaOf);
  }

  function travel(from: 'past' | 'future'): void {
    const state = get();
    const target = state[from].at(-1);
    if (!target) return;
    const to = from === 'past' ? 'future' : 'past';
    lastKey = null;
    dragging = false;
    set({
      ...target,
      [from]: state[from].slice(0, -1),
      [to]: [...state[to], snapshot(state)],
    } as Partial<EditorState>);
  }

  return {
    ...EMPTY,
    clipboard: null,

    async load(workflowId) {
      loadToken += 1;
      const token = loadToken;
      set({ ...EMPTY, status: 'loading' });
      try {
        const [workflow] = await Promise.all([
          ipc.getWorkflow(workflowId),
          useNodeTypes.getState().load(),
        ]);
        if (token !== loadToken) return;
        lastKey = null;
        set({
          ...EMPTY,
          status: 'ready',
          base: workflow,
          name: workflow.name,
          ...toFlow(workflow),
        });
      } catch (error) {
        if (token === loadToken) set({ ...EMPTY, status: 'error', error: errorMessage(error) });
      }
    },

    reset() {
      loadToken += 1;
      set(EMPTY);
    },

    onNodesChange(changes) {
      const nodes = changes.applyTo(get().nodes);
      const positions = changes.getByType('position');
      const structural =
        changes.getByType('remove').length > 0 ||
        changes.getByType('add').length > 0 ||
        changes.getByType('replace').length > 0;
      if (structural) {
        change({ nodes }, { key: 'remove', window: 50 });
      } else if (positions.length > 0) {
        const merge = dragging;
        dragging = positions.some((position) => position.dragging === true);
        change({ nodes }, { merge });
      } else {
        // Selection and measured sizes are view state: no undo step, not a document change.
        set({ nodes });
      }
    },

    onEdgesChange(changes) {
      const edges = changes.applyTo(get().edges);
      if (changes.getByType('select').length === changes.toArray().length) set({ edges });
      else change({ edges }, { key: 'remove', window: 50 });
    },

    isValidConnection(connection) {
      return problemOf(connection) === null;
    },

    connect(connection) {
      const problem = problemOf(connection);
      if (problem) {
        set({ notice: CONNECTION_PROBLEM_TEXT[problem] });
        return false;
      }
      const link = toPortLink(connection);
      const edge: StepEdge = {
        id: edgeId(link),
        source: link.source,
        target: link.target,
        sourceHandle: link.sourcePort,
        targetHandle: link.targetPort,
      };
      change({ edges: [...get().edges, edge] });
      set({ notice: null });
      return true;
    },

    addNode(typeId, position) {
      if (!useNodeTypes.getState().byId[typeId]) return null;
      const { nodes } = get();
      const id = uniqueNodeId(typeId, new Set(nodes.map((node) => node.id)));
      const node: StepNode = {
        id,
        type: 'step',
        position: { x: Math.round(position.x), y: Math.round(position.y) },
        selected: true,
        data: { type: typeId, name: '', config: {}, continue_on_error: false, disabled: false },
      };
      change({
        nodes: [
          ...nodes.map((other) => (other.selected ? { ...other, selected: false } : other)),
          node,
        ],
        edges: get().edges.map((edge) => (edge.selected ? { ...edge, selected: false } : edge)),
      });
      return id;
    },

    updateNode(nodeId, patch, coalesceKey) {
      change(
        {
          nodes: get().nodes.map((node) =>
            node.id === nodeId ? { ...node, data: { ...node.data, ...patch } } : node,
          ),
        },
        { key: coalesceKey ?? null },
      );
    },

    setConfigValue(nodeId, key, value) {
      const node = get().nodes.find((candidate) => candidate.id === nodeId);
      if (!node) return;
      const config = { ...node.data.config };
      if (value === undefined) delete config[key];
      else config[key] = value;
      get().updateNode(nodeId, { config }, `config:${nodeId}:${key}`);
    },

    rename(name) {
      if (name !== get().name) change({ name }, { key: 'name' });
    },

    selectOnly(nodeId) {
      set({
        nodes: get().nodes.map((node) =>
          node.selected === (node.id === nodeId) ? node : { ...node, selected: node.id === nodeId },
        ),
        edges: get().edges.map((edge) => (edge.selected ? { ...edge, selected: false } : edge)),
      });
    },

    selectAll() {
      set({
        nodes: get().nodes.map((node) => (node.selected ? node : { ...node, selected: true })),
      });
    },

    deleteSelection() {
      const { nodes, edges } = get();
      const removed = new Set(nodes.filter((node) => node.selected).map((node) => node.id));
      const keptEdges = edges.filter(
        (edge) => !edge.selected && !removed.has(edge.source) && !removed.has(edge.target),
      );
      if (removed.size === 0 && keptEdges.length === edges.length) return;
      change({ nodes: nodes.filter((node) => !removed.has(node.id)), edges: keptEdges });
    },

    copySelection() {
      const { nodes, edges } = get();
      const selected = nodes.filter((node) => node.selected);
      if (selected.length === 0) return;
      const ids = new Set(selected.map((node) => node.id));
      set({
        clipboard: {
          nodes: selected,
          edges: edges.filter((edge) => ids.has(edge.source) && ids.has(edge.target)),
        },
      });
    },

    paste() {
      const { clipboard, nodes, edges } = get();
      if (!clipboard) return;
      const taken = new Set(nodes.map((node) => node.id));
      const renamed = new Map<string, string>();
      const pasted = clipboard.nodes.map((node): StepNode => {
        const id = uniqueNodeId(node.data.type, taken);
        taken.add(id);
        renamed.set(node.id, id);
        return {
          id,
          type: 'step',
          position: { x: node.position.x + PASTE_OFFSET, y: node.position.y + PASTE_OFFSET },
          selected: true,
          data: structuredClone(node.data),
        };
      });
      const pastedEdges = clipboard.edges.map((edge): StepEdge => {
        const link = toPortLink({
          ...edge,
          source: renamed.get(edge.source)!,
          target: renamed.get(edge.target)!,
        });
        return {
          id: edgeId(link),
          source: link.source,
          target: link.target,
          sourceHandle: link.sourcePort,
          targetHandle: link.targetPort,
        };
      });
      change({
        nodes: [
          ...nodes.map((node) => (node.selected ? { ...node, selected: false } : node)),
          ...pasted,
        ],
        edges: [
          ...edges.map((edge) => (edge.selected ? { ...edge, selected: false } : edge)),
          ...pastedEdges,
        ],
      });
      // Pasting again lands next to the previous paste instead of on top of it.
      set({ clipboard: { nodes: pasted, edges: pastedEdges } });
    },

    undo: () => travel('past'),
    redo: () => travel('future'),

    async save() {
      const state = get();
      if (!state.base || state.saving) return false;
      const workflow = toWorkflow(state.base, state);
      set({ saving: true });
      try {
        await ipc.saveWorkflow(workflow);
        lastKey = null;
        set({
          saving: false,
          savedRevision: state.revision,
          base: workflow,
          validationArmed: true,
          notice: null,
        });
        await get().validate();
        return true;
      } catch (error) {
        set({ saving: false, notice: `Could not save: ${errorMessage(error)}` });
        return false;
      }
    },

    async validate() {
      const state = get();
      if (!state.base) return;
      const { revision } = state;
      try {
        const issues = await ipc.validateWorkflow(toWorkflow(state.base, state));
        if (get().revision === revision) set({ issues });
      } catch {
        // Validation is advisory; a failure here must not get in the way of editing.
      }
    },

    setIssues: (issues) => set({ issues, validationArmed: true }),
    setNotice: (notice) => set({ notice }),
  };
});

export const selectDirty = (state: EditorState): boolean => state.revision !== state.savedRevision;
