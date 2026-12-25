import { EdgeChangeset, NodeChangeset } from '@xyflow/react';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import type { Backend } from '../lib/ipc/index.ts';
import { setBackend } from '../lib/ipc/index.ts';
import { createMockBackend } from '../lib/ipc/mock/index.ts';
import { edge, node, workflow } from '../test/workflows.ts';
import { selectDirty, toFlow, toWorkflow, useEditor } from './editor.ts';
import type { StepEdge, StepNode } from './editor.ts';
import { useNodeTypes } from './nodeTypes.ts';

const editor = () => useEditor.getState();
const ids = (): string[] => editor().nodes.map((item) => item.id);
const connection = (source: string, target: string, sourceHandle = 'out') => ({
  source,
  target,
  sourceHandle,
  targetHandle: 'in',
});

let backend: Backend;
let workflowId: string;

beforeEach(async () => {
  vi.useRealTimers();
  backend = createMockBackend({ stepMs: 0 });
  setBackend(backend);
  useNodeTypes.setState({ status: 'idle', list: [], byId: {} });
  workflowId = (await backend.createWorkflow('Draft')).id;
  await editor().load(workflowId);
});

describe('editor store: document', () => {
  it('loads a workflow as a clean document', () => {
    expect(editor()).toMatchObject({ status: 'ready', name: 'Draft', nodes: [], edges: [] });
    expect(selectDirty(editor())).toBe(false);
  });

  it('reports a workflow that does not exist', async () => {
    await editor().load('missing');
    expect(editor()).toMatchObject({ status: 'error' });
    expect(editor().error).toContain('missing');
  });

  it('round-trips a workflow through the canvas format', () => {
    const original = workflow(
      [
        node('manual', 'trigger.manual', { payload: { a: 1 } }),
        node(
          'check',
          'logic.if',
          { condition: 'input.a > 0' },
          { name: 'Positive?', disabled: true },
        ),
      ],
      [edge('manual', 'check')],
      'wf',
    );
    expect(toWorkflow(original, { name: original.name, ...toFlow(original) })).toEqual(original);
  });

  it('adds nodes with readable unique ids and selects the new one', () => {
    expect(editor().addNode('logic.set_variable', { x: 10.4, y: 20 })).toBe('set_variable');
    expect(editor().addNode('logic.set_variable', { x: 0, y: 0 })).toBe('set_variable_2');
    expect(editor().addNode('no.such.type', { x: 0, y: 0 })).toBeNull();
    expect(editor().nodes.map((item) => item.selected)).toEqual([false, true]);
    expect(editor().nodes[0]!.position).toEqual({ x: 10, y: 20 });
    expect(selectDirty(editor())).toBe(true);
  });

  it('stores config values and removes cleared ones', () => {
    editor().addNode('util.log', { x: 0, y: 0 });
    editor().setConfigValue('log', 'message', 'hello');
    editor().setConfigValue('log', 'level', 'warn');
    expect(editor().nodes[0]!.data.config).toEqual({ message: 'hello', level: 'warn' });
    editor().setConfigValue('log', 'level', undefined);
    expect(editor().nodes[0]!.data.config).toEqual({ message: 'hello' });
  });
});

describe('editor store: connections', () => {
  beforeEach(() => {
    editor().addNode('trigger.manual', { x: 0, y: 0 });
    editor().addNode('logic.if', { x: 200, y: 0 });
    editor().addNode('util.log', { x: 400, y: 0 });
  });

  it('connects compatible ports', () => {
    expect(editor().connect(connection('manual', 'if'))).toBe(true);
    expect(editor().connect(connection('if', 'log', 'true'))).toBe(true);
    expect(editor().edges).toMatchObject([
      { source: 'manual', target: 'if', sourceHandle: 'out', targetHandle: 'in' },
      { source: 'if', target: 'log', sourceHandle: 'true', targetHandle: 'in' },
    ]);
    expect(editor().notice).toBeNull();
  });

  it('refuses a port the node type does not have', () => {
    expect(editor().isValidConnection(connection('if', 'log', 'out'))).toBe(false);
    expect(editor().connect(connection('log', 'manual'))).toBe(false);
    expect(editor().edges).toEqual([]);
    expect(editor().notice).toMatch(/port/);
  });

  it('refuses duplicates and cycles, and says why', () => {
    editor().connect(connection('if', 'log', 'true'));
    expect(editor().connect(connection('if', 'log', 'true'))).toBe(false);
    expect(editor().notice).toMatch(/already connected/);
    expect(editor().connect(connection('log', 'if'))).toBe(false);
    expect(editor().notice).toMatch(/cycle/);
    expect(editor().isValidConnection(connection('log', 'log'))).toBe(false);
    expect(editor().edges).toHaveLength(1);
  });
});

