//! Behavioural tests of the executor, driven through the public [`Engine`] API.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::{
    ConfigField, Edge, Engine, EngineError, EngineOptions, ExecutionEvent, ExecutionReport,
    ExecutionStatus, IssueCode, LogLevel, MemorySink, Node, NodeCategory, NodeContext, NodeError,
    NodeInstance, NodeMeta, NodeOutput, NodeRegistry, NodeStatus, TriggerInfo, TriggerNode,
    Workflow, async_trait,
};

/// `test.emit`: outputs its `value` config.
struct Emit;

#[async_trait]
impl Node for Emit {
    fn meta(&self) -> NodeMeta {
        NodeMeta::new("test.emit", "Emit", NodeCategory::Utility)
            .field(ConfigField::json("value", "Value"))
    }

    async fn execute(&self, ctx: &mut NodeContext<'_>) -> Result<NodeOutput, NodeError> {
        Ok(NodeOutput::new(ctx.get("value").clone()))
    }
}

/// `test.fail`: always fails with its `message` config.
struct Fail;

#[async_trait]
impl Node for Fail {
    fn meta(&self) -> NodeMeta {
        NodeMeta::new("test.fail", "Fail", NodeCategory::Utility)
            .field(ConfigField::text("message", "Message").default("boom"))
            .field(ConfigField::expression("when", "When").default("true"))
    }

    async fn execute(&self, ctx: &mut NodeContext<'_>) -> Result<NodeOutput, NodeError> {
        if ctx.eval_condition(ctx.str("when")?, &[])? {
            return Err(NodeError::new(ctx.str("message")?));
        }
        Ok(NodeOutput::new(ctx.input().clone()))
    }
}

/// `test.count`: counts how often it ran.
struct Count(Arc<AtomicUsize>);

#[async_trait]
impl Node for Count {
    fn meta(&self) -> NodeMeta {
        NodeMeta::new("test.count", "Count", NodeCategory::Utility)
    }

    async fn execute(&self, ctx: &mut NodeContext<'_>) -> Result<NodeOutput, NodeError> {
        let runs = self.0.fetch_add(1, Ordering::SeqCst) + 1;
        Ok(NodeOutput::new(
            json!({ "runs": runs, "input": ctx.input() }),
        ))
    }
}

struct Harness {
    runtime: tokio::runtime::Runtime,
    engine: Engine,
    sink: Arc<MemorySink>,
    counter: Arc<AtomicUsize>,
}

fn harness_with(options: EngineOptions) -> Harness {
    let runtime = crate::build_runtime().expect("runtime builds");
    let counter = Arc::new(AtomicUsize::new(0));
    let mut registry = NodeRegistry::with_builtins();
    registry.register(Emit);
    registry.register(Fail);
    registry.register(Count(Arc::clone(&counter)));
    registry.register(TriggerNode::new(NodeMeta::trigger("trigger.file", "File")));
    let sink = Arc::new(MemorySink::new());
    let engine = Engine::new(
        runtime.handle().clone(),
        Arc::new(registry),
        sink.clone(),
        options,
    );
    Harness {
        runtime,
        engine,
        sink,
        counter,
    }
}

fn harness() -> Harness {
    harness_with(EngineOptions::default())
}

impl Harness {
    fn run(&self, workflow: &Workflow) -> ExecutionReport {
        self.run_with(workflow, TriggerInfo::manual(Value::Null))
    }

    fn run_with(&self, workflow: &Workflow, trigger: TriggerInfo) -> ExecutionReport {
        self.runtime
            .block_on(self.engine.run(workflow, trigger))
            .unwrap_or_else(|err| panic!("workflow should start: {err:?}"))
    }

    fn logs(&self) -> Vec<(LogLevel, String)> {
        self.sink
            .events()
            .into_iter()
            .filter_map(|event| match event {
                ExecutionEvent::Log { entry, .. } => Some((entry.level, entry.message)),
                _ => None,
            })
            .collect()
    }
}

fn workflow(nodes: Vec<NodeInstance>, edges: Vec<Edge>) -> Workflow {
    let mut wf = Workflow::new("Test workflow");
    wf.id = "wf".into();
    wf.nodes = nodes;
    wf.edges = edges;
    wf
}

