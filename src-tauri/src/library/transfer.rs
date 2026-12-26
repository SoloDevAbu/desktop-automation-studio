//! The workflow file format used by export and import.
//!
//! ```json
//! {
//!   "format": "desktop-automation-studio/workflow",
//!   "schema_version": 1,
//!   "app_version": "0.1.0",
//!   "workflow": { "name": "…", "description": "…", "nodes": [], "edges": [], "variables": {} }
//! }
//! ```
//!
//! A file carries the workflow and nothing else from this machine: no workflow id, no enabled
//! flag, no timestamps and no run history. Importing always creates a new, disabled workflow.

use std::collections::BTreeSet;
use std::fmt;
use std::path::Path;

use das_core::{Edge, NodeInstance, NodeRegistry, SCHEMA_VERSION, Workflow, WorkflowParseError};
use serde::Serialize;
use serde_json::{Map, Value};

/// Marks a file as a workflow exported by this application.
pub const FORMAT: &str = "desktop-automation-studio/workflow";
/// Files larger than this are refused before they are parsed.
pub const MAX_IMPORT_BYTES: u64 = 8 * 1024 * 1024;

#[derive(Serialize)]
struct Envelope<'a> {
    format: &'static str,
    schema_version: u32,
    app_version: &'static str,
    workflow: Exported<'a>,
}

/// The parts of a workflow that travel. Field order is the order in the file.
#[derive(Serialize)]
struct Exported<'a> {
    name: &'a str,
    description: &'a str,
    nodes: &'a [NodeInstance],
    edges: &'a [Edge],
    variables: &'a Map<String, Value>,
}

/// Why a file could not be imported. The messages are written for the user.
#[derive(Debug, PartialEq, Eq)]
pub enum ImportError {
    /// The file could not be read.
    Unreadable(String),
    /// Larger than [`MAX_IMPORT_BYTES`].
    TooLarge,
    /// Not JSON at all.
    NotJson(String),
    /// JSON, but not a workflow file of this application.
    UnknownFormat,
    /// Written by a newer build.
    Newer { found: u32, supported: u32 },
    /// A workflow file whose content is broken.
    Malformed(String),
}

impl fmt::Display for ImportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unreadable(detail) => write!(f, "the file could not be read: {detail}"),
            Self::TooLarge => write!(
                f,
                "the file is larger than {} MB, which is too large for a workflow",
                MAX_IMPORT_BYTES / (1024 * 1024)
            ),
            Self::NotJson(detail) => write!(f, "this is not a workflow file: {detail}"),
            Self::UnknownFormat => f.write_str(
                "this is not a workflow file: it was not exported by Desktop Automation Studio",
            ),
            Self::Newer { found, supported } => write!(
                f,
                "this workflow was exported by a newer version of the app (format {found}, this \
                 version reads up to {supported}). Update the app to import it"
            ),
            Self::Malformed(detail) => write!(f, "the workflow file is damaged: {detail}"),
        }
    }
}

impl std::error::Error for ImportError {}

/// The text of the export file for `workflow`.
///
/// Nothing is redacted: every node's config is written as it is, including any secret the user
/// typed into a step. The UI warns about this after an export.
pub fn export(workflow: &Workflow) -> String {
    let envelope = Envelope {
        format: FORMAT,
        schema_version: SCHEMA_VERSION,
        app_version: env!("CARGO_PKG_VERSION"),
        workflow: Exported {
            name: &workflow.name,
            description: &workflow.description,
            nodes: &workflow.nodes,
            edges: &workflow.edges,
            variables: &workflow.variables,
        },
    };
    let mut text = serde_json::to_string_pretty(&envelope).expect("workflow serialises");
    text.push('\n');
    text
}

/// A file name for the export of a workflow called `name`: the name without the characters file
/// systems refuse, plus `.json`.
pub fn file_name(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| match c {
            '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' => '-',
            c if c.is_control() => ' ',
            c => c,
        })
        .collect();
    let cleaned = cleaned.trim().trim_matches('.').trim();
    let stem: String = cleaned.chars().take(80).collect();
    if stem.is_empty() {
        "workflow.json".to_owned()
    } else {
        format!("{stem}.json")
    }
}

fn version_of(value: &Value) -> Option<u32> {
    value
        .get("schema_version")
        .and_then(Value::as_u64)
        .map(|version| u32::try_from(version).unwrap_or(u32::MAX))
}

/// Reads the text of an export file. The result has no id and is disabled.
///
/// A bare workflow document (what the editor stores, without the envelope) is accepted too, so
/// hand-written files work.
pub fn import(text: &str) -> Result<Workflow, ImportError> {
    let text = text.trim_start_matches('\u{feff}');
    let mut document: Value =
        serde_json::from_str(text).map_err(|err| ImportError::NotJson(err.to_string()))?;
    if !document.is_object() {
        return Err(ImportError::UnknownFormat);
    }

    let format = document.get("format").cloned();
    let mut inner = match format {
        Some(format) if format == FORMAT => {
            let version = version_of(&document);
            let Some(Value::Object(mut workflow)) = document.get_mut("workflow").map(Value::take)
            else {
                return Err(ImportError::Malformed("it contains no workflow".into()));
            };
            if let Some(version) = version {
                workflow.insert("schema_version".into(), Value::from(version));
            }
            Value::Object(workflow)
        }
        Some(_) => return Err(ImportError::UnknownFormat),
        None if document.get("name").is_some_and(Value::is_string)
            && document.get("nodes").is_some_and(Value::is_array) =>
        {
            document
        }
        None => return Err(ImportError::UnknownFormat),
    };

    // Checked here as well as by `Workflow::from_json`, so the message can say "update the app".
    if let Some(found) = version_of(&inner).filter(|found| *found > SCHEMA_VERSION) {
        return Err(ImportError::Newer {
            found,
            supported: SCHEMA_VERSION,
        });
    }
    if let Some(workflow) = inner.as_object_mut() {
        // Nothing local travels with a file, whatever it claims.
        workflow.remove("id");
        workflow.remove("enabled");
    }
    let workflow = Workflow::from_json(&inner.to_string()).map_err(|err| match err {
        WorkflowParseError::UnsupportedVersion { found, supported } => {
            ImportError::Newer { found, supported }
        }
        WorkflowParseError::Json(err) => ImportError::Malformed(err.to_string()),
    })?;
    if workflow.name.trim().is_empty() {
        return Err(ImportError::Malformed("the workflow has no name".into()));
    }
    Ok(workflow)
}

/// Reads and parses an export file.
pub fn import_file(path: &Path) -> Result<Workflow, ImportError> {
    let unreadable = |err: std::io::Error| ImportError::Unreadable(err.to_string());
    let size = std::fs::metadata(path).map_err(unreadable)?.len();
    if size > MAX_IMPORT_BYTES {
        return Err(ImportError::TooLarge);
    }
    let bytes = std::fs::read(path).map_err(unreadable)?;
    let text = String::from_utf8(bytes)
        .map_err(|_| ImportError::NotJson("it is not UTF-8 text".into()))?;
    import(&text)
}

/// The node types `workflow` uses that `registry` does not know, sorted and without duplicates.
/// A workflow with missing types can be stored and edited, but not run.
pub fn missing_node_types(workflow: &Workflow, registry: &NodeRegistry) -> Vec<String> {
    workflow
        .nodes
        .iter()
        .filter(|node| !registry.contains(&node.type_id))
        .map(|node| node.type_id.clone())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}
