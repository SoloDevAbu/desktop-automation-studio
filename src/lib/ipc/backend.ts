import type {
  AppInfo,
  ExecutionDetail,
  ExecutionEvent,
  ExecutionQuery,
  ExecutionSummary,
  JsonValue,
  NodeMeta,
  RunningExecution,
  SearchResults,
  ValidationIssue,
  Workflow,
  WorkflowSummary,
} from '../../bindings/index.ts';

export type Unlisten = () => void;
export type ExecutionEventHandler = (event: ExecutionEvent) => void;

/**
 * Everything the UI can ask of the Rust side: one method per command in `docs/IPC.md` plus the
 * `execution-event` subscription. Implemented by the Tauri bridge and by the in-memory mock.
 *
 * Every method rejects with an {@link import('./errors.ts').IpcError}.
 */
export interface Backend {
  listNodeTypes(): Promise<NodeMeta[]>;
  appInfo(): Promise<AppInfo>;

  listWorkflows(): Promise<WorkflowSummary[]>;
  getWorkflow(id: string): Promise<Workflow>;
  createWorkflow(name: string, description?: string): Promise<Workflow>;
  saveWorkflow(workflow: Workflow): Promise<WorkflowSummary>;
  duplicateWorkflow(id: string): Promise<Workflow>;
  deleteWorkflow(id: string): Promise<void>;
  setWorkflowEnabled(id: string, enabled: boolean): Promise<WorkflowSummary>;
  validateWorkflow(workflow: Workflow): Promise<ValidationIssue[]>;

  runWorkflow(id: string, payload?: JsonValue): Promise<string>;
  cancelExecution(executionId: string): Promise<boolean>;
  listRunningExecutions(): Promise<RunningExecution[]>;
  listExecutions(query?: ExecutionQuery): Promise<ExecutionSummary[]>;
  getExecution(executionId: string): Promise<ExecutionDetail>;
  deleteExecution(executionId: string): Promise<void>;
  clearHistory(workflowId?: string): Promise<number>;
  search(query: string, limit?: number): Promise<SearchResults>;

  /** Subscribes to live execution progress. Call the returned function to unsubscribe. */
  onExecutionEvent(handler: ExecutionEventHandler): Promise<Unlisten>;
}
