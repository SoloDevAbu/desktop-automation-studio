import type { NodeMeta } from '../bindings/index.ts';

/** The direction of an edge; all the graph algorithms need. */
export interface Link {
  source: string;
  target: string;
}

/** A connection between two ports, existing or proposed. */
export interface PortLink extends Link {
  sourcePort: string;
  targetPort: string;
}

function adjacency(links: readonly Link[], from: 'source' | 'target'): Map<string, string[]> {
  const to = from === 'source' ? 'target' : 'source';
  const map = new Map<string, string[]>();
  for (const link of links) {
    const list = map.get(link[from]);
    if (list) list.push(link[to]);
    else map.set(link[from], [link[to]]);
  }
  return map;
}

function reachable(start: string, next: Map<string, string[]>): string[] {
  const seen = new Set<string>([start]);
  const queue = [start];
  const found: string[] = [];
  for (let node = queue.shift(); node !== undefined; node = queue.shift()) {
    for (const neighbour of next.get(node) ?? []) {
      if (!seen.has(neighbour)) {
        seen.add(neighbour);
        found.push(neighbour);
        queue.push(neighbour);
      }
    }
  }
  return found;
}

/** Every node that runs before `nodeId` and can feed it, nearest first. */
export function upstreamNodeIds(links: readonly Link[], nodeId: string): string[] {
  return reachable(nodeId, adjacency(links, 'target'));
}

/** Every node reachable from `nodeId`, nearest first. */
export function downstreamNodeIds(links: readonly Link[], nodeId: string): string[] {
  return reachable(nodeId, adjacency(links, 'source'));
}

/** True if adding `source → target` would close a loop (the graph must stay acyclic). */
export function wouldCreateCycle(links: readonly Link[], source: string, target: string): boolean {
  return source === target || downstreamNodeIds(links, target).includes(source);
}

/**
 * Kahn's algorithm with ties resolved by position in `nodeIds`, like the engine. `stuck` lists the
 * nodes on or behind a cycle; it is empty for a valid graph.
 */
export function topologicalOrder(
  nodeIds: readonly string[],
  links: readonly Link[],
): { order: string[]; stuck: string[] } {
  const known = new Set(nodeIds);
  const usable = links.filter((link) => known.has(link.source) && known.has(link.target));
  const outgoing = adjacency(usable, 'source');
  const remaining = new Map<string, number>(nodeIds.map((id) => [id, 0]));
  for (const link of usable) remaining.set(link.target, (remaining.get(link.target) ?? 0) + 1);

  const rank = new Map(nodeIds.map((id, index) => [id, index]));
  const ready = nodeIds.filter((id) => remaining.get(id) === 0);
  const order: string[] = [];
  while (ready.length > 0) {
    ready.sort((a, b) => rank.get(a)! - rank.get(b)!);
    const node = ready.shift()!;
    order.push(node);
    for (const target of outgoing.get(node) ?? []) {
      const left = remaining.get(target)! - 1;
      remaining.set(target, left);
      if (left === 0) ready.push(target);
    }
  }
  return {
    order,
    stuck: nodeIds.filter((id) => (remaining.get(id) ?? 0) > 0 && !order.includes(id)),
  };
}

export type ConnectionProblem = 'self' | 'unknown_node' | 'unknown_port' | 'duplicate' | 'cycle';

export const CONNECTION_PROBLEM_TEXT: Record<ConnectionProblem, string> = {
  self: 'A step cannot connect to itself.',
  unknown_node: 'Both ends of a connection must be steps of this workflow.',
  unknown_port: 'That port does not exist on this step.',
  duplicate: 'These ports are already connected.',
  cycle: 'This connection would create a cycle. Use a Loop step to repeat steps.',
};

/**
 * Checks a proposed connection: it must go from an existing output port to an existing input
 * port, must not repeat an edge and must keep the graph acyclic. Returns `null` when it is fine.
 */
export function checkConnection(
  link: PortLink,
  existing: readonly PortLink[],
  metaOf: (nodeId: string) => NodeMeta | undefined,
): ConnectionProblem | null {
  if (link.source === link.target) return 'self';
  const sourceMeta = metaOf(link.source);
  const targetMeta = metaOf(link.target);
  if (!sourceMeta || !targetMeta) return 'unknown_node';
  if (
    !sourceMeta.outputs.some((port) => port.id === link.sourcePort) ||
    !targetMeta.inputs.some((port) => port.id === link.targetPort)
  ) {
    return 'unknown_port';
  }
  const duplicate = existing.some(
    (edge) =>
      edge.source === link.source &&
      edge.target === link.target &&
      edge.sourcePort === link.sourcePort &&
      edge.targetPort === link.targetPort,
  );
  if (duplicate) return 'duplicate';
  return wouldCreateCycle(existing, link.source, link.target) ? 'cycle' : null;
}

/**
 * A readable node id that is unique in the workflow and can be written in expressions without
 * brackets (`nodes.set_variable_2.output`): the type's own name plus a counter when needed.
 */
export function uniqueNodeId(typeId: string, taken: ReadonlySet<string>): string {
  const base =
    typeId
      .slice(typeId.lastIndexOf('.') + 1)
      .replace(/[^A-Za-z0-9_]+/g, '_')
      .replace(/^(?=[0-9])/, 'n') || 'node';
  if (!taken.has(base)) return base;
  let counter = 2;
  while (taken.has(`${base}_${counter}`)) counter += 1;
  return `${base}_${counter}`;
}

/** The path that reads a node's output (or one field of it) in an expression. */
export function outputReference(nodeId: string, field = ''): string {
  const node = /^[A-Za-z_][A-Za-z0-9_]*$/.test(nodeId)
    ? `nodes.${nodeId}`
    : `nodes[${JSON.stringify(nodeId)}]`;
  const path = field.replace(/\[\]/g, '[0]');
  return path ? `${node}.output.${path}` : `${node}.output`;
}
