//! The trigger manager: one background task that owns every watcher.
//!
//! The manager is told which workflows are enabled ([`TriggerManager::replace_all`],
//! [`TriggerManager::set_workflow`], [`TriggerManager::remove_workflow`]) and keeps the watchers
//! in step: a trigger node whose settings did not change is left alone (a schedule keeps its
//! next time, a folder stays watched), everything else is disarmed and armed again.
//!
//! The task sleeps on its command channel. It only sets a timer while something is pending: the
//! next schedule, a file change in its quiet time, or the next look at the process list.

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use das_core::{Engine, ExecutionReport, TriggerInfo, Workflow};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use tokio::runtime::Handle;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, WeakUnboundedSender};
use tokio::sync::oneshot;
use ts_rs::TS;

use crate::TriggerKey;
use crate::apps::{AppWatch, ProcessLister, SystemProcesses};
use crate::clock::{Clock, SystemClock};
use crate::files::{self, Debouncer, RawKind};
use crate::gate::{Dropped, Gate, Limits, Progress, RunId, Verdict};
use crate::nodes::{APP_LAUNCHED, FILE_WATCH, HOTKEY, SCHEDULE};
use crate::schedule::{self, Missed, NextCron, Timetable};
use crate::spec::{self, Parsed, Spec};

pub use crate::gate::Fire;

/// Resolves when the run it belongs to has ended, however it ended, to the paths of the files
/// and folders the run produced (written, moved, copied, renamed, extracted, deleted). The
/// manager uses them to recognise a workflow that triggers itself: a folder watch that fires for
/// a file its own run produced. Paths the run only read do not belong here.
pub type RunFuture = Pin<Box<dyn Future<Output = Vec<String>> + Send>>;

/// Starts a run for a trigger that fired.
pub trait Launcher: Send + Sync + 'static {
    /// Starts running `workflow` for `fire` and returns a future that resolves when the run has
    /// ended. An error means no run was started; the message is shown as the trigger's status.
    fn launch(&self, workflow: &Arc<Workflow>, fire: &Fire) -> Result<RunFuture, String>;
}

impl<F> Launcher for F
where
    F: Fn(&Arc<Workflow>, &Fire) -> Result<RunFuture, String> + Send + Sync + 'static,
{
    fn launch(&self, workflow: &Arc<Workflow>, fire: &Fire) -> Result<RunFuture, String> {
        self(workflow, fire)
    }
}

/// Runs fired triggers on an [`Engine`].
pub struct EngineLauncher {
    engine: Engine,
}

impl EngineLauncher {
    pub fn new(engine: Engine) -> Self {
        Self { engine }
    }
}

impl Launcher for EngineLauncher {
    fn launch(&self, workflow: &Arc<Workflow>, fire: &Fire) -> Result<RunFuture, String> {
        let trigger = TriggerInfo::fired(&fire.type_id, &fire.key.node_id, fire.payload.clone());
        let handle = self
            .engine
            .start(Workflow::clone(workflow), trigger)
            .map_err(|err| err.to_string())?;
        let trigger_node = fire.key.node_id.clone();
        Ok(Box::pin(async move {
            produced_paths(&handle.wait().await, &trigger_node)
        }))
    }
}

/// Node types whose `path` output names something they only looked at.
const READ_ONLY_NODES: &[&str] = &[
    "files.info",
    "files.read_text",
    "files.list",
    "app.launch",
    "app.open_file",
    "app.open_url",
];
/// Most paths taken from one run; more than this many outputs are not needed to spot a loop.
const MAX_PRODUCED: usize = 2_000;

/// The paths the nodes of a finished run report as their result: a `path` field of a node's
/// output, and the `path` of each entry of a list in it (`files.organize` lists what it moved).
fn produced_paths(report: &ExecutionReport, trigger_node: &str) -> Vec<String> {
    let mut paths = Vec::new();
    let mut add = |value: Option<&Value>| {
        if let Some(Value::String(path)) = value
            && !path.is_empty()
            && paths.len() < MAX_PRODUCED
        {
            paths.push(path.clone());
        }
    };
    for node in &report.nodes {
        if node.node_id == trigger_node
            || node.node_type.starts_with("trigger.")
            || READ_ONLY_NODES.contains(&node.node_type.as_str())
        {
            continue;
        }
        let Value::Object(output) = &node.output else {
            continue;
        };
        add(output.get("path"));
        for value in output.values() {
            if let Value::Array(items) = value {
                for item in items {
                    add(item.get("path"));
                }
            }
        }
    }
    paths
}

/// What is remembered about a schedule between two lives of the application.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScheduleMark {
    /// The schedule's settings; a mark made for other settings is not used.
    pub plan: String,
    /// When the schedule last ran, or was armed if it has not run yet (ms since the epoch).
    pub at_ms: i64,
}

