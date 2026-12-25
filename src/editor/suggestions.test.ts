import { describe, expect, it } from 'vitest';
import { MOCK_NODE_TYPES } from '../lib/ipc/mock/nodeTypes.ts';
import { groupByCategory } from './paletteGroups.ts';
import { buildSuggestions } from './suggestions.ts';

const meta = (id: string) => MOCK_NODE_TYPES.find((candidate) => candidate.id === id);

describe('buildSuggestions', () => {
  const steps = [
    { id: 'manual', name: '', meta: meta('trigger.manual') },
    { id: 'copy', name: 'Back up', meta: meta('files.copy'), lastOutput: { path: 'b', extra: 1 } },
    { id: 'each', name: '', meta: meta('logic.loop') },
    { id: 'log', name: '', meta: meta('util.log') },
    { id: 'elsewhere', name: '', meta: meta('util.log') },
  ];
  const links = [
    { source: 'manual', target: 'copy' },
    { source: 'copy', target: 'each' },
    { source: 'each', target: 'log' },
  ];

  it('offers the outputs of upstream steps only, nearest first', () => {
    const list = buildSuggestions('log', steps, links, ['count']);
    const expressions = list.map((item) => item.expression);
    expect(expressions).toEqual([
      'input',
      'item',
      'index',
      'trigger',
      'vars.count',
      'nodes.each.output',
      'nodes.each.output.count',
      'nodes.each.output.results',
      'nodes.copy.output',
      'nodes.copy.output.path',
      'nodes.copy.output.size',
      'nodes.copy.output.extra',
      'nodes.manual.output',
    ]);
    expect(list.find((item) => item.expression === 'nodes.copy.output.path')?.group).toBe(
      'Back up',
    );
    expect(expressions.some((expression) => expression.includes('elsewhere'))).toBe(false);
  });

  it('offers only workflow-level values to a step with nothing before it', () => {
    expect(buildSuggestions('manual', steps, links, []).map((item) => item.expression)).toEqual([
      'trigger',
    ]);
  });
});

describe('groupByCategory', () => {
  it('groups every node type under its category, triggers first', () => {
    const groups = groupByCategory(MOCK_NODE_TYPES, '');
    expect(groups.map(([category]) => category)).toEqual([
      'trigger',
      'logic',
      'files',
      'network',
      'script',
      'utility',
    ]);
    expect(groups.flatMap(([, items]) => items)).toHaveLength(MOCK_NODE_TYPES.length);
  });

  it('filters by name, description and id', () => {
    expect(
      groupByCategory(MOCK_NODE_TYPES, 'wait').flatMap(([, items]) => items.map((m) => m.id)),
    ).toEqual(['logic.delay']);
    expect(groupByCategory(MOCK_NODE_TYPES, 'no such step')).toEqual([]);
  });

  it('puts categories it has never heard of at the end', () => {
    const future = { ...MOCK_NODE_TYPES[0]!, id: 'ai.summarise', category: 'ai' as never };
    expect(groupByCategory([future, ...MOCK_NODE_TYPES], '').at(-1)![0]).toBe('ai');
  });
});