fn node(id: &str, type_id: &str) -> NodeInstance {
    NodeInstance::new(id, type_id)
}

fn emit(id: &str, value: Value) -> NodeInstance {
    node(id, "test.emit").with("value", value)
}

fn status(report: &ExecutionReport, id: &str) -> NodeStatus {
    report
        .node(id)
        .unwrap_or_else(|| panic!("no node {id}"))
        .status
}

fn output<'r>(report: &'r ExecutionReport, id: &str) -> &'r Value {
    &report
        .node(id)
        .unwrap_or_else(|| panic!("no node {id}"))
        .output
}

#[test]
fn runs_a_chain_and_passes_data_along() {
    let h = harness();
    let mut wf = workflow(
        vec![
            node("start", "trigger.manual"),
            emit(
                "make",
                json!({ "path": "/tmp/{{ vars.name }}.txt", "size": "{{ trigger.size * 2 }}" }),
            ),
            node("log", "util.log").with(
                "message",
                "made {{ nodes.make.output.path }} ({{ input.size }})",
            ),
            node("set", "logic.set_variable")
                .with("name", "seen")
                .with("value", "{{ basename(input.path) }}"),
        ],
        vec![
            Edge::new("start", "make"),
            Edge::new("make", "log"),
            Edge::new("log", "set"),
        ],
    );
    wf.variables.insert("name".into(), json!("report"));

    let report = h.run_with(&wf, TriggerInfo::manual(json!({ "size": 21 })));

    assert_eq!(report.status, ExecutionStatus::Success);
    assert_eq!(report.error, None);
    assert_eq!(output(&report, "start"), &json!({ "size": 21 }));
    assert_eq!(
        output(&report, "make"),
        &json!({ "path": "/tmp/report.txt", "size": 42 })
    );
    assert_eq!(report.variables["seen"], "report.txt");
    assert!(
        report
            .nodes
            .iter()
            .all(|n| n.status == NodeStatus::Success && n.run_count == 1)
    );
    assert!(
        report
            .nodes
            .iter()
            .all(|n| n.started_at.is_some() && n.ended_at.is_some())
    );
    assert_eq!(report.node("log").expect("log").node_name, "Log");
    assert_eq!(
        h.logs(),
        [(LogLevel::Info, "made /tmp/report.txt (42)".to_owned())]
    );
}

#[test]
fn emits_a_well_formed_event_stream() {
    let h = harness();
    let wf = workflow(
        vec![node("start", "trigger.manual"), node("log", "util.log")],
        vec![Edge::new("start", "log")],
    );
    let report = h.run(&wf);

    let kinds: Vec<String> = h
        .sink
        .events()
        .iter()
        .map(|event| {
            assert_eq!(event.execution_id(), report.execution_id);
            match event {
                ExecutionEvent::ExecutionStarted {
                    workflow_name,
                    trigger_kind,
                    ..
                } => {
                    assert_eq!(workflow_name, "Test workflow");
                    assert_eq!(trigger_kind, "manual");
                    "started".to_owned()
                }
                ExecutionEvent::NodeStarted { node_id, .. } => format!("start:{node_id}"),
                ExecutionEvent::NodeFinished { node, .. } => {
                    format!("end:{}:{}", node.node_id, node.status.as_str())
                }
                ExecutionEvent::Log { .. } => "log".to_owned(),
                ExecutionEvent::ExecutionFinished { status, .. } => {
                    format!("finished:{}", status.as_str())
                }
            }
        })
        .collect();
    assert_eq!(
        kinds,
        [
            "started",
            "start:start",
            "end:start:success",
            "start:log",
            "end:log:success",
            "finished:success"
        ]
    );
}

