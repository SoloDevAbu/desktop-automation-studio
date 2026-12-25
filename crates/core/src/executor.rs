//! Runs one execution of a planned workflow.
//!
//! Nodes run one at a time in a deterministic topological order (ties resolved by the position
//! of the node in the workflow). A node runs when at least one of its incoming edges is live,
//! i.e. comes from a port that fired; nodes without any live input are skipped, which is how
//! branches work. Loop nodes run the sub-graph reachable from their `item` port once per element.

use std::collections::HashSet;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::AtomicU32;
use std::time::Instant;

use serde_json::{Map, Value, json};

use crate::cancel::{CancellationToken, Raced, race};
use crate::config;
use crate::engine::{EngineOptions, ExecutionReport};
use crate::event::{
    EventSink, ExecutionEvent, ExecutionStatus, LogLevel, NodeRun, NodeStatus, TriggerInfo,
};
use crate::expr::Scope;
use crate::meta::{LOOP_DONE_PORT, LOOP_ITEM_PORT, NodeBehavior};
use crate::model::Workflow;
use crate::node::{NodeContext, NodeError, NodeOutput, RunLog, RunState, main_input};
use crate::registry::NodeRegistry;
use crate::util::{cap_json, now_ms};
use crate::validate::Plan;

/// Type id of the built-in manual trigger, which manual runs prefer as their entry point.
pub(crate) const MANUAL_TRIGGER: &str = "trigger.manual";

/// What became of a node in the current pass over its scope.
#[derive(Clone, PartialEq)]
enum Outcome {
    NotRun,
    /// Skipped: its output ports are dead.
    Dead,
    /// Ran; `None` means every output port fired.
    Fired(Option<Vec<String>>),
}

/// Why a scope stopped early.
enum Stop {
    Failed(String),
    Cancelled,
}

pub(crate) struct Run<'a> {
    pub workflow: &'a Workflow,
    pub plan: &'a Plan,
    pub registry: &'a NodeRegistry,
    pub options: &'a EngineOptions,
    pub sink: &'a Arc<dyn EventSink>,
    pub cancel: &'a CancellationToken,
    execution_id: String,
    log: RunLog,
    state: RunState,
    records: Vec<NodeRun>,
    outcomes: Vec<Outcome>,
    fired_triggers: HashSet<usize>,
}

/// The trigger nodes that act as entry points for `trigger`.
fn fired_triggers(workflow: &Workflow, plan: &Plan, trigger: &TriggerInfo) -> HashSet<usize> {
    let triggers =
        || (0..workflow.nodes.len()).filter(|&n| plan.behaviors[n] == NodeBehavior::Trigger);
    if let Some(node_id) = &trigger.node_id {
        return triggers()
            .filter(|&n| workflow.nodes[n].id == *node_id)
            .collect();
    }
    let manual: HashSet<usize> = triggers()
        .filter(|&n| workflow.nodes[n].type_id == MANUAL_TRIGGER)
        .collect();
    if manual.is_empty() {
        triggers().collect()
    } else {
        manual
    }
}

