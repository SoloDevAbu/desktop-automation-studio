//! The workflow document: what the editor saves, what import/export exchanges and what the
//! executor runs.
//!
//! Everything here is plain serde data. `schema_version` is written into every document so later
//! versions can migrate old exports (see [`Workflow::from_json`]).

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use ts_rs::TS;

/// Version of the workflow JSON format written by this build.
pub const SCHEMA_VERSION: u32 = 1;

/// Name of the input port used when a node declares a single, unnamed input.
pub const DEFAULT_INPUT_PORT: &str = "in";
/// Name of the output port used when a node declares a single, unnamed output.
pub const DEFAULT_OUTPUT_PORT: &str = "out";

/// A complete workflow: a graph of node instances plus its variables.
///
/// Triggers are nodes too: a node whose type has [`crate::NodeBehavior::Trigger`] is an entry
/// point, and its `config` is the opaque, typed trigger configuration (see [`Workflow::triggers`]).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
pub struct Workflow {
    /// Format version of this document. Always [`SCHEMA_VERSION`] when written by this build.
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    /// Stable identifier. Empty on a document that has not been stored yet.
    #[serde(default)]
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub description: String,
    /// Whether triggers of this workflow are armed. Manual runs ignore this flag.
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub nodes: Vec<NodeInstance>,
    #[serde(default)]
    pub edges: Vec<Edge>,
    /// Initial values of workflow variables, readable as `{{ vars.<name> }}`.
    #[serde(default)]
    #[ts(type = "Record<string, JsonValue>")]
    pub variables: Map<String, Value>,
}

fn default_schema_version() -> u32 {
    SCHEMA_VERSION
}

/// One node placed on the canvas.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
pub struct NodeInstance {
    /// Unique within the workflow. Used in expressions as `nodes.<id>`; ids made of letters,
    /// digits and `_` can be written without brackets.
    pub id: String,
    /// Id of the node type in the registry, e.g. `logic.if`.
    #[serde(rename = "type")]
    pub type_id: String,
    /// Display name chosen by the user. Empty means "use the node type's name".
    #[serde(default)]
    pub name: String,
    /// Values for the config fields declared by the node type. String values may contain
    /// `{{ ... }}` templates.
    #[serde(default)]
    #[ts(type = "Record<string, JsonValue>")]
    pub config: Map<String, Value>,
    #[serde(default)]
    pub position: Position,
    /// When true a failure of this node does not fail the execution: the node is recorded as
    /// failed and downstream nodes receive `{ "error": "<message>" }`.
    #[serde(default)]
    pub continue_on_error: bool,
    /// Disabled nodes are skipped, together with everything that only they feed.
    #[serde(default)]
    pub disabled: bool,
}

/// Canvas position of a node. Ignored by the executor.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize, TS)]
pub struct Position {
    pub x: f64,
    pub y: f64,
}

/// A connection from an output port of one node to an input port of another.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct Edge {
    pub id: String,
    /// Source node id.
    pub source: String,
    #[serde(default = "default_output_port")]
    pub source_port: String,
    /// Target node id.
    pub target: String,
    #[serde(default = "default_input_port")]
    pub target_port: String,
}

fn default_output_port() -> String {
    DEFAULT_OUTPUT_PORT.to_owned()
}

fn default_input_port() -> String {
    DEFAULT_INPUT_PORT.to_owned()
}

/// A trigger declared by a workflow: a view of one trigger node.
///
/// `config` is opaque to the engine; the trigger implementation that owns `type_id` gives it
/// meaning.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
pub struct TriggerConfig {
    /// Id of the trigger node inside the workflow.
    pub node_id: String,
    /// Node type id, e.g. `trigger.manual`.
    pub type_id: String,
    #[ts(type = "Record<string, JsonValue>")]
    pub config: Map<String, Value>,
}

/// Why a workflow document could not be loaded.
#[derive(Debug)]
pub enum WorkflowParseError {
    /// The text is not valid workflow JSON.
    Json(serde_json::Error),
    /// The document was written by a newer build.
    UnsupportedVersion { found: u32, supported: u32 },
}

impl std::fmt::Display for WorkflowParseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Json(err) => write!(f, "invalid workflow JSON: {err}"),
            Self::UnsupportedVersion { found, supported } => write!(
                f,
                "workflow uses schema version {found}, this build supports up to {supported}"
            ),
        }
    }
}

impl std::error::Error for WorkflowParseError {}

