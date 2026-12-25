//! End to end: the engine runs real workflows and the recorder persists their history.

mod common;

use std::sync::Arc;
use std::time::Duration;

use common::TempDir;
use das_core::{
    Edge, Engine, EngineOptions, EventSink, ExecutionEvent, ExecutionStatus, LogLevel, MemorySink,
    NodeInstance, NodeRegistry, NodeStatus, TriggerInfo, Workflow,
};
use das_store::{ExecutionQuery, HistoryRecorder, RetentionPolicy, Store};
use serde_json::{Value, json};

struct App {
    runtime: tokio::runtime::Runtime,
    store: Store,
    recorder: Arc<HistoryRecorder>,
    engine: Engine,
    /// What the UI would receive.
    forwarded: Arc<MemorySink>,
    _dir: TempDir,
}

fn app(retention: RetentionPolicy) -> App {
    let dir = TempDir::new("e2e");
    let runtime = das_core::build_runtime().expect("runtime builds");
    let store = Store::open(dir.file("history.sqlite3")).expect("database opens");
    let forwarded = Arc::new(MemorySink::new());
    let downstream: Arc<dyn EventSink> = forwarded.clone();
    let recorder =
        HistoryRecorder::spawn(runtime.handle(), store.clone(), retention, Some(downstream));
    let engine = Engine::new(
        runtime.handle().clone(),
        Arc::new(NodeRegistry::with_builtins()),
        recorder.clone(),
        EngineOptions::default(),
    );
    App {
        runtime,
        store,
        recorder,
        engine,
        forwarded,
        _dir: dir,
    }
}

/// trigger -> loop over files -> (if large -> log + count) ; done -> summary log
fn sorting_workflow() -> Workflow {
    let mut wf = Workflow::new("Sort downloads");
    wf.id = "sort".into();
    wf.variables.insert("large".into(), json!(0));
    wf.nodes = vec![
        NodeInstance::new("start", "trigger.manual"),
        NodeInstance::new("each", "logic.loop").with("items", "{{ trigger.files }}"),
        NodeInstance::new("is_large", "logic.if").with("condition", "item.size > 1000"),
        NodeInstance::new("note", "util.log").with(
            "message",
            "large file {{ basename(item.path) }} ({{ item.size }} bytes)",
        ),
        NodeInstance::new("tally", "logic.set_variable")
            .with("name", "large")
            .with("value", "{{ vars.large + 1 }}"),
        NodeInstance::new("small", "util.log")
            .with("message", "small file {{ item.path }}")
            .with("level", "debug"),
        NodeInstance::new("summary", "util.log").with(
            "message",
            "{{ vars.large }} of {{ input.count }} files are large",
        ),
    ];
    wf.nodes[3].name = "Note large file".into();
    wf.edges = vec![
        Edge::new("start", "each"),
        Edge::from_port("each", "item", "is_large"),
        Edge::from_port("is_large", "true", "note"),
        Edge::new("note", "tally"),
        Edge::from_port("is_large", "false", "small"),
        Edge::from_port("each", "done", "summary"),
    ];
    wf
}

fn files() -> Value {
    json!({ "files": [
        { "path": "/dl/movie.mkv", "size": 900_000 },
        { "path": "/dl/notes.txt", "size": 120 },
        { "path": "C:\\dl\\photo.raw", "size": 25_000 },
    ]})
}

