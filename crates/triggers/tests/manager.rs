//! The trigger manager end to end: real file events in a temporary folder, a real timer, and
//! fakes for the parts that need a desktop (hotkeys, the process list).

use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use das_core::{
    Edge, Engine, EngineOptions, ExecutionEvent, MemorySink, NodeInstance, NodeRegistry, Workflow,
};
use das_triggers::apps::{ProcessLister, normalize_process_name};
use das_triggers::{
    APP_LAUNCHED, Clock, EngineLauncher, FILE_WATCH, Fire, HOTKEY, HotkeyBackend, Launcher, Limits,
    ManagerOptions, Reading, RunFuture, SCHEDULE, ScheduleMark, ScheduleMemory, TriggerKey,
    TriggerManager, TriggerState, TriggerStatus,
};
use serde_json::json;
use tokio::sync::oneshot;

/// Generous: CI runners can stall for seconds.
const PATIENCE: Duration = Duration::from_secs(20);

fn runtime() -> tokio::runtime::Runtime {
    das_core::build_runtime().expect("runtime builds")
}

/// Records every launched run. Runs end at once unless `hold` is set; held runs end when
/// `release` is called.
#[derive(Default)]
struct Recorder {
    fires: Mutex<Vec<Fire>>,
    hold: Mutex<bool>,
    held: Mutex<Vec<oneshot::Sender<()>>>,
    fail_with: Mutex<Option<String>>,
    /// Every run writes one more file next to the file that started it, and reports it as
    /// produced.
    feed: Mutex<bool>,
}

impl Recorder {
    fn fires(&self) -> Vec<Fire> {
        self.fires.lock().unwrap().clone()
    }

    fn count(&self) -> usize {
        self.fires.lock().unwrap().len()
    }

    fn hold(&self, hold: bool) {
        *self.hold.lock().unwrap() = hold;
    }

    /// Ends the oldest held run.
    fn release(&self) {
        let sender = self.held.lock().unwrap().remove(0);
        let _ = sender.send(());
    }
}

struct RecorderLauncher(Arc<Recorder>);

impl Launcher for RecorderLauncher {
    fn launch(&self, _workflow: &Arc<Workflow>, fire: &Fire) -> Result<RunFuture, String> {
        if let Some(message) = self.0.fail_with.lock().unwrap().clone() {
            return Err(message);
        }
        let number = {
            let mut fires = self.0.fires.lock().unwrap();
            fires.push(fire.clone());
            fires.len()
        };
        let mut produced = Vec::new();
        if *self.0.feed.lock().unwrap() {
            let folder = PathBuf::from(fire.payload["parent"].as_str().unwrap());
            let path = folder.join(format!("copy-{number}.txt"));
            std::fs::write(&path, b"x").unwrap();
            produced.push(path.to_string_lossy().into_owned());
        }
        if *self.0.hold.lock().unwrap() {
            let (tx, rx) = oneshot::channel();
            self.0.held.lock().unwrap().push(tx);
            Ok(Box::pin(async move {
                let _ = rx.await;
                produced
            }))
        } else {
            Ok(Box::pin(async move { produced }))
        }
    }
}

#[derive(Default)]
struct FakeHotkeys {
    registered: Mutex<BTreeSet<String>>,
    calls: Mutex<Vec<String>>,
    taken: Mutex<BTreeSet<String>>,
}

impl FakeHotkeys {
    fn registered(&self) -> Vec<String> {
        self.registered.lock().unwrap().iter().cloned().collect()
    }

    fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }
}

impl HotkeyBackend for FakeHotkeys {
    fn register(&self, accelerator: &str) -> Result<(), String> {
        self.calls.lock().unwrap().push(format!("+{accelerator}"));
        if self.taken.lock().unwrap().contains(accelerator) {
            return Err(format!(
                "{accelerator} is already used by another application"
            ));
        }
        self.registered
            .lock()
            .unwrap()
            .insert(accelerator.to_owned());
        Ok(())
    }

    fn unregister(&self, accelerator: &str) {
        self.calls.lock().unwrap().push(format!("-{accelerator}"));
        self.registered.lock().unwrap().remove(accelerator);
    }
}

struct FakeProcesses(Arc<Mutex<Vec<String>>>);

impl ProcessLister for FakeProcesses {
    fn names(&mut self) -> Vec<String> {
        self.0
            .lock()
            .unwrap()
            .iter()
            .map(|name| normalize_process_name(name))
            .collect()
    }
}

struct Fixture {
    runtime: tokio::runtime::Runtime,
    manager: TriggerManager,
    recorder: Arc<Recorder>,
    hotkeys: Arc<FakeHotkeys>,
    processes: Arc<Mutex<Vec<String>>>,
}

/// A clock that only moves when the test says so; both clocks move together.
struct FakeClock(Mutex<Reading>);

impl FakeClock {
    fn at(wall_ms: i64) -> Arc<Self> {
        Arc::new(Self(Mutex::new(Reading {
            wall_ms,
            mono: Duration::ZERO,
        })))
    }

    fn advance(&self, by: Duration) {
        let mut now = self.0.lock().unwrap();
        now.wall_ms += i64::try_from(by.as_millis()).unwrap();
        now.mono += by;
    }
}

impl Clock for FakeClock {
    fn now(&self) -> Reading {
        *self.0.lock().unwrap()
    }
}

/// What a real application keeps in its settings table.
#[derive(Default)]
struct FakeMemory(Mutex<HashMap<TriggerKey, ScheduleMark>>);

impl FakeMemory {
    fn mark(&self, workflow: &str, node: &str) -> Option<ScheduleMark> {
        let key = TriggerKey::new(workflow, node);
        self.0.lock().unwrap().get(&key).cloned()
    }
}

impl ScheduleMemory for FakeMemory {
    fn load(&self, key: &TriggerKey) -> Option<ScheduleMark> {
        self.0.lock().unwrap().get(key).cloned()
    }

