//! Drives the real commands through Tauri's IPC layer on the mock runtime.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use das_core::{
    Edge, ExecutionEvent, ExecutionStatus, NodeInstance, NodeMeta, NodeStatus, RunningExecution,
    ValidationIssue, Workflow,
};
use das_store::{ExecutionDetail, ExecutionSummary, SearchResults, WorkflowSummary};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tauri::test::{MockRuntime, mock_builder, mock_context, noop_assets};
use tauri::{Listener, WebviewWindow, WebviewWindowBuilder};

use crate::commands::AppInfo;
use crate::error::{CommandError, ErrorCode};
use crate::{EXECUTION_EVENT, configure, init};

/// The runtime shared by every test in this process (Tauri's global runtime can be set once).
pub(crate) fn runtime() -> &'static tokio::runtime::Runtime {
    static RUNTIME: OnceLock<tokio::runtime::Runtime> = OnceLock::new();
    RUNTIME.get_or_init(|| {
        let runtime = das_core::build_runtime().expect("runtime builds");
        tauri::async_runtime::set(runtime.handle().clone());
        runtime
    })
}

pub(crate) struct TestApp {
    pub(crate) app: tauri::App<MockRuntime>,
    window: WebviewWindow<MockRuntime>,
    events: Receiver<ExecutionEvent>,
    pub(crate) data_dir: PathBuf,
}

impl Drop for TestApp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.data_dir);
    }
}

/// Builds the app on the mock runtime. The mock runtime never reaches the `Ready` event that
/// runs Tauri setup hooks, so the state is initialised directly.
fn build_app(data_dir: PathBuf) -> tauri::App<MockRuntime> {
    let handle = runtime().handle().clone();
    let app = configure(mock_builder(), handle.clone())
        .build(mock_context(noop_assets()))
        .expect("app builds");
    init(app.handle(), &handle, Some(data_dir)).expect("state initialises");
    app
}

