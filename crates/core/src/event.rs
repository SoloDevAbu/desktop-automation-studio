//! Execution events and the status types shared with the history store and the UI.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use ts_rs::TS;

/// Status of a whole execution.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum ExecutionStatus {
    Running,
    Success,
    Failed,
    Cancelled,
}

impl ExecutionStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Success => "success",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        Some(match text {
            "running" => Self::Running,
            "success" => Self::Success,
            "failed" => Self::Failed,
            "cancelled" => Self::Cancelled,
            _ => return None,
        })
    }
}

/// Status of one node inside an execution.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum NodeStatus {
    /// Not reached (yet). Nodes stay pending when the execution stops before reaching them.
    Pending,
    Running,
    Success,
    Failed,
    /// Not run because no active branch led to it, or because it is disabled.
    Skipped,
    /// Was running when the execution was cancelled.
    Cancelled,
}

impl NodeStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Running => "running",
            Self::Success => "success",
            Self::Failed => "failed",
            Self::Skipped => "skipped",
            Self::Cancelled => "cancelled",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        Some(match text {
            "pending" => Self::Pending,
            "running" => Self::Running,
            "success" => Self::Success,
            "failed" => Self::Failed,
            "skipped" => Self::Skipped,
            "cancelled" => Self::Cancelled,
            _ => return None,
        })
    }
}

/// What started an execution.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
pub struct TriggerInfo {
    /// `manual` for runs started by the user, otherwise the trigger's node type id, e.g.
    /// `trigger.file_watch`.
    pub kind: String,
    /// The trigger node that fired. `None` on manual runs, which start from every
    /// `trigger.manual` node, or from every trigger node when the workflow has none.
    pub node_id: Option<String>,
    /// Data describing the event, readable as `{{ trigger.<field> }}` and emitted as the output
    /// of the trigger node.
    pub payload: Value,
}

impl TriggerInfo {
    /// Kind used for runs started by the user.
    pub const MANUAL: &'static str = "manual";

    /// A manual run with an optional payload.
    pub fn manual(payload: Value) -> Self {
        Self {
            kind: Self::MANUAL.to_owned(),
            node_id: None,
            payload,
        }
    }

    /// A run started by the trigger node `node_id` of type `kind`.
    pub fn fired(kind: &str, node_id: &str, payload: Value) -> Self {
        Self {
            kind: kind.to_owned(),
            node_id: Some(node_id.to_owned()),
            payload,
        }
    }
}

/// The record of one node inside one execution.
///
/// A node inside a loop body runs once per iteration but keeps a single record: `run_count`
/// counts the runs, `duration_ms` adds them up, and `status`, `output` and `error` describe the
/// latest run. This keeps history bounded however long a loop is.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
pub struct NodeRun {
    pub node_id: String,
    /// Node type id at the time of the run.
    pub node_type: String,
    /// Display name at the time of the run.
    pub node_name: String,
    pub status: NodeStatus,
    /// When the node first started, in milliseconds since the Unix epoch.
    pub started_at: Option<i64>,
    pub ended_at: Option<i64>,
    /// Total time spent in this node across all runs.
    pub duration_ms: u64,
    pub run_count: u32,
    /// Output of the latest run, size-capped (see [`crate::cap_json`]). `null` when there is none.
    pub output: Value,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum LogLevel {
    Debug,
    Info,
    Warn,
    Error,
}

impl LogLevel {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Debug => "debug",
            Self::Info => "info",
            Self::Warn => "warn",
            Self::Error => "error",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        Some(match text {
            "debug" => Self::Debug,
            "info" => Self::Info,
            "warn" => Self::Warn,
            "error" => Self::Error,
            _ => return None,
        })
    }
}

/// One log line written by a node (or by the engine when `node_id` is `None`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct LogEntry {
    pub node_id: Option<String>,
    pub level: LogLevel,
    pub message: String,
    /// Milliseconds since the Unix epoch.
    pub timestamp: i64,
}

/// Live progress of an execution. Every event carries the `execution_id` it belongs to.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ExecutionEvent {
    /// First event of every execution.
    ExecutionStarted {
        execution_id: String,
        workflow_id: String,
        workflow_name: String,
        trigger_kind: String,
        trigger_node_id: Option<String>,
        started_at: i64,
    },
    /// A node began running. `iteration` is the zero-based loop iteration for nodes inside a
    /// loop body.
    NodeStarted {
        execution_id: String,
        node_id: String,
        iteration: Option<u32>,
        started_at: i64,
    },
    /// A node finished, failed, was skipped or was cancelled. `node` is its full record so far.
    NodeFinished {
        execution_id: String,
        iteration: Option<u32>,
        node: NodeRun,
    },
    /// A log line.
    Log {
        execution_id: String,
        entry: LogEntry,
    },
    /// Last event of every execution.
    ExecutionFinished {
        execution_id: String,
        workflow_id: String,
        status: ExecutionStatus,
        ended_at: i64,
        duration_ms: u64,
        error: Option<String>,
    },
}

impl ExecutionEvent {
    pub fn execution_id(&self) -> &str {
        match self {
            Self::ExecutionStarted { execution_id, .. }
            | Self::NodeStarted { execution_id, .. }
            | Self::NodeFinished { execution_id, .. }
            | Self::Log { execution_id, .. }
            | Self::ExecutionFinished { execution_id, .. } => execution_id,
        }
    }
}

/// Receives execution events as they happen.
///
/// `emit` is called on the executor's task and must return quickly without blocking: hand the
/// event to a channel if the work is slow (the history recorder in `das-store` does exactly
/// that).
pub trait EventSink: Send + Sync + 'static {
    fn emit(&self, event: ExecutionEvent);
}

/// A sink that drops every event.
#[derive(Debug, Clone, Copy, Default)]
pub struct NullSink;

impl EventSink for NullSink {
    fn emit(&self, _event: ExecutionEvent) {}
}

/// A sink that keeps every event in memory. Meant for tests.
#[derive(Debug, Default)]
pub struct MemorySink {
    events: std::sync::Mutex<Vec<ExecutionEvent>>,
}

impl MemorySink {
    pub fn new() -> Self {
        Self::default()
    }

    /// A copy of the events received so far.
    pub fn events(&self) -> Vec<ExecutionEvent> {
        self.events.lock().expect("sink lock").clone()
    }
}

impl EventSink for MemorySink {
    fn emit(&self, event: ExecutionEvent) {
        self.events.lock().expect("sink lock").push(event);
    }
}

impl<F> EventSink for F
where
    F: Fn(ExecutionEvent) + Send + Sync + 'static,
{
    fn emit(&self, event: ExecutionEvent) {
        self(event);
    }
}
