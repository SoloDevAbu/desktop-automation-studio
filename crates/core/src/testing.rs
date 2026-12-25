//! A harness for unit-testing a single node without building a workflow.
//!
//! ```
//! use das_core::testing::NodeTester;
//! use das_core::builtin::SetVariable;
//! use serde_json::json;
//!
//! let mut tester = NodeTester::new()
//!     .config(json!({ "name": "total", "value": "{{ input.a + vars.base }}" }))
//!     .input(json!({ "a": 2 }))
//!     .var("base", json!(40));
//! let output = tester.run(&SetVariable).expect("node succeeds");
//! assert_eq!(output.data, json!({ "a": 2 }));
//! assert_eq!(tester.vars()["total"], 42);
//! ```

use std::sync::Arc;
use std::sync::atomic::AtomicU32;

use serde_json::{Map, Value, json};

use crate::cancel::CancellationToken;
use crate::config;
use crate::event::{EventSink, ExecutionEvent, LogEntry, MemorySink};
use crate::expr::Scope;
use crate::model::DEFAULT_INPUT_PORT;
use crate::node::{Node, NodeContext, NodeError, NodeOutput, RunLog, RunState, main_input};

/// Runs one node with hand-picked config, inputs, variables and trigger data.
pub struct NodeTester {
    config: Map<String, Value>,
    inputs: Vec<(String, Value)>,
    locals: Map<String, Value>,
    state: RunState,
    cancel: CancellationToken,
    sink: Arc<MemorySink>,
}

impl Default for NodeTester {
    fn default() -> Self {
        Self::new()
    }
}

impl NodeTester {
    pub fn new() -> Self {
        Self {
            config: Map::new(),
            inputs: Vec::new(),
            locals: Map::new(),
            state: RunState {
                nodes: json!({}),
                vars: json!({}),
                trigger: Value::Null,
                workflow: json!({ "id": "test-workflow", "name": "Test" }),
                execution: json!({ "id": "test-execution", "started_at": 0 }),
            },
            cancel: CancellationToken::new(),
            sink: Arc::new(MemorySink::new()),
        }
    }

    /// The raw config of the node instance (a JSON object); templates are resolved as in a real
    /// run.
    pub fn config(mut self, config: Value) -> Self {
        self.config = config.as_object().cloned().unwrap_or_default();
        self
    }

    /// The value arriving on the default input port.
    pub fn input(self, value: Value) -> Self {
        self.input_on(DEFAULT_INPUT_PORT, value)
    }

    /// A value arriving on a named input port.
    pub fn input_on(mut self, port: &str, value: Value) -> Self {
        self.inputs.push((port.to_owned(), value));
        self
    }

    /// A workflow variable.
    pub fn var(mut self, name: &str, value: Value) -> Self {
        self.state.vars[name] = value;
        self
    }

    /// The trigger payload.
    pub fn trigger(mut self, payload: Value) -> Self {
        self.state.trigger = payload;
        self
    }

    /// The output of another node, as seen by `{{ nodes.<id>.output }}`.
    pub fn node_output(mut self, node_id: &str, output: Value) -> Self {
        self.state.nodes[node_id] = json!({ "output": output, "status": "success" });
        self
    }

    /// A loop local such as `item` or `index`.
    pub fn local(mut self, name: &str, value: Value) -> Self {
        self.locals.insert(name.to_owned(), value);
        self
    }

    /// The token the node sees; cancel it to test cancellation.
    pub fn cancel_token(&self) -> CancellationToken {
        self.cancel.clone()
    }

    /// Runs the node on a small private runtime and waits for it.
    pub fn run(&mut self, node: &dyn Node) -> Result<NodeOutput, NodeError> {
        tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .expect("test runtime builds")
            .block_on(self.run_async(node))
    }

    /// Runs the node on the current runtime.
    pub async fn run_async(&mut self, node: &dyn Node) -> Result<NodeOutput, NodeError> {
        let meta = node.meta();
        let input = main_input(&self.inputs);
        let config = {
            let scope = Scope::new()
                .with("nodes", &self.state.nodes)
                .with("vars", &self.state.vars)
                .with("trigger", &self.state.trigger)
                .with("workflow", &self.state.workflow)
                .with("execution", &self.state.execution)
                .with_all(&self.locals)
                .with("input", &input);
            config::resolve(&meta, &self.config, &scope).map_err(NodeError::Failed)?
        };
        let sink: Arc<dyn EventSink> = self.sink.clone();
        let log = RunLog {
            sink,
            execution_id: "test-execution".to_owned(),
            count: AtomicU32::new(0),
            max_entries: 10_000,
            max_message_bytes: 64 * 1024,
        };
        let mut ctx = NodeContext {
            node_id: "node",
            config,
            inputs: self.inputs.clone(),
            input,
            state: &mut self.state,
            locals: &self.locals,
            cancel: &self.cancel,
            log: &log,
        };
        node.execute(&mut ctx).await
    }

    /// Workflow variables after the run.
    pub fn vars(&self) -> &Value {
        &self.state.vars
    }

    /// Log entries the node wrote.
    pub fn logs(&self) -> Vec<LogEntry> {
        self.sink
            .events()
            .into_iter()
            .filter_map(|event| match event {
                ExecutionEvent::Log { entry, .. } => Some(entry),
                _ => None,
            })
            .collect()
    }
}