/// Keeps [`ScheduleMark`]s across restarts, so a schedule with a long period still runs on a
/// computer that is switched off or restarted more often than that. Implemented by the shell.
///
/// The calls are made on the manager's task and should return quickly. They are rare: a mark is
/// only kept for schedules whose next run is at least [`MARK_MIN_GAP`] away.
pub trait ScheduleMemory: Send + Sync + 'static {
    fn load(&self, key: &TriggerKey) -> Option<ScheduleMark>;
    fn save(&self, key: &TriggerKey, mark: &ScheduleMark);
    fn forget(&self, key: &TriggerKey);
}

/// Schedules that run more often than this are not worth remembering: after a restart their next
/// run is this close anyway.
pub const MARK_MIN_GAP: Duration = Duration::from_secs(60);
/// How often the watched folders are looked at to see whether they are still there, and how
/// often a folder that is missing is looked for again.
pub const DEFAULT_ROOT_CHECK: Duration = Duration::from_secs(30);

/// Registers global keyboard shortcuts with the operating system. Implemented by the shell.
///
/// When a registered shortcut is pressed, the implementation calls
/// [`TriggerManager::hotkey_pressed`] with the same accelerator text.
pub trait HotkeyBackend: Send + Sync + 'static {
    /// Registers `accelerator` (lower case, `ctrl+alt+k`). The error text is shown to the user:
    /// it should say whether the shortcut is malformed or already taken.
    fn register(&self, accelerator: &str) -> Result<(), String>;
    fn unregister(&self, accelerator: &str);
}

/// Whether a trigger is watching for its event.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum TriggerState {
    /// Armed: the workflow runs when the event happens.
    Active,
    /// All automations are paused.
    Paused,
    /// Not armed; `message` says why.
    Error,
}

/// The state of one trigger node of an enabled workflow.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct TriggerStatus {
    pub workflow_id: String,
    pub node_id: String,
    /// Node type id, e.g. `trigger.schedule`.
    pub type_id: String,
    pub state: TriggerState,
    /// Why the trigger is in the `error` state, or why its last run could not be started.
    pub message: Option<String>,
    /// Next due time of a schedule (ms since the epoch); `null` for other triggers.
    pub next_run_at: Option<i64>,
    /// When the trigger last started a run (ms since the epoch).
    pub last_fired_at: Option<i64>,
    /// Runs started since the trigger was armed.
    pub fired: u32,
    /// Events dropped since the trigger was armed: overlap policy, a full waiting line, a run
    /// that waited too long for a free slot, or a scheduled run that was missed and is set to
    /// be skipped.
    pub skipped: u32,
}

/// Settings of a [`TriggerManager`]. `Default` is what the application uses.
pub struct ManagerOptions {
    pub limits: Limits,
    /// Without a backend, hotkey triggers report an error.
    pub hotkeys: Option<Arc<dyn HotkeyBackend>>,
    pub processes: Box<dyn ProcessLister>,
    /// Time between two looks at the process list while an app trigger is armed.
    pub app_poll: Duration,
    pub clock: Arc<dyn Clock>,
    /// Evaluates cron expressions; the local time zone by default.
    pub cron: NextCron,
    /// See [`schedule::DEFAULT_GRACE`].
    pub schedule_grace: Duration,
    /// Called (on the manager's task) after the status of any trigger changed.
    pub on_change: Option<Arc<dyn Fn() + Send + Sync>>,
    /// See [`DEFAULT_ROOT_CHECK`].
    pub root_check: Duration,
    /// Without a memory, schedules start counting afresh every time the application starts.
    pub memory: Option<Arc<dyn ScheduleMemory>>,
}

impl Default for ManagerOptions {
    fn default() -> Self {
        Self {
            limits: Limits::default(),
            hotkeys: None,
            processes: Box::<SystemProcesses>::default(),
            app_poll: Duration::from_secs(3),
            clock: Arc::new(SystemClock::new()),
            cron: schedule::cron_local(),
            schedule_grace: schedule::DEFAULT_GRACE,
            on_change: None,
            root_check: DEFAULT_ROOT_CHECK,
            memory: None,
        }
    }
}

enum Cmd {
    ReplaceAll(Vec<Workflow>),
    Set(Box<Workflow>),
    Remove(String),
    Pause(bool),
    Hotkey(String),
    Fs(notify::Result<notify::Event>),
    Finished(RunId, Vec<String>),
    /// Answered once everything sent before it has been dealt with.
    Sync(oneshot::Sender<()>),
    Shutdown,
}

struct Shared {
    status: Mutex<Vec<TriggerStatus>>,
    paused: AtomicBool,
}

/// Handle to the trigger manager. Cheap to clone; the background task stops when the last
/// handle is dropped or [`TriggerManager::shutdown`] is called.
#[derive(Clone)]
pub struct TriggerManager {
    tx: UnboundedSender<Cmd>,
    shared: Arc<Shared>,
}