#[test]
fn if_routes_to_one_branch_and_skips_the_other() {
    let h = harness();
    let wf = workflow(
        vec![
            emit("src", json!({ "size": 5 })),
            node("if", "logic.if").with("condition", "input.size > 3"),
            emit("big", json!("big")),
            emit("small", json!("small")),
            emit("small_child", json!("child")),
            node("merge", "util.log"),
        ],
        vec![
            Edge::new("src", "if"),
            Edge::from_port("if", "true", "big"),
            Edge::from_port("if", "false", "small"),
            Edge::new("small", "small_child"),
            Edge::new("big", "merge"),
            Edge::new("small_child", "merge"),
        ],
    );
    let report = h.run(&wf);

    assert_eq!(report.status, ExecutionStatus::Success);
    assert_eq!(
        output(&report, "if"),
        &json!({ "size": 5 }),
        "if passes its input through"
    );
    assert_eq!(status(&report, "big"), NodeStatus::Success);
    assert_eq!(status(&report, "small"), NodeStatus::Skipped);
    assert_eq!(status(&report, "small_child"), NodeStatus::Skipped);
    assert_eq!(
        status(&report, "merge"),
        NodeStatus::Success,
        "runs when any input is live"
    );
    assert_eq!(output(&report, "merge"), &json!("big"));
    assert_eq!(report.node("small").expect("small").run_count, 0);

    let mut other = wf.clone();
    other.nodes[1] = node("if", "logic.if").with("condition", "{{ input.size > 30 }}");
    let report = h.run(&other);
    assert_eq!(status(&report, "big"), NodeStatus::Skipped);
    assert_eq!(output(&report, "merge"), &json!("child"));
}

#[test]
fn filter_keeps_matching_items_and_gates_single_values() {
    let h = harness();
    let wf = workflow(
        vec![
            emit("src", json!([{ "n": 1 }, { "n": 5 }, { "n": 9 }])),
            node("filter", "logic.filter").with("condition", "item.n > 2 && index < 2"),
            emit("one", json!({ "ext": "png" })),
            node("gate", "logic.filter").with("condition", "{{ item.ext == 'jpg' }}"),
            node("after_gate", "util.log"),
        ],
        vec![
            Edge::new("src", "filter"),
            Edge::new("one", "gate"),
            Edge::new("gate", "after_gate"),
        ],
    );
    let report = h.run(&wf);
    assert_eq!(output(&report, "filter"), &json!([{ "n": 5 }]));
    assert_eq!(status(&report, "gate"), NodeStatus::Success);
    assert_eq!(status(&report, "after_gate"), NodeStatus::Skipped);
}

#[test]
fn loop_runs_its_body_once_per_item() {
    let h = harness();
    let mut wf = workflow(
        vec![
            emit("src", json!([10, 20, 30])),
            node("loop", "logic.loop"),
            node("add", "logic.set_variable")
                .with("name", "sum")
                .with("value", "{{ vars.sum + item * (index + 1) }}"),
            emit(
                "label",
                json!("#{{ index }}={{ input }} of {{ nodes.loop.output.count }}"),
            ),
            node("count", "test.count"),
            node("after", "util.log").with("message", "sum={{ vars.sum }} n={{ input.count }}"),
        ],
        vec![
            Edge::new("src", "loop"),
            Edge::from_port("loop", "item", "add"),
            Edge::new("add", "label"),
            Edge::from_port("loop", "item", "count"),
            Edge::from_port("loop", "done", "after"),
        ],
    );
    wf.variables.insert("sum".into(), json!(0));
    let report = h.run(&wf);

    assert_eq!(
        report.status,
        ExecutionStatus::Success,
        "{:?}",
        report.error
    );
    assert_eq!(report.variables["sum"], 10 + 40 + 90);
    assert_eq!(h.counter.load(Ordering::SeqCst), 3);
    let add = report.node("add").expect("add");
    assert_eq!((add.run_count, add.status), (3, NodeStatus::Success));
    assert_eq!(
        output(&report, "label"),
        &json!("#2=30 of 3"),
        "record keeps the last iteration"
    );
    assert_eq!(report.node("loop").expect("loop").run_count, 1);
    assert_eq!(output(&report, "loop")["count"], 3);
    // `results` holds the output of the last node of each iteration.
    assert_eq!(output(&report, "loop")["results"][1]["runs"], 2);
    assert_eq!(h.logs(), [(LogLevel::Info, "sum=140 n=3".to_owned())]);

    let iterations: Vec<Option<u32>> = h
        .sink
        .events()
        .iter()
        .filter_map(|event| match event {
            ExecutionEvent::NodeStarted {
                node_id, iteration, ..
            } if node_id == "add" => Some(*iteration),
            _ => None,
        })
        .collect();
    assert_eq!(iterations, [Some(0), Some(1), Some(2)]);
}

