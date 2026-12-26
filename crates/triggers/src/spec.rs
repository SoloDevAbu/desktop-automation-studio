//! Turns a trigger node's `config` into a typed specification.
//!
//! Trigger settings are read when a workflow is armed, outside any execution, so `{{ ... }}`
//! templates cannot be evaluated here and are rejected.

use std::path::PathBuf;
use std::time::Duration;

use das_core::{IssueCode, ValidationIssue, Workflow};
use serde_json::{Map, Value};

use crate::apps::{AppEvent, AppSpec};
use crate::files::FileSpec;
use crate::gate::{Guard, Overlap};
use crate::nodes::{APP_LAUNCHED, FILE_WATCH, HOTKEY, SCHEDULE};
use crate::pattern::NamePattern;
use crate::schedule::Plan;

/// What one trigger node asks for.
#[derive(Debug, Clone)]
pub(crate) enum Spec {
    File(FileSpec),
    Schedule(Plan),
    /// A normalized accelerator, see [`normalize_accelerator`].
    Hotkey(String),
    App(AppSpec),
}

#[derive(Debug, Clone)]
pub(crate) struct Parsed {
    pub spec: Spec,
    pub guard: Guard,
}

/// A setting that cannot be used.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ConfigError {
    pub field: &'static str,
    /// True when the field is simply empty.
    pub missing: bool,
    pub message: String,
}

impl ConfigError {
    fn invalid(field: &'static str, message: impl Into<String>) -> Self {
        Self {
            field,
            missing: false,
            message: message.into(),
        }
    }

    fn missing(field: &'static str, label: &str) -> Self {
        Self {
            field,
            missing: true,
            message: format!("{label} is required"),
        }
    }
}

/// Whether `type_id` is one of the trigger types this crate detects.
pub(crate) fn is_ours(type_id: &str) -> bool {
    matches!(type_id, FILE_WATCH | SCHEDULE | HOTKEY | APP_LAUNCHED)
}

fn text(config: &Map<String, Value>, field: &'static str) -> Result<String, ConfigError> {
    let value = match config.get(field) {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(text)) => text.trim().to_owned(),
        Some(Value::Number(number)) => number.to_string(),
        Some(Value::Bool(flag)) => flag.to_string(),
        Some(_) => return Err(ConfigError::invalid(field, "expected text")),
    };
    if value.contains("{{") {
        return Err(ConfigError::invalid(
            field,
            "expressions cannot be used in trigger settings",
        ));
    }
    Ok(value)
}

fn flag(
    config: &Map<String, Value>,
    field: &'static str,
    default: bool,
) -> Result<bool, ConfigError> {
    match config.get(field) {
        None | Some(Value::Null) => Ok(default),
        Some(Value::Bool(flag)) => Ok(*flag),
        Some(Value::String(text)) if text.trim().eq_ignore_ascii_case("true") => Ok(true),
        Some(Value::String(text)) if text.trim().eq_ignore_ascii_case("false") => Ok(false),
        Some(Value::String(text)) if text.trim().is_empty() => Ok(default),
        Some(_) => Err(ConfigError::invalid(field, "expected true or false")),
    }
}

fn integer(
    config: &Map<String, Value>,
    field: &'static str,
    default: u64,
    range: std::ops::RangeInclusive<u64>,
) -> Result<u64, ConfigError> {
    let number = match config.get(field) {
        None | Some(Value::Null) => return Ok(default),
        Some(Value::Number(number)) => number.as_f64(),
        Some(Value::String(text)) if text.trim().is_empty() => return Ok(default),
        Some(Value::String(text)) => text.trim().parse::<f64>().ok(),
        Some(_) => None,
    };
    match number {
        Some(n) if n.fract() == 0.0 && n >= *range.start() as f64 && n <= *range.end() as f64 => {
            Ok(n as u64)
        }
        _ => Err(ConfigError::invalid(
            field,
            format!(
                "expected a whole number from {} to {}",
                range.start(),
                range.end()
            ),
        )),
    }
}