impl TriggerManager {
    /// Starts the manager's task on `handle`. Nothing is watched until workflows are given.
    pub fn spawn(handle: &Handle, launcher: Arc<dyn Launcher>, options: ManagerOptions) -> Self {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let shared = Arc::new(Shared {
            status: Mutex::new(Vec::new()),
            paused: AtomicBool::new(false),
        });
        let actor = Actor {
            rx,
            tx: tx.downgrade(),
            handle: handle.clone(),
            launcher,
            hotkey_backend: options.hotkeys,
            lister: Arc::new(Mutex::new(options.processes)),
            app_poll: options.app_poll,
            clock: options.clock,
            on_change: options.on_change,
            root_check: options.root_check,
            memory: options.memory,
            shared: Arc::clone(&shared),
            workflows: HashMap::new(),
            records: BTreeMap::new(),
            gate: Gate::new(options.limits),
            timetable: Timetable::new(options.cron, options.schedule_grace),
            debouncer: Debouncer::default(),
            watcher: files::Watcher::default(),
            watches_changed: false,
            apps: AppWatch::default(),
            next_app_poll: None,
            next_root_check: None,
            roots_suspect: false,
            hotkeys: HashMap::new(),
            paused: false,
            dirty: false,
            acks: Vec::new(),
        };
        handle.spawn(actor.run());
        Self { tx, shared }
    }

    fn send(&self, cmd: Cmd) {
        // The task is gone only after shutdown; then there is nothing to tell it.
        let _ = self.tx.send(cmd);
    }

    /// Replaces the whole set of workflows, e.g. at startup. Disabled workflows are ignored.
    pub fn replace_all(&self, workflows: Vec<Workflow>) {
        self.send(Cmd::ReplaceAll(workflows));
    }

    /// Tells the manager a workflow was saved, enabled or disabled. Its triggers are armed if it
    /// is enabled and disarmed if it is not.
    pub fn set_workflow(&self, workflow: Workflow) {
        self.send(Cmd::Set(Box::new(workflow)));
    }

    /// Tells the manager a workflow was deleted.
    pub fn remove_workflow(&self, workflow_id: &str) {
        self.send(Cmd::Remove(workflow_id.to_owned()));
    }

    /// Pauses or resumes all triggers. While paused nothing is watched and nothing is caught up
    /// on afterwards: a schedule starts counting afresh when it is resumed.
    pub fn set_paused(&self, paused: bool) {
        self.shared.paused.store(paused, Ordering::SeqCst);
        self.send(Cmd::Pause(paused));
    }

    pub fn is_paused(&self) -> bool {
        self.shared.paused.load(Ordering::SeqCst)
    }

    /// Reports that a registered global shortcut was pressed.
    pub fn hotkey_pressed(&self, accelerator: &str) {
        self.send(Cmd::Hotkey(accelerator.to_owned()));
    }

    /// The state of every trigger of every enabled workflow, ordered by workflow and node id.
    pub fn status(&self) -> Vec<TriggerStatus> {
        self.shared.status.lock().expect("status lock").clone()
    }

    /// Waits until everything sent so far has been applied and [`TriggerManager::status`]
    /// reflects it.
    pub async fn settled(&self) {
        let (tx, rx) = oneshot::channel();
        self.send(Cmd::Sync(tx));
        let _ = rx.await;
    }

    /// Stops watching. Runs that were already started are not touched.
    pub fn shutdown(&self) {
        self.send(Cmd::Shutdown);
    }
}

struct Record {
    type_id: String,
    /// The node's config as it was parsed, to tell whether a saved workflow changed it.
    config: Map<String, Value>,
    parsed: Option<Parsed>,
    armed: bool,
    /// A folder watch whose folder is missing: looked for again on a slow timer.
    lost: bool,
    status: TriggerStatus,
}

/// How a schedule starts counting when it is armed.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Arming {
    /// Continue from what is remembered of an earlier life of the application.
    Remembered,
    /// Count from now.
    Fresh,
}

/// The schedule settings a [`ScheduleMark`] belongs to.
fn plan_text(config: &Map<String, Value>) -> String {
    let field = |name: &str| config.get(name).map(Value::to_string).unwrap_or_default();
    ["mode", "every", "unit", "cron"].map(field).join("|")
}

const WAITED_TOO_LONG: &str = "A run was dropped because it waited too long for a free slot: \
                               other runs were still going.";

struct Actor {
    rx: UnboundedReceiver<Cmd>,
    /// Weak, so the task ends when the last [`TriggerManager`] handle is dropped.
    tx: WeakUnboundedSender<Cmd>,
    handle: Handle,
    launcher: Arc<dyn Launcher>,
    hotkey_backend: Option<Arc<dyn HotkeyBackend>>,
    lister: Arc<Mutex<Box<dyn ProcessLister>>>,
    app_poll: Duration,
    clock: Arc<dyn Clock>,
    on_change: Option<Arc<dyn Fn() + Send + Sync>>,
    root_check: Duration,
    memory: Option<Arc<dyn ScheduleMemory>>,
    shared: Arc<Shared>,

