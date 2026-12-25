import type { JsonValue, NodeMeta } from '../bindings/index.ts';
import { outputReference, upstreamNodeIds } from '../lib/graph.ts';
import type { Link } from '../lib/graph.ts';

/** One value a config field can refer to, as offered by the "insert value" menu. */
export interface Suggestion {
  group: string;
  label: string;
  /** The bare expression, e.g. `nodes.resize.output.path`. */
  expression: string;
  detail: string;
}

interface StepInfo {
  id: string;
  name: string;
  meta: NodeMeta | undefined;
  /** Output of the step's latest run, if there was one: its real fields are offered too. */
  lastOutput?: JsonValue;
}

/**
 * Everything the step `nodeId` can read: its input, the trigger data, workflow variables and the
 * output of every step that runs before it (nearest first).
 */
export function buildSuggestions(
  nodeId: string,
  steps: readonly StepInfo[],
  links: readonly Link[],
  variables: readonly string[],
): Suggestion[] {
  const byId = new Map(steps.map((step) => [step.id, step]));
  const upstream = upstreamNodeIds(links, nodeId)
    .map((id) => byId.get(id))
    .filter((step) => step !== undefined);

  const list: Suggestion[] = [];
  if (upstream.length > 0) {
    list.push({
      group: 'This step',
      label: 'Input',
      expression: 'input',
      detail: 'What the previous step passed on',
    });
  }
  if (upstream.some((step) => step.meta?.behavior === 'loop')) {
    list.push(
      { group: 'This step', label: 'Loop item', expression: 'item', detail: 'The current item' },
      { group: 'This step', label: 'Loop index', expression: 'index', detail: 'Starts at 0' },
    );
  }
  list.push({
    group: 'Workflow',
    label: 'Trigger data',
    expression: 'trigger',
    detail: 'What started the run',
  });
  for (const name of variables) {
    list.push({
      group: 'Workflow',
      label: `Variable ${name}`,
      expression: /^[A-Za-z_][A-Za-z0-9_]*$/.test(name)
        ? `vars.${name}`
        : `vars[${JSON.stringify(name)}]`,
      detail: '',
    });
  }

  for (const step of upstream) {
    const group = step.name || step.meta?.name || step.id;
    list.push({
      group,
      label: 'Whole output',
      expression: outputReference(step.id),
      detail: '',
    });
    const seen = new Set<string>();
    for (const field of step.meta?.output_fields ?? []) {
      if (!field.name) continue;
      seen.add(field.name);
      list.push({
        group,
        label: field.name,
        expression: outputReference(step.id, field.name),
        detail: field.description || field.kind,
      });
    }
    const output = step.lastOutput;
    if (output && typeof output === 'object' && !Array.isArray(output)) {
      for (const key of Object.keys(output)) {
        if (seen.has(key) || !/^[A-Za-z_][A-Za-z0-9_]*$/.test(key)) continue;
        list.push({
          group,
          label: key,
          expression: outputReference(step.id, key),
          detail: 'From the last run',
        });
      }
    }
  }
  return list;
}
