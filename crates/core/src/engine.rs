//! The engine: the entry point other crates use to validate and run workflows.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use tokio::runtime::Handle;
use tokio::task::JoinHandle;
use ts_rs::TS;

use crate::cancel::CancellationToken;
use crate::event::{EventSink, ExecutionStatus, NodeRun, TriggerInfo};
use crate::executor::Run;
use crate::meta::{NodeBehavior, NodeMeta};
use crate::model::Workflow;
use crate::registry::NodeRegistry;
use crate::util::{new_id, now_ms};
use crate::validate::{self, ValidationIssue};

/// Limits that keep executions and their history bounded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EngineOptions {
    /// Node outputs larger than this (as JSON) are replaced by a truncation marker in events and
    /// history. Downstream nodes still receive the full value.
    pub max_output_bytes: usize,
    /// Log entries per execution; later entries are dropped.
    pub max_log_entries: u32,
    /// Longer log messages are cut.
    pub max_log_message_bytes: usize,
    /// Largest list a loop node will iterate over.
    pub max_loop_iterations: usize,
}

impl Default for EngineOptions {
    fn default() -> Self {
        Self {
            max_output_bytes: 64 * 1024,
            max_log_entries: 1000,
            max_log_message_bytes: 4 * 1024,
            max_loop_iterations: 100_000,
        }
    }
}

/// The final state of an execution.
#[derive(Debug, Clone, PartialEq)]
pub struct ExecutionReport {
    pub execution_id: String,
    pub workflow_id: String,
    pub status: ExecutionStatus,
    pub started_at: i64,
    pub ended_at: i64,
    pub duration_ms: u64,
    /// Why the execution failed.
    pub error: Option<String>,
    /// One record per node of the workflow, in workflow order.
    pub nodes: Vec<NodeRun>,
    /// Workflow variables as they were when the execution ended.
    pub variables: Map<String, Value>,
}

impl ExecutionReport {
    /// The record of one node.
    pub fn node(&self, node_id: &str) -> Option<&NodeRun> {
        self.nodes.iter().find(|node| node.node_id == node_id)
    }
}

/// Why an execution could not be started.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EngineError {
    /// The workflow failed validation.
    Invalid(Vec<ValidationIssue>),
    /// `TriggerInfo::node_id` does not name an enabled trigger node of the workflow.
    UnknownTrigger(String),
}

impl std::fmt::Display for EngineError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Invalid(issues) => {
                write!(f, "the workflow is not valid")?;
                if let Some(first) = issues.first() {
                    write!(f, ": {}", first.message)?;
                    if issues.len() > 1 {
                        write!(f, " (and {} more)", issues.len() - 1)?;
                    }
                }
                Ok(())
            }
            Self::UnknownTrigger(id) => write!(f, "`{id}` is not an enabled trigger node"),
        }
    }
}

impl std::error::Error for EngineError {}

/// An execution that is currently running.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct RunningExecution {
    pub execution_id: String,
    pub workflow_id: String,
    pub started_at: i64,
}

/// A started execution.
#[derive(Debug)]
pub struct ExecutionHandle {
    execution_id: String,
    task: JoinHandle<ExecutionReport>,
}

impl ExecutionHandle {
    pub fn execution_id(&self) -> &str {
        &self.execution_id
    }

    /// Waits for the execution to end. The execution keeps running if the handle is dropped.
    pub async fn wait(self) -> ExecutionReport {
        self.task.await.expect("execution task does not panic")
    }
}

struct Active {
    workflow_id: String,
    started_at: i64,
    cancel: CancellationToken,
}

struct Inner {
    handle: Handle,
    registry: Arc<NodeRegistry>,
    sink: Arc<dyn EventSink>,
    options: EngineOptions,
    active: Mutex<HashMap<String, Active>>,
}

/// Validates and runs workflows, and keeps track of what is running.
///
/// Cheap to clone; all clones share the same state. The engine never touches storage: history is
/// recorded by whatever [`EventSink`] it was given.
#[derive(Clone)]
pub struct Engine {
    inner: Arc<Inner>,
}

impl Engine {
    /// Creates an engine that spawns executions on `handle` and reports progress to `sink`.
    pub fn new(
        handle: Handle,
        registry: Arc<NodeRegistry>,
        sink: Arc<dyn EventSink>,
        options: EngineOptions,
    ) -> Self {
        let inner = Inner {
            handle,
            registry,
            sink,
            options,
            active: Mutex::new(HashMap::new()),
        };
        Self {
            inner: Arc::new(inner),
        }
    }

    pub fn registry(&self) -> &NodeRegistry {
        &self.inner.registry
    }

    /// Metadata of every node type, sorted by id.
    pub fn node_types(&self) -> Vec<NodeMeta> {
        self.inner.registry.metadata()
    }

