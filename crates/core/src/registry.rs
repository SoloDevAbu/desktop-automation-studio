//! The registry of node types.

use std::collections::BTreeMap;
use std::sync::Arc;

use crate::meta::{NodeBehavior, NodeMeta};
use crate::node::{Node, NodeContext, NodeError, NodeOutput};

struct Entry {
    meta: NodeMeta,
    node: Arc<dyn Node>,
}

/// All node types known to the engine, keyed by type id.
///
/// Built once at startup: each crate that provides nodes exposes a `register(&mut NodeRegistry)`
/// function, the shell calls them all and then shares the registry behind an `Arc`.
#[derive(Default)]
pub struct NodeRegistry {
    entries: BTreeMap<String, Entry>,
}

/// Why a node type could not be registered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RegistryError {
    /// Another node type already uses this id.
    Duplicate(String),
    /// The metadata is inconsistent (the message says how).
    InvalidMeta(String),
}

impl std::fmt::Display for RegistryError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Duplicate(id) => write!(f, "node type `{id}` is already registered"),
            Self::InvalidMeta(message) => write!(f, "invalid node metadata: {message}"),
        }
    }
}

impl std::error::Error for RegistryError {}

impl NodeRegistry {
    /// An empty registry.
    pub fn new() -> Self {
        Self::default()
    }

    /// A registry holding the built-in logic nodes (see [`crate::builtin`]).
    pub fn with_builtins() -> Self {
        let mut registry = Self::new();
        crate::builtin::register(&mut registry);
        registry
    }

    /// Registers a node type. Fails on duplicate ids and inconsistent metadata.
    pub fn try_register(&mut self, node: impl Node) -> Result<(), RegistryError> {
        let meta = node.meta();
        check_meta(&meta)?;
        if self.entries.contains_key(&meta.id) {
            return Err(RegistryError::Duplicate(meta.id));
        }
        let node: Arc<dyn Node> = Arc::new(node);
        self.entries.insert(meta.id.clone(), Entry { meta, node });
        Ok(())
    }

    /// Registers a node type, panicking on a duplicate id or inconsistent metadata. Both are
    /// programming errors that should fail at startup (and in tests), not at run time.
    pub fn register(&mut self, node: impl Node) {
        if let Err(err) = self.try_register(node) {
            panic!("{err}");
        }
    }

    /// Metadata of every registered node type, sorted by id.
    pub fn metadata(&self) -> Vec<NodeMeta> {
        self.entries
            .values()
            .map(|entry| entry.meta.clone())
            .collect()
    }

    /// Metadata of one node type.
    pub fn meta(&self, type_id: &str) -> Option<&NodeMeta> {
        self.entries.get(type_id).map(|entry| &entry.meta)
    }

    /// The implementation of one node type.
    pub fn get(&self, type_id: &str) -> Option<Arc<dyn Node>> {
        self.entries
            .get(type_id)
            .map(|entry| Arc::clone(&entry.node))
    }

    pub fn contains(&self, type_id: &str) -> bool {
        self.entries.contains_key(type_id)
    }

