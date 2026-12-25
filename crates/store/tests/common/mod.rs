//! Helpers shared by the store's integration tests.
#![allow(dead_code)]

use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};

use das_core::{
    Edge, ExecutionEvent, ExecutionStatus, LogEntry, LogLevel, NodeInstance, NodeRun, NodeStatus,
    Workflow,
};
use serde_json::{Value, json};

/// A unique temporary directory that is removed when dropped.
pub struct TempDir(pub PathBuf);

impl TempDir {
    pub fn new(label: &str) -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let dir = std::env::temp_dir().join(format!(
            "das-store-{label}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).expect("temp dir is created");
        Self(dir)
    }

    pub fn file(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

pub fn workflow(id: &str, name: &str) -> Workflow {
    let mut wf = Workflow::new(name);
    wf.id = id.to_owned();
    wf.nodes.push(NodeInstance::new("start", "trigger.manual"));
    wf.nodes
        .push(NodeInstance::new("log", "util.log").with("message", "hello"));
    wf.edges.push(Edge::new("start", "log"));
    wf
}

pub fn started(execution: &str, workflow: &str, at: i64) -> ExecutionEvent {
    ExecutionEvent::ExecutionStarted {
        execution_id: execution.to_owned(),
        workflow_id: workflow.to_owned(),
        workflow_name: format!("Workflow {workflow}"),
        trigger_kind: "manual".to_owned(),
        trigger_node_id: None,
        started_at: at,
    }
}

pub fn finished(
    execution: &str,
    workflow: &str,
    status: ExecutionStatus,
    error: Option<&str>,
) -> ExecutionEvent {
    ExecutionEvent::ExecutionFinished {
        execution_id: execution.to_owned(),
        workflow_id: workflow.to_owned(),
        status,
        ended_at: 2_000,
        duration_ms: 1_000,
        error: error.map(str::to_owned),
    }
}

pub fn node_run(node: &str, status: NodeStatus, output: Value) -> NodeRun {
    NodeRun {
        node_id: node.to_owned(),
        node_type: "util.log".to_owned(),
        node_name: format!("Node {node}"),
        status,
        started_at: Some(1_100),
        ended_at: Some(1_200),
        duration_ms: 100,
        run_count: 1,
        output,
        error: (status == NodeStatus::Failed).then(|| "kaboom happened".to_owned()),
    }
}

pub fn node_finished(execution: &str, node: &str, status: NodeStatus) -> ExecutionEvent {
    ExecutionEvent::NodeFinished {
        execution_id: execution.to_owned(),
        iteration: None,
        node: node_run(node, status, json!({ "node": node })),
    }
}

pub fn log(execution: &str, node: Option<&str>, message: &str) -> ExecutionEvent {
    ExecutionEvent::Log {
        execution_id: execution.to_owned(),
        entry: LogEntry {
            node_id: node.map(str::to_owned),
            level: LogLevel::Info,
            message: message.to_owned(),
            timestamp: 1_150,
        },
    }
}

/// A complete, successful execution with one node.
pub fn simple_run(execution: &str, workflow: &str, at: i64) -> Vec<ExecutionEvent> {
    vec![
        started(execution, workflow, at),
        node_finished(execution, "a", NodeStatus::Success),
        finished(execution, workflow, ExecutionStatus::Success, None),
    ]
}
