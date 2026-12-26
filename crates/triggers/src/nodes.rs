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

/// What the safety limit of a trigger does when it is reached.
enum Safety {
    /// Further runs wait their turn (folder watches).
    Slows(u32),
    /// The trigger is switched off (hotkeys, app triggers).
    SwitchesOff(u32),
    /// No limit: the trigger's rate is its own setting (schedules).
    None,
}

/// The guard-rail fields every trigger has, appended after its own fields.
fn guarded(meta: NodeMeta, default_overlap: &str, safety: Safety) -> NodeMeta {
    let meta = meta.field(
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
    );
    let (label, default, description) = match safety {
        Safety::None => return meta,
        Safety::Slows(default) => (
            "Most runs per minute",
            default,
            "When more files than this arrive within a minute, the rest wait their turn; none \
             is lost and the trigger stays on. This keeps a flood of files, or a workflow that \
             keeps making files for itself, from taking over the computer. 0 means no limit.",
        ),
        Safety::SwitchesOff(default) => (
            "Safety limit (runs per minute)",
            default,
            "If the trigger fires more often than this it is switched off with an error, which \
             stops a workflow that keeps triggering itself. 0 turns this protection off.",
        ),
    };
    meta.field(
        ConfigField::number("rate_limit", label)
            .integer()
            .range(Some(0.0), Some(100_000.0))
            .default(default)
            .description(description),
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
        .output_field("folder", "string", "The watched folder.")
        .output_field(
            "size",
            "number",
            "Size of the file in bytes; null for a removed file.",
        );
    // Every file is its own event: running in parallel (up to the global limit) loses none.
    guarded(meta, "parallel", Safety::Slows(600))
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
                     An optional sixth field in front gives seconds.",
                )
                .show_when("mode", &[json!("cron")]),
        )
        .field(
            ConfigField::boolean("catch_up", "Run once after a missed time")
                .default(true)
                .description(
                    "When a run was missed because the computer was off or asleep, or the \
                     application was not running, run once as soon as possible. However many \
                     runs were missed, only one is made up for. Off: missed runs are skipped.",
                ),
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
    guarded(meta, "skip", Safety::None)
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
        )
        .output_field(
            "pressed_time",
            "string",
            "When it was pressed, as local ISO 8601 text.",
        );
    guarded(meta, "skip", Safety::SwitchesOff(60))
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
        )
        .output_field(
            "detected_time",
            "string",
            "When the change was noticed, as local ISO 8601 text.",
        );
    guarded(meta, "skip", Safety::SwitchesOff(60))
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
            let has = |key: &str| meta.config.iter().any(|field| field.key == key);
            assert!(has("overlap"), "{id}.overlap");
            // A schedule's rate is its own setting; it has no safety limit to trip.
            assert_eq!(has("rate_limit"), id != SCHEDULE, "{id}.rate_limit");
            assert_eq!(has("catch_up"), id == SCHEDULE, "{id}.catch_up");
            for field in &meta.config {
                assert!(!field.label.is_empty(), "{id}.{} has a label", field.key);
            }
        }
    }

    /// The form shows the same defaults the manager applies when a setting is left out.
    #[test]
    fn the_defaults_in_the_form_are_the_defaults_that_apply() {
        let mut registry = NodeRegistry::with_builtins();
        register(&mut registry);
        let default_of = |id: &str, key: &str| {
            let meta = registry.meta(id).expect("registered");
            let field = meta.config.iter().find(|field| field.key == key);
            field.expect("has the field").default.clone()
        };
        assert_eq!(default_of(FILE_WATCH, "rate_limit"), crate::spec::FILE_RATE);
        assert_eq!(default_of(HOTKEY, "rate_limit"), crate::spec::TRIP_RATE);
        assert_eq!(
            default_of(APP_LAUNCHED, "rate_limit"),
            crate::spec::TRIP_RATE
        );
        assert_eq!(default_of(FILE_WATCH, "overlap"), "parallel");
        assert_eq!(default_of(SCHEDULE, "catch_up"), true);
    }
}
