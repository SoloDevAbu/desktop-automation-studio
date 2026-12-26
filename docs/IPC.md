# IPC contract

How the frontend talks to the Rust side: Tauri commands (request/response), one event (live
execution progress) and the TypeScript types for both.

- Commands live in [`src-tauri/src/commands.rs`](../src-tauri/src/commands.rs).
- Types are generated from Rust into [`src/bindings/`](../src/bindings) — never edit them by hand.
- All JSON uses `snake_case`, in payloads **and** in command arguments
  (`invoke('get_execution', { execution_id })`).
- Timestamps are milliseconds since the Unix epoch; durations are milliseconds.

```ts
import { invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import { EXECUTION_EVENT } from './bindings';
import type { ExecutionEvent, NodeMeta, Workflow } from './bindings';

const nodeTypes = await invoke<NodeMeta[]>('list_node_types');
const workflow = await invoke<Workflow>('create_workflow', { name: 'My workflow' });
const unlisten = await listen<ExecutionEvent>(EXECUTION_EVENT, ({ payload }) => {
  if (payload.type === 'node_finished') console.log(payload.node.node_id, payload.node.status);
});
const executionId = await invoke<string>('run_workflow', { id: workflow.id });
```

## Commands

Every command either resolves with the listed type or rejects with a [`CommandError`](#errors).
Arguments marked `?` may be omitted.

### Node types

| Command | Arguments | Returns | Notes |
|---|---|---|---|
| `list_node_types` | — | `NodeMeta[]` | Every registered node type, sorted by id. The palette and the config forms render from this; it does not change while the app runs. |
| `app_info` | — | `AppInfo` | Versions and the number of node types. |

### Workflows

| Command | Arguments | Returns | Notes |
|---|---|---|---|
| `list_workflows` | — | `WorkflowSummary[]` | Most recently edited first. Includes the last run's time and status. |
| `get_workflow` | `id: string` | `Workflow` | `not_found` if unknown. |
| `create_workflow` | `name: string`, `description?: string` | `Workflow` | Stores an empty workflow with a new id. `invalid` if the name is blank. |
| `save_workflow` | `workflow: Workflow` | `WorkflowSummary` | Upsert by `workflow.id`; an empty id (an import) gets a new one — read it from the result. Drafts that do not validate **can** be saved. `invalid` for a blank name or a newer `schema_version`. |
| `duplicate_workflow` | `id: string` | `Workflow` | Copy with a new id, ` (copy)` appended to the name, disabled. |
| `delete_workflow` | `id: string` | `null` | Cancels its running executions and deletes its history too. `not_found` if unknown. |
| `set_workflow_enabled` | `id: string`, `enabled: boolean` | `WorkflowSummary` | Arms or disarms the workflow's triggers. Manual runs ignore the flag. |
| `validate_workflow` | `workflow: Workflow` | `ValidationIssue[]` | Checks a draft without saving or running it, including the settings of its trigger nodes (a bad cron expression, an unusable shortcut). Empty list = can run. Never rejects. |

`save_workflow`, `set_workflow_enabled` and `delete_workflow` also update the workflow's
triggers. A trigger that cannot be armed (missing folder, shortcut in use) never fails the
command: it shows up in `list_trigger_status` with state `error`.

### Executions

| Command | Arguments | Returns | Notes |
|---|---|---|---|
| `run_workflow` | `id: string`, `payload?: JsonValue` | `string` (execution id) | Starts a manual run of the **stored** workflow (save first) and returns immediately. `payload` becomes `{{ trigger }}`. Rejects with `validation` (and `issues`) if the workflow cannot run. |
| `cancel_execution` | `execution_id: string` | `boolean` | `false` if it is not running (any more). The run ends with status `cancelled`. |
| `list_running_executions` | — | `RunningExecution[]` | What is running right now, oldest first. Use it to restore live state when a window opens. |
| `list_executions` | `query?: ExecutionQuery` | `ExecutionSummary[]` | History, newest first. `query` filters by `workflow_id`, `status`, a start-time range (`started_after` inclusive, `started_before` exclusive, both in ms) and `search` (full text, same rules as `search` below; blank means no filter); page with `limit` (default 50, max 500) and `before` (the last id of the previous page). |
| `get_execution` | `execution_id: string` | `ExecutionDetail` | The execution, one `NodeRun` per node reached (in the order first reached) and its log. `not_found` if unknown or pruned. |
| `delete_execution` | `execution_id: string` | `null` | `invalid` while it is still running. |
| `clear_history` | `workflow_id?: string` | `number` | Deletes finished executions of one workflow, or of all. Returns how many. |
| `search` | `query: string`, `limit?: number` | `SearchResults` | Full-text search. Workflows match on name, description, node names and node types; executions on workflow name, status, trigger and error texts. Every word must match as a prefix. Default limit 20 per kind. |

### Templates

Templates are JSON files in [`templates/`](../templates/README.md), compiled into the binary.

| Command | Arguments | Returns | Notes |
|---|---|---|---|
| `list_templates` | — | `Template[]` | Every built-in template, sorted by category and name. `Template.workflow` is a complete document without an id, for previews. |
| `create_from_template` | `template_id: string`, `name?: string` | `WorkflowSummary` | Stores a copy as a new, disabled workflow. `name` defaults to the template's name. `not_found` for an unknown template. |

### Import and export

These commands open a native file dialog on the calling window; the file is read and written in
Rust. They resolve with `null` when the user cancels the dialog.

| Command | Arguments | Returns | Notes |
|---|---|---|---|
| `export_workflow` | `id: string` | `string \| null` | Asks where to save, writes the [workflow file](#workflow-files) and returns its path. |
| `import_workflow` | — | `ImportResult \| null` | Asks for a file and stores it as a new, disabled workflow with a new id. `invalid` with a readable message if the file is not a workflow file, was exported by a newer version, or is malformed. |
| `pick_path` | `pick: PathPick`, `current?: string` | `string \| null` | A dialog for a `path` config field, starting near `current`: `file` opens an existing file, `new_file` is a save dialog (the file need not exist; nothing is written), `folder` picks a folder. The UI chooses from the field: `directory` → `folder`; `file` → `file`, or `new_file` when the field is `for_writing`; `any` → two buttons, a file (`file` / `new_file`) and a folder. |

`ImportResult.missing_node_types` lists node types the file uses that this build does not have.
Such a workflow is still imported, as a draft: it opens in the editor but `validation` refuses to
run it until those steps are replaced. `ImportResult.issues` holds every validation issue found.

#### Workflow files

```json
{
  "format": "desktop-automation-studio/workflow",
  "schema_version": 1,
  "app_version": "0.1.0",
  "workflow": { "name": "…", "description": "…", "nodes": [], "edges": [], "variables": {} }
}
```

No workflow id, enabled state, timestamps or history are written. Import also accepts a bare
workflow document (an object with `name` and `nodes`), ignores an `id` or `enabled` in it, and
rejects files over 8 MiB, a different `format`, and a `schema_version` above the one this build
writes.

**The file is not redacted.** It holds every node's `config` as plain text: HTTP headers and
bodies, environment values, script text, paths. Anything secret typed into a step (a token, a
password, an API key) is in the file. The UI says so after every export; any other caller of
`export_workflow` must tell the user too.

### Settings and storage

| Command | Arguments | Returns | Notes |
|---|---|---|---|
| `get_settings` | — | `AppSettings` | The stored settings: the history `retention` and the `background` settings (change those with `set_background_settings`). |
| `set_retention` | `retention: RetentionPolicy` | `number` | Stores the policy, applies it at once and returns how many executions that removed. Each limit is a whole number ≥ 1 or `null` for "no limit"; `invalid` otherwise. |
| `storage_info` | — | `StorageInfo` | The data folder, the database file, and history totals (`HistoryStats`: count, oldest start, database size). |
| `open_data_folder` | — | `null` | Opens the data folder in the system file manager. |

Settings live in the `settings` table of the database (one JSON value per key; the retention is
`history.retention`, close to tray and the pause are `background`; launch at login is asked from
the operating system). An unreadable value falls back to the default.
### Background

See [TRIGGERS.md](TRIGGERS.md) for what triggers do.

| Command | Arguments | Returns | Notes |
|---|---|---|---|
| `get_background_settings` | — | `BackgroundSettings` | `launch_at_login` (read from the operating system), `close_to_tray` (default `true`), `automations_paused`. |
| `set_background_settings` | `settings: BackgroundSettingsPatch` | `BackgroundSettings` | Changes the fields that are present and returns all of them. `invalid` if the operating system refuses launch at login or the settings cannot be stored; nothing is changed then. |
| `list_trigger_status` | `workflow_id?: string` | `TriggerStatus[]` | One entry per trigger node of every enabled workflow (or of one), sorted by workflow and node. Reflects every command that resolved before it. |

`TriggerStatus.state` is `active`, `paused` (all automations are paused) or `error` (with
`message`; an `active` trigger can carry a `message` too, about the last run that could not be
started or was dropped). `next_run_at` is set for schedules. `fired` and `skipped` count since the
trigger was armed; `skipped` covers the overlap policy, a full line, a run that waited too long
and a missed scheduled run that is set to be skipped. A workflow that is disabled, or has only a manual trigger, has no entries.

## Events

Two events are emitted to every window:

| Event name | Payload |
|---|---|
| `execution-event` (exported as `EXECUTION_EVENT`) | `ExecutionEvent` |
| `trigger-status` (exported as `TRIGGER_STATUS_EVENT`) | `TriggerStatusEvent` |

`trigger-status` carries `paused` and the complete `triggers` list (what `list_trigger_status`
returns without an argument) whenever a trigger is armed, disarmed, fires, fails or is paused.
It is not replayed: call `list_trigger_status` when a window opens.

`ExecutionEvent` is a union discriminated by `type`; every variant carries `execution_id`.

| `type` | Fields | When |
|---|---|---|
| `execution_started` | `workflow_id`, `workflow_name`, `trigger_kind`, `trigger_node_id`, `started_at` | First event of an execution, manual or triggered. |
| `node_started` | `node_id`, `iteration`, `started_at` | A node begins. `iteration` is the zero-based loop iteration for nodes inside a loop body, otherwise `null`. |
| `node_finished` | `iteration`, `node: NodeRun` | A node ended with status `success`, `failed`, `skipped` or `cancelled`. `node` is its complete record so far. |
| `log` | `entry: LogEntry` | A node (or the engine, when `entry.node_id` is `null`) wrote a log line. |
| `execution_finished` | `workflow_id`, `status`, `ended_at`, `duration_ms`, `error` | Last event. `status` is `success`, `failed` or `cancelled`. |

Guarantees:

- Events of one execution arrive in order; events of concurrent executions interleave.
- An event is emitted **after** it has been committed to history. When `execution_finished`
  arrives, `get_execution` already returns the final state.
- Events are not replayed. A window that opens mid-run should call `list_running_executions` and
  `get_execution` (which shows the nodes finished so far; the node currently running has no
  record yet), then follow the events.
- Nodes that are never reached produce no event; treat them as `pending`. After a failed or
  cancelled run they stay pending.

### Node records inside loops

A node in a loop body runs once per item but has **one** `NodeRun`: `run_count` counts the runs,
`duration_ms` is the total, and `status` / `output` / `error` describe the latest run. Each run
still emits its own `node_started` / `node_finished` pair with the `iteration` index.

### Size limits

History is bounded, so some values are cut before they reach events and history:

- A node output larger than 64 KiB (as JSON) is replaced by
  `{ "truncated": true, "size": <bytes>, "preview": "<first 2 KiB of the JSON>" }`.
- At most 1000 log entries per execution; a final warning entry says the limit was reached. Log
  messages are cut at 4 KiB.
- History keeps 30 days, 200 executions per workflow and 5000 in total by default; `set_retention`
  changes that. The per-workflow limit is applied as each execution finishes; the whole policy is
  applied in the background at startup and every 6 hours after, and when it is changed. Running
  executions are never pruned.

## Errors

A rejected command yields a `CommandError`:

```ts
type CommandError = { code: ErrorCode; message: string; issues: ValidationIssue[] };
type ErrorCode = 'not_found' | 'invalid' | 'validation' | 'storage';
```

| `code` | Meaning |
|---|---|
| `not_found` | The workflow or execution does not exist. |
| `invalid` | The request is malformed (blank name, newer format, deleting a running execution, a file that cannot be imported, a retention limit of 0). |
| `validation` | The workflow cannot run. `issues` lists why; each issue points at a `node_id`, `edge_id` and/or config `field`. |
| `storage` | The database failed. `message` has the detail. |

`message` is always safe to show to the user. Arguments that fail to deserialize are rejected by
Tauri itself with a plain string instead of a `CommandError`.

## Types

The generated types, by purpose:

- **Workflow document**: `Workflow`, `NodeInstance`, `Edge`, `Position`, `TriggerConfig`.
  `Workflow.schema_version` is the format version; leave it as loaded.
- **Node schema**: `NodeMeta`, `PortMeta`, `ConfigField` (a union on `type`: `text`, `number`,
  `boolean`, `select`, `expression`, `json`, `path`, `list`, `key_value`, `code`), `SelectOption`,
  `ShowWhen`, `OutputField`, `NodeCategory`, `NodeBehavior`, `PathMode`. A `path` field also has
  `for_writing`: true when the node writes to that path.
- **Validation**: `ValidationIssue`, `IssueCode`.
- **Execution**: `ExecutionEvent`, `NodeRun`, `NodeStatus`, `ExecutionStatus`, `LogEntry`,
  `LogLevel`, `TriggerInfo`, `RunningExecution`.
- **History**: `ExecutionSummary`, `ExecutionDetail`, `ExecutionQuery`, `WorkflowSummary`,
  `SearchResults`.
- **Library and settings**: `Template`, `ImportResult`, `PathPick`, `AppSettings`, `RetentionPolicy`,
  `StorageInfo`, `HistoryStats`.
- **Background**: `BackgroundSettings`, `BackgroundSettingsPatch`, `TriggerStatus`,
  `TriggerState`, `TriggerStatusEvent`.
- **Shell**: `AppInfo`, `CommandError`, `ErrorCode`.

How the graph maps to the model:

- A node's ports come from its type: `NodeMeta.inputs` / `outputs`. Most nodes have one input
  `in` and one output `out`; `logic.if` has outputs `true` / `false`; loop nodes have `item` (the
  body) and `done`. An `Edge` names `source` + `source_port` and `target` + `target_port`.
- Triggers are nodes with `behavior: "trigger"` and no inputs. There is no separate trigger list.
- A node's `config` holds one value per `ConfigField.key`. Missing keys fall back to
  `ConfigField.default`. A field with `show_when` is only shown (and only required) while the
  named field has one of the listed values.
- String config values may contain `{{ ... }}` templates (see
  [`crates/core/src/expr.rs`](../crates/core/src/expr.rs) for the language). Available names:
  `nodes.<id>.output`, `vars.<name>`, `trigger`, `input`, `workflow`, `execution`, and inside a
  loop body `item` and `index`. `expression` fields hold a bare expression, with or without the
  braces.

## Regenerating the bindings

The bindings are generated by a Rust test, which also fails when the committed files are stale —
so `cargo test --workspace` (and CI) catches a forgotten regeneration.

```sh
DAS_UPDATE_BINDINGS=1 cargo test -p desktop-automation-studio bindings
```

To expose a new type: derive `ts_rs::TS` on it, add it to the list in
[`src-tauri/src/bindings.rs`](../src-tauri/src/bindings.rs) if it is not reachable from a type
already listed, and regenerate. `i64` / `u64` are exported as `number`.
