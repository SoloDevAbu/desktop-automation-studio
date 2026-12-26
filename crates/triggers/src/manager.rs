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

use das_core::{Engine, TriggerInfo, Workflow};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use tokio::runtime::Handle;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, WeakUnboundedSender};
use tokio::sync::oneshot;
use ts_rs::TS;

use crate::TriggerKey;
use crate::apps::{AppWatch, ProcessLister, SystemProcesses};
use crate::clock::{Clock, SystemClock};
use crate::files::{self, Debouncer};
use crate::gate::{Dropped, Gate, Limits, RunId, Verdict};
use crate::nodes::{APP_LAUNCHED, FILE_WATCH, HOTKEY, SCHEDULE};
use crate::schedule::{self, NextCron, Timetable};
use crate::spec::{self, Parsed, Spec};

pub use crate::gate::Fire;

/// Resolves when the run it belongs to has ended, however it ended.
pub type RunFuture = Pin<Box<dyn Future<Output = ()> + Send>>;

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
        Ok(Box::pin(async move {
            handle.wait().await;
        }))
    }
}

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
    /// Events dropped since the trigger was armed: overlap policy, a full waiting line, or a
    /// scheduled run missed while the computer was asleep.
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
    Finished(RunId),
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
    /// on afterwards.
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
    status: TriggerStatus,
}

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
                    self.debouncer.raw(&raw, now);
                }
            }
            // A watch error (for instance an overflowing event queue) loses events but leaves
            // the watch in place; there is nothing useful to do about it here.
            Cmd::Fs(Err(_)) => {}
            Cmd::Finished(run) => {
                let now = self.clock.now().mono;
                let next = self.gate.finished(run, now);
                self.start(next.into());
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
            self.arm(&key);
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

    fn fail(record: &mut Record, message: String) {
        record.armed = false;
        record.status.state = TriggerState::Error;
        record.status.message = Some(message);
        record.status.next_run_at = None;
    }

    /// Starts watching for the trigger's event.
    fn arm(&mut self, key: &TriggerKey) {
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
            Spec::Schedule(plan) => {
                self.timetable.insert(key.clone(), plan, now);
                record.status.next_run_at = self.timetable.next_for(key);
                if record.status.next_run_at.is_none() {
                    self.timetable.remove(key);
                    Self::fail(record, "This schedule never comes up.".to_owned());
                    return;
                }
            }
            Spec::File(spec) => match files::resolve_root(&spec.folder) {
                Ok(root) => {
                    self.debouncer.insert(key.clone(), spec, root);
                    self.watches_changed = true;
                }
                Err(message) => {
                    Self::fail(record, message);
                    return;
                }
            },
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
            Some(Spec::Schedule(_)) => self.timetable.remove(key),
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
                self.arm(&key);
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
                self.debouncer.remove(&key);
                self.gate.remove(&key);
                if let Some(record) = self.records.get_mut(&key) {
                    Self::fail(record, message.clone());
                }
            }
            self.dirty = true;
        }
    }

    fn hotkey_pressed(&mut self, accelerator: &str) {
        let Some(users) = self.hotkeys.get(accelerator) else {
            return;
        };
        let pressed_at = self.clock.now().wall_ms;
        let keys: Vec<TriggerKey> = users.iter().cloned().collect();
        for key in keys {
            let payload = json!({ "shortcut": accelerator, "pressed_at": pressed_at });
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
                        run_ended.await;
                        if let Some(tx) = tx.upgrade() {
                            let _ = tx.send(Cmd::Finished(run));
                        }
                    });
                }
                Err(message) => {
                    if let Some(record) = record {
                        record.status.message = Some(format!("Could not start a run: {message}"));
                    }
                    todo.extend(self.gate.finished(run, self.clock.now().mono));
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