#[test]
fn a_multi_node_workflow_is_recorded_in_history() {
    let app = app(RetentionPolicy::default());
    let workflow = sorting_workflow();
    app.store
        .call_blocking(|db| db.save_workflow(&workflow).map(|_| ()))
        .expect("workflow is saved");

    let (report, detail, listed) = app.runtime.block_on(async {
        let stored = app
            .store
            .call(|db| db.get_workflow("sort"))
            .await
            .expect("reads")
            .expect("workflow exists");
        let report = app
            .engine
            .start(stored, TriggerInfo::manual(files()))
            .expect("starts")
            .wait()
            .await;
        app.recorder.flush().await;
        let id = report.execution_id.clone();
        let detail = app
            .store
            .call(move |db| db.get_execution(&id))
            .await
            .expect("reads")
            .expect("execution is in history");
        let listed = app
            .store
            .call(|db| db.list_executions(&ExecutionQuery::default()))
            .await
            .expect("lists");
        (report, detail, listed)
    });

    // The run itself.
    assert_eq!(
        report.status,
        ExecutionStatus::Success,
        "{:?}",
        report.error
    );
    assert_eq!(report.variables["large"], 2);

    // The execution row.
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0], detail.execution);
    let execution = &detail.execution;
    assert_eq!(execution.id, report.execution_id);
    assert_eq!(execution.workflow_id, "sort");
    assert_eq!(execution.workflow_name, "Sort downloads");
    assert_eq!(execution.trigger_kind, "manual");
    assert_eq!(execution.status, ExecutionStatus::Success);
    assert_eq!(execution.started_at, report.started_at);
    assert_eq!(execution.ended_at, Some(report.ended_at));
    assert_eq!(execution.duration_ms, Some(report.duration_ms));
    assert_eq!(execution.error, None);

    // One row per node, in the order the nodes were first reached, equal to the engine's report.
    let order: Vec<&str> = detail.nodes.iter().map(|n| n.node_id.as_str()).collect();
    assert_eq!(
        order,
        [
            "start", "is_large", "note", "tally", "small", "each", "summary"
        ]
    );
    for stored in &detail.nodes {
        assert_eq!(
            Some(stored),
            report.node(&stored.node_id),
            "{}",
            stored.node_id
        );
    }
    let node = |id: &str| {
        detail
            .nodes
            .iter()
            .find(|n| n.node_id == id)
            .expect("node row")
    };
    assert_eq!(node("start").output, files());
    assert_eq!(
        (node("is_large").run_count, node("is_large").status),
        (3, NodeStatus::Success)
    );
    assert_eq!(node("note").run_count, 2);
    assert_eq!(node("note").node_name, "Note large file");
    assert_eq!(node("small").run_count, 1);
    assert_eq!(
        node("small").status,
        NodeStatus::Skipped,
        "skipped in the last iteration"
    );
    assert_eq!(node("each").node_type, "logic.loop");
    assert_eq!(node("each").output["count"], 3);
    assert_eq!(node("summary").node_name, "Log");
    assert!(detail.nodes.iter().all(|n| n.ended_at >= n.started_at));

    // The log, in order.
    let logs: Vec<(LogLevel, Option<&str>, &str)> = detail
        .logs
        .iter()
        .map(|l| (l.level, l.node_id.as_deref(), l.message.as_str()))
        .collect();
    assert_eq!(
        logs,
        [
            (
                LogLevel::Info,
                Some("note"),
                "large file movie.mkv (900000 bytes)"
            ),
            (LogLevel::Debug, Some("small"), "small file /dl/notes.txt"),
            (
                LogLevel::Info,
                Some("note"),
                "large file photo.raw (25000 bytes)"
            ),
            (LogLevel::Info, Some("summary"), "2 of 3 files are large"),
        ]
    );

    // Everything recorded was forwarded to the UI sink, in order, after being committed.
    let forwarded = app.forwarded.events();
    assert!(matches!(
        forwarded.first(),
        Some(ExecutionEvent::ExecutionStarted { .. })
    ));
    assert!(matches!(
        forwarded.last(),
        Some(ExecutionEvent::ExecutionFinished {
            status: ExecutionStatus::Success,
            ..
        })
    ));
    assert!(
        forwarded
            .iter()
            .all(|event| event.execution_id() == report.execution_id)
    );

    // And it is searchable, and shows up on the workflow.
    let (hits, summary) = app
        .store
        .call_blocking(|db| Ok((db.search("sort downl", 5)?, db.workflow_summary("sort")?)))
        .expect("queries");
    assert_eq!(hits.workflows.len(), 1);
    assert_eq!(hits.executions.len(), 1);
    let summary = summary.expect("workflow exists");
    assert_eq!(summary.last_run_status, Some(ExecutionStatus::Success));
    assert_eq!(summary.last_run_at, Some(report.started_at));
}