pub(crate) fn test_app() -> TestApp {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let data_dir = std::env::temp_dir().join(format!(
        "das-shell-test-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let app = build_app(data_dir.clone());
    let window = WebviewWindowBuilder::new(&app, "main", Default::default())
        .build()
        .expect("window builds");

    let (sender, events) = channel();
    let sender = Mutex::new(sender);
    app.listen(EXECUTION_EVENT, move |event| {
        let parsed: ExecutionEvent =
            serde_json::from_str(event.payload()).expect("event payload parses");
        let _ = sender.lock().expect("sender lock").send(parsed);
    });
    TestApp {
        app,
        window,
        events,
        data_dir,
    }
}

impl TestApp {
    pub(crate) fn invoke_raw(&self, cmd: &str, args: Value) -> Result<Value, Value> {
        let request = tauri::webview::InvokeRequest {
            cmd: cmd.into(),
            callback: tauri::ipc::CallbackFn(0),
            error: tauri::ipc::CallbackFn(1),
            url: if cfg!(windows) {
                "http://tauri.localhost"
            } else {
                "tauri://localhost"
            }
            .parse()
            .expect("url parses"),
            body: tauri::ipc::InvokeBody::Json(args),
            headers: Default::default(),
            invoke_key: tauri::test::INVOKE_KEY.to_string(),
        };
        tauri::test::get_ipc_response(&self.window, request)
            .map(|body| body.deserialize::<Value>().expect("response is JSON"))
    }

    pub(crate) fn invoke<T: DeserializeOwned>(&self, cmd: &str, args: Value) -> T {
        let value = self
            .invoke_raw(cmd, args)
            .unwrap_or_else(|err| panic!("{cmd} failed: {err}"));
        serde_json::from_value(value)
            .unwrap_or_else(|err| panic!("{cmd} returned an unexpected shape: {err}"))
    }

    pub(crate) fn invoke_err(&self, cmd: &str, args: Value) -> CommandError {
        let value = self.invoke_raw(cmd, args).expect_err("command should fail");
        serde_json::from_value(value).expect("error is a CommandError")
    }

    /// Collects events until the execution finishes.
    pub(crate) fn events_until_finished(&self) -> Vec<ExecutionEvent> {
        let mut events = Vec::new();
        loop {
            let event = self
                .events
                .recv_timeout(Duration::from_secs(30))
                .expect("execution events keep arriving");
            let done = matches!(event, ExecutionEvent::ExecutionFinished { .. });
            events.push(event);
            if done {
                return events;
            }
        }
    }
}

pub(crate) fn demo_workflow(id: &str) -> Workflow {
    let mut wf = Workflow::new("Greeter");
    wf.id = id.to_owned();
    wf.description = "Says hello".into();
    wf.nodes = vec![
        NodeInstance::new("start", "trigger.manual"),
        NodeInstance::new("greet", "util.log").with("message", "hello {{ trigger.name }}"),
    ];
    wf.edges = vec![Edge::new("start", "greet")];
    wf
}

#[test]
fn node_metadata_and_app_info_are_served() {
    let app = test_app();
    let types: Vec<NodeMeta> = app.invoke("list_node_types", json!({}));
    let ids: Vec<&str> = types.iter().map(|meta| meta.id.as_str()).collect();
    assert!(ids.is_sorted(), "node types are served sorted by id");
    // The built-in nodes of the engine ...
    let builtin: Vec<&str> = ids
        .iter()
        .copied()
        .filter(|id| {
            ["logic.", "trigger.", "util."]
                .iter()
                .any(|ns| id.starts_with(ns))
        })
        .collect();
    assert_eq!(
        builtin,
        [
            "logic.delay",
            "logic.filter",
            "logic.if",
            "logic.loop",
            "logic.set_variable",
            "trigger.manual",
            "util.log"
        ]
    );
    // ... and the action nodes of `das-nodes`.
    for id in [
        "files.move",
        "archive.extract",
        "image.resize",
        "http.request",
        "script.shell",
    ] {
        assert!(ids.contains(&id), "{id} is registered");
    }

    // The wire format is what the UI renders forms from: spot-check it.
    let raw = app.invoke_raw("list_node_types", json!({})).expect("ok");
    let find = |id: &str| {
        let types = raw.as_array().expect("array");
        types
            .iter()
            .find(|meta| meta["id"] == id)
            .expect("node type")
            .clone()
    };
    let delay = find("logic.delay");
    assert_eq!(delay["category"], "logic");
    assert_eq!(delay["behavior"], "action");
    assert_eq!(delay["config"][0]["key"], "duration");
    assert_eq!(delay["config"][0]["type"], "number");
    assert_eq!(delay["config"][0]["required"], true);
    assert_eq!(delay["config"][1]["type"], "select");
    assert_eq!(
        delay["config"][1]["options"][1],
        json!({ "value": "seconds", "label": "Seconds" })
    );
    assert_eq!(
        find("logic.if")["outputs"][0],
        json!({ "id": "true", "label": "True" })
    );

    let info: AppInfo = app.invoke("app_info", json!({}));
    assert_eq!(info.node_type_count as usize, ids.len());
    assert_eq!(ids.len(), 7 + 26);
    assert_eq!(info.schema_version, 1);
    assert_eq!(info.engine_version, crate::engine_version());
}

#[test]
fn workflow_crud_over_ipc() {
    let app = test_app();
    assert!(
        app.invoke::<Vec<WorkflowSummary>>("list_workflows", json!({}))
            .is_empty()
    );

    let created: Workflow = app.invoke("create_workflow", json!({ "name": "  First  " }));
    assert_eq!(created.name, "First");
    assert_eq!(created.id.len(), 20);
    assert!(created.nodes.is_empty());

    let mut edited = demo_workflow(&created.id);
    edited.name = "First, edited".into();
    let summary: WorkflowSummary = app.invoke("save_workflow", json!({ "workflow": edited }));
    assert_eq!(
        (summary.id.as_str(), summary.node_count),
        (created.id.as_str(), 2)
    );
    let loaded: Workflow = app.invoke("get_workflow", json!({ "id": created.id }));
    assert_eq!(loaded, edited);

    // An import has no id yet and gets one.
    let imported: WorkflowSummary =
        app.invoke("save_workflow", json!({ "workflow": demo_workflow("") }));
    assert_eq!(imported.id.len(), 20);
    let copy: Workflow = app.invoke("duplicate_workflow", json!({ "id": created.id }));
    assert_eq!(copy.name, "First, edited (copy)");
    assert_ne!(copy.id, created.id);

    let enabled: WorkflowSummary = app.invoke(
        "set_workflow_enabled",
        json!({ "id": created.id, "enabled": true }),
    );
    assert!(enabled.enabled);
    assert_eq!(
        app.invoke::<Vec<WorkflowSummary>>("list_workflows", json!({}))
            .len(),
        3
    );

    let hits: SearchResults = app.invoke("search", json!({ "query": "edited" }));
    assert_eq!(hits.workflows.len(), 2);

    app.invoke::<()>("delete_workflow", json!({ "id": created.id }));
    let missing = app.invoke_err("get_workflow", json!({ "id": created.id }));
    assert_eq!(missing.code, ErrorCode::NotFound);
    assert_eq!(
        app.invoke_err("delete_workflow", json!({ "id": "nope" }))
            .code,
        ErrorCode::NotFound
    );
    assert_eq!(
        app.invoke_err(
            "set_workflow_enabled",
            json!({ "id": "nope", "enabled": true })
        )
        .code,
        ErrorCode::NotFound
    );
    let unnamed = app.invoke_err("create_workflow", json!({ "name": "   " }));
    assert_eq!(unnamed.code, ErrorCode::Invalid);
    let mut future = demo_workflow("x");
    future.schema_version = 99;
    assert_eq!(
        app.invoke_err("save_workflow", json!({ "workflow": future }))
            .code,
        ErrorCode::Invalid
    );
}

#[test]
fn running_a_workflow_emits_events_and_records_history() {
    let app = test_app();
    app.invoke::<WorkflowSummary>(
        "save_workflow",
        json!({ "workflow": demo_workflow("greeter") }),
    );

    let execution_id: String = app.invoke(
        "run_workflow",
        json!({ "id": "greeter", "payload": { "name": "Abu" } }),
    );
    let events = app.events_until_finished();
    assert!(
        events
            .iter()
            .all(|event| event.execution_id() == execution_id)
    );
    assert!(
        matches!(&events[0], ExecutionEvent::ExecutionStarted { workflow_id, .. } if workflow_id == "greeter")
    );
    assert!(events.iter().any(|event| {
        matches!(event, ExecutionEvent::Log { entry, .. } if entry.message == "hello Abu")
    }));
    assert!(matches!(
        events.last(),
        Some(ExecutionEvent::ExecutionFinished {
            status: ExecutionStatus::Success,
            ..
        })
    ));

    // By the time the finished event arrives, history is queryable.
    let detail: ExecutionDetail =
        app.invoke("get_execution", json!({ "execution_id": execution_id }));
    assert_eq!(detail.execution.status, ExecutionStatus::Success);
    assert_eq!(detail.nodes.len(), 2);
    assert_eq!(detail.nodes[0].output, json!({ "name": "Abu" }));
    assert_eq!(detail.logs[0].message, "hello Abu");

    let listed: Vec<ExecutionSummary> = app.invoke(
        "list_executions",
        json!({ "query": { "workflow_id": "greeter", "limit": 10 } }),
    );
    assert_eq!(listed.len(), 1);
    assert_eq!(
        app.invoke::<Vec<ExecutionSummary>>("list_executions", json!({}))
            .len(),
        1
    );
    let summaries: Vec<WorkflowSummary> = app.invoke("list_workflows", json!({}));
    assert_eq!(summaries[0].last_run_status, Some(ExecutionStatus::Success));

    assert_eq!(
        app.invoke::<u32>("clear_history", json!({ "workflow_id": "greeter" })),
        1
    );
    assert_eq!(
        app.invoke_err("get_execution", json!({ "execution_id": execution_id }))
            .code,
        ErrorCode::NotFound
    );
    assert_eq!(
        app.invoke_err("run_workflow", json!({ "id": "nope" })).code,
        ErrorCode::NotFound
    );
}

#[test]
fn invalid_workflows_are_reported_not_run() {
    let app = test_app();
    let mut broken = demo_workflow("broken");
    broken.nodes.push(NodeInstance::new("if", "logic.if"));
    broken
        .nodes
        .push(NodeInstance::new("mystery", "does.not_exist"));

    let issues: Vec<ValidationIssue> =
        app.invoke("validate_workflow", json!({ "workflow": broken }));
    assert_eq!(issues.len(), 2);
    assert_eq!(issues[0].node_id.as_deref(), Some("if"));
    assert_eq!(issues[0].field.as_deref(), Some("condition"));

    // Drafts can be saved, but running one is refused with the same issues.
    app.invoke::<WorkflowSummary>("save_workflow", json!({ "workflow": broken }));
    let err = app.invoke_err("run_workflow", json!({ "id": "broken" }));
    assert_eq!(err.code, ErrorCode::Validation);
    assert_eq!(err.issues, issues);
    assert!(
        app.invoke::<Vec<ExecutionSummary>>("list_executions", json!({}))
            .is_empty()
    );
    assert!(
        app.invoke::<Vec<ValidationIssue>>(
            "validate_workflow",
            json!({ "workflow": demo_workflow("ok") })
        )
        .is_empty()
    );
}

#[test]
fn a_running_execution_can_be_cancelled() {
    let app = test_app();
    let mut slow = demo_workflow("slow");
    slow.nodes[1] = NodeInstance::new("greet", "logic.delay")
        .with("duration", 5)
        .with("unit", "minutes");
    app.invoke::<WorkflowSummary>("save_workflow", json!({ "workflow": slow }));

    let execution_id: String = app.invoke("run_workflow", json!({ "id": "slow" }));
    // Wait until the delay node is running.
    loop {
        let event = app
            .events
            .recv_timeout(Duration::from_secs(30))
            .expect("events arrive");
        if matches!(&event, ExecutionEvent::NodeStarted { node_id, .. } if node_id == "greet") {
            break;
        }
    }
    let running: Vec<RunningExecution> = app.invoke("list_running_executions", json!({}));
    assert_eq!(running.len(), 1);
    assert_eq!(running[0].execution_id, execution_id);
    assert_eq!(
        app.invoke_err("delete_execution", json!({ "execution_id": execution_id }))
            .code,
        ErrorCode::Invalid
    );

    assert!(app.invoke::<bool>("cancel_execution", json!({ "execution_id": execution_id })));
    let events = app.events_until_finished();
    assert!(matches!(
        events.last(),
        Some(ExecutionEvent::ExecutionFinished {
            status: ExecutionStatus::Cancelled,
            ..
        })
    ));
    let detail: ExecutionDetail =
        app.invoke("get_execution", json!({ "execution_id": execution_id }));
    assert_eq!(detail.execution.status, ExecutionStatus::Cancelled);
    assert_eq!(detail.nodes[1].status, NodeStatus::Cancelled);

    assert!(!app.invoke::<bool>("cancel_execution", json!({ "execution_id": execution_id })));
    assert!(
        app.invoke::<Vec<RunningExecution>>("list_running_executions", json!({}))
            .is_empty()
    );
    app.invoke::<()>("delete_execution", json!({ "execution_id": execution_id }));
}

#[test]
fn state_survives_a_restart_and_closes_interrupted_runs() {
    let first = test_app();
    first.invoke::<WorkflowSummary>(
        "save_workflow",
        json!({ "workflow": demo_workflow("kept") }),
    );
    // Simulate a run that was in progress when the process died.
    let state = tauri::Manager::state::<crate::state::AppState>(&first.window);
    state
        .store
        .call_blocking(|db| {
            db.apply_events(&[ExecutionEvent::ExecutionStarted {
                execution_id: "interrupted".into(),
                workflow_id: "kept".into(),
                workflow_name: "Greeter".into(),
                trigger_kind: "manual".into(),
                trigger_node_id: None,
                started_at: das_core::now_ms(),
            }])
        })
        .expect("records");
    let data_dir = first.data_dir.clone();

    // A second app on the same directory (the first one is still alive, as WAL allows).
    let app = build_app(data_dir);
    let state = tauri::Manager::state::<crate::state::AppState>(&app);
    let (workflows, interrupted) = state
        .store
        .call_blocking(|db| Ok((db.list_workflows()?, db.get_execution("interrupted")?)))
        .expect("reads");
    assert_eq!(workflows.len(), 1);
    let interrupted = interrupted.expect("exists");
    assert_eq!(interrupted.execution.status, ExecutionStatus::Failed);
    assert!(
        interrupted
            .execution
            .error
            .expect("error")
            .starts_with("Interrupted")
    );
}
