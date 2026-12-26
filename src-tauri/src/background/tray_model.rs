//! What the tray shows, worked out without touching the tray itself.

use das_triggers::{TriggerState, TriggerStatus};

/// Enabled workflows listed in the tray menu with a "Run now" entry.
pub const MAX_TRAY_WORKFLOWS: usize = 8;

const APP_NAME: &str = "Desktop Automation Studio";

/// The content of the tray icon's tooltip and menu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrayModel {
    pub tooltip: String,
    pub paused: bool,
    /// `(workflow id, name)` of the enabled workflows shown, at most [`MAX_TRAY_WORKFLOWS`].
    pub workflows: Vec<(String, String)>,
    /// Enabled workflows that did not fit.
    pub hidden: usize,
}

fn plural(count: usize, one: &str, many: &str) -> String {
    format!("{count} {}", if count == 1 { one } else { many })
}

/// Builds the model from the enabled workflows (most recently edited first) and the trigger
/// statuses.
pub fn tray_model(
    enabled: &[(String, String)],
    status: &[TriggerStatus],
    paused: bool,
) -> TrayModel {
    let active = status
        .iter()
        .filter(|trigger| trigger.state == TriggerState::Active)
        .count();
    let errors = status
        .iter()
        .filter(|trigger| trigger.state == TriggerState::Error)
        .count();
    let mut summary = if paused {
        "Automations paused".to_owned()
    } else if active == 0 {
        "No active triggers".to_owned()
    } else {
        format!("{} active", plural(active, "trigger", "triggers"))
    };
    if errors > 0 {
        summary.push_str(&format!(", {} with a problem", errors));
    }
    TrayModel {
        tooltip: format!("{APP_NAME}\n{summary}"),
        paused,
        workflows: enabled.iter().take(MAX_TRAY_WORKFLOWS).cloned().collect(),
        hidden: enabled.len().saturating_sub(MAX_TRAY_WORKFLOWS),
    }
}

/// What a tray menu entry does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MenuAction {
    Open,
    TogglePause,
    /// Run the workflow with this id now.
    Run(String),
    Quit,
}

impl MenuAction {
    /// The menu item id for this action.
    pub fn id(&self) -> String {
        match self {
            Self::Open => "open".to_owned(),
            Self::TogglePause => "pause".to_owned(),
            Self::Run(workflow_id) => format!("run:{workflow_id}"),
            Self::Quit => "quit".to_owned(),
        }
    }

    pub fn parse(id: &str) -> Option<Self> {
        match id {
            "open" => Some(Self::Open),
            "pause" => Some(Self::TogglePause),
            "quit" => Some(Self::Quit),
            _ => id
                .strip_prefix("run:")
                .map(|workflow| Self::Run(workflow.to_owned())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn status(state: TriggerState) -> TriggerStatus {
        TriggerStatus {
            workflow_id: "wf".into(),
            node_id: "n".into(),
            type_id: "trigger.schedule".into(),
            state,
            message: None,
            next_run_at: None,
            last_fired_at: None,
            fired: 0,
            skipped: 0,
        }
    }

    #[test]
    fn tooltip_summarises_the_triggers() {
        let none = tray_model(&[], &[], false);
        assert_eq!(
            none.tooltip,
            "Desktop Automation Studio\nNo active triggers"
        );

        let mixed = [
            status(TriggerState::Active),
            status(TriggerState::Active),
            status(TriggerState::Error),
        ];
        assert_eq!(
            tray_model(&[], &mixed, false).tooltip,
            "Desktop Automation Studio\n2 triggers active, 1 with a problem"
        );
        assert!(
            tray_model(&[], &[status(TriggerState::Active)], false)
                .tooltip
                .ends_with("1 trigger active")
        );

        let paused = tray_model(&[], &[status(TriggerState::Paused)], true);
        assert!(paused.paused);
        assert!(paused.tooltip.ends_with("Automations paused"));
    }

    #[test]
    fn only_a_short_list_of_workflows_is_shown() {
        let enabled: Vec<(String, String)> = (0..11)
            .map(|n| (format!("id{n}"), format!("Workflow {n}")))
            .collect();
        let model = tray_model(&enabled, &[], false);
        assert_eq!(model.workflows.len(), MAX_TRAY_WORKFLOWS);
        assert_eq!(
            model.workflows[0],
            ("id0".to_owned(), "Workflow 0".to_owned())
        );
        assert_eq!(model.hidden, 3);
        assert_eq!(tray_model(&enabled[..2], &[], false).hidden, 0);
    }

    #[test]
    fn menu_ids_round_trip() {
        for action in [
            MenuAction::Open,
            MenuAction::TogglePause,
            MenuAction::Quit,
            MenuAction::Run("wf:1".into()),
        ] {
            assert_eq!(MenuAction::parse(&action.id()), Some(action));
        }
        assert_eq!(MenuAction::parse("something"), None);
    }
}