    workflows: HashMap<String, Arc<Workflow>>,
    records: BTreeMap<TriggerKey, Record>,
    gate: Gate,
    timetable: Timetable,
    debouncer: Debouncer,
    watcher: files::Watcher,
    watches_changed: bool,
    apps: AppWatch,
    /// When to look at the process list next (monotonic); `None` without app triggers.
    next_app_poll: Option<Duration>,
    /// When to look at the watched folders next (monotonic); `None` without folder watches.
    next_root_check: Option<Duration>,
    /// Something suggests a watched folder is gone: look now.
    roots_suspect: bool,
    /// Registered accelerators and the triggers that use each.
    hotkeys: HashMap<String, BTreeSet<TriggerKey>>,
    paused: bool,
    dirty: bool,
    acks: Vec<oneshot::Sender<()>>,
}

impl Actor {
    async fn run(mut self) {
        loop {
            let received = match self.next_wake() {
                Some(wait) => tokio::time::timeout(wait, self.rx.recv()).await.ok(),
                None => Some(self.rx.recv().await),
            };
            match received {
                // Every handle is gone.
                Some(None) => break,
                Some(Some(cmd)) => {
                    let mut stop = self.handle_cmd(cmd);
                    // Take what else is waiting (a burst of file events) before doing more work.
                    while !stop {
                        match self.rx.try_recv() {
                            Ok(cmd) => stop = self.handle_cmd(cmd),
                            Err(_) => break,
                        }
                    }
                    if stop {
                        break;
                    }
                }
                // The timer.
                None => {}
            }
            self.sync_watches();
            self.tick().await;
            self.publish();
        }
    }

    /// How long to sleep at most; `None` to wait for a command only.
    fn next_wake(&self) -> Option<Duration> {
        let now = self.clock.now();
        let until = |at: Duration| at.saturating_sub(now.mono);
        [
            self.timetable.wake_in(now),
            self.debouncer.next_due().map(until),
            self.next_app_poll.map(until),
            self.gate.next_release().map(until),
            self.next_root_check.map(until),
            self.roots_suspect.then_some(Duration::ZERO),
        ]
        .into_iter()
        .flatten()
        .min()
    }

    /// Returns true when the task should stop.
    fn handle_cmd(&mut self, cmd: Cmd) -> bool {
        match cmd {
            Cmd::ReplaceAll(workflows) => {
                let keep: BTreeSet<&str> = workflows
                    .iter()
                    .filter(|workflow| workflow.enabled)
                    .map(|workflow| workflow.id.as_str())
                    .collect();
                let gone: Vec<String> = self
                    .workflows
                    .keys()
                    .filter(|id| !keep.contains(id.as_str()))
                    .cloned()
                    .collect();
                for id in gone {
                    self.remove_workflow(&id);
                }
                for workflow in workflows {
                    self.set_workflow(workflow);
                }
            }
            Cmd::Set(workflow) => self.set_workflow(*workflow),
            Cmd::Remove(id) => self.remove_workflow(&id),
            Cmd::Pause(paused) => self.set_paused(paused),
            Cmd::Hotkey(accelerator) => self.hotkey_pressed(&accelerator),
            Cmd::Fs(Ok(event)) => {
                let now = self.clock.now().mono;
                for raw in files::translate(&event) {
                    // The watched folder itself was deleted or renamed.
                    if matches!(raw.kind, RawKind::Remove | RawKind::RenameFrom)
                        && self.debouncer.is_root(&raw.path)
                    {
                        self.roots_suspect = true;
                    }
                    self.debouncer.raw(&raw, now);
                }
            }
            // A watch error is how some systems say that the watched folder is gone. Others
            // (an overflowing event queue) lose events but leave the watch in place.
            Cmd::Fs(Err(_)) => self.roots_suspect = !self.debouncer.is_empty(),
            Cmd::Finished(run, produced) => {
                let now = self.clock.now().mono;
                let produced: Vec<String> = produced
                    .iter()
                    .map(|path| self.debouncer.as_reported(path))
                    .collect();
                let progress = self.gate.finished(run, &produced, now);
                self.apply(progress);
            }
            Cmd::Sync(ack) => self.acks.push(ack),
            Cmd::Shutdown => return true,
        }
        false
    }