    /// Checks a workflow. An empty result means it can run.
    pub fn validate(&self, workflow: &Workflow) -> Vec<ValidationIssue> {
        validate::validate(workflow, &self.inner.registry)
    }

    /// Validates `workflow` and starts running it in the background.
    ///
    /// Returns as soon as the execution is registered; progress arrives through the event sink.
    /// The same workflow may run several times concurrently.
    pub fn start(
        &self,
        workflow: Workflow,
        trigger: TriggerInfo,
    ) -> Result<ExecutionHandle, EngineError> {
        let plan = self.prepare(&workflow, &trigger)?;
        let (execution_id, cancel) = self.register(&workflow.id);
        let inner = Arc::clone(&self.inner);
        let id = execution_id.clone();
        let task = self.inner.handle.spawn(async move {
            let _guard = ActiveGuard {
                inner: &inner,
                id: &id,
            };
            let run = Run::new(
                &workflow,
                &plan,
                &inner.registry,
                &inner.options,
                &inner.sink,
                &cancel,
                id.clone(),
                &trigger,
            );
            run.run(&trigger).await
        });
        Ok(ExecutionHandle { execution_id, task })
    }

    /// Validates `workflow` and runs it to completion on the current task.
    pub async fn run(
        &self,
        workflow: &Workflow,
        trigger: TriggerInfo,
    ) -> Result<ExecutionReport, EngineError> {
        let plan = self.prepare(workflow, &trigger)?;
        let (execution_id, cancel) = self.register(&workflow.id);
        let inner = &self.inner;
        let _guard = ActiveGuard {
            inner,
            id: &execution_id,
        };
        let run = Run::new(
            workflow,
            &plan,
            &inner.registry,
            &inner.options,
            &inner.sink,
            &cancel,
            execution_id.clone(),
            &trigger,
        );
        Ok(run.run(&trigger).await)
    }

    fn prepare(
        &self,
        workflow: &Workflow,
        trigger: &TriggerInfo,
    ) -> Result<validate::Plan, EngineError> {
        let plan = validate::plan(workflow, &self.inner.registry).map_err(EngineError::Invalid)?;
        if let Some(node_id) = &trigger.node_id {
            let is_trigger = workflow.nodes.iter().enumerate().any(|(n, node)| {
                node.id == *node_id && !node.disabled && plan.behaviors[n] == NodeBehavior::Trigger
            });
            if !is_trigger {
                return Err(EngineError::UnknownTrigger(node_id.clone()));
            }
        }
        Ok(plan)
    }

    fn register(&self, workflow_id: &str) -> (String, CancellationToken) {
        let execution_id = new_id();
        let cancel = CancellationToken::new();
        let active = Active {
            workflow_id: workflow_id.to_owned(),
            started_at: now_ms(),
            cancel: cancel.clone(),
        };
        self.inner
            .active
            .lock()
            .expect("active executions lock")
            .insert(execution_id.clone(), active);
        (execution_id, cancel)
    }

    /// Requests cancellation of a running execution. Returns `false` when no such execution is
    /// running (it may have just finished).
    pub fn cancel(&self, execution_id: &str) -> bool {
        let active = self.inner.active.lock().expect("active executions lock");
        active
            .get(execution_id)
            .map(|execution| execution.cancel.cancel())
            .is_some()
    }

    /// Requests cancellation of every running execution of `workflow_id`, or of all executions
    /// when it is `None`. Returns how many were signalled.
    pub fn cancel_all(&self, workflow_id: Option<&str>) -> usize {
        let active = self.inner.active.lock().expect("active executions lock");
        active
            .values()
            .filter(|execution| workflow_id.is_none_or(|id| execution.workflow_id == id))
            .map(|execution| execution.cancel.cancel())
            .count()
    }

    /// The executions running right now, oldest first.
    pub fn running(&self) -> Vec<RunningExecution> {
        let active = self.inner.active.lock().expect("active executions lock");
        let mut running: Vec<RunningExecution> = active
            .iter()
            .map(|(id, execution)| RunningExecution {
                execution_id: id.clone(),
                workflow_id: execution.workflow_id.clone(),
                started_at: execution.started_at,
            })
            .collect();
        running.sort_by(|a, b| a.execution_id.cmp(&b.execution_id));
        running
    }

    pub fn is_running(&self, execution_id: &str) -> bool {
        self.inner
            .active
            .lock()
            .expect("active executions lock")
            .contains_key(execution_id)
    }
}

/// Removes an execution from the active set when it ends, however it ends.
struct ActiveGuard<'a> {
    inner: &'a Inner,
    id: &'a str,
}

impl Drop for ActiveGuard<'_> {
    fn drop(&mut self) {
        if let Ok(mut active) = self.inner.active.lock() {
            active.remove(self.id);
        }
    }
}
