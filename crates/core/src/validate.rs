//! Static checks on a workflow and the execution plan derived from a valid one.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use ts_rs::TS;

use crate::config;
use crate::expr::{self, Expr};
use crate::meta::{FieldType, LOOP_ITEM_PORT, NodeBehavior};
use crate::model::Workflow;
use crate::node::Node;
use crate::registry::NodeRegistry;

/// One problem found in a workflow. The ids point the UI at the offending element.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ValidationIssue {
    pub code: IssueCode,
    /// Human readable explanation.
    pub message: String,
    pub node_id: Option<String>,
    pub edge_id: Option<String>,
    /// Config key, for config problems.
    pub field: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum IssueCode {
    /// The workflow has no nodes.
    Empty,
    /// A node has an empty id.
    EmptyNodeId,
    DuplicateNodeId,
    /// The node's type is not registered.
    UnknownNodeType,
    /// An edge refers to a node that does not exist.
    UnknownEdgeNode,
    /// An edge refers to a port its node type does not declare.
    UnknownPort,
    /// The graph contains a cycle. Repetition is expressed with a loop node, not with back edges.
    Cycle,
    /// A node inside a loop body is also fed from outside that loop.
    LoopBodyEntry,
    /// A required config field has no value.
    MissingConfig,
    /// A config value does not fit its field.
    InvalidConfig,
    /// A template or expression does not parse.
    InvalidExpression,
}

impl ValidationIssue {
    fn node(code: IssueCode, node_id: &str, message: String) -> Self {
        Self {
            code,
            message,
            node_id: Some(node_id.to_owned()),
            edge_id: None,
            field: None,
        }
    }

    fn field(code: IssueCode, node_id: &str, field: &str, message: String) -> Self {
        Self {
            field: Some(field.to_owned()),
            ..Self::node(code, node_id, message)
        }
    }

    fn edge(code: IssueCode, edge_id: &str, message: String) -> Self {
        Self {
            code,
            message,
            node_id: None,
            edge_id: Some(edge_id.to_owned()),
            field: None,
        }
    }
}

/// How a valid workflow is run. Node and edge numbers index `Workflow::nodes` / `::edges`.
pub(crate) struct Plan {
    pub nodes: Vec<Arc<dyn Node>>,
    pub behaviors: Vec<NodeBehavior>,
    /// Incoming edges of each node.
    pub incoming: Vec<Vec<usize>>,
    /// Source node of each edge.
    pub edge_source: Vec<usize>,
    /// Scope 0 holds the top-level nodes; every loop node owns one more scope holding the nodes
    /// directly inside its body. Each list is in execution order.
    pub scopes: Vec<Vec<usize>>,
    /// The scope owned by a loop node.
    pub loop_scope: HashMap<usize, usize>,
    /// Every node inside a loop's body, nested loops included.
    pub loop_body: HashMap<usize, Vec<usize>>,
}

/// Checks `workflow` against `registry`. An empty result means the workflow can run.
pub fn validate(workflow: &Workflow, registry: &NodeRegistry) -> Vec<ValidationIssue> {
    match plan(workflow, registry) {
        Ok(_) => Vec::new(),
        Err(issues) => issues,
    }
}

