//! The node contract: what a node type implements and what it gets to work with.
//!
//! See `docs/NODES.md` for a walkthrough.

use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use serde::de::DeserializeOwned;
use serde_json::{Map, Value};

use crate::cancel::{CancellationToken, Raced, race};
use crate::event::{EventSink, ExecutionEvent, LogEntry, LogLevel};
use crate::expr::{self, Scope};
use crate::meta::NodeMeta;
use crate::model::DEFAULT_INPUT_PORT;
use crate::util::{cap_text, now_ms};

/// A node type: metadata plus behaviour.
///
/// One instance is registered per type and shared by every execution, so implementations must be
/// stateless (or internally synchronised). Per-run data lives in the [`NodeContext`].
#[async_trait::async_trait]
pub trait Node: Send + Sync + 'static {
    /// The schema of this node type. Called once, at registration.
    fn meta(&self) -> NodeMeta;

    /// Runs the node once.
    ///
    /// The returned future may be dropped at any await point when the execution is cancelled, so
    /// keep external resources in RAII guards (e.g. kill a child process on drop).
    async fn execute(&self, ctx: &mut NodeContext<'_>) -> Result<NodeOutput, NodeError>;
}

/// What a node produced.
#[derive(Debug, Clone, PartialEq)]
pub struct NodeOutput {
    /// The output value, readable downstream as `{{ nodes.<id>.output }}` and delivered as input
    /// to every node connected to an active port.
    pub data: Value,
    /// The output ports that fire. `None` means all of them. Nodes connected only to ports that
    /// did not fire are skipped.
    pub ports: Option<Vec<String>>,
}

impl NodeOutput {
    /// Fires every output port with `data`.
    pub fn new(data: impl Into<Value>) -> Self {
        Self {
            data: data.into(),
            ports: None,
        }
    }

    /// Fires only `port` (branching), e.g. `NodeOutput::on("true", input)`.
    pub fn on(port: &str, data: impl Into<Value>) -> Self {
        Self {
            data: data.into(),
            ports: Some(vec![port.to_owned()]),
        }
    }

    /// Fires no port: the node succeeds but nothing downstream runs.
    pub fn stop(data: impl Into<Value>) -> Self {
        Self {
            data: data.into(),
            ports: Some(Vec::new()),
        }
    }

    /// Whether `port` fired.
    pub fn fires(&self, port: &str) -> bool {
        self.ports
            .as_ref()
            .is_none_or(|ports| ports.iter().any(|p| p == port))
    }
}

impl From<Value> for NodeOutput {
    fn from(data: Value) -> Self {
        Self::new(data)
    }
}

/// Why a node did not produce an output.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NodeError {
    /// The node failed; the message is shown to the user and stored in history.
    Failed(String),
    /// The node noticed the cancellation request and stopped.
    Cancelled,
}

impl NodeError {
    pub fn new(message: impl Into<String>) -> Self {
        Self::Failed(message.into())
    }
}

impl fmt::Display for NodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Failed(message) => f.write_str(message),
            Self::Cancelled => f.write_str("cancelled"),
        }
    }
}

impl std::error::Error for NodeError {}

impl From<String> for NodeError {
    fn from(message: String) -> Self {
        Self::Failed(message)
    }
}

impl From<&str> for NodeError {
    fn from(message: &str) -> Self {
        Self::Failed(message.to_owned())
    }
}

impl From<expr::ExprError> for NodeError {
    fn from(err: expr::ExprError) -> Self {
        Self::Failed(err.message)
    }
}

impl From<std::io::Error> for NodeError {
    fn from(err: std::io::Error) -> Self {
        Self::Failed(err.to_string())
    }
}

impl From<serde_json::Error> for NodeError {
    fn from(err: serde_json::Error) -> Self {
        Self::Failed(err.to_string())
    }
}

/// The mutable data of one execution that expressions can read.
#[derive(Debug, Clone)]
pub(crate) struct RunState {
    /// `{ "<node id>": { "output": ..., "status": "success" } }`
    pub nodes: Value,
    /// Workflow variables, seeded from `Workflow::variables`.
    pub vars: Value,
    /// The trigger payload.
    pub trigger: Value,
    /// `{ "id": ..., "name": ... }`
    pub workflow: Value,
    /// `{ "id": ..., "started_at": ... }`
    pub execution: Value,
}

