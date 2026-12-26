//! Workflow triggers: folder watch, schedule, global hotkey and app launch, plus the guard rails
//! that keep triggered runs bounded.
//!
//! A trigger is a node with `behavior: trigger`; its `config` is the trigger's configuration.
//! [`register`] adds the trigger node types to the registry, so the palette and the config forms
//! show them. [`TriggerManager`] is the part that detects events: give it the enabled workflows
//! and it starts and stops the watchers their trigger nodes need, and starts a run through a
//! [`Launcher`] when one fires.
//!
//! Everything is event-driven. With no enabled trigger the manager holds no watcher, no timer and
//! no thread; it only waits on its command channel.
//!
//! - Folder watches use OS file events ([`notify`]).
//! - All schedules share one timer that sleeps until the next due time.
//! - Global hotkeys are registered through a [`HotkeyBackend`] the shell provides.
//! - The app-launch trigger compares the process list every few seconds, and only while an
//!   enabled workflow uses it (see [`apps`] for why and what it costs).

pub mod apps;
mod clock;
pub mod files;
pub mod gate;
mod manager;
mod nodes;
mod pattern;
pub mod schedule;
mod spec;

pub use clock::{Clock, Reading, SystemClock};
pub use gate::{Limits, Overlap};
pub use manager::{
    DEFAULT_ROOT_CHECK, EngineLauncher, Fire, HotkeyBackend, Launcher, MARK_MIN_GAP,
    ManagerOptions, RunFuture, ScheduleMark, ScheduleMemory, TriggerManager, TriggerState,
    TriggerStatus,
};
pub use nodes::{APP_LAUNCHED, FILE_WATCH, HOTKEY, SCHEDULE, register};
pub use pattern::NamePattern;
pub use spec::{normalize_accelerator, validate_workflow};

/// Identifies one trigger node: the workflow and the node inside it.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct TriggerKey {
    pub workflow_id: String,
    pub node_id: String,
}

impl TriggerKey {
    pub fn new(workflow_id: &str, node_id: &str) -> Self {
        Self {
            workflow_id: workflow_id.to_owned(),
            node_id: node_id.to_owned(),
        }
    }
}