    fn set_workflow(&mut self, workflow: Workflow) {
        let id = workflow.id.clone();
        if !workflow.enabled {
            self.remove_workflow(&id);
            return;
        }
        let wanted: Vec<_> = workflow
            .nodes
            .iter()
            .filter(|node| !node.disabled && spec::is_ours(&node.type_id))
            .collect();
        let stale: Vec<TriggerKey> = self
            .records
            .keys()
            .filter(|key| key.workflow_id == id && !wanted.iter().any(|n| n.id == key.node_id))
            .cloned()
            .collect();
        for key in stale {
            self.drop_record(&key);
            self.forget_mark(&key);
        }
        for node in wanted {
            let key = TriggerKey::new(&id, &node.id);
            // A trigger in the error state is tried again: that is how a tripped trigger or a
            // folder that did not exist comes back after the workflow is saved or re-enabled.
            let unchanged = self.records.get(&key).is_some_and(|record| {
                record.type_id == node.type_id
                    && record.config == node.config
                    && record.status.state != TriggerState::Error
            });
            if unchanged {
                continue;
            }
            self.drop_record(&key);
            let parsed = spec::parse(&node.type_id, &node.config).expect("filtered above");
            let mut record = Record {
                type_id: node.type_id.clone(),
                config: node.config.clone(),
                parsed: None,
                armed: false,
                lost: false,
                status: TriggerStatus {
                    workflow_id: id.clone(),
                    node_id: node.id.clone(),
                    type_id: node.type_id.clone(),
                    state: TriggerState::Active,
                    message: None,
                    next_run_at: None,
                    last_fired_at: None,
                    fired: 0,
                    skipped: 0,
                },
            };
            match parsed {
                Ok(parsed) => record.parsed = Some(parsed),
                Err(err) => {
                    record.status.state = TriggerState::Error;
                    record.status.message = Some(err.message);
                }
            }
            self.records.insert(key.clone(), record);
            self.arm(&key, Arming::Remembered);
        }
        self.workflows.insert(id, Arc::new(workflow));
        self.dirty = true;
    }

    fn remove_workflow(&mut self, id: &str) {
        let keys: Vec<TriggerKey> = self
            .records
            .keys()
            .filter(|key| key.workflow_id == id)
            .cloned()
            .collect();
        for key in keys {
            self.drop_record(&key);
            self.forget_mark(&key);
        }
        if self.workflows.remove(id).is_some() {
            self.dirty = true;
        }
    }

    fn drop_record(&mut self, key: &TriggerKey) {
        self.disarm(key);
        self.gate.remove(key);
        if self.records.remove(key).is_some() {
            self.dirty = true;
        }
    }

    fn forget_mark(&self, key: &TriggerKey) {
        if let Some(memory) = &self.memory {
            memory.forget(key);
        }
    }

    /// Remembers that the schedule `key` ran (or was armed) at `at_ms`, if its next run is far
    /// enough away for that to matter after a restart.
    fn mark(&self, key: &TriggerKey, at_ms: i64) {
        let (Some(memory), Some(record)) = (&self.memory, self.records.get(key)) else {
            return;
        };
        let far = self
            .timetable
            .next_for(key)
            .is_some_and(|next| next.saturating_sub(at_ms) >= schedule::millis(MARK_MIN_GAP));
        if far {
            let mark = ScheduleMark {
                plan: plan_text(&record.config),
                at_ms,
            };
            memory.save(key, &mark);
        } else {
            memory.forget(key);
        }
    }

    fn fail(record: &mut Record, message: String) {
        record.armed = false;
        record.status.state = TriggerState::Error;
        record.status.message = Some(message);
        record.status.next_run_at = None;
    }

    /// Starts watching for the trigger's event.
    fn arm(&mut self, key: &TriggerKey, arming: Arming) {
        let Some(record) = self.records.get_mut(key) else {
            return;
        };
        let Some(parsed) = record.parsed.clone() else {
            return;
        };
        self.dirty = true;
        if self.paused {
            record.status.state = TriggerState::Paused;
            return;
        }
        let now = self.clock.now();
        match parsed.spec {
            Spec::Schedule { plan, catch_up } => {
                let missed = if catch_up {
                    Missed::RunOnce
                } else {
                    Missed::Skip
                };
                let plan_text = plan_text(&record.config);
                let since = self
                    .memory
                    .as_ref()
                    .filter(|_| catch_up && arming == Arming::Remembered)
                    .and_then(|memory| memory.load(key))
                    .filter(|mark| mark.plan == plan_text && mark.at_ms <= now.wall_ms)
                    .map(|mark| mark.at_ms);
                self.timetable.insert(key.clone(), plan, missed, since, now);
                record.status.next_run_at = self.timetable.next_for(key);
                if record.status.next_run_at.is_none() {
                    self.timetable.remove(key);
                    Self::fail(record, "This schedule never comes up.".to_owned());
                    return;
                }
                if since.is_none() {
                    // Nothing usable is remembered: the schedule counts from now.
                    if catch_up {
                        self.mark(key, now.wall_ms);
                    } else {
                        self.forget_mark(key);
                    }
                }
            }
            Spec::File(spec) => {
                self.next_root_check
                    .get_or_insert(now.mono + self.root_check);
                match files::resolve_root(&spec.folder) {
                    Ok(root) => {
                        self.debouncer.insert(key.clone(), spec, root);
                        self.watches_changed = true;
                    }
                    // Looked for again: the message says what happened to the folder.
                    Err(_) if record.lost => return,
                    Err(message) => {
                        Self::fail(
                            record,
                            format!(
                                "{message}. The trigger starts by itself when the folder is there."
                            ),
                        );
                        record.lost = true;
                        return;
                    }
                }
            }
            Spec::Hotkey(accelerator) => {
                if !self.hotkeys.contains_key(&accelerator) {
                    let registered = match &self.hotkey_backend {
                        Some(backend) => backend.register(&accelerator),
                        None => Err("Global shortcuts are not available here.".to_owned()),
                    };
                    if let Err(message) = registered {
                        Self::fail(record, message);
                        return;
                    }
                }
                self.hotkeys
                    .entry(accelerator)
                    .or_default()
                    .insert(key.clone());
            }
            Spec::App(spec) => {
                self.apps.insert(key.clone(), spec);
                // Look right away, to learn whether the program is already running.
                self.next_app_poll.get_or_insert(now.mono);
            }
        }
        self.gate.configure(key.clone(), parsed.guard);
        let record = self.records.get_mut(key).expect("looked up above");
        record.lost = false;
        record.armed = true;
        record.status.state = TriggerState::Active;
        record.status.message = None;
    }

