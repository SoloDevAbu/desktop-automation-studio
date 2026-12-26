import type { ExecutionEvent, Workflow } from '../bindings/index.ts';
import type { Backend } from '../lib/ipc/index.ts';
import { edge, node, workflow } from './workflows.ts';

/** Stores a two-step workflow. With `fail` its second step is a request that is refused. */
export async function seedWorkflow(
  backend: Backend,
  name: string,
  options: { fail?: boolean; message?: string } = {},
): Promise<Workflow> {
  const second = options.fail
    ? node('upload', 'network.http_request', { url: 'https://fail.example' }, { name: 'Upload' })
    : node('greet', 'util.log', { message: options.message ?? `hello from ${name}` });
  const draft = {
    ...workflow([node('start', 'trigger.manual'), second], [edge('start', second.id)]),
    name,
  };
  const { id } = await backend.saveWorkflow(draft);
  return backend.getWorkflow(id);
}

/** Runs a stored workflow and resolves with the execution id once it has finished. */
export async function runToEnd(backend: Backend, workflowId: string): Promise<string> {
  let executionId: string | null = null;
  const seen: ExecutionEvent[] = [];
  let finish: () => void = () => undefined;
  const finished = new Promise<void>((resolve) => {
    finish = resolve;
  });
  const done = (event: ExecutionEvent): boolean =>
    event.type === 'execution_finished' && event.execution_id === executionId;
  const stop = await backend.onExecutionEvent((event) => {
    seen.push(event);
    if (done(event)) finish();
  });
  executionId = await backend.runWorkflow(workflowId);
  if (seen.some(done)) finish();
  await finished;
  stop();
  return executionId;
}