#[test]
fn nested_loops_and_branches_inside_a_loop() {
    let h = harness();
    let mut wf = workflow(
        vec![
            node("outer", "logic.loop").with("items", json!([[1, 2], [3], []])),
            node("inner", "logic.loop").with("items", "{{ item }}"),
            node("if", "logic.if").with("condition", "item % 2 == 1"),
            node("odd", "logic.set_variable")
                .with("name", "odd")
                .with("value", "{{ vars.odd + [item] }}"),
            node("rows", "logic.set_variable")
                .with("name", "rows")
                .with("value", "{{ vars.rows + [input.count] }}"),
        ],
        vec![
            Edge::from_port("outer", "item", "inner"),
            Edge::from_port("inner", "item", "if"),
            Edge::from_port("if", "true", "odd"),
            Edge::from_port("inner", "done", "rows"),
        ],
    );
    wf.variables.insert("odd".into(), json!([]));
    wf.variables.insert("rows".into(), json!([]));
    let report = h.run(&wf);

    assert_eq!(
        report.status,
        ExecutionStatus::Success,
        "{:?}",
        report.error
    );
    assert_eq!(report.variables["odd"], json!([1, 3]));
    assert_eq!(report.variables["rows"], json!([2, 1, 0]));
    assert_eq!(report.node("inner").expect("inner").run_count, 3);
    assert_eq!(report.node("if").expect("if").run_count, 3);
    assert_eq!(report.node("odd").expect("odd").run_count, 2);
}

#[test]
fn empty_and_invalid_loop_inputs() {
    let h = harness();
    let wf = workflow(
        vec![
            node("loop", "logic.loop").with("items", json!([])),
            node("body", "test.count"),
            node("after", "util.log"),
        ],
        vec![
            Edge::from_port("loop", "item", "body"),
            Edge::from_port("loop", "done", "after"),
        ],
    );
    let report = h.run(&wf);
    assert_eq!(report.status, ExecutionStatus::Success);
    assert_eq!(status(&report, "body"), NodeStatus::Skipped);
    assert_eq!(status(&report, "after"), NodeStatus::Success);
    assert_eq!(
        output(&report, "loop"),
        &json!({ "count": 0, "results": [] })
    );

    let mut bad = wf.clone();
    bad.nodes[0] = node("loop", "logic.loop").with("items", json!({ "not": "a list" }));
    let report = h.run(&bad);
    assert_eq!(report.status, ExecutionStatus::Failed);
    assert!(report.error.expect("error").contains("needs a list"));

    let small = harness_with(EngineOptions {
        max_loop_iterations: 2,
        ..EngineOptions::default()
    });
    let mut long = wf;
    long.nodes[0] = node("loop", "logic.loop").with("items", json!([1, 2, 3]));
    let report = small.run(&long);
    assert!(report.error.expect("error").contains("limit of 2"));
}

#[test]
fn a_failing_node_fails_the_execution() {
    let h = harness();
    let wf = workflow(
        vec![
            emit("a", json!(1)),
            node("bad", "test.fail").with("message", "disk full"),
            node("never", "test.count"),
            emit("independent", json!(2)),
        ],
        vec![Edge::new("a", "bad"), Edge::new("bad", "never")],
    );
    let mut wf = wf;
    wf.nodes[1].name = "Write file".into();
    let report = h.run(&wf);

    assert_eq!(report.status, ExecutionStatus::Failed);
    assert_eq!(report.error.as_deref(), Some("Write file: disk full"));
    assert_eq!(status(&report, "a"), NodeStatus::Success);
    let bad = report.node("bad").expect("bad");
    assert_eq!(bad.status, NodeStatus::Failed);
    assert_eq!(bad.error.as_deref(), Some("disk full"));
    assert_eq!(status(&report, "never"), NodeStatus::Pending);
    assert_eq!(
        status(&report, "independent"),
        NodeStatus::Pending,
        "execution stops at the failure"
    );
    assert_eq!(h.counter.load(Ordering::SeqCst), 0);
    assert!(
        h.logs()
            .contains(&(LogLevel::Error, "disk full".to_owned()))
    );
}