describe('editor store: undo and redo', () => {
  it('undoes and redoes structural changes', () => {
    editor().addNode('trigger.manual', { x: 0, y: 0 });
    editor().addNode('util.log', { x: 200, y: 0 });
    editor().connect(connection('manual', 'log'));

    editor().undo();
    expect(editor().edges).toEqual([]);
    editor().undo();
    expect(ids()).toEqual(['manual']);
    editor().redo();
    editor().redo();
    expect(ids()).toEqual(['manual', 'log']);
    expect(editor().edges).toHaveLength(1);
    expect(editor().future).toEqual([]);
  });

  it('drops the redo stack on a new change', () => {
    editor().addNode('trigger.manual', { x: 0, y: 0 });
    editor().addNode('util.log', { x: 0, y: 0 });
    editor().undo();
    editor().addNode('logic.delay', { x: 0, y: 0 });
    editor().redo();
    expect(ids()).toEqual(['manual', 'delay']);
  });

  it('is clean again after undoing back to the saved state', async () => {
    editor().addNode('trigger.manual', { x: 0, y: 0 });
    expect(await editor().save()).toBe(true);
    expect(selectDirty(editor())).toBe(false);

    editor().addNode('util.log', { x: 0, y: 0 });
    expect(selectDirty(editor())).toBe(true);
    editor().undo();
    expect(selectDirty(editor())).toBe(false);
    editor().redo();
    expect(selectDirty(editor())).toBe(true);
  });

  it('folds typing in one field into a single undo step', () => {
    vi.useFakeTimers();
    editor().addNode('util.log', { x: 0, y: 0 });
    for (const text of ['h', 'he', 'hey']) editor().setConfigValue('log', 'message', text);
    editor().setConfigValue('log', 'level', 'warn');
    vi.advanceTimersByTime(5000);
    editor().setConfigValue('log', 'level', 'error');

    editor().undo();
    expect(editor().nodes[0]!.data.config).toEqual({ message: 'hey', level: 'warn' });
    editor().undo();
    expect(editor().nodes[0]!.data.config).toEqual({ message: 'hey' });
    editor().undo();
    expect(editor().nodes[0]!.data.config).toEqual({});
  });

  it('treats a whole drag as one undo step', () => {
    editor().addNode('util.log', { x: 0, y: 0 });
    const move = (x: number, dragging: boolean) =>
      editor().onNodesChange(
        new NodeChangeset<StepNode>([
          { id: 'log', type: 'position', position: { x, y: 0 }, dragging },
        ]),
      );
    move(10, true);
    move(50, true);
    move(80, false);
    expect(editor().nodes[0]!.position.x).toBe(80);
    editor().undo();
    expect(editor().nodes[0]!.position.x).toBe(0);
    editor().redo();
    expect(editor().nodes[0]!.position.x).toBe(80);
  });

  it('does not record selection as a change', () => {
    editor().addNode('util.log', { x: 0, y: 0 });
    const before = editor().past.length;
    const { revision } = editor();
    editor().onNodesChange(
      new NodeChangeset<StepNode>([{ id: 'log', type: 'select', selected: false }]),
    );
    expect(editor().nodes[0]!.selected).toBe(false);
    expect(editor().past).toHaveLength(before);
    expect(editor().revision).toBe(revision);
  });

  it('undoes a canvas delete of a node and its edges in one step', () => {
    editor().addNode('trigger.manual', { x: 0, y: 0 });
    editor().addNode('util.log', { x: 0, y: 0 });
    editor().connect(connection('manual', 'log'));
    const edgeId = editor().edges[0]!.id;

    // The canvas reports the node and its edges as two change sets, one after the other.
    editor().onNodesChange(new NodeChangeset<StepNode>([{ id: 'log', type: 'remove' }]));
    editor().onEdgesChange(new EdgeChangeset<StepEdge>([{ id: edgeId, type: 'remove' }]));
    expect(ids()).toEqual(['manual']);
    expect(editor().edges).toEqual([]);

    editor().undo();
    expect(ids()).toEqual(['manual', 'log']);
    expect(editor().edges).toHaveLength(1);
  });
});

