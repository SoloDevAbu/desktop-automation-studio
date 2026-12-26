//! The trigger node types: metadata only. Detection lives in the [`crate::TriggerManager`].

use das_core::{ConfigField, NodeMeta, NodeRegistry, PathMode, TriggerNode};
use serde_json::json;

/// Fires when files appear, change or disappear in a folder.
pub const FILE_WATCH: &str = "trigger.file_watch";
/// Fires on an interval or a cron expression.
pub const SCHEDULE: &str = "trigger.schedule";
/// Fires when a global keyboard shortcut is pressed.
pub const HOTKEY: &str = "trigger.hotkey";
/// Fires when a program starts or exits.
pub const APP_LAUNCHED: &str = "trigger.app_launched";

/// Registers the four trigger node types.
pub fn register(registry: &mut NodeRegistry) {
    registry.register(TriggerNode::new(file_watch()));
    registry.register(TriggerNode::new(schedule()));
    registry.register(TriggerNode::new(hotkey()));
    registry.register(TriggerNode::new(app_launched()));
}

/// The guard-rail fields every trigger has, appended after its own fields.
fn guarded(meta: NodeMeta, default_overlap: &str, default_rate: u32) -> NodeMeta {
    meta.field(
        ConfigField::select(
            "overlap",
            "If the previous run is still going",
            &[
                ("skip", "Skip this run"),
                ("queue", "Run once afterwards"),
                ("parallel", "Run in parallel"),
            ],
        )
        .default(default_overlap)
        .description(
            "What happens when this trigger fires again before its last run has finished.",
        ),
    )
    .field(
        ConfigField::number("rate_limit", "Safety limit (runs per minute)")
            .integer()
            .range(Some(0.0), Some(100_000.0))
            .default(default_rate)
            .description(
                "If the trigger fires more often than this it is switched off with an error, \
                 which stops a workflow that keeps triggering itself. 0 turns this protection off.",
            ),
    )
}

fn file_watch() -> NodeMeta {
    let meta = NodeMeta::trigger(FILE_WATCH, "Folder watch")
        .description("Starts the workflow when a file appears, changes or disappears in a folder.")
        .icon("folder-search")
        .field(
            ConfigField::path("path", "Folder", PathMode::Directory)
                .required()
                .description("The folder to watch. Expressions are not available here."),
        )
        .field(ConfigField::boolean("recursive", "Include subfolders").default(false))
        .field(ConfigField::boolean("on_created", "When a file is created").default(true))
        .field(
            ConfigField::boolean("on_renamed", "When a file is renamed")
                .default(true)
                .description(
                    "Includes downloads, which are renamed to their final name when complete.",
                ),
        )
        .field(ConfigField::boolean("on_modified", "When a file is modified").default(false))
        .field(ConfigField::boolean("on_removed", "When a file is removed").default(false))
        .field(
            ConfigField::text("pattern", "File name pattern")
                .placeholder("*.jpg;*.png")
                .description(
                    "Only files whose name matches one of these patterns. Empty means every file.",
                ),
        )
        .field(
            ConfigField::number("debounce_ms", "Quiet time (ms)")
                .integer()
                .range(Some(0.0), Some(600_000.0))
                .default(500)
                .description(
                    "Several changes to one file within this time count as a single event.",
                ),
        )
        .field(
            ConfigField::boolean("wait_stable", "Wait until the file is complete")
                .default(true)
                .description(
                    "Waits until the file has stopped growing and is no longer locked, so \
                     half-written downloads and copies do not start the workflow early.",
                ),
        )
        .output_field("path", "string", "Full path of the file.")
        .output_field("name", "string", "File name with extension.")
        .output_field("stem", "string", "File name without extension.")
        .output_field(
            "extension",
            "string",
            "Extension in lower case, without the dot.",
        )
        .output_field("parent", "string", "Folder that contains the file.")
        .output_field("event", "string", "created, renamed, modified or removed.")
        .output_field(
            "old_path",
            "string",
            "Previous path of a renamed file, when known; otherwise null.",
        )
        .output_field("folder", "string", "The watched folder.");
    // Every file is its own event: running in parallel (up to the global limit) loses none.
    guarded(meta, "parallel", 120)
}

