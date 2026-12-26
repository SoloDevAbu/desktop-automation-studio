import type {
  AppInfo,
  AppSettings,
  BackgroundSettings,
  BackgroundSettingsPatch,
  ExecutionDetail,
  ExecutionEvent,
  ExecutionQuery,
  ExecutionSummary,
  ImportResult,
  JsonValue,
  NodeMeta,
  PathPick,
  RetentionPolicy,
  RunningExecution,
  SearchResults,
  StorageInfo,
  Template,
  TriggerStatus,
  TriggerStatusEvent,
  ValidationIssue,
  Workflow,
  WorkflowSummary,
} from '../../bindings/index.ts';

export type Unlisten = () => void;
export type ExecutionEventHandler = (event: ExecutionEvent) => void;
export type TriggerStatusHandler = (event: TriggerStatusEvent) => void;

/**
 * Everything the UI can ask of the Rust side: one method per command in `docs/IPC.md` plus the
 * `execution-event` and `trigger-status` subscriptions. Implemented by the Tauri bridge and by the in-memory mock.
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

  listTemplates(): Promise<Template[]>;
  /** Stores a new, disabled workflow made from a template. */
  createFromTemplate(templateId: string, name?: string): Promise<Workflow>;
  /**
   * Lets the user choose where to save the workflow as a file and writes it. Resolves with the
   * place it went to (a path; in a browser the downloaded file's name), or `null` if cancelled.
   */
  exportWorkflow(id: string): Promise<string | null>;
  /**
   * Lets the user choose a workflow file and imports it as a new, disabled workflow. Resolves
   * with `null` if cancelled; rejects with `invalid` when the file cannot be read.
   */
  importWorkflow(): Promise<ImportResult | null>;
  /**
   * A native dialog for a `path` field: an existing file, a file to write (it need not exist) or
   * a folder. `null` if cancelled or unavailable.
   */
  pickPath(pick: PathPick, current?: string): Promise<string | null>;

  getSettings(): Promise<AppSettings>;
  /** Stores the history retention policy and applies it. Resolves with how many runs it deleted. */
  setRetention(retention: RetentionPolicy): Promise<number>;
  storageInfo(): Promise<StorageInfo>;
  openDataFolder(): Promise<void>;
  /** Launch at login, close to tray and whether all automations are paused. */
  getBackgroundSettings(): Promise<BackgroundSettings>;
  /** Changes the given settings and resolves with all of them. */
  setBackgroundSettings(settings: BackgroundSettingsPatch): Promise<BackgroundSettings>;
  /** The state of every trigger of every enabled workflow, or of one workflow. */
  listTriggerStatus(workflowId?: string): Promise<TriggerStatus[]>;

  /** Subscribes to live execution progress. Call the returned function to unsubscribe. */
  onExecutionEvent(handler: ExecutionEventHandler): Promise<Unlisten>;
  /** Subscribes to trigger state changes; every event carries the complete list. */
  onTriggerStatus(handler: TriggerStatusHandler): Promise<Unlisten>;
}
