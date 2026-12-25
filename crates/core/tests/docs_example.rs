//! Keeps the example of `docs/NODES.md` honest: the node below is the one shown there, written
//! against the public API only, exactly as another crate would.

use das_core::testing::NodeTester;
use das_core::{
    ConfigField, Engine, EngineOptions, ExecutionStatus, Node, NodeCategory, NodeContext,
    NodeError, NodeInstance, NodeMeta, NodeOutput, NodeRegistry, NullSink, PathMode, TriggerInfo,
    TriggerNode, Workflow, async_trait,
};
use serde::Deserialize;
use serde_json::json;
use std::sync::Arc;

/// `files.copy`: copies a file.
pub struct CopyFile;

#[derive(Deserialize)]
struct Config {
    source: String,
    destination: String,
    overwrite: bool,
}

#[async_trait]
impl Node for CopyFile {
    fn meta(&self) -> NodeMeta {
        NodeMeta::new("files.copy", "Copy file", NodeCategory::Files)
            .description("Copies a file to another location.")
            .icon("copy")
            .field(
                ConfigField::path("source", "Source", PathMode::File)
                    .required()
                    .default("{{ input.path }}"),
            )
            .field(ConfigField::path("destination", "Destination", PathMode::Any).required())
            .field(ConfigField::boolean("overwrite", "Overwrite existing file").default(false))
            .output_field("path", "string", "Path of the copy.")
            .output_field("size", "number", "Bytes copied.")
    }

    async fn execute(&self, ctx: &mut NodeContext<'_>) -> Result<NodeOutput, NodeError> {
        let config: Config = ctx.config_as()?;
        if !config.overwrite && std::path::Path::new(&config.destination).exists() {
            return Err(NodeError::new(format!(
                "{} already exists",
                config.destination
            )));
        }
        let (source, destination) = (config.source, config.destination.clone());
        let size = ctx
            .until_cancelled(tokio::task::spawn_blocking(move || {
                std::fs::copy(source, destination)
            }))
            .await?
            .map_err(|err| NodeError::new(err.to_string()))??;
        ctx.info(format!("copied {size} bytes"));
        Ok(NodeOutput::new(
            json!({ "path": config.destination, "size": size }),
        ))
    }
}

pub fn register(registry: &mut NodeRegistry) {
    registry.register(CopyFile);
    registry.register(TriggerNode::new(
        NodeMeta::trigger("trigger.file_watch", "File watch")
            .field(ConfigField::path("path", "Folder", PathMode::Directory).required())
            .output_field("path", "string", "The file that changed."),
    ));
}

fn temp_dir(label: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("das-docs-{label}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("temp dir");
    std::fs::write(dir.join("a.txt"), "hello").expect("fixture");
    dir
}

#[test]
fn copies_a_file() {
    let dir = temp_dir("tester");
    let mut tester = NodeTester::new()
        .config(json!({ "destination": dir.join("b.txt") }))
        .input(json!({ "path": dir.join("a.txt") })); // feeds the `{{ input.path }}` default

    let output = tester.run(&CopyFile).expect("copies");

    assert_eq!(output.data["size"], 5);
    assert_eq!(tester.logs()[0].message, "copied 5 bytes");
    assert_eq!(
        std::fs::read_to_string(dir.join("b.txt")).expect("copy exists"),
        "hello"
    );

    // A second run refuses to overwrite, and the message names the file.
    let err = tester.run(&CopyFile).expect_err("refuses to overwrite");
    assert!(err.to_string().ends_with("b.txt already exists"), "{err}");
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn a_registered_node_runs_inside_a_workflow_started_by_a_trigger() {
    let dir = temp_dir("workflow");
    let mut registry = NodeRegistry::with_builtins();
    register(&mut registry);
    let registry = Arc::new(registry);

    let mut workflow = Workflow::new("Copy new files");
    workflow.id = "copy".into();
    workflow.nodes = vec![
        NodeInstance::new("watch", "trigger.file_watch").with("path", dir.to_string_lossy()),
        NodeInstance::new("copy", "files.copy").with(
            "destination",
            "{{ join_path(dirname(input.path), 'copy-of-' + basename(input.path)) }}",
        ),
    ];
    workflow.edges = vec![das_core::Edge::new("watch", "copy")];

    // What a trigger implementation does: find its nodes, then start an execution per event.
    let triggers = workflow.triggers(|type_id| registry.is_trigger(type_id));
    assert_eq!(triggers.len(), 1);
    assert_eq!(triggers[0].config["path"], json!(dir.to_string_lossy()));

    let runtime = das_core::build_runtime().expect("runtime");
    let engine = Engine::new(
        runtime.handle().clone(),
        registry,
        Arc::new(NullSink),
        EngineOptions::default(),
    );
    let payload = json!({ "path": dir.join("a.txt") });
    let report = runtime.block_on(
        engine
            .start(
                workflow,
                TriggerInfo::fired(&triggers[0].type_id, &triggers[0].node_id, payload),
            )
            .expect("starts")
            .wait(),
    );

    assert_eq!(
        report.status,
        ExecutionStatus::Success,
        "{:?}",
        report.error
    );
    assert_eq!(report.node("copy").expect("ran").output["size"], 5);
    assert!(dir.join("copy-of-a.txt").exists());
    let _ = std::fs::remove_dir_all(dir);
}