#[test]
fn continue_on_error_keeps_going_and_exposes_the_error() {
    let h = harness();
    let wf = workflow(
        vec![
            node("bad", "test.fail")
                .with("message", "no network")
                .continue_on_error(),
            node("if", "logic.if").with("condition", "input.error"),
            emit(
                "handled",
                json!("recovered from: {{ nodes.bad.output.error }}"),
            ),
            emit("fine", json!("fine")),
        ],
        vec![
            Edge::new("bad", "if"),
            Edge::from_port("if", "true", "handled"),
            Edge::from_port("if", "false", "fine"),
        ],
    );
    let report = h.run(&wf);

    assert_eq!(report.status, ExecutionStatus::Success);
    assert_eq!(status(&report, "bad"), NodeStatus::Failed);
    assert_eq!(output(&report, "bad"), &json!({ "error": "no network" }));
    assert_eq!(
        output(&report, "handled"),
        &json!("recovered from: no network")
    );
    assert_eq!(status(&report, "fine"), NodeStatus::Skipped);
}

#[test]
fn a_failure_inside_a_loop_stops_at_that_item() {
    let h = harness();
    let wf = workflow(
        vec![
            node("loop", "logic.loop").with("items", json!([1, 2, 3])),
            node("count", "test.count"),
            node("bad", "test.fail")
                .with("when", "item == 2")
                .with("message", "bad item"),
            node("after", "util.log"),
        ],
        vec![
            Edge::from_port("loop", "item", "count"),
            Edge::new("count", "bad"),
            Edge::from_port("loop", "done", "after"),
        ],
    );
    let report = h.run(&wf);
    assert_eq!(report.status, ExecutionStatus::Failed);
    assert_eq!(
        report.error.as_deref(),
        Some("Loop: item 2: Fail: bad item")
    );
    assert_eq!(h.counter.load(Ordering::SeqCst), 2);
    assert_eq!(status(&report, "loop"), NodeStatus::Failed);
    assert_eq!(status(&report, "after"), NodeStatus::Pending);

    // With "continue on error" on the body node every item is processed.
    let mut tolerant = wf;
    tolerant.nodes[2].continue_on_error = true;
    let report = h.run(&tolerant);
    assert_eq!(report.status, ExecutionStatus::Success);
    assert_eq!(h.counter.load(Ordering::SeqCst), 5);
    assert_eq!(status(&report, "after"), NodeStatus::Success);
}

#[test]
fn config_that_resolves_badly_fails_the_node_at_run_time() {
    let h = harness();
    let wf = workflow(
        vec![
            node("set", "logic.set_variable").with("name", "{{ vars.missing }}"),
            node("delay", "logic.delay").with("duration", "{{ 'soon' }}"),
        ],
        vec![],
    );
    let report = h.run(&wf);
    assert_eq!(
        report.error.as_deref(),
        Some("Set variable: Name is required")
    );

    let mut second = wf;
    second.nodes.remove(0);
    let report = h.run(&second);
    assert!(
        report
            .error
            .expect("error")
            .contains("Duration: expected a number")
    );
}

