import type {
  ExecutionDetail,
  ExecutionEvent,
  ExecutionStatus,
  ExecutionSummary,
  JsonValue,
  LogLevel,
  NodeInstance,
  NodeMeta,
  NodeRun,
  NodeStatus,
  ValidationIssue,
  Workflow,
  WorkflowSummary,
} from '../../../bindings/index.ts';
import { effectiveValue, isFieldVisible, isMissing } from '../../config.ts';
import { downstreamNodeIds, topologicalOrder } from '../../graph.ts';
import type { Backend, ExecutionEventHandler } from '../backend.ts';
import { IpcError } from '../errors.ts';
import { evaluate, renderDeep, syntaxError } from './expr.ts';
import type { Scope } from './expr.ts';
import { MOCK_NODE_TYPES, SIMULATORS } from './nodeTypes.ts';
import type { SimResult } from './nodeTypes.ts';

export { MOCK_NODE_TYPES } from './nodeTypes.ts';

export interface MockOptions {
  /** Where workflows are kept between page loads. `null` keeps everything in memory. */
  storage?: Pick<Storage, 'getItem' | 'setItem'> | null;
  nodeTypes?: NodeMeta[];
  /** How long each simulated node takes, in milliseconds. */
  stepMs?: number;
  now?: () => number;
}

const STORAGE_KEY = 'das.mock.workflows.v1';
const SCHEMA_VERSION = 1;
const HISTORY_LIMIT = 200;

interface StoredWorkflow {
  workflow: Workflow;
  created_at: number;
  updated_at: number;
}

interface Run {
  detail: ExecutionDetail;
  workflow: Workflow;
  cancelled: boolean;
  /** Wakes a sleeping node so that cancelling takes effect at once. */
  interrupt: (() => void) | null;
  vars: Record<string, JsonValue>;
  outputs: Record<string, JsonValue>;
  trigger: JsonValue;
  /** Edges whose source fired, i.e. that carry a value. */
  live: Set<string>;
}

class Cancelled extends Error {}
class Failed extends Error {}

function clone<T>(value: T): T {
  return structuredClone(value);
}

/**
 * An in-memory stand-in for the Rust backend, so the app runs in a plain browser (Vite dev
 * server, Playwright) and in unit tests. It follows `docs/IPC.md`: same commands, same errors,
 * same event order, and a simulated executor that walks the graph like the engine does.
 */