    fn save(&self, key: &TriggerKey, mark: &ScheduleMark) {
        self.0.lock().unwrap().insert(key.clone(), mark.clone());
    }

    fn forget(&self, key: &TriggerKey) {
        self.0.lock().unwrap().remove(key);
    }
}

fn fixture_with(limits: Limits) -> Fixture {
    fixture_from(|options| options.limits = limits)
}

fn fixture_from(adjust: impl FnOnce(&mut ManagerOptions)) -> Fixture {
    let runtime = runtime();
    let recorder = Arc::new(Recorder::default());
    let hotkeys = Arc::new(FakeHotkeys::default());
    let processes = Arc::new(Mutex::new(Vec::new()));
    let mut options = ManagerOptions {
        hotkeys: Some(hotkeys.clone()),
        processes: Box::new(FakeProcesses(processes.clone())),
        app_poll: Duration::from_millis(20),
        root_check: Duration::from_millis(100),
        ..ManagerOptions::default()
    };
    adjust(&mut options);
    let manager = TriggerManager::spawn(
        runtime.handle(),
        Arc::new(RecorderLauncher(recorder.clone())),
        options,
    );
    Fixture {
        runtime,
        manager,
        recorder,
        hotkeys,
        processes,
    }
}

fn fixture() -> Fixture {
    fixture_with(Limits::default())
}

impl Fixture {
    /// Applies everything sent so far and returns the statuses.
    fn status(&self) -> Vec<TriggerStatus> {
        self.runtime.block_on(self.manager.settled());
        self.manager.status()
    }

    fn one_status(&self) -> TriggerStatus {
        let status = self.status();
        assert_eq!(status.len(), 1, "{status:?}");
        status.into_iter().next().unwrap()
    }