    /// Whether `type_id` is a registered trigger node type.
    pub fn is_trigger(&self, type_id: &str) -> bool {
        self.meta(type_id)
            .is_some_and(|meta| meta.behavior == NodeBehavior::Trigger)
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

fn check_meta(meta: &NodeMeta) -> Result<(), RegistryError> {
    let fail = |message: String| {
        Err(RegistryError::InvalidMeta(format!(
            "{}: {message}",
            meta.id
        )))
    };
    let valid_id = !meta.id.is_empty()
        && meta
            .id
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '.' || c == '_');
    if !valid_id {
        return Err(RegistryError::InvalidMeta(format!(
            "`{}`: ids use lowercase letters, digits, `.` and `_`",
            meta.id
        )));
    }
    for (kind, ports) in [("input", &meta.inputs), ("output", &meta.outputs)] {
        for (index, port) in ports.iter().enumerate() {
            if port.id.is_empty() || ports[..index].iter().any(|p| p.id == port.id) {
                return fail(format!("empty or duplicate {kind} port `{}`", port.id));
            }
        }
    }
    for (index, field) in meta.config.iter().enumerate() {
        if field.key.is_empty() || meta.config[..index].iter().any(|f| f.key == field.key) {
            return fail(format!("empty or duplicate config key `{}`", field.key));
        }
        if let Some(show_when) = &field.show_when
            && !meta.config.iter().any(|f| f.key == show_when.field)
        {
            return fail(format!(
                "`{}` is shown depending on unknown field `{}`",
                field.key, show_when.field
            ));
        }
        if !field.default.is_null()
            && let Err(message) = crate::config::coerce(field, &field.default)
        {
            return fail(format!("default of `{}`: {message}", field.key));
        }
    }
    match meta.behavior {
        NodeBehavior::Trigger if !meta.inputs.is_empty() => {
            fail("trigger nodes cannot have inputs".to_owned())
        }
        NodeBehavior::Loop
            if !(meta.has_output(crate::meta::LOOP_ITEM_PORT)
                && meta.has_output(crate::meta::LOOP_DONE_PORT)) =>
        {
            fail("loop nodes need the output ports `item` and `done`".to_owned())
        }
        _ => Ok(()),
    }
}

/// A trigger node type that simply outputs the trigger payload.
///
/// The engine never waits inside a trigger node: whatever detects the event (file watcher,
/// scheduler, hotkey) lives outside the graph and starts an execution with a payload. So a
/// trigger type usually needs nothing but metadata, and this wrapper supplies the behaviour:
///
/// ```
/// use das_core::{ConfigField, NodeMeta, NodeRegistry, PathMode, TriggerNode};
///
/// let mut registry = NodeRegistry::new();
/// registry.register(TriggerNode::new(
///     NodeMeta::trigger("trigger.file_watch", "File watch")
///         .field(ConfigField::path("path", "Folder", PathMode::Directory).required()),
/// ));
/// assert!(registry.is_trigger("trigger.file_watch"));
/// ```
pub struct TriggerNode {
    meta: NodeMeta,
}

impl TriggerNode {
    pub fn new(meta: NodeMeta) -> Self {
        Self { meta }
    }
}

#[async_trait::async_trait]
impl Node for TriggerNode {
    fn meta(&self) -> NodeMeta {
        self.meta.clone()
    }

    async fn execute(&self, ctx: &mut NodeContext<'_>) -> Result<NodeOutput, NodeError> {
        Ok(NodeOutput::new(ctx.trigger().clone()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::meta::{ConfigField, NodeCategory, PortMeta};

    fn node(meta: NodeMeta) -> TriggerNode {
        TriggerNode::new(meta)
    }

    #[test]
    fn registers_and_lists_sorted_metadata() {
        let mut registry = NodeRegistry::new();
        registry.register(node(NodeMeta::new("b.two", "Two", NodeCategory::Utility)));
        registry.register(node(NodeMeta::new("a.one", "One", NodeCategory::Utility)));
        let ids: Vec<String> = registry.metadata().into_iter().map(|m| m.id).collect();
        assert_eq!(ids, ["a.one", "b.two"]);
        assert!(registry.contains("a.one") && registry.get("a.one").is_some());
        assert!(registry.get("missing").is_none());
        assert_eq!(registry.len(), 2);
    }

    #[test]
    fn rejects_duplicates_and_bad_metadata() {
        let mut registry = NodeRegistry::new();
        let ok = NodeMeta::new("a.one", "One", NodeCategory::Utility);
        registry.register(node(ok.clone()));
        assert_eq!(
            registry.try_register(node(ok.clone())),
            Err(RegistryError::Duplicate("a.one".into()))
        );

        let mut bad_id = ok.clone();
        bad_id.id = "Has Space".into();
        assert!(matches!(
            registry.try_register(node(bad_id)),
            Err(RegistryError::InvalidMeta(_))
        ));

        let mut dup_field = ok.clone();
        dup_field.id = "a.dup".into();
        dup_field = dup_field
            .field(ConfigField::text("k", "K"))
            .field(ConfigField::text("k", "K"));
        assert!(registry.try_register(node(dup_field)).is_err());

        let mut bad_default = ok.clone();
        bad_default.id = "a.default".into();
        bad_default = bad_default.field(ConfigField::number("n", "N").default("abc"));
        assert!(registry.try_register(node(bad_default)).is_err());

        let mut bad_loop = ok.clone();
        bad_loop.id = "a.loop".into();
        bad_loop.behavior = NodeBehavior::Loop;
        assert!(registry.try_register(node(bad_loop)).is_err());

        let mut bad_trigger = NodeMeta::trigger("a.trigger", "T");
        bad_trigger.inputs.push(PortMeta::new("in", ""));
        assert!(registry.try_register(node(bad_trigger)).is_err());
    }

    #[test]
    fn builtins_register_cleanly() {
        let registry = NodeRegistry::with_builtins();
        for id in [
            "trigger.manual",
            "logic.if",
            "logic.filter",
            "logic.loop",
            "logic.delay",
            "logic.set_variable",
            "util.log",
        ] {
            assert!(registry.contains(id), "{id} is registered");
        }
        assert!(registry.is_trigger("trigger.manual"));
        assert!(!registry.is_trigger("logic.if"));
    }
}
