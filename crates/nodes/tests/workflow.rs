//! Engine-level tests: the action nodes inside real workflows, run by `das-core`'s executor on
//! the same kind of runtime the application uses.

use std::fs;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use das_core::{
    Edge, Engine, EngineOptions, ExecutionReport, ExecutionStatus, MemorySink, NodeInstance,
    NodeRegistry, NodeStatus, TriggerInfo, Workflow,
};
use image::{Rgb, RgbImage};
use serde_json::{Value, json};
use tempfile::tempdir;

struct Harness {
    runtime: tokio::runtime::Runtime,
    engine: Engine,
}

fn harness() -> Harness {
    // The application's runtime: two workers, timers only. Process and HTTP nodes must work on
    // it even though it has no IO driver.
    let runtime = das_core::build_runtime().expect("runtime builds");
    let mut registry = NodeRegistry::with_builtins();
    das_nodes::register(&mut registry);
    let engine = Engine::new(
        runtime.handle().clone(),
        Arc::new(registry),
        Arc::new(MemorySink::new()),
        EngineOptions::default(),
    );
    Harness { runtime, engine }
}

impl Harness {
    fn run(&self, workflow: &Workflow) -> ExecutionReport {
        let issues = self.engine.validate(workflow);
        assert!(issues.is_empty(), "the workflow is valid: {issues:?}");
        self.runtime
            .block_on(self.engine.run(workflow, TriggerInfo::manual(Value::Null)))
            .unwrap_or_else(|err| panic!("workflow should start: {err:?}"))
    }
}

fn workflow(nodes: Vec<NodeInstance>, edges: Vec<Edge>) -> Workflow {
    let mut workflow = Workflow::new("Test workflow");
    workflow.id = "wf".into();
    workflow.nodes = nodes;
    workflow.edges = edges;
    workflow
}

fn node(id: &str, type_id: &str) -> NodeInstance {
    NodeInstance::new(id, type_id)
}

fn text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

fn output<'r>(report: &'r ExecutionReport, id: &str) -> &'r Value {
    &report
        .node(id)
        .unwrap_or_else(|| panic!("no node {id}"))
        .output
}

fn assert_success(report: &ExecutionReport) {
    let failed: Vec<_> = report
        .nodes
        .iter()
        .filter_map(|node| {
            node.error
                .as_ref()
                .map(|err| format!("{}: {err}", node.node_id))
        })
        .collect();
    assert_eq!(
        report.status,
        ExecutionStatus::Success,
        "{:?} {failed:?}",
        report.error
    );
}

#[test]
fn list_folder_loop_resize_and_move() {
    let dir = tempdir().expect("temp dir");
    let inbox = dir.path().join("inbox");
    let done = dir.path().join("done");
    fs::create_dir(&inbox).expect("mkdir");
    for (name, width, height) in [("a.png", 400, 200), ("b.png", 300, 300), ("c.png", 90, 60)] {
        RgbImage::from_pixel(width, height, Rgb([200, 80, 40]))
            .save(inbox.join(name))
            .expect("save image");
    }
    fs::write(inbox.join("notes.txt"), "not an image").expect("write");

    let wf = workflow(
        vec![
            node("start", "trigger.manual"),
            node("list", "files.list")
                .with("folder", text(&inbox))
                .with("pattern", "*.png"),
            node("each", "logic.loop").with("items", "{{ input.files }}"),
            // Defaults do the wiring: the image and the file to move are `{{ input.path }}`.
            node("resize", "image.resize").with("width", 120).with(
                "destination",
                "{{ input.parent }}/thumb_{{ index }}_{{ input.name }}",
            ),
            node("move", "files.move").with("destination", format!("{}/", text(&done))),
            node("after", "util.log").with("message", "moved {{ input.count }} thumbnails"),
        ],
        vec![
            Edge::new("start", "list"),
            Edge::new("list", "each"),
            Edge::from_port("each", "item", "resize"),
            Edge::new("resize", "move"),
            Edge::from_port("each", "done", "after"),
        ],
    );

    let h = harness();
    let report = h.run(&wf);
    assert_success(&report);

    assert_eq!(output(&report, "list")["count"], 3);
    assert_eq!(report.node("resize").expect("resize").run_count, 3);
    assert_eq!(report.node("move").expect("move").run_count, 3);
    assert_eq!(output(&report, "each")["count"], 3);
    let results = output(&report, "each")["results"]
        .as_array()
        .expect("results");
    assert_eq!(results[0]["name"], "thumb_0_a.png");
    assert_eq!(results[0]["skipped"], false);

    // Thumbnails were made next to the originals, then moved; the originals stayed.
    for (name, expected) in [
        ("thumb_0_a.png", (120, 60)),
        ("thumb_1_b.png", (120, 120)),
        ("thumb_2_c.png", (90, 60)), // already small: not enlarged
    ] {
        let moved = done.join(name);
        assert_eq!(
            image::image_dimensions(&moved).expect("thumbnail"),
            expected,
            "{name}"
        );
        assert!(
            !inbox.join(name).exists(),
            "{name} was moved out of the inbox"
        );
    }
    assert_eq!(
        fs::read_dir(&inbox).expect("list").count(),
        4,
        "originals and notes stay"
    );
    assert_eq!(fs::read_dir(&done).expect("list").count(), 3);
}

