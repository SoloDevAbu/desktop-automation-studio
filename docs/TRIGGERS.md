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
| `path` | — (required) | Folder to watch. If it does not exist the trigger reports `error` and starts watching by itself once the folder is there. |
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
| `size` | number \| null | Size in bytes when the file was looked at; null for `removed`. A browser that creates the final file name empty while it downloads (Firefox) fires with `size` 0 first and again when the download has replaced it. |

Only files fire, not folders. With `recursive`, a folder that is moved or copied into the watched
folder is read once (at most 20 000 entries, 32 levels deep, links not followed) and every
matching file in it fires as `created`: moving a folder is a single event for the folder and none
for its files.

**When the watched folder disappears** (deleted, renamed, a drive unplugged) the trigger goes to
`error` with a message that says so, and comes back by itself when a folder is there again under
that path. Not every operating system reports the loss, so besides reacting to the event the
watched folders are looked at every 30 s (one `stat` each, only while a folder watch is armed);
the same timer looks for a folder that is missing. Saving the workflow or resuming from a pause
tries at once. A folder that was replaced by another one of the same name is watched afresh.

On macOS the system repeats a file's earlier events with its later ones, and reading a file
(copying it, for one) counts as a later event. A file that was already reported as new and is
reported as new again is therefore looked at: if its size and modification time are what they
were, nothing happened; if they changed, it counts as `modified`. Without this, a workflow that
copies the file it was started for would be started for it again, without end. A file that
exists for less than the quiet time can still be reported as `removed` without a `created`.

### `trigger.schedule` — Schedule

| Setting | Default | Meaning |
|---|---|---|
| `mode` | `interval` | `interval` or `cron`. |
| `every`, `unit` | `5`, `minutes` | For `interval`: every N `seconds`, `minutes` or `hours`, counted from when the trigger was armed. |
| `cron` | — (required for `cron`) | `minute hour day-of-month month day-of-week`, with an optional seconds field in front, in the computer's local time. |
| `catch_up` | `true` | Run once after a missed time (see below). `false`: missed runs are skipped. |

All schedules share one timer that sleeps until the next due time (and wakes at least once a
minute to notice a changed clock or a resume from sleep).

**Missed runs.** A run is missed when its time passes while the computer is asleep or off, or the
application is not running.

- With `catch_up` (the default) the schedule runs **once** as soon as it can — on waking, or when
  the application starts — however many times were missed, and continues from then: an interval
  counts a full period from that run, a cron schedule goes on to its next time. Nothing is ever
  replayed more than once. `scheduled_at` of that run is the first time that was missed.
- For this to work across restarts, the time a schedule last ran (or was first armed) is kept in
  the database (`settings` table, key `trigger.last_run.<workflow id>/<node id>`), but only for
  schedules whose next run is at least a minute away. When the application starts, a schedule
  whose time has passed since then runs once; otherwise it waits for what is left of its period.
  So "every 24 hours" runs daily on a computer that is switched on for a few hours a day, instead
  of starting to count from zero at every start. The mark belongs to the schedule's settings
  (changing the interval or the expression starts afresh) and is removed when the workflow is
  disabled or deleted.
- Without `catch_up`, a run that is more than 90 s late is dropped and counted in `skipped`, and
  the schedule continues from now.
- Pausing all automations is not a missed run: a schedule starts counting afresh on resume.

If the clock is moved back, due times are computed again from the new time. On a daylight-saving change, a fixed time that does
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
state with a message; nothing panics. Payload: `shortcut`, `pressed_at` (ms since 1970) and
`pressed_time` (the same moment as local ISO 8601 text, e.g. `2026-03-14T09:30:00+01:00`).

### `trigger.app_launched` — App started or closed

| Setting | Default | Meaning |
|---|---|---|
| `process` | — (required) | Process name without a path, e.g. `notepad.exe`. Case and a trailing `.exe` are ignored. |
| `event` | `started` | `started`: the first process with this name appears. `exited`: the last one is gone. |

There is no portable event for this, so the process list is compared every 3 s — only while an
enabled workflow uses this trigger; otherwise nothing polls. One look costs a few milliseconds of
CPU on a typical desktop and no memory between looks. Programs already running when the trigger
is armed do not fire. Payload: `name`, `event`, `count`, `detected_at` (ms since 1970) and
`detected_time` (the same moment as local ISO 8601 text).

