# Templates

Built-in workflow templates. Each `*.json` file is a workflow document (the same format the editor
saves: `name`, `description`, `nodes`, `edges`, `variables`) plus a `category` label. The file
name without `.json` is the template id.

The files are compiled into the binary (`src-tauri/src/library/templates.rs`), so keep them small.
To add one:

1. Add `templates/<id>.json`. Give every node a `position` and exactly one trigger node, and say
   in the description which trigger the workflow is meant for (`Trigger: ...`). Most templates
   start with `trigger.manual`; one built around a real trigger (`trigger.file_watch`,
   `trigger.schedule`, `trigger.hotkey`, `trigger.app_launched`, see `docs/TRIGGERS.md`) must also be
   listed in `TRIGGER_TEMPLATES` in `src-tauri/src/library/tests.rs`. Use `/path/to/...` for folders
   the user has to set.
2. Add `<id>` to the `TEMPLATES` list in `src-tauri/src/library/templates.rs`.
3. Run `cargo test -p desktop-automation-studio templates`. The tests fail when a file is not
   listed, does not parse, or does not validate against the real node registry.

Templates must not contain an `id` or `enabled`: using a template always creates a new, disabled
workflow.