/// Emits log events for one execution and enforces the per-execution log budget.
pub(crate) struct RunLog {
    pub sink: Arc<dyn EventSink>,
    pub execution_id: String,
    pub count: AtomicU32,
    pub max_entries: u32,
    pub max_message_bytes: usize,
}

impl RunLog {
    pub fn write(&self, node_id: Option<&str>, level: LogLevel, message: &str) {
        let seen = self.count.fetch_add(1, Ordering::Relaxed);
        if seen > self.max_entries {
            return;
        }
        let entry = if seen == self.max_entries {
            LogEntry {
                node_id: None,
                level: LogLevel::Warn,
                message: format!(
                    "log limit of {} entries reached, further entries are dropped",
                    self.max_entries
                ),
                timestamp: now_ms(),
            }
        } else {
            LogEntry {
                node_id: node_id.map(str::to_owned),
                level,
                message: cap_text(message, self.max_message_bytes),
                timestamp: now_ms(),
            }
        };
        self.sink.emit(ExecutionEvent::Log {
            execution_id: self.execution_id.clone(),
            entry,
        });
    }
}

/// Everything a node can see and do while it runs.
pub struct NodeContext<'a> {
    pub(crate) node_id: &'a str,
    pub(crate) config: Map<String, Value>,
    /// Values arriving on live incoming edges, in edge order: `(target port, value)`.
    pub(crate) inputs: Vec<(String, Value)>,
    pub(crate) input: Value,
    pub(crate) state: &'a mut RunState,
    /// Loop locals (`item`, `index`) of the enclosing loops, innermost last.
    pub(crate) locals: &'a Map<String, Value>,
    pub(crate) cancel: &'a CancellationToken,
    pub(crate) log: &'a RunLog,
}