#[test]
fn failed_and_cancelled_runs_are_recorded_with_their_outcome() {
    let app = app(RetentionPolicy::default());

    // A run that fails halfway: an unknown variable makes the delay's config invalid.
    let mut failing = Workflow::new("Failing");
    failing.id = "failing".into();
    failing.nodes = vec![
        NodeInstance::new("start", "trigger.manual"),
        NodeInstance::new("wait", "logic.delay").with("duration", "{{ trigger.seconds }}"),
        NodeInstance::new("after", "util.log"),
    ];
    failing.edges = vec![Edge::new("start", "wait"), Edge::new("wait", "after")];

    let mut slow = failing.clone();
    slow.id = "slow".into();
    slow.name = "Slow".into();

    let (failed, cancelled) = app.runtime.block_on(async {
        let failed = app
            .engine
            .run(&failing, TriggerInfo::manual(json!({ "seconds": "soon" })))
            .await
            .expect("starts");

        let handle = app
            .engine
            .start(slow, TriggerInfo::manual(json!({ "seconds": 120 })))
            .expect("starts");
        let id = handle.execution_id().to_owned();
        // The UI learns that the delay is running from the forwarded events, then cancels.
        loop {
            let waiting = app.forwarded.events().iter().any(|event| {
                matches!(event, ExecutionEvent::NodeStarted { execution_id, node_id, .. }
                    if *execution_id == id && node_id == "wait")
            });
            if waiting {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        // While it runs, history already shows it as running.
        let running_id = id.clone();
        let running = app
            .store
            .call(move |db| db.get_execution(&running_id))
            .await
            .expect("reads")
            .expect("exists");
        assert_eq!(running.execution.status, ExecutionStatus::Running);
        assert!(app.engine.cancel(&id));
        let cancelled = handle.wait().await;
        app.recorder.flush().await;
        (failed, cancelled)
    });

    let detail = |id: String| {
        app.store
            .call_blocking(move |db| db.get_execution(&id))
            .expect("reads")
            .expect("exists")
    };

    let stored = detail(failed.execution_id.clone());
    assert_eq!(stored.execution.status, ExecutionStatus::Failed);
    assert_eq!(
        stored.execution.error.as_deref(),
        Some("Delay: Duration: expected a number, got text")
    );
    let statuses: Vec<(&str, NodeStatus)> = stored
        .nodes
        .iter()
        .map(|n| (n.node_id.as_str(), n.status))
        .collect();
    assert_eq!(
        statuses,
        [("start", NodeStatus::Success), ("wait", NodeStatus::Failed)]
    );
    assert_eq!(
        stored.nodes[1].error.as_deref(),
        Some("Duration: expected a number, got text")
    );
    assert!(stored.logs.iter().any(|l| l.level == LogLevel::Error));

    let stored = detail(cancelled.execution_id.clone());
    assert_eq!(cancelled.status, ExecutionStatus::Cancelled);
    assert_eq!(stored.execution.status, ExecutionStatus::Cancelled);
    assert_eq!(stored.execution.error, None);
    assert_eq!(
        stored.nodes.last().map(|n| n.status),
        Some(NodeStatus::Cancelled)
    );

    let failed_only = app
        .store
        .call_blocking(|db| {
            db.list_executions(&ExecutionQuery {
                status: Some(ExecutionStatus::Failed),
                ..ExecutionQuery::default()
            })
        })
        .expect("lists");
    assert_eq!(failed_only.len(), 1);
    assert_eq!(failed_only[0].workflow_id, "failing");
}

#[test]
fn history_is_pruned_per_workflow_as_executions_finish() {
    let app = app(RetentionPolicy {
        max_per_workflow: Some(3),
        ..RetentionPolicy::KEEP_ALL
    });
    let mut wf = Workflow::new("Tiny");
    wf.id = "tiny".into();
    wf.nodes = vec![NodeInstance::new("log", "util.log").with("message", "run")];

    let ids: Vec<String> = app.runtime.block_on(async {
        let mut ids = Vec::new();
        for _ in 0..8 {
            let report = app
                .engine
                .run(&wf, TriggerInfo::manual(Value::Null))
                .await
                .expect("runs");
            ids.push(report.execution_id);
        }
        app.recorder.flush().await;
        ids
    });

    let kept: Vec<String> = app
        .store
        .call_blocking(|db| db.list_executions(&ExecutionQuery::default()))
        .expect("lists")
        .into_iter()
        .map(|e| e.id)
        .collect();
    let newest: Vec<String> = ids.iter().rev().take(3).cloned().collect();
    assert_eq!(kept, newest);
    let (node_rows, log_rows): (i64, i64) = app
        .store
        .call_blocking(|db| {
            let conn = db.connection();
            Ok((
                conn.query_row("SELECT count(*) FROM node_runs", [], |row| row.get(0))?,
                conn.query_row("SELECT count(*) FROM logs", [], |row| row.get(0))?,
            ))
        })
        .expect("counts");
    assert_eq!((node_rows, log_rows), (3, 3));
}