fn guard(
    config: &Map<String, Value>,
    default_overlap: Overlap,
    default_rate: u64,
) -> Result<Guard, ConfigError> {
    let overlap = match text(config, "overlap")?.as_str() {
        "" => default_overlap,
        "skip" => Overlap::Skip,
        "queue" => Overlap::Queue,
        "parallel" => Overlap::Parallel,
        other => {
            return Err(ConfigError::invalid(
                "overlap",
                format!("`{other}` is not one of skip, queue, parallel"),
            ));
        }
    };
    let rate_limit = integer(config, "rate_limit", default_rate, 0..=100_000)?;
    Ok(Guard {
        overlap,
        rate_limit: u32::try_from(rate_limit).unwrap_or(u32::MAX),
    })
}

/// Parses the config of a trigger node of type `type_id`. `None` for types this crate does not
/// detect (such as `trigger.manual`).
pub(crate) fn parse(
    type_id: &str,
    config: &Map<String, Value>,
) -> Option<Result<Parsed, ConfigError>> {
    let parsed = match type_id {
        FILE_WATCH => file(config),
        SCHEDULE => schedule(config),
        HOTKEY => hotkey(config),
        APP_LAUNCHED => app(config),
        _ => return None,
    };
    Some(parsed)
}

fn file(config: &Map<String, Value>) -> Result<Parsed, ConfigError> {
    let path = text(config, "path")?;
    if path.is_empty() {
        return Err(ConfigError::missing("path", "Folder"));
    }
    let spec = FileSpec {
        folder: PathBuf::from(path),
        recursive: flag(config, "recursive", false)?,
        on_created: flag(config, "on_created", true)?,
        on_renamed: flag(config, "on_renamed", true)?,
        on_modified: flag(config, "on_modified", false)?,
        on_removed: flag(config, "on_removed", false)?,
        pattern: NamePattern::parse(&text(config, "pattern")?),
        debounce: Duration::from_millis(integer(config, "debounce_ms", 500, 0..=600_000)?),
        wait_stable: flag(config, "wait_stable", true)?,
    };
    if !(spec.on_created || spec.on_renamed || spec.on_modified || spec.on_removed) {
        return Err(ConfigError::invalid(
            "on_created",
            "choose at least one kind of change to react to",
        ));
    }
    Ok(Parsed {
        spec: Spec::File(spec),
        guard: guard(config, Overlap::Parallel, 120)?,
    })
}

fn schedule(config: &Map<String, Value>) -> Result<Parsed, ConfigError> {
    let plan = match text(config, "mode")?.as_str() {
        "" | "interval" => {
            let every = integer(config, "every", 5, 1..=100_000)?;
            let unit_ms = match text(config, "unit")?.as_str() {
                "seconds" => 1_000,
                "" | "minutes" => 60_000,
                "hours" => 3_600_000,
                other => {
                    return Err(ConfigError::invalid(
                        "unit",
                        format!("`{other}` is not one of seconds, minutes, hours"),
                    ));
                }
            };
            Plan::every_ms(i64::try_from(every * unit_ms).unwrap_or(i64::MAX))
        }
        "cron" => {
            let expression = text(config, "cron")?;
            if expression.is_empty() {
                return Err(ConfigError::missing("cron", "Cron expression"));
            }
            Plan::cron(&expression).map_err(|message| ConfigError::invalid("cron", message))?
        }
        other => {
            return Err(ConfigError::invalid(
                "mode",
                format!("`{other}` is not one of interval, cron"),
            ));
        }
    };
    Ok(Parsed {
        spec: Spec::Schedule(plan),
        guard: guard(config, Overlap::Skip, 60)?,
    })
}

fn hotkey(config: &Map<String, Value>) -> Result<Parsed, ConfigError> {
    let shortcut = text(config, "shortcut")?;
    if shortcut.is_empty() {
        return Err(ConfigError::missing("shortcut", "Shortcut"));
    }
    let accelerator = normalize_accelerator(&shortcut)
        .map_err(|message| ConfigError::invalid("shortcut", message))?;
    Ok(Parsed {
        spec: Spec::Hotkey(accelerator),
        guard: guard(config, Overlap::Skip, 60)?,
    })
}

