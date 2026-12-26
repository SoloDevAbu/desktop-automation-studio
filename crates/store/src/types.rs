//! Row types returned by the repository. They cross the IPC boundary, so they derive `TS`.

use das_core::{ExecutionStatus, LogEntry, NodeRun};
use serde::{Deserialize, Serialize};
use ts_rs::TS;

/// A workflow as shown in lists: everything but the graph.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct WorkflowSummary {
    pub id: String,
    pub name: String,
    pub description: String,
    pub enabled: bool,
    pub node_count: u32,
    /// Milliseconds since the Unix epoch.
    pub created_at: i64,
    pub updated_at: i64,
    /// Start time of the most recent execution in history.
    pub last_run_at: Option<i64>,
    pub last_run_status: Option<ExecutionStatus>,
}

/// One execution as shown in history lists.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ExecutionSummary {
    pub id: String,
    pub workflow_id: String,
    /// Name of the workflow when the execution started.
    pub workflow_name: String,
    /// `manual` or the trigger's node type id.
    pub trigger_kind: String,
    pub trigger_node_id: Option<String>,
    pub status: ExecutionStatus,
    /// Milliseconds since the Unix epoch.
    pub started_at: i64,
    pub ended_at: Option<i64>,
    pub duration_ms: Option<u64>,
    pub error: Option<String>,
}

/// One execution with its node records and log.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
pub struct ExecutionDetail {
    pub execution: ExecutionSummary,
    /// Records of the nodes that were reached, in the order they were first reached.
    pub nodes: Vec<NodeRun>,
    pub logs: Vec<LogEntry>,
}

/// Filter and paging for history lists. Results are newest first.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(optional_fields)]
pub struct ExecutionQuery {
    /// Only executions of this workflow.
    #[serde(default)]
    pub workflow_id: Option<String>,
    #[serde(default)]
    pub status: Option<ExecutionStatus>,
    /// Page size; defaults to 50, capped at 500.
    #[serde(default)]
    pub limit: Option<u32>,
    /// Only executions older than the one with this id (pass the last id of the previous page).
    #[serde(default)]
    pub before: Option<String>,
    /// Only executions that started at or after this time (milliseconds since the Unix epoch).
    #[serde(default)]
    pub started_after: Option<i64>,
    /// Only executions that started before this time.
    #[serde(default)]
    pub started_before: Option<i64>,
    /// Full-text filter: every word must match, as a prefix, the workflow name, status, trigger,
    /// a step name or an error text.
    #[serde(default)]
    pub search: Option<String>,
}

/// How much history is stored right now.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct HistoryStats {
    pub execution_count: u64,
    /// Start time of the oldest execution in history.
    pub oldest_started_at: Option<i64>,
    /// Size of the database file (workflows and history together), in bytes.
    pub database_bytes: u64,
}

/// Full-text search results, best matches first for workflows and newest first for executions.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct SearchResults {
    pub workflows: Vec<WorkflowSummary>,
    pub executions: Vec<ExecutionSummary>,
}

/// How much history to keep. `None` disables a rule.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct RetentionPolicy {
    /// Delete executions that started more than this many days ago.
    pub max_age_days: Option<u32>,
    /// Keep at most this many executions per workflow.
    pub max_per_workflow: Option<u32>,
    /// Keep at most this many executions in total.
    pub max_total: Option<u32>,
}

impl Default for RetentionPolicy {
    fn default() -> Self {
        Self {
            max_age_days: Some(30),
            max_per_workflow: Some(200),
            max_total: Some(5000),
        }
    }
}

impl RetentionPolicy {
    /// Keeps everything.
    pub const KEEP_ALL: Self = Self {
        max_age_days: None,
        max_per_workflow: None,
        max_total: None,
    };

    /// Rejects limits of zero: they would delete every execution as soon as it finishes. Use
    /// `None` to switch a rule off.
    pub fn validate(&self) -> Result<(), String> {
        let rules = [
            ("the number of days", self.max_age_days),
            ("the number of runs per workflow", self.max_per_workflow),
            ("the total number of runs", self.max_total),
        ];
        match rules.iter().find(|(_, limit)| *limit == Some(0)) {
            Some((what, _)) => Err(format!("{what} to keep must be at least 1")),
            None => Ok(()),
        }
    }
}