impl NodeContext<'_> {
    /// Id of the node instance being run.
    pub fn node_id(&self) -> &str {
        self.node_id
    }

    /// Id of the current execution.
    pub fn execution_id(&self) -> &str {
        &self.log.execution_id
    }

    /// Id of the workflow being run.
    pub fn workflow_id(&self) -> &str {
        self.state.workflow["id"].as_str().unwrap_or_default()
    }

    // --- config -------------------------------------------------------------------------------

    /// The resolved config: defaults applied, templates rendered and values coerced to the kinds
    /// declared in the node's metadata. `expression` fields are left as written.
    pub fn config(&self) -> &Map<String, Value> {
        &self.config
    }

    /// The resolved config deserialised into the node's own config struct.
    pub fn config_as<T: DeserializeOwned>(&self) -> Result<T, NodeError> {
        serde_json::from_value(Value::Object(self.config.clone()))
            .map_err(|err| NodeError::new(format!("invalid configuration: {err}")))
    }

    /// One config value; `null` when it is absent.
    pub fn get(&self, key: &str) -> &Value {
        static NULL: Value = Value::Null;
        self.config.get(key).unwrap_or(&NULL)
    }

    /// A config value that must be a non-empty string.
    pub fn str(&self, key: &str) -> Result<&str, NodeError> {
        match self.get(key) {
            Value::String(text) if !text.is_empty() => Ok(text),
            _ => Err(NodeError::new(format!(
                "`{key}` must be a non-empty string"
            ))),
        }
    }

    /// A config value that must be a number.
    pub fn number(&self, key: &str) -> Result<f64, NodeError> {
        self.get(key)
            .as_f64()
            .ok_or_else(|| NodeError::new(format!("`{key}` must be a number")))
    }

    /// A boolean config value; absent or non-boolean values count as `false`.
    pub fn flag(&self, key: &str) -> bool {
        self.get(key).as_bool().unwrap_or(false)
    }

    // --- data ---------------------------------------------------------------------------------

    /// The value arriving on the default input port (or on the first live edge when the node has
    /// no default port). `null` for nodes without live inputs.
    pub fn input(&self) -> &Value {
        &self.input
    }

    /// The value arriving on a named input port.
    pub fn input_on(&self, port: &str) -> Option<&Value> {
        self.inputs
            .iter()
            .find(|(name, _)| name == port)
            .map(|(_, value)| value)
    }

    /// Every live input as `(port, value)`, in edge order. A port appears once per live edge.
    pub fn inputs(&self) -> &[(String, Value)] {
        &self.inputs
    }

    /// The payload of the trigger that started the execution.
    pub fn trigger(&self) -> &Value {
        &self.state.trigger
    }

    /// A workflow variable.
    pub fn var(&self, name: &str) -> Option<&Value> {
        self.state.vars.get(name)
    }

    /// Sets a workflow variable for the rest of the execution.
    pub fn set_var(&mut self, name: &str, value: Value) {
        if let Value::Object(vars) = &mut self.state.vars {
            vars.insert(name.to_owned(), value);
        }
    }

    // --- expressions --------------------------------------------------------------------------

    fn scope<'s>(&'s self, extra: &[(&'s str, &'s Value)]) -> Scope<'s> {
        let mut scope = Scope::new()
            .with("nodes", &self.state.nodes)
            .with("vars", &self.state.vars)
            .with("trigger", &self.state.trigger)
            .with("workflow", &self.state.workflow)
            .with("execution", &self.state.execution)
            .with_all(self.locals)
            .with("input", &self.input);
        for (name, value) in extra {
            scope = scope.with(name, value);
        }
        scope
    }

    /// Evaluates an expression (written with or without `{{ }}`) in this node's scope. `extra`
    /// adds names such as `item` for per-element evaluation.
    pub fn eval(&self, source: &str, extra: &[(&str, &Value)]) -> Result<Value, NodeError> {
        let scope = self.scope(extra);
        let value = if expr::is_template(source) {
            expr::render(source, &scope)?
        } else {
            expr::evaluate(source, &scope)?
        };
        Ok(value)
    }

    /// Evaluates an expression and reports whether the result is truthy.
    pub fn eval_condition(
        &self,
        source: &str,
        extra: &[(&str, &Value)],
    ) -> Result<bool, NodeError> {
        Ok(expr::evaluate_condition(source, &self.scope(extra))?)
    }

    /// Renders a `{{ }}` template in this node's scope.
    pub fn render(&self, template: &str) -> Result<Value, NodeError> {
        Ok(expr::render(template, &self.scope(&[]))?)
    }

    // --- logging ------------------------------------------------------------------------------

    /// Writes a line to the execution log (shown live and stored in history).
    pub fn log(&self, level: LogLevel, message: impl AsRef<str>) {
        self.log.write(Some(self.node_id), level, message.as_ref());
    }

    pub fn debug(&self, message: impl AsRef<str>) {
        self.log(LogLevel::Debug, message);
    }

    pub fn info(&self, message: impl AsRef<str>) {
        self.log(LogLevel::Info, message);
    }

    pub fn warn(&self, message: impl AsRef<str>) {
        self.log(LogLevel::Warn, message);
    }

    pub fn error(&self, message: impl AsRef<str>) {
        self.log(LogLevel::Error, message);
    }

    // --- cancellation -------------------------------------------------------------------------

    /// The execution's cancellation token, for racing long waits against cancellation.
    pub fn cancel_token(&self) -> &CancellationToken {
        self.cancel
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancel.is_cancelled()
    }

    /// Returns `Err(NodeError::Cancelled)` once cancellation was requested. Call it between the
    /// steps of long-running work: `ctx.check_cancelled()?;`.
    pub fn check_cancelled(&self) -> Result<(), NodeError> {
        if self.cancel.is_cancelled() {
            Err(NodeError::Cancelled)
        } else {
            Ok(())
        }
    }

    /// Sleeps for `duration`, returning early with `Err(NodeError::Cancelled)` on cancellation.
    pub async fn sleep(&self, duration: Duration) -> Result<(), NodeError> {
        match race(self.cancel, tokio::time::sleep(duration)).await {
            Raced::Done(()) => Ok(()),
            Raced::Cancelled => Err(NodeError::Cancelled),
        }
    }

    /// Awaits `future`, returning `Err(NodeError::Cancelled)` if the execution is cancelled
    /// first (the future is dropped).
    pub async fn until_cancelled<T>(
        &self,
        future: impl Future<Output = T>,
    ) -> Result<T, NodeError> {
        match race(self.cancel, future).await {
            Raced::Done(value) => Ok(value),
            Raced::Cancelled => Err(NodeError::Cancelled),
        }
    }
}

/// Picks the value a node sees as `input`: the default port if it has a live edge, otherwise the
/// first live edge.
pub(crate) fn main_input(inputs: &[(String, Value)]) -> Value {
    inputs
        .iter()
        .find(|(port, _)| port == DEFAULT_INPUT_PORT)
        .or_else(|| inputs.first())
        .map_or(Value::Null, |(_, value)| value.clone())
}