fn app(config: &Map<String, Value>) -> Result<Parsed, ConfigError> {
    let process = text(config, "process")?;
    if process.is_empty() {
        return Err(ConfigError::missing("process", "Program name"));
    }
    if process.contains(['/', '\\']) {
        return Err(ConfigError::invalid(
            "process",
            "give the program's name only, without a folder",
        ));
    }
    let event = match text(config, "event")?.as_str() {
        "" | "started" => AppEvent::Started,
        "exited" => AppEvent::Exited,
        other => {
            return Err(ConfigError::invalid(
                "event",
                format!("`{other}` is not one of started, exited"),
            ));
        }
    };
    Ok(Parsed {
        spec: Spec::App(AppSpec::new(&process, event)),
        guard: guard(config, Overlap::Skip, 60)?,
    })
}

const MODIFIERS: &[&str] = &[
    "ctrl",
    "control",
    "alt",
    "option",
    "shift",
    "super",
    "cmd",
    "command",
    "meta",
    "win",
    "cmdorctrl",
    "cmdorcontrol",
    "commandorcontrol",
    "commandorctrl",
];

/// Brings a shortcut such as `Ctrl + Alt+K` into the canonical form `ctrl+alt+k`, so two
/// spellings of one shortcut are recognised as the same. Checks the shape only (modifiers, then
/// exactly one key); whether the key exists is decided by the [`crate::HotkeyBackend`].
pub fn normalize_accelerator(text: &str) -> Result<String, String> {
    let parts: Vec<String> = text
        .split('+')
        .map(|part| part.trim().to_lowercase())
        .collect();
    // "Ctrl++" style input (the plus key itself) is written as `Ctrl+Plus`.
    if parts.iter().any(String::is_empty) {
        return Err(format!(
            "`{text}` is not a shortcut; write it like Ctrl+Alt+K"
        ));
    }
    let (key, modifiers) = parts.split_last().expect("split yields at least one part");
    if MODIFIERS.contains(&key.as_str()) {
        return Err(format!("`{text}` needs a key after the modifiers"));
    }
    if let Some(wrong) = modifiers.iter().find(|m| !MODIFIERS.contains(&m.as_str())) {
        return Err(format!(
            "`{wrong}` is not a modifier; a shortcut has modifiers and one key, like Ctrl+Alt+K"
        ));
    }
    Ok(parts.join("+"))
}