describe('editor store: selection, clipboard, delete', () => {
  beforeEach(() => {
    editor().addNode('trigger.manual', { x: 0, y: 0 });
    editor().addNode('util.log', { x: 200, y: 0 });
    editor().addNode('util.log', { x: 400, y: 0 });
    editor().connect(connection('manual', 'log'));
    editor().connect(connection('log', 'log_2'));
  });

  it('deletes the selection together with its edges', () => {
    editor().selectOnly('log');
    editor().deleteSelection();
    expect(ids()).toEqual(['manual', 'log_2']);
    expect(editor().edges).toEqual([]);
    editor().undo();
    expect(editor().edges).toHaveLength(2);
  });

  it('pastes copies with new ids, keeping the edges between them', () => {
    editor().setConfigValue('log', 'message', 'hello');
    editor().selectOnly(null);
    editor().onNodesChange(
      new NodeChangeset<StepNode>([
        { id: 'log', type: 'select', selected: true },
        { id: 'log_2', type: 'select', selected: true },
      ]),
    );
    editor().copySelection();
    editor().paste();

    expect(ids()).toEqual(['manual', 'log', 'log_2', 'log_3', 'log_4']);
    const pasted = editor().nodes.slice(3);
    expect(pasted.map((item) => item.selected)).toEqual([true, true]);
    expect(pasted[0]!.data.config).toEqual({ message: 'hello' });
    expect(pasted[0]!.position).toEqual({ x: 240, y: 40 });
    expect(editor().edges.at(-1)).toMatchObject({ source: 'log_3', target: 'log_4' });
    expect(editor().edges).toHaveLength(3);

    // A copy is independent of its original.
    editor().setConfigValue('log_3', 'message', 'changed');
    expect(editor().nodes[1]!.data.config).toEqual({ message: 'hello' });

    editor().paste();
    expect(ids()).toHaveLength(7);
  });

  it('selects everything', () => {
    editor().selectAll();
    expect(editor().nodes.every((item) => item.selected)).toBe(true);
  });
});

describe('editor store: saving and validation', () => {
  it('saves what is on the canvas and shows the backend problems', async () => {
    editor().rename('Renamed');
    editor().addNode('trigger.manual', { x: 0, y: 0 });
    editor().addNode('logic.set_variable', { x: 200, y: 0 });
    editor().connect(connection('manual', 'set_variable'));
    expect(await editor().save()).toBe(true);

    const stored = await backend.getWorkflow(workflowId);
    expect(stored.name).toBe('Renamed');
    expect(stored.nodes.map((item) => [item.id, item.type])).toEqual([
      ['manual', 'trigger.manual'],
      ['set_variable', 'logic.set_variable'],
    ]);
    expect(stored.edges).toMatchObject([
      { source: 'manual', source_port: 'out', target: 'set_variable', target_port: 'in' },
    ]);
    expect(editor().issues).toMatchObject([
      { code: 'missing_config', node_id: 'set_variable', field: 'name' },
    ]);

    editor().setConfigValue('set_variable', 'name', 'counter');
    await editor().validate();
    expect(editor().issues).toEqual([]);
  });

  it('stays dirty and explains when saving fails', async () => {
    editor().rename('   ');
    expect(await editor().save()).toBe(false);
    expect(selectDirty(editor())).toBe(true);
    expect(editor().notice).toMatch(/Could not save/);
  });
});
