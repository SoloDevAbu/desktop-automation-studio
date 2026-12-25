import type { Edge, JsonValue, NodeInstance, Workflow } from '../bindings/index.ts';

/** Builds a node instance for tests. */
export function node(
  id: string,
  type: string,
  config: Record<string, JsonValue> = {},
  extra: Partial<NodeInstance> = {},
): NodeInstance {
  return {
    id,
    type,
    name: '',
    config,
    position: { x: 0, y: 0 },
    continue_on_error: false,
    disabled: false,
    ...extra,
  };
}

/** Builds an edge from `a.port` → `b` (`a` alone means its `out` port). */
export function edge(from: string, to: string): Edge {
  const [source = '', sourcePort = 'out'] = from.split('.');
  return {
    id: `${from}->${to}`,
    source,
    source_port: sourcePort,
    target: to,
    target_port: 'in',
  };
}

export function workflow(nodes: NodeInstance[], edges: Edge[] = [], id = ''): Workflow {
  return {
    schema_version: 1,
    id,
    name: 'Test workflow',
    description: '',
    enabled: false,
    nodes,
    edges,
    variables: {},
  };
}