/// Checks the settings of every enabled trigger node this crate detects. The result uses the
/// same issue type as the engine's validation, so an editor can show both together.
pub fn validate_workflow(workflow: &Workflow) -> Vec<ValidationIssue> {
    workflow
        .nodes
        .iter()
        .filter(|node| !node.disabled)
        .filter_map(|node| match parse(&node.type_id, &node.config)? {
            Ok(_) => None,
            Err(err) => Some(ValidationIssue {
                code: if err.missing {
                    IssueCode::MissingConfig
                } else {
                    IssueCode::InvalidConfig
                },
                message: err.message,
                node_id: Some(node.id.clone()),
                edge_id: None,
                field: Some(err.field.to_owned()),
            }),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use das_core::NodeInstance;
    use serde_json::json;

    fn config(value: Value) -> Map<String, Value> {
        value.as_object().expect("object").clone()
    }

    fn parsed(type_id: &str, value: Value) -> Result<Parsed, ConfigError> {
        parse(type_id, &config(value)).expect("known type")
    }

    #[test]
    fn unknown_types_are_not_ours() {
        assert!(parse("trigger.manual", &Map::new()).is_none());
        assert!(!is_ours("files.copy"));
        assert!(is_ours(SCHEDULE));
    }

    #[test]
    fn file_watch_defaults_and_overrides() {
        let Spec::File(spec) = parsed(FILE_WATCH, json!({"path": " C:/in "})).unwrap().spec else {
            panic!("file spec");
        };
        assert_eq!(spec.folder, PathBuf::from("C:/in"));
        assert!(spec.on_created && spec.on_renamed && !spec.on_modified && !spec.on_removed);
        assert!(spec.wait_stable && !spec.recursive);
        assert_eq!(spec.debounce, Duration::from_millis(500));

        let parsed = parsed(
            FILE_WATCH,
            json!({"path": "/in", "recursive": "true", "debounce_ms": "50", "overlap": "queue",
                   "rate_limit": 0, "pattern": "*.png"}),
        )
        .unwrap();
        assert_eq!(
            parsed.guard,
            Guard {
                overlap: Overlap::Queue,
                rate_limit: 0
            }
        );
        let Spec::File(spec) = parsed.spec else {
            panic!("file spec")
        };
        assert!(spec.recursive);
        assert_eq!(spec.debounce, Duration::from_millis(50));
        assert!(spec.pattern.matches("a.PNG") && !spec.pattern.matches("a.jpg"));
    }

    #[test]
    fn file_watch_rejects_bad_settings() {
        let err = parsed(FILE_WATCH, json!({})).unwrap_err();
        assert!(err.missing && err.field == "path");
        let err = parsed(FILE_WATCH, json!({"path": "{{ vars.dir }}"})).unwrap_err();
        assert!(err.message.contains("expressions"));
        let err = parsed(
            FILE_WATCH,
            json!({"path": "/in", "on_created": false, "on_renamed": false}),
        )
        .unwrap_err();
        assert!(err.message.contains("at least one"));
        let err = parsed(FILE_WATCH, json!({"path": "/in", "debounce_ms": -1})).unwrap_err();
        assert_eq!(err.field, "debounce_ms");
    }

    #[test]
    fn schedule_modes() {
        let Spec::Schedule(plan) = parsed(SCHEDULE, json!({})).unwrap().spec else {
            panic!("schedule");
        };
        assert_eq!(plan.interval_ms(), Some(300_000));
        let Spec::Schedule(plan) = parsed(SCHEDULE, json!({"every": 2, "unit": "hours"}))
            .unwrap()
            .spec
        else {
            panic!("schedule");
        };
        assert_eq!(plan.interval_ms(), Some(7_200_000));
        assert!(parsed(SCHEDULE, json!({"mode": "cron", "cron": "0 9 * * 1-5"})).is_ok());

        let err = parsed(SCHEDULE, json!({"mode": "cron"})).unwrap_err();
        assert!(err.missing && err.field == "cron");
        let err = parsed(SCHEDULE, json!({"mode": "cron", "cron": "every day"})).unwrap_err();
        assert_eq!(err.field, "cron");
        assert!(parsed(SCHEDULE, json!({"every": 0})).is_err());
        assert!(parsed(SCHEDULE, json!({"every": 1.5})).is_err());
    }

    #[test]
    fn accelerators_are_normalized() {
        assert_eq!(
            normalize_accelerator(" Ctrl + Alt+K ").unwrap(),
            "ctrl+alt+k"
        );
        assert_eq!(normalize_accelerator("F9").unwrap(), "f9");
        assert!(normalize_accelerator("Ctrl+").is_err());
        assert!(normalize_accelerator("Ctrl+Alt").is_err());
        assert!(normalize_accelerator("K+Ctrl+J").is_err());
        assert!(normalize_accelerator("").is_err());
    }

    #[test]
    fn app_trigger_settings() {
        let Spec::App(spec) = parsed(APP_LAUNCHED, json!({"process": "Notepad.EXE"}))
            .unwrap()
            .spec
        else {
            panic!("app");
        };
        assert_eq!(spec.event, AppEvent::Started);
        assert!(spec.matches("notepad"));
        assert!(parsed(APP_LAUNCHED, json!({"process": "C:\\x\\a.exe"})).is_err());
        assert!(parsed(APP_LAUNCHED, json!({"process": "a", "event": "crashed"})).is_err());
    }

    #[test]
    fn validation_points_at_node_and_field() {
        let mut workflow = Workflow::new("w");
        workflow.nodes.push(NodeInstance::new("ok", SCHEDULE));
        workflow
            .nodes
            .push(NodeInstance::new("bad", HOTKEY).with("shortcut", "Ctrl+"));
        workflow.nodes.push(NodeInstance::new("empty", FILE_WATCH));
        let mut off = NodeInstance::new("off", HOTKEY);
        off.disabled = true;
        workflow.nodes.push(off);
        workflow
            .nodes
            .push(NodeInstance::new("manual", "trigger.manual"));

        let issues = validate_workflow(&workflow);
        assert_eq!(issues.len(), 2);
        assert_eq!(issues[0].node_id.as_deref(), Some("bad"));
        assert_eq!(issues[0].field.as_deref(), Some("shortcut"));
        assert_eq!(issues[0].code, IssueCode::InvalidConfig);
        assert_eq!(issues[1].node_id.as_deref(), Some("empty"));
        assert_eq!(issues[1].code, IssueCode::MissingConfig);
    }
}