    /// Waits until `done` holds. Only the test polls; the manager does not.
    fn wait_for(&self, what: &str, done: impl Fn() -> bool) {
        let start = Instant::now();
        while !done() {
            assert!(start.elapsed() < PATIENCE, "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn wait_for_fires(&self, count: usize) -> Vec<Fire> {
        self.wait_for(&format!("{count} fires"), || self.recorder.count() >= count);
        self.recorder.fires()
    }

    fn press(&self, accelerator: &str) {
        self.manager.hotkey_pressed(accelerator);
        self.runtime.block_on(self.manager.settled());
    }
}

fn workflow(id: &str, trigger: NodeInstance) -> Workflow {
    let mut workflow = Workflow::new(format!("Workflow {id}"));
    workflow.id = id.to_owned();
    workflow.enabled = true;
    workflow.edges.push(Edge::new(&trigger.id, "log"));
    workflow.nodes.push(trigger);
    workflow
        .nodes
        .push(NodeInstance::new("log", "util.log").with("message", "ran"));
    workflow
}

fn hotkey_node(shortcut: &str) -> NodeInstance {
    NodeInstance::new("key", HOTKEY).with("shortcut", shortcut)
}

fn watch_node(folder: &Path) -> NodeInstance {
    NodeInstance::new("watch", FILE_WATCH)
        .with("path", folder.to_string_lossy().into_owned())
        .with("debounce_ms", 50)
}

fn path_of(fire: &Fire) -> PathBuf {
    PathBuf::from(fire.payload["path"].as_str().expect("payload has a path"))
}

fn file_name(fire: &Fire) -> String {
    fire.payload["name"]
        .as_str()
        .expect("payload has a name")
        .to_owned()
}

#[test]
fn a_new_file_in_a_watched_folder_starts_one_run() {
    let fx = fixture();
    let dir = tempfile::tempdir().unwrap();
    fx.manager
        .set_workflow(workflow("wf", watch_node(dir.path())));
    assert_eq!(fx.one_status().state, TriggerState::Active);

    // Written in several steps: still one event, and only once the file is complete.
    let path = dir.path().join("Report.TXT");
    {
        use std::io::Write;
        let mut file = std::fs::File::create(&path).unwrap();
        for chunk in 0..5 {
            file.write_all(format!("chunk {chunk}\n").as_bytes())
                .unwrap();
            file.sync_all().unwrap();
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    let fires = fx.wait_for_fires(1);
    let fire = &fires[0];
    assert_eq!(fire.type_id, FILE_WATCH);
    assert_eq!(
        (fire.key.workflow_id.as_str(), fire.key.node_id.as_str()),
        ("wf", "watch")
    );
    assert_eq!(fire.payload["event"], "created");
    assert_eq!(fire.payload["name"], "Report.TXT");
    assert_eq!(fire.payload["stem"], "Report");
    assert_eq!(fire.payload["extension"], "txt");
    assert_eq!(
        std::fs::read_to_string(path_of(fire))
            .unwrap()
            .lines()
            .count(),
        5
    );
    assert_eq!(
        std::fs::canonicalize(fire.payload["parent"].as_str().unwrap()).unwrap(),
        std::fs::canonicalize(dir.path()).unwrap()
    );

    // Nothing else arrives for the same file.
    std::thread::sleep(Duration::from_millis(600));
    assert_eq!(fx.recorder.count(), 1);
    let status = fx.one_status();
    assert_eq!(status.fired, 1);
    assert!(status.last_fired_at.is_some());
}

#[test]
fn the_name_pattern_and_the_chosen_changes_filter_file_events() {
    let fx = fixture();
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("old.jpg"), b"x").unwrap();
    let node = watch_node(dir.path())
        .with("pattern", "*.jpg;*.png")
        .with("on_removed", true)
        .with("wait_stable", false);
    fx.manager.set_workflow(workflow("wf", node));
    assert_eq!(fx.one_status().state, TriggerState::Active);

    // Looks for a fire by name and event rather than by position: macOS may also report the
    // file that was written just before the watch started.
    let wait_for_file = |name: &str, events: &[&str]| -> Fire {
        let found = || {
            fx.recorder.fires().into_iter().find(|fire| {
                file_name(fire) == name
                    && events.contains(&fire.payload["event"].as_str().unwrap_or_default())
            })
        };
        fx.wait_for(&format!("{name} {events:?}"), || found().is_some());
        found().unwrap()
    };

    std::fs::write(dir.path().join("notes.txt"), b"ignored").unwrap();
    std::fs::write(dir.path().join("a.png"), b"png").unwrap();
    wait_for_file("a.png", &["created"]);

    std::fs::remove_file(dir.path().join("old.jpg")).unwrap();
    wait_for_file("old.jpg", &["removed"]);

    // A download: written under a temporary name, then renamed to its final one.
    let partial = dir.path().join("photo.jpg.part");
    std::fs::write(&partial, b"jpeg").unwrap();
    std::thread::sleep(Duration::from_millis(200));
    std::fs::rename(&partial, dir.path().join("photo.jpg")).unwrap();
    let renamed = wait_for_file("photo.jpg", &["renamed", "created"]);
    assert_eq!(renamed.payload["extension"], "jpg");
    let names: BTreeSet<String> = fx.recorder.fires().iter().map(file_name).collect();
    assert!(
        !names.contains("notes.txt") && !names.contains("photo.jpg.part"),
        "{names:?}"
    );
}

#[test]
fn subfolders_are_watched_only_when_asked() {
    let fx = fixture();
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("sub")).unwrap();
    let flat = watch_node(dir.path());
    let mut deep = watch_node(dir.path()).with("recursive", true);
    deep.id = "deep".into();
    let mut wf = workflow("wf", flat);
    wf.edges.push(Edge::new("deep", "log"));
    wf.nodes.push(deep);
    fx.manager.set_workflow(wf);
    assert_eq!(fx.status().len(), 2);

    std::fs::write(dir.path().join("sub").join("inner.txt"), b"x").unwrap();
    let fires = fx.wait_for_fires(1);
    assert_eq!(fires[0].key.node_id, "deep");
    std::fs::write(dir.path().join("top.txt"), b"x").unwrap();
    let fires = fx.wait_for_fires(3);
    let top: BTreeSet<&str> = fires[1..]
        .iter()
        .map(|fire| fire.key.node_id.as_str())
        .collect();
    assert_eq!(top, BTreeSet::from(["deep", "watch"]));
    std::thread::sleep(Duration::from_millis(400));
    assert_eq!(
        fx.recorder.count(),
        3,
        "the flat watch never saw the subfolder"
    );
}

#[test]
fn a_missing_folder_is_an_error_until_the_workflow_is_saved_again() {
    let fx = fixture();
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join("later");
    let wf = workflow("wf", watch_node(&folder));
    fx.manager.set_workflow(wf.clone());
    let status = fx.one_status();
    assert_eq!(status.state, TriggerState::Error);
    assert!(status.message.unwrap().contains("does not exist"));

    std::fs::create_dir(&folder).unwrap();
    fx.manager.set_workflow(wf);
    assert_eq!(fx.one_status().state, TriggerState::Active);
    std::fs::write(folder.join("a.txt"), b"x").unwrap();
    fx.wait_for_fires(1);
}

#[test]
fn an_interval_schedule_fires_and_reports_its_next_run() {
    let fx = fixture();
    let node = NodeInstance::new("tick", SCHEDULE)
        .with("every", 1)
        .with("unit", "seconds");
    fx.manager.set_workflow(workflow("wf", node));
    let armed = fx.one_status();
    assert_eq!(armed.state, TriggerState::Active);
    let first_due = armed.next_run_at.expect("a schedule has a next run");

    let fires = fx.wait_for_fires(1);
    let payload = &fires[0].payload;
    assert_eq!(fires[0].type_id, SCHEDULE);
    assert_eq!(payload["scheduled_at"], first_due);
    assert!(payload["fired_at"].as_i64().unwrap() >= first_due);
    assert!(payload["scheduled_time"].as_str().unwrap().contains('T'));

    fx.wait_for("the next run to be scheduled", || {
        fx.manager.status()[0]
            .next_run_at
            .is_some_and(|next| next > first_due)
    });
}

#[test]
fn saving_an_unchanged_workflow_leaves_its_triggers_alone() {
    let fx = fixture();
    let node = NodeInstance::new("tick", SCHEDULE)
        .with("every", 2)
        .with("unit", "hours");
    let mut wf = workflow("wf", node);
    wf.nodes.push(hotkey_node("Ctrl+Alt+K"));
    wf.edges.push(Edge::new("key", "log"));
    fx.manager.set_workflow(wf.clone());
    let before = fx.status();
    assert_eq!(before.len(), 2);
    assert_eq!(fx.hotkeys.calls(), vec!["+ctrl+alt+k"]);

    // Only an action node changed: the schedule keeps its due time, the hotkey stays put.
    std::thread::sleep(Duration::from_millis(30));
    wf.nodes[1]
        .config
        .insert("message".into(), json!("changed"));
    fx.manager.set_workflow(wf.clone());
    assert_eq!(fx.status(), before);
    assert_eq!(fx.hotkeys.calls(), vec!["+ctrl+alt+k"]);

    // The schedule changed: only that trigger is armed again.
    wf.nodes[0].config.insert("every".into(), json!(3));
    fx.manager.set_workflow(wf.clone());
    let after = fx.status();
    let tick = |status: &[TriggerStatus]| {
        status
            .iter()
            .find(|s| s.node_id == "tick")
            .unwrap()
            .next_run_at
            .unwrap()
    };
    assert!(tick(&after) > tick(&before));
    assert_eq!(fx.hotkeys.calls(), vec!["+ctrl+alt+k"]);

    // The hotkey node is disabled, then the workflow is, then it is deleted.
    wf.nodes[2].disabled = true;
    fx.manager.set_workflow(wf.clone());
    assert_eq!(fx.status().len(), 1);
    assert_eq!(fx.hotkeys.calls(), vec!["+ctrl+alt+k", "-ctrl+alt+k"]);
    wf.enabled = false;
    fx.manager.set_workflow(wf);
    assert!(fx.status().is_empty());
    fx.manager.remove_workflow("wf");
    assert!(fx.status().is_empty());
}

#[test]
fn replace_all_arms_enabled_workflows_and_drops_the_rest() {
    let fx = fixture();
    let mut disabled = workflow("off", hotkey_node("Ctrl+1"));
    disabled.enabled = false;
    fx.manager.replace_all(vec![
        workflow("a", hotkey_node("Ctrl+2")),
        workflow("b", hotkey_node("Ctrl+3")),
        disabled,
        workflow("manual-only", NodeInstance::new("m", "trigger.manual")),
    ]);
    let ids: Vec<String> = fx.status().into_iter().map(|s| s.workflow_id).collect();
    assert_eq!(ids, vec!["a", "b"]);
    assert_eq!(fx.hotkeys.registered(), vec!["ctrl+2", "ctrl+3"]);

    fx.manager
        .replace_all(vec![workflow("b", hotkey_node("Ctrl+3"))]);
    assert_eq!(fx.status().len(), 1);
    assert_eq!(fx.hotkeys.registered(), vec!["ctrl+3"]);
}

#[test]
fn a_hotkey_fires_every_workflow_that_uses_it() {
    let fx = fixture();
    fx.manager
        .set_workflow(workflow("a", hotkey_node("Ctrl+Alt+K")));
    fx.manager
        .set_workflow(workflow("b", hotkey_node("ctrl + alt + k")));
    assert_eq!(fx.status().len(), 2);
    assert_eq!(fx.hotkeys.calls(), vec!["+ctrl+alt+k"], "registered once");

    fx.press("ctrl+alt+k");
    let fires = fx.wait_for_fires(2);
    assert_eq!(fires[0].type_id, HOTKEY);
    assert_eq!(fires[0].payload["shortcut"], "ctrl+alt+k");
    assert!(fires[0].payload["pressed_at"].as_i64().unwrap() > 0);
    fx.press("ctrl+alt+j");
    assert_eq!(fx.recorder.count(), 2, "an unknown shortcut does nothing");

    // Still registered while one workflow uses it.
    fx.manager.remove_workflow("a");
    fx.status();
    assert_eq!(fx.hotkeys.registered(), vec!["ctrl+alt+k"]);
    fx.manager.remove_workflow("b");
    fx.status();
    assert!(fx.hotkeys.registered().is_empty());
}

#[test]
fn a_shortcut_that_cannot_be_registered_is_reported_not_fatal() {
    let fx = fixture();
    fx.hotkeys.taken.lock().unwrap().insert("ctrl+c".into());
    fx.manager
        .set_workflow(workflow("taken", hotkey_node("Ctrl+C")));
    fx.manager
        .set_workflow(workflow("bad", hotkey_node("Ctrl+")));
    fx.manager
        .set_workflow(workflow("fine", hotkey_node("Ctrl+Alt+F")));
    let status = fx.status();
    let of = |id: &str| status.iter().find(|s| s.workflow_id == id).unwrap().clone();
    assert_eq!(of("taken").state, TriggerState::Error);
    assert!(of("taken").message.unwrap().contains("already used"));
    assert_eq!(of("bad").state, TriggerState::Error);
    assert!(of("bad").message.unwrap().contains("not a shortcut"));
    assert_eq!(of("fine").state, TriggerState::Active);

    // Without any backend (a headless build) hotkeys report that instead.
    let runtime = runtime();
    let manager = TriggerManager::spawn(
        runtime.handle(),
        Arc::new(RecorderLauncher(Arc::default())),
        ManagerOptions::default(),
    );
    manager.set_workflow(workflow("wf", hotkey_node("Ctrl+Alt+F")));
    runtime.block_on(manager.settled());
    let status = manager.status();
    assert_eq!(status[0].state, TriggerState::Error);
    assert!(
        status[0]
            .message
            .as_deref()
            .unwrap()
            .contains("not available")
    );
}

#[test]
fn overlap_policies_skip_queue_and_run_in_parallel() {
    let fx = fixture();
    let node = |id: &str, shortcut: &str, overlap: &str| {
        let mut node = hotkey_node(shortcut).with("overlap", overlap);
        node.id = id.into();
        node
    };
    fx.manager
        .set_workflow(workflow("skip", node("key", "Ctrl+1", "skip")));
    fx.manager
        .set_workflow(workflow("queue", node("key", "Ctrl+2", "queue")));
    fx.manager
        .set_workflow(workflow("parallel", node("key", "Ctrl+3", "parallel")));
    fx.recorder.hold(true);
    let count_for = |id: &str| {
        fx.recorder
            .fires()
            .iter()
            .filter(|fire| fire.key.workflow_id == id)
            .count()
    };
    let status_of = |id: &str| {
        fx.status()
            .into_iter()
            .find(|s| s.workflow_id == id)
            .unwrap()
    };

    // Skip: presses during the run are dropped.
    for _ in 0..3 {
        fx.press("ctrl+1");
    }
    assert_eq!(count_for("skip"), 1);
    assert_eq!(status_of("skip").skipped, 2);
    fx.recorder.release();
    fx.status();
    assert_eq!(count_for("skip"), 1, "nothing was kept for later");

    // Queue: one run is kept and starts when the first ends.
    for _ in 0..3 {
        fx.press("ctrl+2");
    }
    assert_eq!(count_for("queue"), 1);
    fx.recorder.release();
    fx.wait_for("the queued run", || count_for("queue") == 2);
    fx.recorder.release();
    fx.status();
    assert_eq!(count_for("queue"), 2);

    // Parallel: every press runs.
    for _ in 0..3 {
        fx.press("ctrl+3");
    }
    assert_eq!(count_for("parallel"), 3);
    assert_eq!(status_of("parallel").fired, 3);
}

#[test]
fn the_global_cap_makes_further_runs_wait_their_turn() {
    // Hotkeys have slots of their own.
    let fx = fixture_with(Limits {
        max_interactive: 2,
        ..Limits::default()
    });
    fx.manager.set_workflow(workflow(
        "wf",
        hotkey_node("Ctrl+1").with("overlap", "parallel"),
    ));
    fx.recorder.hold(true);
    for _ in 0..5 {
        fx.press("ctrl+1");
    }
    assert_eq!(fx.recorder.count(), 2, "two run, three wait");
    fx.recorder.release();
    fx.wait_for("the third run", || fx.recorder.count() == 3);
    fx.recorder.release();
    fx.recorder.release();
    fx.wait_for("all five runs", || fx.recorder.count() == 5);
    assert_eq!(fx.one_status().skipped, 0);
}

#[test]
fn a_trigger_that_fires_too_often_is_switched_off_with_an_explanation() {
    let fx = fixture();
    let wf = workflow(
        "wf",
        hotkey_node("Ctrl+1")
            .with("overlap", "parallel")
            .with("rate_limit", 3),
    );
    fx.manager.set_workflow(wf.clone());
    for _ in 0..6 {
        fx.press("ctrl+1");
    }
    assert_eq!(fx.recorder.count(), 3);
    let status = fx.one_status();
    assert_eq!(status.state, TriggerState::Error);
    let message = status.message.unwrap();
    assert!(
        message.contains("more than 3 times") && message.contains("loop"),
        "{message}"
    );
    assert!(
        fx.hotkeys.registered().is_empty(),
        "the shortcut is released"
    );

    // Saving the workflow switches it back on.
    fx.manager.set_workflow(wf);
    assert_eq!(fx.one_status().state, TriggerState::Active);
    fx.press("ctrl+1");
    assert_eq!(fx.recorder.count(), 4);
}

/// The second half of review finding 1: a workflow that does write into the folder it watches is
/// still stopped.
#[test]
fn a_workflow_that_writes_into_its_own_folder_is_stopped() {
    let fx = fixture_with(Limits {
        max_chain: 4,
        ..Limits::default()
    });
    let dir = tempfile::tempdir().unwrap();
    let node = watch_node(dir.path()).with("wait_stable", false);
    fx.manager.set_workflow(workflow("wf", node));
    assert_eq!(fx.one_status().state, TriggerState::Active);

    // The "workflow": every run writes one more file into the watched folder and says so.
    *fx.recorder.feed.lock().unwrap() = true;
    std::fs::write(dir.path().join("first.txt"), b"x").unwrap();

    fx.wait_for("the loop to be stopped", || {
        fx.manager
            .status()
            .first()
            .is_some_and(|status| status.state == TriggerState::Error)
    });
    let status = fx.one_status();
    assert!(status.message.unwrap().contains("triggers itself"));
    assert_eq!(fx.recorder.count(), 5, "generations 0 to 4 ran");
    std::thread::sleep(Duration::from_millis(400));
    assert_eq!(fx.recorder.count(), 5, "and nothing after that");
}

/// Review finding 1: files that keep arriving from outside while runs are going are not a loop.
/// (With the chain limit at 2, the fourth file used to switch the trigger off.)
#[test]
fn a_steady_stream_of_files_from_outside_is_not_mistaken_for_a_loop() {
    let fx = fixture_with(Limits {
        max_chain: 2,
        ..Limits::default()
    });
    let dir = tempfile::tempdir().unwrap();
    let node = watch_node(dir.path()).with("wait_stable", false);
    fx.manager.set_workflow(workflow("wf", node));
    assert_eq!(fx.one_status().state, TriggerState::Active);

    fx.recorder.hold(true);
    for n in 0..12 {
        // Each file appears while the run for the file before it is still going.
        std::fs::write(dir.path().join(format!("in-{n:02}.csv")), b"x").unwrap();
        fx.wait_for_fires(n + 1);
        if n > 0 {
            fx.recorder.release();
        }
    }
    let status = fx.one_status();
    assert_eq!(
        (status.state, status.fired, status.skipped, status.message),
        (TriggerState::Active, 12, 0, None)
    );
}

/// Review finding 2: a big batch dropped into the folder at once is processed completely, and
/// the trigger stays on.
#[test]
fn five_hundred_files_dropped_at_once_all_run() {
    let fx = fixture();
    let dir = tempfile::tempdir().unwrap();
    fx.manager
        .set_workflow(workflow("wf", watch_node(dir.path())));
    assert_eq!(fx.one_status().state, TriggerState::Active);
    for n in 0..500 {
        std::fs::write(dir.path().join(format!("file-{n:03}.txt")), b"data").unwrap();
    }
    let fires = fx.wait_for_fires(500);
    let names: BTreeSet<String> = fires.iter().map(file_name).collect();
    assert_eq!(names.len(), 500);
    std::thread::sleep(Duration::from_millis(300));
    let status = fx.one_status();
    assert_eq!(
        (status.state, status.fired, status.skipped, status.message),
        (TriggerState::Active, 500, 0, None)
    );
}

/// Review finding 3: a schedule that runs every second, with nothing else configured, keeps
/// running. (Its sixty-first run used to switch it off.)
#[test]
fn an_every_second_schedule_runs_for_ten_minutes_without_tripping() {
    let clock = FakeClock::at(1_780_000_000_000);
    let fx = fixture_from(|options| options.clock = clock.clone());
    let node = NodeInstance::new("tick", SCHEDULE)
        .with("every", 1)
        .with("unit", "seconds");
    fx.manager.set_workflow(workflow("wf", node));
    assert_eq!(fx.one_status().state, TriggerState::Active);

    for second in 1..=600 {
        clock.advance(Duration::from_secs(1));
        let status = fx.one_status();
        assert_eq!(status.state, TriggerState::Active, "second {second}");
        assert_eq!(status.fired + status.skipped, second);
        // The run ends at once, but word of that reaches the manager from another thread. A
        // due time that beats it there is skipped ("previous run still going"), not a trip.
        std::thread::yield_now();
    }
    let status = fx.one_status();
    assert_eq!(status.state, TriggerState::Active);
    assert!(status.fired >= 500, "{status:?}");
    assert_eq!(fx.recorder.count(), status.fired as usize);
}

/// Review finding 4: the watched folder is deleted and made again.
#[test]
fn a_watched_folder_that_disappears_is_reported_and_picked_up_again() {
    let fx = fixture();
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join("inbox");
    std::fs::create_dir(&folder).unwrap();
    fx.manager.set_workflow(workflow("wf", watch_node(&folder)));
    assert_eq!(fx.one_status().state, TriggerState::Active);
    std::fs::write(folder.join("before.txt"), b"x").unwrap();
    fx.wait_for_fires(1);

    std::fs::remove_dir_all(&folder).unwrap();
    fx.wait_for("the missing folder to be noticed", || {
        fx.one_status().state == TriggerState::Error
    });
    let message = fx.one_status().message.unwrap();
    assert!(message.contains("no longer there"), "{message}");

    std::fs::create_dir(&folder).unwrap();
    fx.wait_for("the folder to be watched again", || {
        fx.one_status().state == TriggerState::Active
    });
    assert_eq!(fx.one_status().message, None);
    std::fs::write(folder.join("after.txt"), b"x").unwrap();
    fx.wait_for("a file in the new folder to fire", || {
        fx.recorder
            .fires()
            .iter()
            .any(|fire| file_name(fire) == "after.txt")
    });
}

/// Review finding 4: a folder that is not there yet (a drive that is not plugged in) is watched
/// as soon as it appears, without saving the workflow again.
#[test]
fn a_folder_that_did_not_exist_is_watched_once_it_appears() {
    let fx = fixture();
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join("later");
    fx.manager.set_workflow(workflow("wf", watch_node(&folder)));
    assert_eq!(fx.one_status().state, TriggerState::Error);

    std::fs::create_dir(&folder).unwrap();
    fx.wait_for("the folder to be watched", || {
        fx.one_status().state == TriggerState::Active
    });
    std::fs::write(folder.join("a.txt"), b"x").unwrap();
    fx.wait_for_fires(1);
}

/// Review finding 7: a folder with files in it is moved into a folder watched with subfolders.
#[test]
fn files_in_a_folder_moved_into_a_recursive_watch_each_fire() {
    let fx = fixture();
    let dir = tempfile::tempdir().unwrap();
    let inbox = dir.path().join("inbox");
    let album = dir.path().join("staging").join("album");
    std::fs::create_dir_all(album.join("deep")).unwrap();
    std::fs::create_dir(&inbox).unwrap();
    for name in ["a.jpg", "b.jpg", "deep/c.jpg", "notes.txt"] {
        std::fs::write(album.join(name), b"x").unwrap();
    }
    let node = watch_node(&inbox)
        .with("recursive", true)
        .with("pattern", "*.jpg");
    fx.manager.set_workflow(workflow("wf", node));
    assert_eq!(fx.one_status().state, TriggerState::Active);

    std::fs::rename(&album, inbox.join("album")).unwrap();
    let fires = fx.wait_for_fires(3);
    std::thread::sleep(Duration::from_millis(600));
    let fires = if fx.recorder.count() == 3 {
        fires
    } else {
        fx.recorder.fires()
    };
    let mut names: Vec<String> = fires.iter().map(file_name).collect();
    names.sort();
    assert_eq!(
        names,
        ["a.jpg", "b.jpg", "c.jpg"],
        "one run per matching file"
    );
    for fire in &fires {
        assert_eq!(fire.payload["event"], "created");
        assert!(path_of(fire).is_file(), "{:?}", fire.payload);
    }
}

fn daily_node() -> NodeInstance {
    NodeInstance::new("tick", SCHEDULE)
        .with("every", 24)
        .with("unit", "hours")
}

const HOUR: Duration = Duration::from_secs(3_600);

/// Review finding 6: an "every 24 hours" schedule on a computer that is restarted before the
/// day is over. The time since the last run is remembered across the restart.
#[test]
fn a_long_schedule_survives_restarts_of_the_application() {
    let clock = FakeClock::at(1_780_000_000_000);
    let memory = Arc::new(FakeMemory::default());
    let start = |clock: &Arc<FakeClock>, memory: &Arc<FakeMemory>| {
        let (clock, memory) = (clock.clone(), memory.clone());
        let fx = fixture_from(|options| {
            options.clock = clock;
            options.memory = Some(memory);
        });
        fx.manager.replace_all(vec![workflow("wf", daily_node())]);
        fx
    };
    let armed_at = clock.now().wall_ms;
    let day_ms = 24 * 3_600_000;

    let first = start(&clock, &memory);
    assert_eq!(first.one_status().next_run_at, Some(armed_at + day_ms));
    assert_eq!(
        memory.mark("wf", "tick").map(|mark| mark.at_ms),
        Some(armed_at)
    );
    first.manager.shutdown();

    // Restarted six hours later: eighteen hours are left, not twenty-four.
    clock.advance(6 * HOUR);
    let second = start(&clock, &memory);
    assert_eq!(second.one_status().next_run_at, Some(armed_at + day_ms));
    assert_eq!(second.recorder.count(), 0);
    second.manager.shutdown();

    // Switched on again three days later: one run, at once, and the next one a day from now.
    clock.advance(72 * HOUR);
    let third = start(&clock, &memory);
    let now = clock.now().wall_ms;
    let status = third.one_status();
    assert_eq!(third.recorder.count(), 1, "one run for three missed days");
    assert_eq!(status.next_run_at, Some(now + day_ms));
    assert_eq!(memory.mark("wf", "tick").map(|mark| mark.at_ms), Some(now));
    let payload = &third.recorder.fires()[0].payload;
    assert_eq!(payload["scheduled_at"], armed_at + day_ms);
    assert_eq!(payload["fired_at"], now);
    third.manager.shutdown();

    // A schedule whose settings changed in the meantime starts counting afresh.
    clock.advance(30 * HOUR);
    let (changed_clock, changed_memory) = (clock.clone(), memory.clone());
    let fourth = fixture_from(|options| {
        options.clock = changed_clock;
        options.memory = Some(changed_memory);
    });
    let changed = daily_node().with("every", 12);
    fourth.manager.replace_all(vec![workflow("wf", changed)]);
    let now = clock.now().wall_ms;
    assert_eq!(fourth.one_status().next_run_at, Some(now + day_ms / 2));
    assert_eq!(fourth.recorder.count(), 0);

    // Disabling the workflow forgets the schedule.
    let mut off = workflow("wf", daily_node().with("every", 12));
    off.enabled = false;
    fourth.manager.set_workflow(off);
    assert!(fourth.status().is_empty());
    assert_eq!(memory.mark("wf", "tick"), None);
}

/// Review finding 6: the computer sleeps through several due times. One run on waking.
#[test]
fn a_schedule_that_slept_through_its_times_runs_once_on_waking() {
    let clock = FakeClock::at(1_780_000_000_000);
    let fx = fixture_from(|options| options.clock = clock.clone());
    let skipping = NodeInstance::new("skipping", SCHEDULE)
        .with("every", 6)
        .with("unit", "hours")
        .with("catch_up", false);
    let mut wf = workflow("wf", daily_node().with("every", 6));
    wf.nodes.push(skipping);
    fx.manager.set_workflow(wf);
    assert_eq!(fx.status().len(), 2);

    clock.advance(50 * HOUR);
    let status = fx.status();
    let fires = fx.recorder.fires();
    assert_eq!(fires.len(), 1, "one run for eight missed times");
    assert_eq!(fires[0].key.node_id, "tick");
    let now = clock.now().wall_ms;
    for trigger in &status {
        assert_eq!(trigger.next_run_at, Some(now + 6 * 3_600_000));
    }
    let skipped: Vec<u32> = status.iter().map(|trigger| trigger.skipped).collect();
    assert_eq!(
        skipped,
        [1, 0],
        "the other schedule is set to skip what it missed"
    );

    // And nothing more until the next due time.
    clock.advance(Duration::from_secs(60));
    fx.status();
    assert_eq!(fx.recorder.count(), 1);
}

/// Review finding 8: a key press does not wait behind long runs of other workflows, and one that
/// cannot start in time is dropped instead of starting minutes later.
#[test]
fn hotkeys_have_slots_of_their_own_and_do_not_start_late() {
    let clock = FakeClock::at(1_780_000_000_000);
    let fx = fixture_from(|options| {
        options.clock = clock.clone();
        options.limits.max_interactive = 2;
    });
    // Four long runs of something else take every shared slot, and more are waiting.
    let busy = NodeInstance::new("busy", APP_LAUNCHED)
        .with("process", "worker")
        .with("overlap", "parallel");
    fx.manager.set_workflow(workflow("long", busy));
    for (n, shortcut) in ["Ctrl+1", "Ctrl+2", "Ctrl+3"].into_iter().enumerate() {
        fx.manager
            .set_workflow(workflow(&format!("key{n}"), hotkey_node(shortcut)));
    }
    fx.recorder.hold(true);
    // The program starts six times: four runs take the shared slots, the others wait.
    for round in 0..13 {
        let running = if round % 2 == 0 {
            Vec::new()
        } else {
            vec!["worker".to_owned()]
        };
        *fx.processes.lock().unwrap() = running;
        clock.advance(Duration::from_millis(20));
        fx.status();
    }
    let before = fx.recorder.count();
    assert_eq!(before, 4, "every shared slot is taken by a long run");

    fx.press("ctrl+1");
    fx.press("ctrl+2");
    assert_eq!(fx.recorder.count(), before + 2, "both start at once");

    // Both hotkey slots are taken: the third press waits, but only for ten seconds.
    fx.press("ctrl+3");
    assert_eq!(fx.recorder.count(), before + 2);
    clock.advance(Duration::from_secs(9));
    let third = |status: Vec<TriggerStatus>| {
        status
            .into_iter()
            .find(|trigger| trigger.workflow_id == "key2")
            .unwrap()
    };
    assert_eq!(third(fx.status()).skipped, 0);
    clock.advance(Duration::from_secs(2));
    let status = third(fx.status());
    assert_eq!(status.skipped, 1);
    let message = status.message.unwrap();
    assert!(message.contains("waited too long"), "{message}");

    // Twenty minutes later the slots free up: the old key press does not come back to life.
    clock.advance(Duration::from_secs(1_200));
    let held = fx.recorder.held.lock().unwrap().len();
    for _ in 0..held {
        fx.recorder.release();
    }
    fx.runtime.block_on(async {
        tokio::time::sleep(Duration::from_millis(200)).await;
    });
    fx.status();
    let late: Vec<Fire> = fx.recorder.fires().split_off(before + 2);
    assert!(late.iter().all(|fire| fire.type_id != HOTKEY), "{late:?}");
    // The key works again.
    fx.recorder.hold(false);
    fx.press("ctrl+3");
    assert_eq!(fx.recorder.fires().last().unwrap().key.workflow_id, "key2");
}

#[test]
fn pausing_disarms_everything_and_resuming_arms_it_again() {
    let fx = fixture();
    let dir = tempfile::tempdir().unwrap();
    fx.manager
        .set_workflow(workflow("keys", hotkey_node("Ctrl+1")));
    fx.manager
        .set_workflow(workflow("files", watch_node(dir.path())));
    assert!(fx.status().iter().all(|s| s.state == TriggerState::Active));

    fx.manager.set_paused(true);
    assert!(fx.manager.is_paused());
    assert!(fx.status().iter().all(|s| s.state == TriggerState::Paused));
    assert!(fx.hotkeys.registered().is_empty());
    fx.press("ctrl+1");
    std::fs::write(dir.path().join("while-paused.txt"), b"x").unwrap();
    std::thread::sleep(Duration::from_millis(400));
    assert_eq!(fx.recorder.count(), 0);

    // A workflow enabled while paused is paused too.
    fx.manager
        .set_workflow(workflow("late", hotkey_node("Ctrl+2")));
    assert_eq!(fx.status().len(), 3);
    assert!(fx.hotkeys.registered().is_empty());

    fx.manager.set_paused(false);
    assert!(fx.status().iter().all(|s| s.state == TriggerState::Active));
    assert_eq!(fx.hotkeys.registered(), vec!["ctrl+1", "ctrl+2"]);
    fx.press("ctrl+1");
    std::fs::write(dir.path().join("after.txt"), b"x").unwrap();
    let fires = fx.wait_for_fires(2);
    assert!(
        fires
            .iter()
            .all(|fire| fire.type_id == HOTKEY || file_name(fire) == "after.txt")
    );
}

#[test]
fn an_app_trigger_fires_when_the_program_starts() {
    let fx = fixture();
    *fx.processes.lock().unwrap() = vec!["explorer.exe".into()];
    let node = NodeInstance::new("app", APP_LAUNCHED).with("process", "Notepad.exe");
    fx.manager.set_workflow(workflow("wf", node));
    assert_eq!(fx.one_status().state, TriggerState::Active);
    std::thread::sleep(Duration::from_millis(150));
    assert_eq!(fx.recorder.count(), 0);

    fx.processes.lock().unwrap().push("notepad.exe".into());
    let fires = fx.wait_for_fires(1);
    assert_eq!(fires[0].type_id, APP_LAUNCHED);
    assert_eq!(fires[0].payload["name"], "Notepad.exe");
    assert_eq!(fires[0].payload["event"], "started");
    assert_eq!(fires[0].payload["count"], 1);
    std::thread::sleep(Duration::from_millis(150));
    assert_eq!(fx.recorder.count(), 1, "still running is not another start");
}

#[test]
fn a_run_that_cannot_start_is_reported_on_the_trigger() {
    let fx = fixture();
    fx.manager
        .set_workflow(workflow("wf", hotkey_node("Ctrl+1")));
    *fx.recorder.fail_with.lock().unwrap() = Some("the workflow is not valid".into());
    fx.press("ctrl+1");
    let status = fx.one_status();
    assert_eq!(status.state, TriggerState::Active, "it stays armed");
    assert_eq!(status.fired, 0);
    assert!(
        status
            .message
            .unwrap()
            .contains("the workflow is not valid")
    );

    // The failed start did not leave the trigger "busy".
    *fx.recorder.fail_with.lock().unwrap() = None;
    fx.press("ctrl+1");
    assert_eq!(fx.recorder.count(), 1);
    assert_eq!(fx.one_status().message, None);
}

#[test]
fn status_changes_are_announced() {
    let runtime = runtime();
    let changes = Arc::new(Mutex::new(0_u32));
    let counter = changes.clone();
    let options = ManagerOptions {
        hotkeys: Some(Arc::new(FakeHotkeys::default())),
        on_change: Some(Arc::new(move || *counter.lock().unwrap() += 1)),
        ..ManagerOptions::default()
    };
    let manager = TriggerManager::spawn(
        runtime.handle(),
        Arc::new(RecorderLauncher(Arc::default())),
        options,
    );
    let wf = workflow("wf", hotkey_node("Ctrl+1"));
    manager.set_workflow(wf.clone());
    runtime.block_on(manager.settled());
    assert_eq!(*changes.lock().unwrap(), 1);
    manager.set_workflow(wf);
    runtime.block_on(manager.settled());
    assert_eq!(*changes.lock().unwrap(), 1, "nothing changed");
    manager.set_paused(true);
    runtime.block_on(manager.settled());
    assert_eq!(*changes.lock().unwrap(), 2);

    manager.shutdown();
    runtime.block_on(manager.settled());
}

#[test]
fn a_fired_trigger_runs_the_workflow_on_the_engine() {
    let runtime = runtime();
    let mut registry = NodeRegistry::with_builtins();
    das_triggers::register(&mut registry);
    let sink = Arc::new(MemorySink::new());
    let engine = Engine::new(
        runtime.handle().clone(),
        Arc::new(registry),
        sink.clone(),
        EngineOptions::default(),
    );
    let options = ManagerOptions {
        hotkeys: Some(Arc::new(FakeHotkeys::default())),
        ..ManagerOptions::default()
    };
    let manager = TriggerManager::spawn(
        runtime.handle(),
        Arc::new(EngineLauncher::new(engine)),
        options,
    );

    let mut wf = workflow("wf", hotkey_node("Ctrl+Alt+R"));
    wf.nodes[1]
        .config
        .insert("message".into(), json!("pressed {{ trigger.shortcut }}"));
    manager.set_workflow(wf);
    manager.hotkey_pressed("ctrl+alt+r");

    let start = Instant::now();
    let events = loop {
        let events = sink.events();
        if events
            .iter()
            .any(|event| matches!(event, ExecutionEvent::ExecutionFinished { .. }))
        {
            break events;
        }
        assert!(
            start.elapsed() < PATIENCE,
            "the workflow never finished: {events:?}"
        );
        std::thread::sleep(Duration::from_millis(10));
    };
    let text = serde_json::to_string(&events).unwrap();
    assert!(
        text.contains(r#""trigger_kind":"trigger.hotkey""#),
        "{text}"
    );
    assert!(text.contains(r#""trigger_node_id":"key""#), "{text}");
    assert!(text.contains("pressed ctrl+alt+r"), "{text}");
    assert!(text.contains(r#""status":"success""#), "{text}");

    runtime.block_on(manager.settled());
    let status = manager.status();
    assert_eq!(
        (status[0].fired, status[0].message.clone()),
        (1, None::<String>)
    );
}