#[test]
fn cancelling_stops_a_waiting_node_promptly() {
    let h = harness();
    let wf = workflow(
        vec![
            node("start", "trigger.manual"),
            node("wait", "logic.delay").with("duration", 60),
            node("never", "test.count"),
        ],
        vec![Edge::new("start", "wait"), Edge::new("wait", "never")],
    );
    let started = Instant::now();
    let handle = h
        .engine
        .start(wf, TriggerInfo::manual(Value::Null))
        .expect("starts");
    let id = handle.execution_id().to_owned();

    let report = h.runtime.block_on(async {
        // Wait until the delay node is actually running.
        while !h.sink.events().iter().any(|event| {
            matches!(event, ExecutionEvent::NodeStarted { node_id, .. } if node_id == "wait")
        }) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert!(h.engine.is_running(&id));
        assert_eq!(h.engine.running()[0].workflow_id, "wf");
        assert!(h.engine.cancel(&id));
        handle.wait().await
    });

    assert!(started.elapsed() < Duration::from_secs(20));
    assert_eq!(report.status, ExecutionStatus::Cancelled);
    assert_eq!(report.error, None);
    assert_eq!(status(&report, "start"), NodeStatus::Success);
    assert_eq!(status(&report, "wait"), NodeStatus::Cancelled);
    assert_eq!(status(&report, "never"), NodeStatus::Pending);
    assert!(!h.engine.is_running(&id));
    assert!(!h.engine.cancel(&id), "nothing left to cancel");
    assert!(matches!(
        h.sink.events().last(),
        Some(ExecutionEvent::ExecutionFinished {
            status: ExecutionStatus::Cancelled,
            ..
        })
    ));
}

#[test]
fn cancel_all_stops_every_execution_of_a_workflow() {
    let h = harness();
    let wf = workflow(
        vec![node("wait", "logic.delay").with("duration", 60)],
        vec![],
    );
    let first = h
        .engine
        .start(wf.clone(), TriggerInfo::manual(Value::Null))
        .expect("starts");
    let second = h
        .engine
        .start(wf, TriggerInfo::manual(Value::Null))
        .expect("starts");
    assert_eq!(h.engine.running().len(), 2);
    assert_eq!(h.engine.cancel_all(Some("other")), 0);
    assert_eq!(h.engine.cancel_all(Some("wf")), 2);
    let (a, b) = h
        .runtime
        .block_on(async { (first.wait().await, second.wait().await) });
    assert_eq!(a.status, ExecutionStatus::Cancelled);
    assert_eq!(b.status, ExecutionStatus::Cancelled);
    assert!(h.engine.running().is_empty());
}

#[test]
fn only_the_trigger_that_fired_starts_its_branch() {
    let h = harness();
    let wf = workflow(
        vec![
            node("manual", "trigger.manual").with("payload", json!({ "path": "test.txt" })),
            node("file", "trigger.file"),
            emit("from_manual", json!("{{ input.path }}")),
            emit("from_file", json!("{{ trigger.path }}")),
            node("shared", "util.log"),
        ],
        vec![
            Edge::new("manual", "from_manual"),
            Edge::new("file", "from_file"),
            Edge::new("from_manual", "shared"),
            Edge::new("from_file", "shared"),
        ],
    );

    let manual = h.run(&wf);
    assert_eq!(status(&manual, "file"), NodeStatus::Skipped);
    assert_eq!(status(&manual, "from_file"), NodeStatus::Skipped);
    assert_eq!(
        output(&manual, "from_manual"),
        &json!("test.txt"),
        "falls back to the test data"
    );
    assert_eq!(output(&manual, "shared"), &json!("test.txt"));

    let fired = h.run_with(
        &wf,
        TriggerInfo::fired("trigger.file", "file", json!({ "path": "/in/a.png" })),
    );
    assert_eq!(status(&fired, "manual"), NodeStatus::Skipped);
    assert_eq!(output(&fired, "file"), &json!({ "path": "/in/a.png" }));
    assert_eq!(output(&fired, "shared"), &json!("/in/a.png"));

    // A manual run of a workflow without a manual trigger starts from every trigger.
    let mut no_manual = wf.clone();
    no_manual.nodes.remove(0);
    no_manual.nodes.remove(1);
    no_manual
        .edges
        .retain(|edge| edge.source != "manual" && edge.source != "from_manual");
    let report = h.run_with(&no_manual, TriggerInfo::manual(json!({ "path": "x" })));
    assert_eq!(status(&report, "file"), NodeStatus::Success);
    assert_eq!(output(&report, "shared"), &json!("x"));

    let unknown = h.runtime.block_on(h.engine.run(
        &wf,
        TriggerInfo::fired("trigger.file", "shared", Value::Null),
    ));
    assert_eq!(
        unknown.unwrap_err(),
        EngineError::UnknownTrigger("shared".into())
    );
}

