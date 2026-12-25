import { describe, expect, it } from 'vitest';
import type { NodeMeta } from '../bindings/index.ts';
import {
  checkConnection,
  outputReference,
  topologicalOrder,
  uniqueNodeId,
  upstreamNodeIds,
  wouldCreateCycle,
} from './graph.ts';
import type { PortLink } from './graph.ts';
import { MOCK_NODE_TYPES } from './ipc/mock/nodeTypes.ts';

const link = (source: string, target: string, sourcePort = 'out'): PortLink => ({
  source,
  target,
  sourcePort,
  targetPort: 'in',
});

const chain = [link('a', 'b'), link('b', 'c'), link('b', 'd')];

describe('graph', () => {
  it('finds upstream nodes nearest first', () => {
    expect(upstreamNodeIds(chain, 'c')).toEqual(['b', 'a']);
    expect(upstreamNodeIds(chain, 'a')).toEqual([]);
  });

  it('detects connections that would close a loop', () => {
    expect(wouldCreateCycle(chain, 'c', 'a')).toBe(true);
    expect(wouldCreateCycle(chain, 'd', 'b')).toBe(true);
    expect(wouldCreateCycle(chain, 'a', 'a')).toBe(true);
    expect(wouldCreateCycle(chain, 'c', 'd')).toBe(false);
    expect(wouldCreateCycle(chain, 'a', 'd')).toBe(false);
  });

  it('orders nodes topologically, keeping list order for ties', () => {
    expect(topologicalOrder(['d', 'c', 'b', 'a'], chain)).toEqual({
      order: ['a', 'b', 'd', 'c'],
      stuck: [],
    });
  });

  it('reports the nodes stuck on a cycle', () => {
    const { order, stuck } = topologicalOrder(
      ['a', 'b', 'c'],
      [link('a', 'b'), link('b', 'c'), link('c', 'b')],
    );
    expect(order).toEqual(['a']);
    expect(stuck).toEqual(['b', 'c']);
  });

  it('makes readable, unique node ids', () => {
    expect(uniqueNodeId('logic.set_variable', new Set())).toBe('set_variable');
    expect(uniqueNodeId('logic.set_variable', new Set(['set_variable']))).toBe('set_variable_2');
    expect(uniqueNodeId('logic.if', new Set(['if', 'if_2']))).toBe('if_3');
    expect(uniqueNodeId('media.3d-render', new Set())).toBe('n3d_render');
  });

  it('writes output references that the expression language accepts', () => {
    expect(outputReference('resize')).toBe('nodes.resize.output');
    expect(outputReference('resize', 'path')).toBe('nodes.resize.output.path');
    expect(outputReference('my-node', 'files[].size')).toBe(
      'nodes["my-node"].output.files[0].size',
    );
  });
});

describe('checkConnection', () => {
  const types: Record<string, NodeMeta> = Object.fromEntries(
    MOCK_NODE_TYPES.map((meta) => [meta.id, meta]),
  );
  const nodes: Record<string, string> = {
    start: 'trigger.manual',
    check: 'logic.if',
    log: 'util.log',
    end: 'util.log',
  };
  const metaOf = (id: string): NodeMeta | undefined => types[nodes[id] ?? ''];
  const existing = [link('start', 'check'), link('check', 'log', 'true')];

  it('accepts an output port connected to an input port', () => {
    expect(checkConnection(link('check', 'end', 'false'), existing, metaOf)).toBeNull();
    // Several edges may leave one port and several may enter one input.
    expect(checkConnection(link('check', 'end', 'true'), existing, metaOf)).toBeNull();
    expect(checkConnection(link('start', 'log'), existing, metaOf)).toBeNull();
  });

  it('rejects self connections, unknown nodes and unknown ports', () => {
    expect(checkConnection(link('log', 'log'), existing, metaOf)).toBe('self');
    expect(checkConnection(link('ghost', 'log'), existing, metaOf)).toBe('unknown_node');
    expect(checkConnection(link('check', 'end', 'out'), existing, metaOf)).toBe('unknown_port');
    // A trigger has no inputs, so nothing can connect into it.
    expect(checkConnection(link('log', 'start'), existing, metaOf)).toBe('unknown_port');
  });

  it('rejects duplicates and cycles', () => {
    expect(checkConnection(link('check', 'log', 'true'), existing, metaOf)).toBe('duplicate');
    expect(checkConnection(link('log', 'check'), existing, metaOf)).toBe('cycle');
  });
});