    /// Stops watching for the trigger's event. The record and its status stay.
    fn disarm(&mut self, key: &TriggerKey) {
        let Some(record) = self.records.get_mut(key) else {
            return;
        };
        if !record.armed {
            return;
        }
        record.armed = false;
        record.status.next_run_at = None;
        self.dirty = true;
        match record.parsed.as_ref().map(|parsed| &parsed.spec) {
            Some(Spec::Schedule { .. }) => self.timetable.remove(key),
            Some(Spec::File(_)) => {
                self.debouncer.remove(key);
                self.watches_changed = true;
            }
            Some(Spec::Hotkey(accelerator)) => {
                if let Some(users) = self.hotkeys.get_mut(accelerator) {
                    users.remove(key);
                    if users.is_empty() {
                        self.hotkeys.remove(accelerator);
                        if let Some(backend) = &self.hotkey_backend {
                            backend.unregister(accelerator);
                        }
                    }
                }
            }
            Some(Spec::App(_)) => {
                self.apps.remove(key);
                if self.apps.is_empty() {
                    self.next_app_poll = None;
                    self.lister.lock().expect("process lister lock").release();
                }
            }
            None => {}
        }
    }

    fn set_paused(&mut self, paused: bool) {
        if self.paused == paused {
            return;
        }
        self.paused = paused;
        self.dirty = true;
        let keys: Vec<TriggerKey> = self.records.keys().cloned().collect();
        for key in keys {
            if paused {
                if self.records[&key].armed {
                    self.disarm(&key);
                    self.gate.remove(&key);
                    if let Some(record) = self.records.get_mut(&key) {
                        record.status.state = TriggerState::Paused;
                    }
                }
            } else if self.records[&key].status.state == TriggerState::Paused {
                self.arm(&key, Arming::Fresh);
            }
        }
    }

    /// Brings the OS watches in line with the armed folder watches.
    fn sync_watches(&mut self) {
        if !std::mem::take(&mut self.watches_changed) {
            return;
        }
        let tx = self.tx.clone();
        let failed = self.watcher.sync(&self.debouncer.roots(), move |event| {
            if let Some(tx) = tx.upgrade() {
                let _ = tx.send(Cmd::Fs(event));
            }
        });
        for (root, message) in failed {
            for key in self.debouncer.keys_on(&root) {
                self.lose(&key, message.clone());
            }
        }
    }

    /// Stops a folder watch whose folder cannot be watched (any more). It stays on the list of
    /// folders to look for again.
    fn lose(&mut self, key: &TriggerKey, message: String) {
        self.debouncer.remove(key);
        self.watches_changed = true;
        self.gate.remove(key);
        if let Some(record) = self.records.get_mut(key) {
            Self::fail(record, message);
            record.lost = true;
        }
        self.dirty = true;
    }

    /// Looks whether every watched folder is still the folder that was armed, and whether a
    /// missing one is back.
    async fn check_roots(&mut self) {
        self.roots_suspect = false;
        let watched = self.watcher.roots();
        if !watched.is_empty() {
            let looked = tokio::task::spawn_blocking(move || {
                watched
                    .into_iter()
                    .map(|(root, before)| {
                        let now = files::root_id(&root);
                        (root, before, now)
                    })
                    .collect::<Vec<_>>()
            })
            .await
            .unwrap_or_default();
            for (root, before, now) in looked {
                if now.is_some() && now == before {
                    continue;
                }
                // Gone, or another folder under the same name: the old watch sees nothing.
                self.watcher.forget(&root);
                self.watches_changed = true;
                if now.is_none() {
                    let message = format!(
                        "The folder {} is no longer there. The trigger starts again by itself \
                         when the folder is back.",
                        root.display()
                    );
                    for key in self.debouncer.keys_on(&root) {
                        self.lose(&key, message.clone());
                    }
                }
            }
        }

        if !self.paused {
            let lost: Vec<TriggerKey> = self
                .records
                .iter()
                .filter(|(_, record)| record.lost)
                .map(|(key, _)| key.clone())
                .collect();
            for key in lost {
                self.arm(&key, Arming::Fresh);
            }
        }
        self.sync_watches();
        let again = !self.debouncer.is_empty() || self.records.values().any(|r| r.lost);
        self.next_root_check = again.then(|| self.clock.now().mono + self.root_check);
    }

