//! The trigger manager end to end: real file events in a temporary folder, a real timer, and
//! fakes for the parts that need a desktop (hotkeys, the process list).

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use das_core::{
    Edge, Engine, EngineOptions, ExecutionEvent, MemorySink, NodeInstance, NodeRegistry, Workflow,
};
use das_triggers::apps::{ProcessLister, normalize_process_name};
use das_triggers::{
    APP_LAUNCHED, EngineLauncher, FILE_WATCH, Fire, HOTKEY, HotkeyBackend, Launcher, Limits,
    ManagerOptions, RunFuture, SCHEDULE, TriggerManager, TriggerState, TriggerStatus,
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
        self.0.fires.lock().unwrap().push(fire.clone());
        if *self.0.hold.lock().unwrap() {
            let (tx, rx) = oneshot::channel();
            self.0.held.lock().unwrap().push(tx);
            Ok(Box::pin(async move {
                let _ = rx.await;
            }))
        } else {
            Ok(Box::pin(async {}))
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

fn fixture_with(limits: Limits) -> Fixture {
    let runtime = runtime();
    let recorder = Arc::new(Recorder::default());
    let hotkeys = Arc::new(FakeHotkeys::default());
    let processes = Arc::new(Mutex::new(Vec::new()));
    let options = ManagerOptions {
        limits,
        hotkeys: Some(hotkeys.clone()),
        processes: Box::new(FakeProcesses(processes.clone())),
        app_poll: Duration::from_millis(20),
        ..ManagerOptions::default()
    };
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
    // macOS reports what happened to a path shortly before the watch started together with
    // what happens next, so this file's creation would merge with its removal below and look
    // like a file that came and went. Let the creation age out first.
    if cfg!(target_os = "macos") {
        std::thread::sleep(Duration::from_secs(3));
    }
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
    let fx = fixture_with(Limits {
        max_concurrent: 2,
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

#[test]
fn a_workflow_that_writes_into_its_own_folder_is_stopped() {
    let fx = fixture_with(Limits {
        max_chain: 4,
        ..Limits::default()
    });
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().to_path_buf();
    // Queued, so each run is started by exactly the file the run before it wrote.
    let node = watch_node(&folder)
        .with("wait_stable", false)
        .with("overlap", "queue");
    fx.manager.set_workflow(workflow("wf", node));
    assert_eq!(fx.one_status().state, TriggerState::Active);
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let stopped =
        |stop: &Arc<std::sync::atomic::AtomicBool>| stop.load(std::sync::atomic::Ordering::SeqCst);

    // The "workflow": every run writes one more file into the watched folder.
    let recorder = fx.recorder.clone();
    let writer_stop = stop.clone();
    let writer = std::thread::spawn(move || {
        let mut written = 0;
        while !stopped(&writer_stop) {
            let runs = recorder.count();
            if runs > written {
                written = runs;
                std::fs::write(folder.join(format!("copy-{written}.txt")), b"x").unwrap();
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    });
    fx.recorder.hold(true);
    let recorder = fx.recorder.clone();
    let releaser_stop = stop.clone();
    let releaser = std::thread::spawn(move || {
        while !stopped(&releaser_stop) {
            // Each run lasts long enough for the file it wrote to be noticed.
            std::thread::sleep(Duration::from_millis(150));
            if !recorder.held.lock().unwrap().is_empty() {
                recorder.release();
            }
        }
    });

    std::fs::write(dir.path().join("first.txt"), b"x").unwrap();
    let tripped = || {
        fx.manager
            .status()
            .first()
            .is_some_and(|s| s.state == TriggerState::Error)
    };
    let start = Instant::now();
    while !tripped() && start.elapsed() < PATIENCE {
        std::thread::sleep(Duration::from_millis(10));
    }
    if !tripped() {
        stop.store(true, std::sync::atomic::Ordering::SeqCst);
        panic!(
            "the loop was never stopped after {} runs",
            fx.recorder.count()
        );
    }
    let status = fx.manager.status().remove(0);
    assert!(status.message.unwrap().contains("trigger itself"));
    assert_eq!(fx.recorder.count(), 5, "generations 0 to 4 ran");
    stop.store(true, std::sync::atomic::Ordering::SeqCst);
    writer.join().unwrap();
    releaser.join().unwrap();
}

#[test]
fn a_burst_of_files_all_run_without_tripping_loop_protection() {
    let fx = fixture();
    let dir = tempfile::tempdir().unwrap();
    fx.manager
        .set_workflow(workflow("wf", watch_node(dir.path())));
    assert_eq!(fx.one_status().state, TriggerState::Active);
    for n in 0..40 {
        std::fs::write(dir.path().join(format!("file-{n:02}.txt")), b"data").unwrap();
    }
    let fires = fx.wait_for_fires(40);
    let names: BTreeSet<String> = fires.iter().map(file_name).collect();
    assert_eq!(names.len(), 40);
    let status = fx.one_status();
    assert_eq!((status.state, status.skipped), (TriggerState::Active, 0));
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