export function createMockBackend(options: MockOptions = {}): Backend {
  const nodeTypes = [...(options.nodeTypes ?? MOCK_NODE_TYPES)].sort((a, b) =>
    a.id.localeCompare(b.id),
  );
  const metaById = new Map(nodeTypes.map((meta) => [meta.id, meta]));
  const stepMs = options.stepMs ?? 150;
  const now = options.now ?? Date.now;
  const storage = options.storage ?? null;

  const workflows = new Map<string, StoredWorkflow>();
  const history: ExecutionDetail[] = [];
  const running = new Map<string, Run>();
  const listeners = new Set<ExecutionEventHandler>();
  let counter = 0;

  try {
    const saved = JSON.parse(storage?.getItem(STORAGE_KEY) ?? '[]') as StoredWorkflow[];
    for (const entry of saved) workflows.set(entry.workflow.id, entry);
  } catch {
    // A corrupt mock store is not worth failing over: start empty.
  }

  function persist(): void {
    try {
      storage?.setItem(STORAGE_KEY, JSON.stringify([...workflows.values()]));
    } catch {
      // Quota or privacy mode: the mock simply stays in memory.
    }
  }

  function newId(prefix: string): string {
    counter += 1;
    return `${prefix}_${now().toString(36)}${counter.toString(36)}${Math.random().toString(36).slice(2, 6)}`;
  }

  function emit(event: ExecutionEvent): void {
    for (const listener of [...listeners]) listener(clone(event));
  }

  function stored(id: string): StoredWorkflow {
    const entry = workflows.get(id);
    if (!entry) throw new IpcError('not_found', `workflow \`${id}\` does not exist`);
    return entry;
  }

  function summary(entry: StoredWorkflow): WorkflowSummary {
    const { workflow } = entry;
    const last = history.find((detail) => detail.execution.workflow_id === workflow.id)?.execution;
    return {
      id: workflow.id,
      name: workflow.name,
      description: workflow.description,
      enabled: workflow.enabled,
      node_count: workflow.nodes.length,
      created_at: entry.created_at,
      updated_at: entry.updated_at,
      last_run_at: last?.started_at ?? null,
      last_run_status: last?.status ?? null,
    };
  }

  function requireName(name: string): string {
    if (!name.trim()) throw new IpcError('invalid', 'the workflow name must not be empty');
    return name.trim();
  }

  // --- validation -------------------------------------------------------------------------------

  function validate(workflow: Workflow): ValidationIssue[] {
    const issue = (
      code: ValidationIssue['code'],
      message: string,
      at: Partial<ValidationIssue> = {},
    ): ValidationIssue => ({ code, message, node_id: null, edge_id: null, field: null, ...at });

    if (workflow.nodes.length === 0) return [issue('empty', 'the workflow has no nodes')];

    const issues: ValidationIssue[] = [];
    const seen = new Set<string>();
    for (const node of workflow.nodes) {
      if (seen.has(node.id)) {
        issues.push(
          issue('duplicate_node_id', `more than one node has the id \`${node.id}\``, {
            node_id: node.id,
          }),
        );
      }
      seen.add(node.id);
      const meta = metaById.get(node.type);
      if (!meta) {
        issues.push(
          issue('unknown_node_type', `unknown node type \`${node.type}\``, { node_id: node.id }),
        );
        continue;
      }
      if (node.disabled) continue;
      for (const field of meta.config) {
        const value = effectiveValue(field, node.config);
        const at = { node_id: node.id, field: field.key };
        if (isMissing(value)) {
          if (field.required && isFieldVisible(field, meta, node.config)) {
            issues.push(issue('missing_config', `${field.label} is required`, at));
          }
        } else if (field.type === 'expression' && typeof value === 'string') {
          const problem = syntaxError(value);
          if (problem) issues.push(issue('invalid_expression', `${field.label}: ${problem}`, at));
        } else if (field.type === 'number' && typeof value === 'string' && !value.includes('{{')) {
          if (!Number.isFinite(Number(value))) {
            issues.push(issue('invalid_config', `${field.label}: expected a number`, at));
          }
        }
      }
    }

    for (const edge of workflow.edges) {
      const source = workflow.nodes.find((node) => node.id === edge.source);
      const target = workflow.nodes.find((node) => node.id === edge.target);
      if (!source || !target) {
        issues.push(
          issue(
            'unknown_edge_node',
            `edge \`${edge.id}\` connects \`${edge.source}\` to \`${edge.target}\`, but not both nodes exist`,
            { edge_id: edge.id },
          ),
        );
        continue;
      }
      const outputs = metaById.get(source.type)?.outputs;
      const inputs = metaById.get(target.type)?.inputs;
      if (outputs && !outputs.some((port) => port.id === edge.source_port)) {
        issues.push(
          issue('unknown_port', `\`${edge.source}\` has no output port \`${edge.source_port}\``, {
            edge_id: edge.id,
          }),
        );
      }
      if (inputs && !inputs.some((port) => port.id === edge.target_port)) {
        issues.push(
          issue('unknown_port', `\`${edge.target}\` has no input port \`${edge.target_port}\``, {
            edge_id: edge.id,
          }),
        );
      }
    }
    if (issues.length > 0) return issues;

    const { stuck } = topologicalOrder(
      workflow.nodes.map((node) => node.id),
      workflow.edges,
    );
    if (stuck.length > 0) {
      issues.push(
        issue(
          'cycle',
          `the workflow contains a cycle through: ${stuck.join(', ')}. Use a Loop node to repeat steps`,
          { node_id: stuck[0]! },
        ),
      );
    }
    return issues;
  }

  // --- simulated executor -----------------------------------------------------------------------

  function sleep(run: Run, ms: number): Promise<void> {
    if (run.cancelled) return Promise.reject(new Cancelled());
    return new Promise((resolve, reject) => {
      const finish = (): void => {
        clearTimeout(timer);
        run.interrupt = null;
        if (run.cancelled) reject(new Cancelled());
        else resolve();
      };
      const timer = setTimeout(finish, ms);
      run.interrupt = finish;
    });
  }

  function record(run: Run, node: NodeInstance): NodeRun {
    let entry = run.detail.nodes.find((candidate) => candidate.node_id === node.id);
    if (!entry) {
      entry = {
        node_id: node.id,
        node_type: node.type,
        node_name: node.name || (metaById.get(node.type)?.name ?? node.type),
        status: 'pending',
        started_at: null,
        ended_at: null,
        duration_ms: 0,
        run_count: 0,
        output: null,
        error: null,
      };
      run.detail.nodes.push(entry);
    }
    return entry;
  }

  function finishNode(
    run: Run,
    entry: NodeRun,
    iteration: number | null,
    status: NodeStatus,
    startedAt: number | null,
  ): void {
    const endedAt = now();
    entry.status = status;
    entry.ended_at = endedAt;
    if (startedAt !== null) entry.duration_ms += endedAt - startedAt;
    emit({
      type: 'node_finished',
      execution_id: run.detail.execution.id,
      iteration,
      node: entry,
    });
  }

  function log(run: Run, nodeId: string | null, level: LogLevel, message: string): void {
    const entry = { node_id: nodeId, level, message, timestamp: now() };
    run.detail.logs.push(entry);
    emit({ type: 'log', execution_id: run.detail.execution.id, entry });
  }

  /** Runs one node. Returns the ports that fired. */
  async function runNode(
    run: Run,
    node: NodeInstance,
    input: JsonValue,
    locals: Scope,
    iteration: number | null,
    isStart: boolean,
  ): Promise<SimResult> {
    const meta = metaById.get(node.type)!;
    const entry = record(run, node);
    const startedAt = now();
    entry.status = 'running';
    entry.started_at ??= startedAt;
    entry.run_count += 1;
    entry.error = null;
    emit({
      type: 'node_started',
      execution_id: run.detail.execution.id,
      node_id: node.id,
      iteration,
      started_at: startedAt,
    });

    const scope: Scope = {
      nodes: Object.fromEntries(
        Object.entries(run.outputs).map(([id, output]) => [id, { output }]),
      ),
      vars: run.vars,
      trigger: run.trigger,
      input,
      workflow: { id: run.workflow.id, name: run.workflow.name },
      execution: { id: run.detail.execution.id },
      ...locals,
    };

    try {
      const config: Record<string, JsonValue> = {};
      for (const field of meta.config) {
        const raw = effectiveValue(field, node.config);
        const value = field.type === 'expression' ? raw : renderDeep(raw, scope);
        if (field.required && isMissing(value) && isFieldVisible(field, meta, node.config)) {
          throw new Error(`${field.label} is required`);
        }
        config[field.key] =
          field.type === 'number' && typeof value === 'string' ? Number(value) : value;
      }

      await sleep(run, stepMs);
      let result: SimResult;
      if (meta.behavior === 'trigger') {
        result = {
          output: isStart && run.trigger !== null ? run.trigger : (config.payload ?? null),
        };
      } else if (meta.behavior === 'loop') {
        result = { output: config.items ?? null };
      } else {
        const simulate = SIMULATORS[node.type];
        result = simulate
          ? await simulate({
              config,
              input,
              setVar: (name, value) => {
                run.vars[name] = value;
              },
              log: (level, message) => log(run, node.id, level, message),
              sleep: (ms) => sleep(run, ms),
              evalCondition: (expression, extra) =>
                Boolean(evaluate(expression, { ...scope, ...extra })),
            })
          : { output: input };
      }
      if (meta.behavior !== 'loop') {
        entry.output = result.output;
        run.outputs[node.id] = result.output;
        finishNode(run, entry, iteration, 'success', startedAt);
      }
      return result;
    } catch (error) {
      if (error instanceof Cancelled) {
        finishNode(run, entry, iteration, 'cancelled', startedAt);
        throw error;
      }
      const message = error instanceof Error ? error.message : String(error);
      entry.error = message;
      log(run, node.id, 'error', message);
      if (node.continue_on_error) {
        entry.output = { error: message };
        run.outputs[node.id] = entry.output;
        finishNode(run, entry, iteration, 'failed', startedAt);
        return { output: entry.output };
      }
      finishNode(run, entry, iteration, 'failed', startedAt);
      throw new Failed(`${entry.node_name}: ${message}`);
    }
  }

  /** Runs `ids` (already in execution order) once. Returns the output of the last node that ran. */
  async function runScope(
    run: Run,
    ids: string[],
    starts: ReadonlySet<string>,
    locals: Scope,
    iteration: number | null,
  ): Promise<JsonValue> {
    const { workflow } = run;
    const inNestedLoop = new Set<string>();
    let last: JsonValue = null;

    for (const id of ids) {
      if (inNestedLoop.has(id)) continue;
      if (run.cancelled) throw new Cancelled();
      const node = workflow.nodes.find((candidate) => candidate.id === id)!;
      const meta = metaById.get(node.type)!;
      const incoming = workflow.edges.filter((edge) => edge.target === id);
      const liveEdge = incoming.find((edge) => run.live.has(edge.id));
      const outgoing = workflow.edges.filter((edge) => edge.source === id);
      const isStart = starts.has(id);

      if (!isStart && !liveEdge) {
        // Fed only by ports that did not fire: skipped. Never reached at all: stays pending.
        const reached = incoming.some((edge) =>
          run.detail.nodes.some((entry) => entry.node_id === edge.source),
        );
        if (reached) finishNode(run, record(run, node), iteration, 'skipped', null);
        continue;
      }
      if (node.disabled) {
        finishNode(run, record(run, node), iteration, 'skipped', null);
        continue;
      }

      const input = liveEdge ? (run.outputs[liveEdge.source] ?? null) : null;
      const result = await runNode(run, node, input, locals, iteration, isStart);

      if (meta.behavior === 'loop') {
        const entry = record(run, node);
        const startedAt = now();
        const itemEdges = outgoing.filter((edge) => edge.source_port === 'item');
        const body = new Set(
          itemEdges.flatMap((edge) => [
            edge.target,
            ...downstreamNodeIds(workflow.edges, edge.target),
          ]),
        );
        const bodyOrder = ids.filter((candidate) => body.has(candidate));
        const bodyEdges = workflow.edges.filter((edge) => body.has(edge.source));
        const items = Array.isArray(result.output) ? result.output : [];
        const results: JsonValue[] = [];
        try {
          for (const [index, item] of items.entries()) {
            for (const edge of bodyEdges) run.live.delete(edge.id);
            for (const edge of itemEdges) run.live.add(edge.id);
            run.outputs[id] = item;
            results.push(
              await runScope(run, bodyOrder, new Set(), { ...locals, item, index }, index),
            );
          }
        } catch (error) {
          finishNode(
            run,
            entry,
            iteration,
            error instanceof Cancelled ? 'cancelled' : 'failed',
            startedAt,
          );
          throw error;
        }
        for (const edge of itemEdges) run.live.delete(edge.id);
        for (const member of body) inNestedLoop.add(member);
        entry.output = { count: items.length, results };
        run.outputs[id] = entry.output;
        finishNode(run, entry, iteration, 'success', startedAt);
        for (const edge of outgoing) if (edge.source_port === 'done') run.live.add(edge.id);
        last = entry.output;
        continue;
      }

      for (const edge of outgoing) {
        const fires = result.port === undefined || result.port === edge.source_port;
        if (fires) run.live.add(edge.id);
        else run.live.delete(edge.id);
      }
      last = result.output;
    }
    return last;
  }

  async function execute(run: Run): Promise<void> {
    const { workflow, detail } = run;
    const { execution } = detail;
    emit({
      type: 'execution_started',
      execution_id: execution.id,
      workflow_id: workflow.id,
      workflow_name: workflow.name,
      trigger_kind: execution.trigger_kind,
      trigger_node_id: null,
      started_at: execution.started_at,
    });

    const triggers = workflow.nodes.filter(
      (node) => metaById.get(node.type)?.behavior === 'trigger',
    );
    const manual = triggers.filter((node) => node.type === 'trigger.manual');
    const starts = new Set((manual.length > 0 ? manual : triggers).map((node) => node.id));
    const { order } = topologicalOrder(
      workflow.nodes.map((node) => node.id),
      workflow.edges,
    );

    let status: ExecutionStatus = 'success';
    let error: string | null = null;
    try {
      await runScope(run, order, starts, {}, null);
    } catch (caught) {
      if (caught instanceof Cancelled) status = 'cancelled';
      else {
        status = 'failed';
        error = caught instanceof Error ? caught.message : String(caught);
      }
    }

    execution.status = status;
    execution.ended_at = now();
    execution.duration_ms = execution.ended_at - execution.started_at;
    execution.error = error;
    running.delete(execution.id);
    emit({
      type: 'execution_finished',
      execution_id: execution.id,
      workflow_id: workflow.id,
      status,
      ended_at: execution.ended_at,
      duration_ms: execution.duration_ms,
      error,
    });
  }

  function findExecution(executionId: string): ExecutionDetail {
    const detail = history.find((candidate) => candidate.execution.id === executionId);
    if (!detail) throw new IpcError('not_found', `execution \`${executionId}\` does not exist`);
    return detail;
  }

  function matches(text: string, query: string): boolean {
    const words = text.toLowerCase().split(/[^a-z0-9]+/);
    return query
      .toLowerCase()
      .split(/\s+/)
      .filter(Boolean)
      .every((term) => words.some((word) => word.startsWith(term)));
  }

  // --- commands ---------------------------------------------------------------------------------

  // `async` on every command turns a thrown `IpcError` into a rejection, like `invoke` does.
  return {
    listNodeTypes: async () => clone(nodeTypes),
    appInfo: async () => ({
      version: '0.1.0-mock',
      engine_version: 'mock',
      schema_version: SCHEMA_VERSION,
      node_type_count: nodeTypes.length,
    }),

    listWorkflows: async () =>
      [...workflows.values()].sort((a, b) => b.updated_at - a.updated_at).map(summary),
    getWorkflow: async (id) => clone(stored(id).workflow),
    createWorkflow: async (name, description) => {
      const workflow: Workflow = {
        schema_version: SCHEMA_VERSION,
        id: newId('wf'),
        name: requireName(name),
        description: description ?? '',
        enabled: false,
        nodes: [],
        edges: [],
        variables: {},
      };
      const timestamp = now();
      workflows.set(workflow.id, { workflow, created_at: timestamp, updated_at: timestamp });
      persist();
      return clone(workflow);
    },
    saveWorkflow: async (input) => {
      if (input.schema_version > SCHEMA_VERSION) {
        throw new IpcError('invalid', 'this workflow was made with a newer version of the app');
      }
      const workflow = { ...clone(input), name: requireName(input.name) };
      if (!workflow.id) workflow.id = newId('wf');
      const timestamp = now();
      const entry: StoredWorkflow = {
        workflow,
        created_at: workflows.get(workflow.id)?.created_at ?? timestamp,
        updated_at: timestamp,
      };
      workflows.set(workflow.id, entry);
      persist();
      return summary(entry);
    },
    duplicateWorkflow: async (id) => {
      const source = stored(id).workflow;
      const workflow: Workflow = {
        ...clone(source),
        id: newId('wf'),
        name: `${source.name} (copy)`,
        enabled: false,
      };
      const timestamp = now();
      workflows.set(workflow.id, { workflow, created_at: timestamp, updated_at: timestamp });
      persist();
      return clone(workflow);
    },
    deleteWorkflow: async (id) => {
      stored(id);
      for (const run of running.values()) {
        if (run.workflow.id === id) {
          run.cancelled = true;
          run.interrupt?.();
        }
      }
      workflows.delete(id);
      for (let i = history.length - 1; i >= 0; i -= 1) {
        if (history[i]!.execution.workflow_id === id) history.splice(i, 1);
      }
      persist();
    },
    setWorkflowEnabled: async (id, enabled) => {
      const entry = stored(id);
      entry.workflow.enabled = enabled;
      persist();
      return summary(entry);
    },
    validateWorkflow: async (workflow) => validate(workflow),

    runWorkflow: async (id, payload) => {
      const workflow = clone(stored(id).workflow);
      const issues = validate(workflow);
      if (issues.length > 0) {
        throw new IpcError('validation', 'the workflow cannot run: fix the problems first', issues);
      }
      const execution: ExecutionSummary = {
        id: newId('ex'),
        workflow_id: workflow.id,
        workflow_name: workflow.name,
        trigger_kind: 'manual',
        trigger_node_id: null,
        status: 'running',
        started_at: now(),
        ended_at: null,
        duration_ms: null,
        error: null,
      };
      const run: Run = {
        detail: { execution, nodes: [], logs: [] },
        workflow,
        cancelled: false,
        interrupt: null,
        vars: clone(workflow.variables),
        outputs: {},
        trigger: payload ?? null,
        live: new Set(),
      };
      history.unshift(run.detail);
      history.length = Math.min(history.length, HISTORY_LIMIT);
      running.set(execution.id, run);
      // Like the engine, return the id first and report progress through events.
      setTimeout(() => void execute(run), 0);
      return execution.id;
    },
    cancelExecution: async (executionId) => {
      const run = running.get(executionId);
      if (!run) return false;
      run.cancelled = true;
      run.interrupt?.();
      return true;
    },
    listRunningExecutions: async () =>
      [...running.values()]
        .map(({ detail: { execution } }) => ({
          execution_id: execution.id,
          workflow_id: execution.workflow_id,
          started_at: execution.started_at,
        }))
        .sort((a, b) => a.started_at - b.started_at),
    listExecutions: async (query = {}) => {
      let list = history.map((detail) => detail.execution);
      if (query.before) {
        const index = list.findIndex((execution) => execution.id === query.before);
        list = index >= 0 ? list.slice(index + 1) : list;
      }
      return clone(
        list
          .filter((execution) => !query.workflow_id || execution.workflow_id === query.workflow_id)
          .filter((execution) => !query.status || execution.status === query.status)
          .slice(0, Math.min(query.limit ?? 50, 500)),
      );
    },
    getExecution: async (executionId) => clone(findExecution(executionId)),
    deleteExecution: async (executionId) => {
      const detail = findExecution(executionId);
      if (running.has(executionId)) {
        throw new IpcError('invalid', 'the execution is still running');
      }
      history.splice(history.indexOf(detail), 1);
    },
    clearHistory: async (workflowId) => {
      const before = history.length;
      for (let i = history.length - 1; i >= 0; i -= 1) {
        const { execution } = history[i]!;
        const selected = !workflowId || execution.workflow_id === workflowId;
        if (selected && !running.has(execution.id)) history.splice(i, 1);
      }
      return before - history.length;
    },
    search: async (query, limit = 20) => ({
      workflows: [...workflows.values()]
        .filter(({ workflow }) =>
          matches(
            [
              workflow.name,
              workflow.description,
              ...workflow.nodes.flatMap((node) => [node.name, node.type]),
            ].join(' '),
            query,
          ),
        )
        .slice(0, limit)
        .map(summary),
      executions: clone(
        history
          .map((detail) => detail.execution)
          .filter((execution) =>
            matches(
              [
                execution.workflow_name,
                execution.status,
                execution.trigger_kind,
                execution.error ?? '',
              ].join(' '),
              query,
            ),
          )
          .slice(0, limit),
      ),
    }),

    onExecutionEvent: async (handler) => {
      listeners.add(handler);
      return () => {
        listeners.delete(handler);
      };
    },
  };
}