    /// Acts on what the gate reports after a run ended or time passed.
    fn apply(&mut self, progress: Progress) {
        for key in progress.expired {
            if let Some(record) = self.records.get_mut(&key) {
                record.status.skipped = record.status.skipped.saturating_add(1);
                record.status.message = Some(WAITED_TOO_LONG.to_owned());
                self.dirty = true;
            }
        }
        for (key, message) in progress.tripped {
            self.disarm(&key);
            if let Some(record) = self.records.get_mut(&key) {
                Self::fail(record, message);
            }
            self.dirty = true;
        }
        self.start(progress.started.into());
    }

    fn hotkey_pressed(&mut self, accelerator: &str) {
        let Some(users) = self.hotkeys.get(accelerator) else {
            return;
        };
        let pressed_at = self.clock.now().wall_ms;
        let keys: Vec<TriggerKey> = users.iter().cloned().collect();
        for key in keys {
            let payload = json!({
                "shortcut": accelerator,
                "pressed_at": pressed_at,
                "pressed_time": schedule::local_iso(pressed_at),
            });
            self.fire(key, HOTKEY, payload, None);
        }
    }

    /// Deals with everything that is due: schedules, settled file changes, the process list.
    async fn tick(&mut self) {
        let now = self.clock.now();

        if !self.timetable.is_empty() {
            let poll = self.timetable.poll(now);
            for key in poll.missed {
                if let Some(record) = self.records.get_mut(&key) {
                    record.status.skipped = record.status.skipped.saturating_add(1);
                    self.dirty = true;
                }
            }
            for due in poll.due {
                self.mark(&due.key, now.wall_ms);
                let payload = json!({
                    "scheduled_at": due.scheduled_ms,
                    "fired_at": now.wall_ms,
                    "scheduled_time": schedule::local_iso(due.scheduled_ms),
                    "fired_time": schedule::local_iso(now.wall_ms),
                });
                self.fire(due.key, SCHEDULE, payload, None);
            }
            for (key, record) in &mut self.records {
                if record.armed && record.type_id == SCHEDULE {
                    let next = self.timetable.next_for(key);
                    if record.status.next_run_at != next {
                        record.status.next_run_at = next;
                        self.dirty = true;
                    }
                }
            }
        }

        if self.roots_suspect || self.next_root_check.is_some_and(|at| at <= now.mono) {
            self.check_roots().await;
        }

        // Things that appeared under a watch with subfolders: a folder brings its files along.
        let arrivals = self.debouncer.take_arrivals(now.mono);
        if !arrivals.is_empty() {
            let found = tokio::task::spawn_blocking(move || {
                let mut found = Vec::new();
                for path in arrivals {
                    let room = files::WALK_LIMIT.saturating_sub(found.len());
                    found.extend(files::walk_files(&path).into_iter().take(room));
                }
                found
            })
            .await
            .unwrap_or_default();
            let now = self.clock.now().mono;
            for path in found {
                self.debouncer.found(&path, now);
            }
        }

        if self.gate.next_release().is_some_and(|at| at <= now.mono) {
            let progress = self.gate.release(now.mono);
            self.apply(progress);
        }

        for candidate in self.debouncer.pop_due(now.mono) {
            let probe = if candidate.needs_probe() {
                let path = candidate.path.clone();
                tokio::task::spawn_blocking(move || files::probe(&path))
                    .await
                    .unwrap_or(files::Probe::Missing)
            } else {
                files::Probe::Missing
            };
            let now = self.clock.now().mono;
            if let Some(fire) = self.debouncer.settle(candidate, probe, now) {
                let payload = fire.payload();
                self.fire(fire.key, FILE_WATCH, payload, Some(fire.seen_at));
            }
        }

        if self.next_app_poll.is_some_and(|at| at <= now.mono) {
            let lister = Arc::clone(&self.lister);
            let names = tokio::task::spawn_blocking(move || {
                lister.lock().expect("process lister lock").names()
            })
            .await
            .unwrap_or_default();
            let now = self.clock.now();
            for change in self.apps.observe(&names) {
                let payload = json!({
                    "name": change.name,
                    "event": change.event.as_str(),
                    "count": change.count,
                    "detected_at": now.wall_ms,
                    "detected_time": schedule::local_iso(now.wall_ms),
                });
                self.fire(change.key, APP_LAUNCHED, payload, None);
            }
            self.next_app_poll = (!self.apps.is_empty()).then(|| now.mono + self.app_poll);
        }
    }