pub(crate) fn plan(
    workflow: &Workflow,
    registry: &NodeRegistry,
) -> Result<Plan, Vec<ValidationIssue>> {
    let mut issues = Vec::new();
    let count = workflow.nodes.len();
    if count == 0 {
        issues.push(ValidationIssue {
            code: IssueCode::Empty,
            message: "the workflow has no nodes".to_owned(),
            node_id: None,
            edge_id: None,
            field: None,
        });
        return Err(issues);
    }

    // --- nodes ---------------------------------------------------------------------------------
    let mut index: HashMap<&str, usize> = HashMap::with_capacity(count);
    for (i, node) in workflow.nodes.iter().enumerate() {
        if node.id.is_empty() {
            issues.push(ValidationIssue::node(
                IssueCode::EmptyNodeId,
                "",
                format!("node #{} has an empty id", i + 1),
            ));
        } else if index.insert(node.id.as_str(), i).is_some() {
            issues.push(ValidationIssue::node(
                IssueCode::DuplicateNodeId,
                &node.id,
                format!("more than one node has the id `{}`", node.id),
            ));
        }
        let Some(meta) = registry.meta(&node.type_id) else {
            issues.push(ValidationIssue::node(
                IssueCode::UnknownNodeType,
                &node.id,
                format!("unknown node type `{}`", node.type_id),
            ));
            continue;
        };
        if node.disabled {
            continue;
        }
        for field in &meta.config {
            let value = node
                .config
                .get(&field.key)
                .filter(|value| !value.is_null())
                .unwrap_or(&field.default);
            if config::is_missing(value) {
                if field.required && config::is_visible(field, meta, &node.config) {
                    issues.push(ValidationIssue::field(
                        IssueCode::MissingConfig,
                        &node.id,
                        &field.key,
                        format!("{} is required", field.label),
                    ));
                }
                continue;
            }
            let syntax = match (&field.field_type, value) {
                (FieldType::Expression, Value::String(text)) if !expr::is_template(text) => {
                    Expr::parse(text).map(|_| ())
                }
                _ => expr::check_value(value),
            };
            if let Err(err) = syntax {
                issues.push(ValidationIssue::field(
                    IssueCode::InvalidExpression,
                    &node.id,
                    &field.key,
                    format!("{}: {}", field.label, err.message),
                ));
            } else if !config::has_template(value)
                && let Err(message) = config::coerce(field, value)
            {
                issues.push(ValidationIssue::field(
                    IssueCode::InvalidConfig,
                    &node.id,
                    &field.key,
                    format!("{}: {message}", field.label),
                ));
            }
        }
    }

    // --- edges ---------------------------------------------------------------------------------
    let mut incoming: Vec<Vec<usize>> = vec![Vec::new(); count];
    let mut outgoing: Vec<Vec<usize>> = vec![Vec::new(); count];
    let mut edge_source = vec![usize::MAX; workflow.edges.len()];
    let mut edge_target = vec![usize::MAX; workflow.edges.len()];
    for (e, edge) in workflow.edges.iter().enumerate() {
        let (Some(&source), Some(&target)) = (
            index.get(edge.source.as_str()),
            index.get(edge.target.as_str()),
        ) else {
            issues.push(ValidationIssue::edge(
                IssueCode::UnknownEdgeNode,
                &edge.id,
                format!(
                    "edge `{}` connects `{}` to `{}`, but not both nodes exist",
                    edge.id, edge.source, edge.target
                ),
            ));
            continue;
        };
        let source_meta = registry.meta(&workflow.nodes[source].type_id);
        let target_meta = registry.meta(&workflow.nodes[target].type_id);
        if source_meta.is_some_and(|meta| !meta.has_output(&edge.source_port)) {
            issues.push(ValidationIssue::edge(
                IssueCode::UnknownPort,
                &edge.id,
                format!(
                    "`{}` has no output port `{}`",
                    edge.source, edge.source_port
                ),
            ));
        }
        if target_meta.is_some_and(|meta| !meta.has_input(&edge.target_port)) {
            issues.push(ValidationIssue::edge(
                IssueCode::UnknownPort,
                &edge.id,
                format!("`{}` has no input port `{}`", edge.target, edge.target_port),
            ));
        }
        edge_source[e] = source;
        edge_target[e] = target;
        incoming[target].push(e);
        outgoing[source].push(e);
    }
    if !issues.is_empty() {
        return Err(issues);
    }

    // --- order (Kahn; ties resolved by position in `workflow.nodes`) ----------------------------
    let mut remaining: Vec<usize> = incoming.iter().map(Vec::len).collect();
    let mut ready: BTreeSet<usize> = (0..count).filter(|&n| remaining[n] == 0).collect();
    let mut order = Vec::with_capacity(count);
    while let Some(n) = ready.pop_first() {
        order.push(n);
        for &e in &outgoing[n] {
            let target = edge_target[e];
            remaining[target] -= 1;
            if remaining[target] == 0 {
                ready.insert(target);
            }
        }
    }
    if order.len() < count {
        let stuck: Vec<&str> = (0..count)
            .filter(|&n| remaining[n] > 0)
            .map(|n| workflow.nodes[n].id.as_str())
            .collect();
        issues.push(ValidationIssue::node(
            IssueCode::Cycle,
            stuck[0],
            format!(
                "the workflow contains a cycle through: {}. Use a Loop node to repeat steps",
                stuck.join(", ")
            ),
        ));
        return Err(issues);
    }

    // --- loops ---------------------------------------------------------------------------------
    let behaviors: Vec<NodeBehavior> = workflow
        .nodes
        .iter()
        .map(|node| {
            registry
                .meta(&node.type_id)
                .map_or(NodeBehavior::Action, |m| m.behavior)
        })
        .collect();
    let mut loop_body: HashMap<usize, Vec<usize>> = HashMap::new();
    // Innermost enclosing loop of each node, found by visiting loops from the outermost inwards:
    // `order` lists an outer loop before the loops inside its body.
    let mut owner: Vec<Option<usize>> = vec![None; count];
    for &l in order
        .iter()
        .filter(|&&n| behaviors[n] == NodeBehavior::Loop)
    {
        let mut body: HashSet<usize> = HashSet::new();
        let mut stack: Vec<usize> = outgoing[l]
            .iter()
            .filter(|&&e| workflow.edges[e].source_port == LOOP_ITEM_PORT)
            .map(|&e| edge_target[e])
            .collect();
        while let Some(n) = stack.pop() {
            if body.insert(n) {
                stack.extend(outgoing[n].iter().map(|&e| edge_target[e]));
            }
        }
        for &n in &body {
            for &e in &incoming[n] {
                let source = edge_source[e];
                let from_loop = source == l && workflow.edges[e].source_port == LOOP_ITEM_PORT;
                if !from_loop && !body.contains(&source) {
                    issues.push(ValidationIssue {
                        edge_id: Some(workflow.edges[e].id.clone()),
                        ..ValidationIssue::node(
                            IssueCode::LoopBodyEntry,
                            &workflow.nodes[n].id,
                            format!(
                                "`{}` runs inside the loop `{}` but is also connected from `{}` \
                                 outside of it",
                                workflow.nodes[n].id,
                                workflow.nodes[l].id,
                                workflow.nodes[source].id
                            ),
                        )
                    });
                }
            }
            owner[n] = Some(l);
        }
        let mut body: Vec<usize> = body.into_iter().collect();
        body.sort_unstable();
        loop_body.insert(l, body);
    }
    if !issues.is_empty() {
        return Err(issues);
    }

    let mut scopes: Vec<Vec<usize>> = vec![Vec::new()];
    let mut loop_scope: HashMap<usize, usize> = HashMap::new();
    for &n in &order {
        if behaviors[n] == NodeBehavior::Loop {
            loop_scope.insert(n, scopes.len());
            scopes.push(Vec::new());
        }
    }
    for &n in &order {
        let scope = owner[n].map_or(0, |l| loop_scope[&l]);
        scopes[scope].push(n);
    }

    let nodes = workflow
        .nodes
        .iter()
        .map(|node| registry.get(&node.type_id).expect("type checked above"))
        .collect();
    Ok(Plan {
        nodes,
        behaviors,
        incoming,
        edge_source,
        scopes,
        loop_scope,
        loop_body,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Edge, NodeInstance};
    use serde_json::json;

    fn codes(workflow: &Workflow) -> Vec<IssueCode> {
        validate(workflow, &NodeRegistry::with_builtins())
            .into_iter()
            .map(|issue| issue.code)
            .collect()
    }

    fn log(id: &str) -> NodeInstance {
        NodeInstance::new(id, "util.log")
    }

    fn workflow(nodes: Vec<NodeInstance>, edges: Vec<Edge>) -> Workflow {
        let mut wf = Workflow::new("test");
        wf.nodes = nodes;
        wf.edges = edges;
        wf
    }

    #[test]
    fn accepts_a_simple_chain() {
        let wf = workflow(
            vec![
                NodeInstance::new("start", "trigger.manual"),
                log("a"),
                log("b"),
            ],
            vec![Edge::new("start", "a"), Edge::new("a", "b")],
        );
        assert!(codes(&wf).is_empty());
    }

    #[test]
    fn reports_structural_problems() {
        assert_eq!(codes(&workflow(vec![], vec![])), [IssueCode::Empty]);
        assert_eq!(
            codes(&workflow(vec![log("a"), log("a"), log("")], vec![])),
            [IssueCode::DuplicateNodeId, IssueCode::EmptyNodeId]
        );
        assert_eq!(
            codes(&workflow(vec![NodeInstance::new("a", "nope.nope")], vec![])),
            [IssueCode::UnknownNodeType]
        );
        assert_eq!(
            codes(&workflow(vec![log("a")], vec![Edge::new("a", "ghost")])),
            [IssueCode::UnknownEdgeNode]
        );
        assert_eq!(
            codes(&workflow(
                vec![log("a"), log("b"), NodeInstance::new("t", "trigger.manual")],
                vec![Edge::from_port("a", "nope", "b"), Edge::new("a", "t")]
            )),
            [IssueCode::UnknownPort, IssueCode::UnknownPort]
        );
    }

    #[test]
    fn reports_cycles() {
        let wf = workflow(
            vec![log("a"), log("b"), log("c")],
            vec![
                Edge::new("a", "b"),
                Edge::new("b", "c"),
                Edge::new("c", "b"),
            ],
        );
        let issues = validate(&wf, &NodeRegistry::with_builtins());
        assert_eq!(issues.len(), 1);
        assert_eq!(issues[0].code, IssueCode::Cycle);
        assert!(issues[0].message.contains("b, c"));

        let selfloop = workflow(vec![log("a")], vec![Edge::new("a", "a")]);
        assert_eq!(codes(&selfloop), [IssueCode::Cycle]);
    }

    #[test]
    fn reports_config_problems() {
        let wf = workflow(
            vec![
                NodeInstance::new("if", "logic.if"),
                NodeInstance::new("if2", "logic.if").with("condition", "1 +"),
                NodeInstance::new("d", "logic.delay").with("duration", "soon"),
                NodeInstance::new("d2", "logic.delay").with("duration", "{{ vars.x }}"),
                NodeInstance::new("l", "util.log").with("message", "{{ oops( }}"),
                NodeInstance::new("off", "logic.if"),
            ],
            vec![],
        );
        let mut wf = wf;
        wf.nodes[5].disabled = true;
        let issues = validate(&wf, &NodeRegistry::with_builtins());
        let summary: Vec<(IssueCode, &str, &str)> = issues
            .iter()
            .map(|i| {
                (
                    i.code,
                    i.node_id.as_deref().unwrap_or(""),
                    i.field.as_deref().unwrap_or(""),
                )
            })
            .collect();
        assert_eq!(
            summary,
            [
                (IssueCode::MissingConfig, "if", "condition"),
                (IssueCode::InvalidExpression, "if2", "condition"),
                (IssueCode::InvalidConfig, "d", "duration"),
                (IssueCode::InvalidExpression, "l", "message"),
            ]
        );
    }

    #[test]
    fn loop_bodies_form_nested_scopes() {
        let wf = workflow(
            vec![
                NodeInstance::new("outer", "logic.loop").with("items", json!([[1], [2]])),
                NodeInstance::new("inner", "logic.loop"),
                log("leaf"),
                log("after_inner"),
                log("after_outer"),
            ],
            vec![
                Edge::from_port("outer", "item", "inner"),
                Edge::from_port("inner", "item", "leaf"),
                Edge::from_port("inner", "done", "after_inner"),
                Edge::from_port("outer", "done", "after_outer"),
            ],
        );
        let plan = plan(&wf, &NodeRegistry::with_builtins()).unwrap_or_else(|i| panic!("{i:?}"));
        assert_eq!(plan.scopes[0], [0, 4]);
        assert_eq!(plan.scopes[plan.loop_scope[&0]], [1, 3]);
        assert_eq!(plan.scopes[plan.loop_scope[&1]], [2]);
        assert_eq!(plan.loop_body[&0], [1, 2, 3]);
    }

    #[test]
    fn loop_body_cannot_be_entered_from_outside() {
        let wf = workflow(
            vec![
                NodeInstance::new("loop", "logic.loop").with("items", json!([1])),
                log("body"),
                log("outside"),
            ],
            vec![
                Edge::from_port("loop", "item", "body"),
                Edge::new("outside", "body"),
            ],
        );
        assert_eq!(codes(&wf), [IssueCode::LoopBodyEntry]);

        let done_into_body = workflow(
            vec![
                NodeInstance::new("loop", "logic.loop").with("items", json!([1])),
                log("body"),
            ],
            vec![
                Edge::from_port("loop", "item", "body"),
                Edge::ports("loop", "done", "body", "in"),
            ],
        );
        assert_eq!(codes(&done_into_body), [IssueCode::LoopBodyEntry]);
    }
}