#[test]
fn command_output_feeds_file_nodes_on_the_app_runtime() {
    let dir = tempdir().expect("temp dir");
    let report_file = dir.path().join("out").join("report.txt");
    let (program, args) = if cfg!(windows) {
        ("cmd", json!(["/D", "/C", "echo from-command"]))
    } else {
        ("sh", json!(["-c", "echo from-command"]))
    };
    let script = if cfg!(windows) {
        "echo %DAS_INPUT%"
    } else {
        "echo \"$DAS_INPUT\""
    };

    let wf = workflow(
        vec![
            node("start", "trigger.manual"),
            node("cmd", "app.run_command")
                .with("program", program)
                .with("args", args),
            node("script", "script.shell")
                .with("script", script)
                .with("input", "{{ upper(input.result) }}"),
            node("write", "files.write_text")
                .with("path", text(&report_file))
                .with(
                    "content",
                    "{{ nodes.cmd.output.result }} / {{ input.result }}",
                ),
            node("read", "files.read_text"),
            node("zip", "archive.compress")
                .with("sources", json!(["{{ input.path }}"]))
                .with("destination", text(&dir.path().join("report.zip"))),
        ],
        vec![
            Edge::new("start", "cmd"),
            Edge::new("cmd", "script"),
            Edge::new("script", "write"),
            Edge::new("write", "read"),
            Edge::new("read", "zip"),
        ],
    );

    let h = harness();
    let report = h.run(&wf);
    assert_success(&report);
    assert_eq!(
        output(&report, "read")["content"],
        "from-command / FROM-COMMAND"
    );
    assert_eq!(output(&report, "zip")["files"], 1);
    assert!(dir.path().join("report.zip").is_file());
}

#[test]
fn a_failing_node_fails_the_run_with_a_readable_error() {
    let dir = tempdir().expect("temp dir");
    let wf = workflow(
        vec![
            node("start", "trigger.manual"),
            node("read", "files.read_text").with("path", text(&dir.path().join("missing.txt"))),
            node("never", "files.delete"),
        ],
        vec![Edge::new("start", "read"), Edge::new("read", "never")],
    );
    let h = harness();
    let report = h.run(&wf);
    assert_eq!(report.status, ExecutionStatus::Failed);
    let error = report
        .node("read")
        .expect("read")
        .error
        .clone()
        .expect("error");
    assert!(error.starts_with("cannot read "), "{error}");
    assert!(error.contains("missing.txt"), "{error}");
    assert_ne!(
        report.node("never").expect("never").status,
        NodeStatus::Success
    );
}

#[test]
fn cancelling_an_execution_stops_a_running_command() {
    let dir = tempdir().expect("temp dir");
    let marker = dir.path().join("late.txt");
    let (program, args) = if cfg!(windows) {
        (
            "cmd",
            json!([
                "/D",
                "/C",
                "ping -n 5 127.0.0.1 >nul & echo late> %DAS_MARKER%"
            ]),
        )
    } else {
        ("sh", json!(["-c", "sleep 4; echo late > \"$DAS_MARKER\""]))
    };
    let wf = workflow(
        vec![
            node("start", "trigger.manual"),
            node("slow", "app.run_command")
                .with("program", program)
                .with("args", args)
                .with("env", json!({ "DAS_MARKER": text(&marker) })),
        ],
        vec![Edge::new("start", "slow")],
    );

    let h = harness();
    let started = Instant::now();
    let handle = h
        .engine
        .start(wf, TriggerInfo::manual(Value::Null))
        .unwrap_or_else(|err| panic!("workflow should start: {err:?}"));
    std::thread::sleep(Duration::from_millis(700));
    assert!(
        h.engine.cancel(handle.execution_id()),
        "the execution is running"
    );
    let report = h.runtime.block_on(handle.wait());

    assert_eq!(report.status, ExecutionStatus::Cancelled);
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "cancelled promptly"
    );
    std::thread::sleep(Duration::from_secs(5));
    assert!(!marker.exists(), "the command was killed, not left running");
}