    /// Passes an event of an armed trigger through the gate and starts a run if it may.
    fn fire(&mut self, key: TriggerKey, type_id: &str, payload: Value, seen_at: Option<Duration>) {
        if !self.records.get(&key).is_some_and(|record| record.armed) {
            return;
        }
        let fire = Fire {
            key: key.clone(),
            type_id: type_id.to_owned(),
            payload,
            seen_at,
        };
        self.dirty = true;
        match self.gate.offer(fire, self.clock.now().mono) {
            Verdict::Start(run, fire) => self.start(VecDeque::from([(run, fire)])),
            Verdict::Held => {}
            Verdict::Dropped(reason) => {
                if let Some(record) = self.records.get_mut(&key) {
                    record.status.skipped = record.status.skipped.saturating_add(1);
                    if reason == Dropped::LineFull {
                        record.status.message =
                            Some("Too many runs are waiting; this event was dropped.".to_owned());
                    }
                }
            }
            Verdict::Tripped(message) => {
                self.disarm(&key);
                if let Some(record) = self.records.get_mut(&key) {
                    Self::fail(record, message);
                }
            }
        }
    }

    /// Starts the runs the gate let through. A run that cannot be started frees its slot at
    /// once, which may let the next one through.
    fn start(&mut self, mut todo: VecDeque<(RunId, Fire)>) {
        while let Some((run, fire)) = todo.pop_front() {
            let launched = match self.workflows.get(&fire.key.workflow_id) {
                Some(workflow) => self.launcher.launch(workflow, &fire),
                None => Err("the workflow no longer exists".to_owned()),
            };
            let record = self.records.get_mut(&fire.key);
            self.dirty = true;
            match launched {
                Ok(run_ended) => {
                    if let Some(record) = record {
                        record.status.fired = record.status.fired.saturating_add(1);
                        record.status.last_fired_at = Some(self.clock.now().wall_ms);
                        record.status.message = None;
                    }
                    let tx = self.tx.clone();
                    self.handle.spawn(async move {
                        let produced = run_ended.await;
                        if let Some(tx) = tx.upgrade() {
                            let _ = tx.send(Cmd::Finished(run, produced));
                        }
                    });
                }
                Err(message) => {
                    if let Some(record) = record {
                        record.status.message = Some(format!("Could not start a run: {message}"));
                    }
                    let progress = self.gate.finished(run, &[], self.clock.now().mono);
                    todo.extend(progress.started);
                    for key in progress.expired {
                        if let Some(record) = self.records.get_mut(&key) {
                            record.status.skipped = record.status.skipped.saturating_add(1);
                            record.status.message = Some(WAITED_TOO_LONG.to_owned());
                        }
                    }
                }
            }
        }
    }

    /// Publishes the statuses if anything changed, then answers pending `settled` calls.
    fn publish(&mut self) {
        if std::mem::take(&mut self.dirty) {
            let status: Vec<TriggerStatus> = self
                .records
                .values()
                .map(|record| record.status.clone())
                .collect();
            let changed = {
                let mut published = self.shared.status.lock().expect("status lock");
                let changed = *published != status;
                *published = status;
                changed
            };
            if changed && let Some(on_change) = &self.on_change {
                on_change();
            }
        }
        for ack in self.acks.drain(..) {
            let _ = ack.send(());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use das_core::{ExecutionStatus, NodeRun, NodeStatus};

    fn node(id: &str, node_type: &str, output: Value) -> NodeRun {
        NodeRun {
            node_id: id.to_owned(),
            node_type: node_type.to_owned(),
            node_name: id.to_owned(),
            status: NodeStatus::Success,
            started_at: Some(1),
            ended_at: Some(2),
            duration_ms: 1,
            run_count: 1,
            output,
            error: None,
        }
    }

    /// What counts as evidence that a run made a file (review finding 1): results of steps that
    /// write, not the file that started the run and not files that were only read.
    #[test]
    fn produced_paths_are_what_the_steps_of_a_run_wrote() {
        let report = ExecutionReport {
            execution_id: "e".into(),
            workflow_id: "w".into(),
            status: ExecutionStatus::Success,
            started_at: 1,
            ended_at: 2,
            duration_ms: 1,
            error: None,
            nodes: vec![
                node(
                    "watch",
                    "trigger.file_watch",
                    json!({ "path": "/in/a.csv" }),
                ),
                node("read", "files.read_text", json!({ "path": "/in/a.csv" })),
                node("info", "files.info", json!({ "path": "/in/a.csv" })),
                node("copy", "files.copy", json!({ "path": "/in/a-copy.csv" })),
                node(
                    "sort",
                    "files.organize",
                    json!({ "moved": [{ "from": "/in/x", "path": "/in/img/x" }], "moved_count": 1 }),
                ),
                node("skipped", "files.move", Value::Null),
                node("log", "util.log", json!({ "message": "done" })),
            ],
            variables: Map::new(),
        };
        assert_eq!(
            produced_paths(&report, "watch"),
            ["/in/a-copy.csv", "/in/img/x"]
        );
    }

    #[test]
    fn a_schedule_mark_belongs_to_the_settings_it_was_made_for() {
        let config = |every: u64| {
            let Value::Object(map) = json!({ "every": every, "unit": "hours", "overlap": "skip" })
            else {
                unreachable!()
            };
            map
        };
        assert_ne!(plan_text(&config(12)), plan_text(&config(24)));
        let mut same = config(24);
        same.insert("overlap".into(), json!("queue"));
        assert_eq!(plan_text(&same), plan_text(&config(24)));
    }
}