#[test]
fn disabled_nodes_are_skipped_with_their_exclusive_descendants() {
    let h = harness();
    let mut wf = workflow(
        vec![
            emit("a", json!(1)),
            node("off", "test.count"),
            node("child", "util.log"),
            emit("b", json!(2)),
        ],
        vec![
            Edge::new("a", "off"),
            Edge::new("off", "child"),
            Edge::new("a", "b"),
        ],
    );
    wf.nodes[1].disabled = true;
    let report = h.run(&wf);
    assert_eq!(report.status, ExecutionStatus::Success);
    assert_eq!(status(&report, "off"), NodeStatus::Skipped);
    assert_eq!(status(&report, "child"), NodeStatus::Skipped);
    assert_eq!(status(&report, "b"), NodeStatus::Success);
    assert_eq!(h.counter.load(Ordering::SeqCst), 0);
}

#[test]
fn large_outputs_are_capped_in_records_but_not_downstream() {
    let h = harness_with(EngineOptions {
        max_output_bytes: 200,
        ..EngineOptions::default()
    });
    let wf = workflow(
        vec![
            emit("big", json!("x".repeat(5000))),
            emit("len", json!("{{ len(input) }}")),
        ],
        vec![Edge::new("big", "len")],
    );
    let report = h.run(&wf);
    assert_eq!(output(&report, "big")["truncated"], true);
    assert_eq!(output(&report, "big")["size"], 5002);
    assert_eq!(output(&report, "len"), &json!(5000));
}

#[test]
fn logs_are_bounded_per_execution() {
    let h = harness_with(EngineOptions {
        max_log_entries: 3,
        max_log_message_bytes: 10,
        ..EngineOptions::default()
    });
    let wf = workflow(
        vec![
            node("loop", "logic.loop").with("items", json!([1, 2, 3, 4, 5, 6])),
            node("log", "util.log").with("message", "a rather long message {{ item }}"),
        ],
        vec![Edge::from_port("loop", "item", "log")],
    );
    h.run(&wf);
    let logs = h.logs();
    assert_eq!(logs.len(), 4);
    assert_eq!(logs[0].1, "a rather l… [truncated]");
    assert!(logs[3].1.contains("log limit of 3"));
}

#[test]
fn invalid_workflows_do_not_start() {
    let h = harness();
    let wf = workflow(vec![node("x", "does.not_exist")], vec![]);
    let err = h
        .runtime
        .block_on(h.engine.run(&wf, TriggerInfo::manual(Value::Null)))
        .unwrap_err();
    let EngineError::Invalid(issues) = &err else {
        panic!("expected validation issues, got {err:?}");
    };
    assert_eq!(issues[0].code, IssueCode::UnknownNodeType);
    assert!(err.to_string().contains("unknown node type"));
    assert!(
        h.engine
            .start(wf, TriggerInfo::manual(Value::Null))
            .is_err()
    );
    assert!(h.sink.events().is_empty(), "nothing was emitted");
    assert_eq!(
        h.engine
            .validate(&workflow(vec![node("a", "util.log")], vec![])),
        []
    );
}

#[test]
fn node_tester_runs_a_node_in_isolation() {
    use crate::testing::NodeTester;

    let mut tester = NodeTester::new()
        .config(json!({ "condition": "input.n > vars.limit" }))
        .input(json!({ "n": 5 }))
        .var("limit", json!(3));
    let out = tester.run(&crate::builtin::If).expect("runs");
    assert!(out.fires("true") && !out.fires("false"));

    let mut tester = NodeTester::new()
        .config(json!({ "message": "hello {{ trigger.who }}", "level": "warn" }))
        .trigger(json!({ "who": "you" }));
    tester.run(&crate::builtin::Log).expect("runs");
    assert_eq!(tester.logs()[0].message, "hello you");
    assert_eq!(tester.logs()[0].level, LogLevel::Warn);

    let mut tester = NodeTester::new().config(json!({ "duration": 60 }));
    tester.cancel_token().cancel();
    assert_eq!(
        tester.run(&crate::builtin::Delay),
        Err(NodeError::Cancelled)
    );
}