impl Workflow {
    /// An empty workflow with the given name and no id.
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            id: String::new(),
            name: name.into(),
            description: String::new(),
            enabled: false,
            nodes: Vec::new(),
            edges: Vec::new(),
            variables: Map::new(),
        }
    }

    /// Parses a workflow document, migrating older schema versions to the current one.
    ///
    /// Use this for anything that did not come from this build (imports, stored rows).
    pub fn from_json(text: &str) -> Result<Self, WorkflowParseError> {
        let mut raw: Value = serde_json::from_str(text).map_err(WorkflowParseError::Json)?;
        let found = raw
            .get("schema_version")
            .and_then(Value::as_u64)
            .map_or(SCHEMA_VERSION, |v| u32::try_from(v).unwrap_or(u32::MAX));
        if found > SCHEMA_VERSION {
            return Err(WorkflowParseError::UnsupportedVersion {
                found,
                supported: SCHEMA_VERSION,
            });
        }
        // Migrations from older versions run here, each one rewriting `raw` one version up.
        if let Some(obj) = raw.as_object_mut() {
            obj.insert("schema_version".to_owned(), Value::from(SCHEMA_VERSION));
        }
        serde_json::from_value(raw).map_err(WorkflowParseError::Json)
    }

    /// Serialises the workflow as pretty JSON (the export format).
    pub fn to_json(&self) -> String {
        serde_json::to_string_pretty(self).expect("workflow serialises")
    }

    /// The node with the given id.
    pub fn node(&self, id: &str) -> Option<&NodeInstance> {
        self.nodes.iter().find(|node| node.id == id)
    }

    /// The trigger nodes of this workflow, as decided by `is_trigger` (usually
    /// [`crate::NodeRegistry::is_trigger`]). Disabled nodes are left out.
    pub fn triggers(&self, is_trigger: impl Fn(&str) -> bool) -> Vec<TriggerConfig> {
        self.nodes
            .iter()
            .filter(|node| !node.disabled && is_trigger(&node.type_id))
            .map(|node| TriggerConfig {
                node_id: node.id.clone(),
                type_id: node.type_id.clone(),
                config: node.config.clone(),
            })
            .collect()
    }
}

impl NodeInstance {
    /// A node of the given type with empty config.
    pub fn new(id: impl Into<String>, type_id: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            type_id: type_id.into(),
            name: String::new(),
            config: Map::new(),
            position: Position::default(),
            continue_on_error: false,
            disabled: false,
        }
    }

    /// Sets one config value (builder style, handy in tests and templates).
    pub fn with(mut self, key: &str, value: impl Into<Value>) -> Self {
        self.config.insert(key.to_owned(), value.into());
        self
    }

    /// Marks the node as "continue on error".
    pub fn continue_on_error(mut self) -> Self {
        self.continue_on_error = true;
        self
    }
}

impl Edge {
    /// An edge between the default ports of two nodes.
    pub fn new(source: &str, target: &str) -> Self {
        Self::ports(source, DEFAULT_OUTPUT_PORT, target, DEFAULT_INPUT_PORT)
    }

    /// An edge from a named output port to the default input port.
    pub fn from_port(source: &str, source_port: &str, target: &str) -> Self {
        Self::ports(source, source_port, target, DEFAULT_INPUT_PORT)
    }

    /// An edge between named ports.
    pub fn ports(source: &str, source_port: &str, target: &str, target_port: &str) -> Self {
        Self {
            id: format!("{source}:{source_port}->{target}:{target_port}"),
            source: source.to_owned(),
            source_port: source_port.to_owned(),
            target: target.to_owned(),
            target_port: target_port.to_owned(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn round_trips_through_json() {
        let mut wf = Workflow::new("Demo");
        wf.id = "wf1".into();
        wf.nodes
            .push(NodeInstance::new("a", "trigger.manual").with("payload", json!({"x": 1})));
        wf.nodes.push(NodeInstance::new("b", "util.log"));
        wf.edges.push(Edge::new("a", "b"));
        wf.variables.insert("greeting".into(), json!("hi"));

        let parsed = Workflow::from_json(&wf.to_json()).expect("parses");
        assert_eq!(parsed, wf);
        assert!(wf.to_json().contains("\"schema_version\": 1"));
        assert!(wf.to_json().contains("\"type\": \"trigger.manual\""));
    }

    #[test]
    fn minimal_document_gets_defaults() {
        let wf = Workflow::from_json(
            r#"{"name":"x","nodes":[{"id":"n","type":"util.log"}],
                "edges":[{"id":"e","source":"n","target":"n"}]}"#,
        )
        .expect("parses");
        assert_eq!(wf.schema_version, SCHEMA_VERSION);
        assert!(!wf.enabled);
        assert_eq!(wf.edges[0].source_port, "out");
        assert_eq!(wf.edges[0].target_port, "in");
        assert!(!wf.nodes[0].continue_on_error);
    }

    #[test]
    fn rejects_newer_schema_versions() {
        let err = Workflow::from_json(r#"{"schema_version":99,"name":"x"}"#).unwrap_err();
        assert!(matches!(
            err,
            WorkflowParseError::UnsupportedVersion { found: 99, .. }
        ));
        assert!(Workflow::from_json("not json").is_err());
    }

    #[test]
    fn lists_trigger_nodes() {
        let mut wf = Workflow::new("t");
        wf.nodes.push(NodeInstance::new("a", "trigger.manual"));
        wf.nodes.push(NodeInstance::new("b", "util.log"));
        let triggers = wf.triggers(|type_id| type_id.starts_with("trigger."));
        assert_eq!(triggers.len(), 1);
        assert_eq!(triggers[0].node_id, "a");
    }
}