## Guard rails

| Setting | On | Default | Meaning |
|---|---|---|---|
| `overlap` | every trigger | `skip` (`parallel` for folder watches) | What happens when the trigger fires while its previous run is still going: `skip` drops the event, `queue` runs once more afterwards (one waiting run at most), `parallel` starts another run. |
| `rate_limit` | folder watch | `600` per minute | **Slows down, never switches off.** At most this many runs start per minute; files beyond that wait their turn and all of them are processed. `0`: no limit. |
| `rate_limit` | hotkey, app trigger | `60` per minute | **Switches off.** More fires than this within 60 s put the trigger in `error` ("looks like a loop"). `0`: no limit. |

A schedule has no `rate_limit`: how often it runs is its own setting, so "every second" simply
runs every second (a value left in an older workflow file is ignored).

Folder watches default to `parallel` because every file is its own event and `skip` would lose
files that arrive together. A folder watch is never switched off for being busy: 500 files
dropped in at once all run (four at a time), and 5 000 run over a little more than eight minutes.

On top of that:

- **Concurrency.** At most 4 triggered runs are in progress at once, whatever started them; more
  wait in line, oldest first (up to 100 000, beyond which events are dropped and counted in
  `skipped`). Hotkeys do not stand in that line: they have 4 slots of their own, so a key press
  starts at once even when four long runs of other workflows are going. Manual runs are not
  counted anywhere.
- **Waiting has an age limit.** A run that could not start in time is dropped, counted in
  `skipped` and reported in the trigger's `message`, instead of starting when it no longer
  makes sense: a hotkey after **10 s**, a scheduled or app-triggered run after **5 minutes**.
  Files have no limit; every file is processed however long the line is.
- **Self-triggering is stopped, on evidence.** When a run ends, the paths its steps report as
  their result are noted (the `path` output of steps that write: copy, move, rename, write,
  convert, extract, …; not the file that started the run and not files that were only read). A
  folder watch that fires for one of those paths, for a file that appeared while that run was
  going or within 2 s of its end, was started by its own workflow. 20 such generations in a row
  switch the trigger off with an error that says so — typically a workflow that writes into the
  folder it watches. Files that merely arrive while runs are going are never counted, so a
  program that drops a file every second for hours is not mistaken for a loop. A loop the steps
  do not report (a script that writes files on its own) cannot be recognised this way; the
  folder watch's `rate_limit` keeps it slow, and the workflow list shows it running.

A trigger that was switched off stays in the `error` state until its workflow is saved, disabled
and enabled, or the application restarts.

## Seeing what triggers are doing

The workflow list shows one line per enabled workflow with armed triggers: *Trigger active* (with
the next run of a schedule), *Trigger paused*, or *Trigger problem* with the message. In the
editor, the settings panel of a trigger step shows the same for that step, plus when it last ran
and how many runs it started and skipped. Both are loaded with `list_trigger_status` and follow
the `trigger-status` event ([IPC.md](IPC.md#background)).

## Lifecycle

- Triggers of **enabled** workflows are armed at startup and follow `save_workflow`,
  `set_workflow_enabled` and `delete_workflow` one workflow at a time; untouched triggers keep
  running. A trigger that cannot be armed does not fail the save: it reports `error`.
- **Pause all** stops every trigger from watching; nothing is caught up on afterwards.
- Closing the window destroys it, webview included, and the process stays in the tray with the
  triggers armed (setting *close to tray*, on by default; off means closing quits). Opening the
  window again creates a new one.
- `--background` starts without a window; launch at login uses it.
- Starting the application a second time shows the window of the running one.
- Quit (tray menu) stops the triggers, cancels running executions, waits up to 3 s for them to
  be written to history and exits.

The tray menu: Open, Pause all / Resume, "Run now" for up to 8 enabled workflows, Quit. Left
click opens the window; the tooltip summarises the trigger states.

Close to tray and the pause are kept in the database (`settings` table, key `background`; the
`trigger.last_run.*` keys next to it belong to schedules, see above);
launch at login is read from the operating system. The Settings page has a switch for each.
