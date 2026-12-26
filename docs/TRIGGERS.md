# Triggers and background operation

Triggers start a workflow without anyone pressing Run. They are ordinary nodes with
`behavior: trigger` (see [NODES.md](NODES.md#special-behaviours)); what detects the events lives
in [`crates/triggers`](../crates/triggers), which has no Tauri dependency. The shell
([`src-tauri/src/background`](../src-tauri/src/background) and
[`desktop.rs`](../src-tauri/src/desktop.rs)) connects it to the engine, the store, the tray and
the window.

## Trigger types

The fired trigger node outputs its payload, which the rest of the workflow reads as
`{{ trigger.<field> }}`. Trigger settings are fixed values: `{{ }}` templates are rejected there,
because nothing has run yet when a trigger is armed.

### `trigger.file_watch` — Folder watch

Uses the operating system's file events (the `notify` crate); nothing polls.

| Setting | Default | Meaning |
|---|---|---|
| `path` | — (required) | Folder to watch. It must exist when the trigger is armed. |
| `recursive` | `false` | Include subfolders. |
| `on_created`, `on_renamed`, `on_modified`, `on_removed` | `true`, `true`, `false`, `false` | Which events fire. A download that is renamed to its final name counts as `renamed`. |
| `pattern` | empty (every file) | File name patterns separated by `;`, e.g. `*.jpg;*.png`. `*` and `?` are wildcards; case is ignored. |
| `debounce_ms` | `500` | Changes to one file within this time are one event. |
| `wait_stable` | `true` | Wait until the file has stopped growing and can be opened, so a half-written copy does not start the workflow. Gives up waiting for a locked file after 30 s and fires anyway. |

Payload:

| Field | Type | |
|---|---|---|
| `path` | string | Full path of the file. |
| `name` | string | File name with extension. |
| `stem` | string | File name without extension. |
| `extension` | string | Lower case, without the dot; empty if there is none. |
| `parent` | string | Folder that contains the file. |
| `event` | string | `created`, `renamed`, `modified` or `removed`. |
| `old_path` | string \| null | Previous path of a renamed file, when the OS reported it. |
| `folder` | string | The watched folder. |

Only files fire, not folders.

On macOS the system repeats a file's earlier events with its later ones, so a file that was
created a moment ago and is then modified can be reported as `created` once more, and a file
that exists for less than the quiet time can be reported as `removed` without a `created`.

### `trigger.schedule` — Schedule

| Setting | Default | Meaning |
|---|---|---|
| `mode` | `interval` | `interval` or `cron`. |
| `every`, `unit` | `5`, `minutes` | For `interval`: every N `seconds`, `minutes` or `hours`, counted from when the trigger was armed. |
| `cron` | — (required for `cron`) | `minute hour day-of-month month day-of-week`, with an optional seconds field in front, in the computer's local time. |

All schedules share one timer that sleeps until the next due time (and wakes at least once a
minute to notice a changed clock). Missed runs are skipped, never replayed: after the computer
was off or asleep, or the clock was moved forward, a run that is more than 90 s late is dropped
and counted in `skipped`, and the schedule continues from now. If the clock is moved back, due
times are computed again from the new time. On a daylight-saving change, a fixed time that does
not exist that day (02:30 when clocks go forward) runs at the first valid moment after it, and a
time that occurs twice runs once.

Payload: `scheduled_at` and `fired_at` (ms since 1970), `scheduled_time` and `fired_time` (the
same as local ISO 8601 text).

### `trigger.hotkey` — Hotkey

| Setting | Meaning |
|---|---|
| `shortcut` (required) | Modifiers (`Ctrl`, `Alt`, `Shift`, `Super`, `CmdOrCtrl`) and one key joined with `+`, e.g. `Ctrl+Alt+K`. |

Registered system-wide through `tauri-plugin-global-shortcut`. A shortcut that cannot be parsed,
that another application owns, or that two workflows both ask for puts the trigger in the `error`
state with a message; nothing panics. Payload: `shortcut`, `pressed_at`.

### `trigger.app_launched` — App started or closed

| Setting | Default | Meaning |
|---|---|---|
| `process` | — (required) | Process name without a path, e.g. `notepad.exe`. Case and a trailing `.exe` are ignored. |
| `event` | `started` | `started`: the first process with this name appears. `exited`: the last one is gone. |

There is no portable event for this, so the process list is compared every 3 s — only while an
enabled workflow uses this trigger; otherwise nothing polls. One look costs a few milliseconds of
CPU on a typical desktop and no memory between looks. Programs already running when the trigger
is armed do not fire. Payload: `name`, `event`, `count`, `detected_at`.

## Guard rails

Every trigger has two more settings:

| Setting | Default | Meaning |
|---|---|---|
| `overlap` | `skip` (`parallel` for folder watches) | What happens when the trigger fires while its previous run is still going: `skip` drops the event, `queue` runs once more afterwards (one waiting run at most), `parallel` starts another run. |
| `rate_limit` | `60` per minute (`120` for folder watches) | Fires above this switch the trigger off with an error. `0` turns the protection off. |

Folder watches default to `parallel` because every file is its own event and `skip` would lose
files that arrive together.

On top of that:

- At most 4 triggered runs are in progress at once, whatever started them; more wait in line (up
  to 1000, beyond which events are dropped and counted in `skipped`). Manual runs are not counted.
- Self-triggering is stopped: when the files a folder watch reports keep appearing while its own
  runs are going (or within 2 s of one ending) 20 times in a row, the trigger is switched off
  with an error that says so — typically a workflow that writes into the folder it watches.
  This check is part of `rate_limit` and is off when that is `0`.

A trigger that was switched off stays in the `error` state until its workflow is saved, disabled
and enabled, or the application restarts.

## Lifecycle

- Triggers of **enabled** workflows are armed at startup and follow `save_workflow`,
  `set_workflow_enabled` and `delete_workflow` one workflow at a time; untouched triggers keep
  running. A trigger that cannot be armed does not fail the save: it reports `error`.
- **Pause all** keeps every trigger registered but drops its events.
- Closing the window destroys it, webview included, and the process stays in the tray with the
  triggers armed (setting *close to tray*, on by default; off means closing quits). Opening the
  window again creates a new one.
- `--background` starts without a window; launch at login uses it.
- Starting the application a second time shows the window of the running one.
- Quit (tray menu) stops the triggers, cancels running executions, waits up to 3 s for them to
  be written to history and exits.

The tray menu: Open, Pause all / Resume, "Run now" for up to 8 enabled workflows, Quit. Left
click opens the window; the tooltip summarises the trigger states.

Close to tray and the pause are kept in the database (`settings` table, key `background`);
launch at login is read from the operating system. The Settings page has a switch for each.