impl<'a> Run<'a> {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        workflow: &'a Workflow,
        plan: &'a Plan,
        registry: &'a NodeRegistry,
        options: &'a EngineOptions,
        sink: &'a Arc<dyn EventSink>,
        cancel: &'a CancellationToken,
        execution_id: String,
        trigger: &TriggerInfo,
    ) -> Self {
        let records = workflow
            .nodes
            .iter()
            .map(|node| NodeRun {
                node_id: node.id.clone(),
                node_type: node.type_id.clone(),
                node_name: if node.name.is_empty() {
                    registry
                        .meta(&node.type_id)
                        .map_or_else(|| node.type_id.clone(), |meta| meta.name.clone())
                } else {
                    node.name.clone()
                },
                status: NodeStatus::Pending,
                started_at: None,
                ended_at: None,
                duration_ms: 0,
                run_count: 0,
                output: Value::Null,
                error: None,
            })
            .collect();
        Self {
            workflow,
            plan,
            registry,
            options,
            sink,
            cancel,
            log: RunLog {
                sink: Arc::clone(sink),
                execution_id: execution_id.clone(),
                count: AtomicU32::new(0),
                max_entries: options.max_log_entries,
                max_message_bytes: options.max_log_message_bytes,
            },
            state: RunState {
                nodes: Value::Object(Map::new()),
                vars: Value::Object(workflow.variables.clone()),
                trigger: trigger.payload.clone(),
                workflow: json!({ "id": workflow.id, "name": workflow.name }),
                execution: Value::Null,
            },
            records,
            outcomes: vec![Outcome::NotRun; workflow.nodes.len()],
            fired_triggers: fired_triggers(workflow, plan, trigger),
            execution_id,
        }
    }

    /// Runs the whole workflow and reports what happened. Emits the full event stream, from
    /// `ExecutionStarted` to `ExecutionFinished`.
    pub async fn run(mut self, trigger: &TriggerInfo) -> ExecutionReport {
        let started_at = now_ms();
        let clock = Instant::now();
        self.state.execution = json!({ "id": self.execution_id, "started_at": started_at });
        self.sink.emit(ExecutionEvent::ExecutionStarted {
            execution_id: self.execution_id.clone(),
            workflow_id: self.workflow.id.clone(),
            workflow_name: self.workflow.name.clone(),
            trigger_kind: trigger.kind.clone(),
            trigger_node_id: trigger.node_id.clone(),
            started_at,
        });

        let locals = Map::new();
        let (status, error) = match self.run_scope(0, &locals, None).await {
            Ok(_) => (ExecutionStatus::Success, None),
            Err(Stop::Failed(message)) => {
                self.log.write(None, LogLevel::Error, &message);
                (ExecutionStatus::Failed, Some(message))
            }
            Err(Stop::Cancelled) => {
                self.log.write(None, LogLevel::Warn, "execution cancelled");
                (ExecutionStatus::Cancelled, None)
            }
        };

        let ended_at = now_ms();
        let duration_ms = elapsed_ms(clock);
        self.sink.emit(ExecutionEvent::ExecutionFinished {
            execution_id: self.execution_id.clone(),
            workflow_id: self.workflow.id.clone(),
            status,
            ended_at,
            duration_ms,
            error: error.clone(),
        });
        let Value::Object(variables) = self.state.vars else {
            unreachable!("variables are always an object");
        };
        ExecutionReport {
            execution_id: self.execution_id,
            workflow_id: self.workflow.id.clone(),
            status,
            started_at,
            ended_at,
            duration_ms,
            error,
            nodes: self.records,
            variables,
        }
    }

    /// Runs the nodes of one scope in order. Returns the last node that ran successfully.
    fn run_scope<'s>(
        &'s mut self,
        scope: usize,
        locals: &'s Map<String, Value>,
        // The loop node owning this scope and the current iteration.
        owner: Option<(usize, u32)>,
    ) -> Pin<Box<dyn Future<Output = Result<Option<usize>, Stop>> + Send + 's>> {
        Box::pin(async move {
            let plan = self.plan;
            let mut last = None;
            for &n in &plan.scopes[scope] {
                if self.cancel.is_cancelled() {
                    return Err(Stop::Cancelled);
                }
                let node = &self.workflow.nodes[n];
                let iteration = owner.map(|(_, iteration)| iteration);
                if node.disabled {
                    self.skip(n, iteration);
                    continue;
                }
                let inputs = if plan.incoming[n].is_empty() {
                    if plan.behaviors[n] == NodeBehavior::Trigger
                        && !self.fired_triggers.contains(&n)
                    {
                        self.skip(n, iteration);
                        continue;
                    }
                    Vec::new()
                } else {
                    let inputs = self.live_inputs(n, owner.map(|(l, _)| l), locals);
                    if inputs.is_empty() {
                        self.skip(n, iteration);
                        continue;
                    }
                    inputs
                };
                if self.run_node(n, inputs, locals, iteration).await? {
                    last = Some(n);
                }
            }
            Ok(last)
        })
    }

    /// Values arriving at `n` over live edges, as `(target port, value)`.
    fn live_inputs(
        &self,
        n: usize,
        owner: Option<usize>,
        locals: &Map<String, Value>,
    ) -> Vec<(String, Value)> {
        let mut inputs = Vec::new();
        for &e in &self.plan.incoming[n] {
            let edge = &self.workflow.edges[e];
            let source = self.plan.edge_source[e];
            let value = if owner == Some(source) {
                // The loop that owns this scope feeds its body the current item.
                if edge.source_port != LOOP_ITEM_PORT {
                    continue;
                }
                locals.get("item").cloned().unwrap_or(Value::Null)
            } else {
                match &self.outcomes[source] {
                    Outcome::Fired(ports)
                        if ports.as_ref().is_none_or(|p| p.contains(&edge.source_port)) =>
                    {
                        self.state.nodes[&edge.source]["output"].clone()
                    }
                    _ => continue,
                }
            };
            inputs.push((edge.target_port.clone(), value));
        }
        inputs
    }

    fn emit_finished(&self, n: usize, iteration: Option<u32>) {
        self.sink.emit(ExecutionEvent::NodeFinished {
            execution_id: self.execution_id.clone(),
            iteration,
            node: self.records[n].clone(),
        });
    }

    fn set_node_state(&mut self, n: usize, output: Value, status: NodeStatus) {
        let id = self.workflow.nodes[n].id.clone();
        if let Value::Object(nodes) = &mut self.state.nodes {
            nodes.insert(id, json!({ "output": output, "status": status.as_str() }));
        }
    }

    /// Marks `n` (and, for a loop, everything in its body) as skipped.
    fn skip(&mut self, n: usize, iteration: Option<u32>) {
        let plan = self.plan;
        let body = plan.loop_body.get(&n).map_or(&[][..], Vec::as_slice);
        for &m in std::iter::once(&n).chain(body) {
            self.outcomes[m] = Outcome::Dead;
            self.records[m].status = NodeStatus::Skipped;
            self.set_node_state(m, Value::Null, NodeStatus::Skipped);
            self.emit_finished(m, iteration);
        }
    }

    /// Runs one node and records the result. Returns whether it succeeded; `Err` stops the
    /// execution.
    async fn run_node(
        &mut self,
        n: usize,
        inputs: Vec<(String, Value)>,
        locals: &Map<String, Value>,
        iteration: Option<u32>,
    ) -> Result<bool, Stop> {
        let instance = &self.workflow.nodes[n];
        let started_at = now_ms();
        let clock = Instant::now();
        {
            let record = &mut self.records[n];
            record.status = NodeStatus::Running;
            record.started_at.get_or_insert(started_at);
            record.ended_at = None;
            record.run_count += 1;
            record.error = None;
        }
        self.sink.emit(ExecutionEvent::NodeStarted {
            execution_id: self.execution_id.clone(),
            node_id: instance.id.clone(),
            iteration,
            started_at,
        });

        let result = if self.plan.behaviors[n] == NodeBehavior::Loop {
            self.run_loop(n, inputs, locals).await
        } else {
            self.call_node(n, inputs, locals).await
        };

        let record = &mut self.records[n];
        record.ended_at = Some(now_ms());
        record.duration_ms += elapsed_ms(clock);
        match result {
            Ok(output) => {
                record.status = NodeStatus::Success;
                record.output = cap_json(&output.data, self.options.max_output_bytes);
                self.outcomes[n] = Outcome::Fired(output.ports);
                self.set_node_state(n, output.data, NodeStatus::Success);
                self.emit_finished(n, iteration);
                Ok(true)
            }
            Err(NodeError::Cancelled) => {
                record.status = NodeStatus::Cancelled;
                self.emit_finished(n, iteration);
                Err(Stop::Cancelled)
            }
            Err(NodeError::Failed(message)) => {
                record.status = NodeStatus::Failed;
                record.error = Some(message.clone());
                let output = json!({ "error": message });
                record.output = output.clone();
                let label = record.node_name.clone();
                self.log
                    .write(Some(&instance.id), LogLevel::Error, &message);
                self.emit_finished(n, iteration);
                if instance.continue_on_error {
                    self.outcomes[n] = Outcome::Fired(None);
                    self.set_node_state(n, output, NodeStatus::Failed);
                    Ok(false)
                } else {
                    Err(Stop::Failed(format!("{label}: {message}")))
                }
            }
        }
    }

    /// Resolves the config of `n` and calls its implementation, giving up as soon as the
    /// execution is cancelled.
    async fn call_node(
        &mut self,
        n: usize,
        inputs: Vec<(String, Value)>,
        locals: &Map<String, Value>,
    ) -> Result<NodeOutput, NodeError> {
        let instance = &self.workflow.nodes[n];
        let meta = self
            .registry
            .meta(&instance.type_id)
            .expect("planned nodes are registered");
        let input = main_input(&inputs);
        let config = {
            let scope = Scope::new()
                .with("nodes", &self.state.nodes)
                .with("vars", &self.state.vars)
                .with("trigger", &self.state.trigger)
                .with("workflow", &self.state.workflow)
                .with("execution", &self.state.execution)
                .with_all(locals)
                .with("input", &input);
            config::resolve(meta, &instance.config, &scope).map_err(NodeError::Failed)?
        };
        let node = Arc::clone(&self.plan.nodes[n]);
        let cancel = self.cancel;
        let mut ctx = NodeContext {
            node_id: &instance.id,
            config,
            inputs,
            input,
            state: &mut self.state,
            locals,
            cancel,
            log: &self.log,
        };
        match race(cancel, node.execute(&mut ctx)).await {
            Raced::Done(result) => result,
            Raced::Cancelled => Err(NodeError::Cancelled),
        }
    }

    /// Runs a loop node: asks it for the items, then runs its body once per item.
    async fn run_loop(
        &mut self,
        n: usize,
        inputs: Vec<(String, Value)>,
        locals: &Map<String, Value>,
    ) -> Result<NodeOutput, NodeError> {
        let plan = self.plan;
        let items = match self.call_node(n, inputs, locals).await?.data {
            Value::Array(items) => items,
            Value::Null => Vec::new(),
            other => {
                return Err(NodeError::new(format!(
                    "a loop needs a list to iterate over, got {}",
                    match other {
                        Value::Object(_) => "an object",
                        Value::String(_) => "text",
                        Value::Number(_) => "a number",
                        _ => "a boolean",
                    }
                )));
            }
        };
        if items.len() > self.options.max_loop_iterations {
            return Err(NodeError::new(format!(
                "the list has {} items, more than the limit of {} per loop",
                items.len(),
                self.options.max_loop_iterations
            )));
        }
        let scope = plan.loop_scope[&n];
        let body = &plan.loop_body[&n];
        let count = items.len();
        let mut results = Vec::with_capacity(count);
        for (index, item) in items.into_iter().enumerate() {
            let iteration = u32::try_from(index).unwrap_or(u32::MAX);
            for &m in body {
                self.outcomes[m] = Outcome::NotRun;
            }
            let mut inner = locals.clone();
            inner.insert("index".to_owned(), Value::from(index));
            inner.insert("item".to_owned(), item);
            self.set_node_state(
                n,
                json!({ "item": inner["item"], "index": index, "count": count }),
                NodeStatus::Running,
            );
            match self.run_scope(scope, &inner, Some((n, iteration))).await {
                Ok(last) => results.push(last.map_or(Value::Null, |m| {
                    self.state.nodes[&self.workflow.nodes[m].id]["output"].clone()
                })),
                Err(Stop::Cancelled) => return Err(NodeError::Cancelled),
                Err(Stop::Failed(message)) => {
                    return Err(NodeError::new(format!("item {}: {message}", index + 1)));
                }
            }
        }
        if count == 0 {
            // Nothing in the body ran: show it as skipped rather than leaving it pending.
            for &m in body {
                if self.records[m].run_count == 0 {
                    self.outcomes[m] = Outcome::Dead;
                    self.records[m].status = NodeStatus::Skipped;
                    self.set_node_state(m, Value::Null, NodeStatus::Skipped);
                    self.emit_finished(m, None);
                }
            }
        }
        Ok(NodeOutput::on(
            LOOP_DONE_PORT,
            json!({ "count": count, "results": results }),
        ))
    }
}

fn elapsed_ms(clock: Instant) -> u64 {
    u64::try_from(clock.elapsed().as_millis()).unwrap_or(u64::MAX)
}