fn schedule() -> NodeMeta {
    let meta = NodeMeta::trigger(SCHEDULE, "Schedule")
        .description(
            "Starts the workflow on a fixed interval or at times given by a cron expression.",
        )
        .icon("clock")
        .field(
            ConfigField::select(
                "mode",
                "Repeat",
                &[("interval", "Every ..."), ("cron", "Cron expression")],
            )
            .default("interval"),
        )
        .field(
            ConfigField::number("every", "Every")
                .integer()
                .range(Some(1.0), Some(100_000.0))
                .default(5)
                .show_when("mode", &[json!("interval")]),
        )
        .field(
            ConfigField::select(
                "unit",
                "Unit",
                &[
                    ("seconds", "Seconds"),
                    ("minutes", "Minutes"),
                    ("hours", "Hours"),
                ],
            )
            .default("minutes")
            .show_when("mode", &[json!("interval")]),
        )
        .field(
            ConfigField::text("cron", "Cron expression")
                .required()
                .placeholder("0 9 * * 1-5")
                .description(
                    "minute hour day-of-month month day-of-week, in this computer's local time. \
                     An optional sixth field in front gives seconds. Runs missed while the \
                     computer was off or asleep are skipped.",
                )
                .show_when("mode", &[json!("cron")]),
        )
        .output_field(
            "scheduled_at",
            "number",
            "When the run was due (ms since 1970).",
        )
        .output_field(
            "fired_at",
            "number",
            "When it actually started (ms since 1970).",
        )
        .output_field(
            "scheduled_time",
            "string",
            "Due time as local ISO 8601 text.",
        )
        .output_field("fired_time", "string", "Start time as local ISO 8601 text.");
    guarded(meta, "skip", 60)
}

fn hotkey() -> NodeMeta {
    let meta = NodeMeta::trigger(HOTKEY, "Hotkey")
        .description("Starts the workflow when a keyboard shortcut is pressed, in any application.")
        .icon("keyboard")
        .field(
            ConfigField::text("shortcut", "Shortcut")
                .required()
                .placeholder("Ctrl+Alt+K")
                .description(
                    "Modifiers (Ctrl, Alt, Shift, Super, CmdOrCtrl) and one key, joined with +. \
                     A shortcut another application already owns cannot be registered.",
                ),
        )
        .output_field("shortcut", "string", "The shortcut that was pressed.")
        .output_field(
            "pressed_at",
            "number",
            "When it was pressed (ms since 1970).",
        );
    guarded(meta, "skip", 60)
}

fn app_launched() -> NodeMeta {
    let meta = NodeMeta::trigger(APP_LAUNCHED, "App started or closed")
        .description("Starts the workflow when a program starts running or when it exits.")
        .icon("app-window")
        .field(
            ConfigField::text("process", "Program name")
                .required()
                .placeholder("notepad.exe")
                .description(
                    "Name of the program's process, without a path. Case and a trailing .exe are \
                     ignored. The process list is checked every few seconds.",
                ),
        )
        .field(
            ConfigField::select(
                "event",
                "When it",
                &[("started", "Starts"), ("exited", "Exits")],
            )
            .default("started")
            .description(
                "Starts: the first process with this name appears. Exits: the last one is gone.",
            ),
        )
        .output_field("name", "string", "The program name that was configured.")
        .output_field("event", "string", "started or exited.")
        .output_field(
            "count",
            "number",
            "Processes with this name that are running now.",
        )
        .output_field(
            "detected_at",
            "number",
            "When the change was noticed (ms since 1970).",
        );
    guarded(meta, "skip", 60)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registers_four_trigger_types_with_guard_fields() {
        let mut registry = NodeRegistry::with_builtins();
        register(&mut registry);
        for id in [FILE_WATCH, SCHEDULE, HOTKEY, APP_LAUNCHED] {
            assert!(registry.is_trigger(id), "{id} is a trigger");
            let meta = registry.meta(id).expect("registered");
            assert!(meta.inputs.is_empty());
            assert!(!meta.description.is_empty() && !meta.icon.is_empty());
            assert!(!meta.output_fields.is_empty(), "{id} documents its payload");
            for key in ["overlap", "rate_limit"] {
                assert!(
                    meta.config.iter().any(|field| field.key == key),
                    "{id}.{key}"
                );
            }
            for field in &meta.config {
                assert!(!field.label.is_empty(), "{id}.{} has a label", field.key);
            }
        }
    }
}
