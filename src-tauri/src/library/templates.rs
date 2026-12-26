//! Built-in workflow templates, compiled into the binary from `templates/*.json`.
//!
//! A template file is a workflow document plus a `category`. The files are parsed on demand and
//! nothing is kept in memory between calls: the templates page is opened rarely, and an idle
//! tray process should not pay for it.

use das_core::{SCHEMA_VERSION, Workflow, new_id};
use serde::{Deserialize, Serialize};
use ts_rs::TS;

macro_rules! templates {
    ($($id:literal),* $(,)?) => {
        &[$(($id, include_str!(concat!("../../../templates/", $id, ".json")))),*]
    };
}

/// Every template as `(id, JSON source)`, in the order the library shows them. The id is the
/// file name without `.json`.
pub const TEMPLATES: &[(&str, &str)] = templates![
    "organize-downloads",
    "trash-old-files",
    "resize-images",
    "zip-folder-with-date",
    "mirror-folder",
    "call-a-webhook",
    "check-a-website",
    "run-a-script",
    "loop-over-a-list",
    "filter-and-count",
    "delayed-reminder",
    // Built around a trigger: these run by themselves once the workflow is enabled.
    "sort-new-downloads",
    "resize-dropped-images",
    "nightly-zip-backup",
    "uptime-check-every-5-minutes",
    "hotkey-run-a-script",
    "note-when-an-app-starts",
];

/// A ready-made workflow the user can start from.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
pub struct Template {
    /// Stable identifier, e.g. `organize-downloads`.
    pub id: String,
    pub name: String,
    /// What it does and which trigger it is meant for.
    pub description: String,
    /// Display label used to group templates, e.g. `Files`.
    pub category: String,
    /// The workflow that "Use template" creates. It has no id and is disabled.
    pub workflow: Workflow,
}

#[derive(Deserialize)]
struct TemplateFile {
    category: String,
    #[serde(flatten)]
    workflow: Workflow,
}

/// Parses one embedded template.
pub fn parse(id: &str, source: &str) -> Result<Template, String> {
    let file: TemplateFile =
        serde_json::from_str(source).map_err(|err| format!("template `{id}`: {err}"))?;
    let mut workflow = file.workflow;
    workflow.id = String::new();
    workflow.enabled = false;
    workflow.schema_version = SCHEMA_VERSION;
    Ok(Template {
        id: id.to_owned(),
        name: workflow.name.clone(),
        description: workflow.description.clone(),
        category: file.category,
        workflow,
    })
}

/// Every built-in template. A file that does not parse is left out (the tests make sure that
/// never ships).
pub fn all() -> Vec<Template> {
    TEMPLATES
        .iter()
        .filter_map(|(id, source)| parse(id, source).ok())
        .collect()
}

/// The template with the given id.
pub fn find(id: &str) -> Option<Template> {
    TEMPLATES
        .iter()
        .find(|(candidate, _)| *candidate == id)
        .and_then(|(id, source)| parse(id, source).ok())
}

/// A new workflow made from `template`: fresh id, disabled, optionally renamed.
pub fn instantiate(template: &Template, name: Option<&str>) -> Workflow {
    let mut workflow = template.workflow.clone();
    workflow.id = new_id();
    workflow.enabled = false;
    if let Some(name) = name.map(str::trim).filter(|name| !name.is_empty()) {
        workflow.name = name.to_owned();
    }
    workflow
}
