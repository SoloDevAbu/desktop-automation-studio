//! Templates, the workflow file format, and the library/settings commands on the mock runtime.
//! The three commands that open a native dialog (`export_workflow`, `import_workflow`,
//! `pick_path`) are covered through the functions they call once the user has answered.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use das_core::{
    ExecutionEvent, ExecutionStatus, IssueCode, NodeInstance, SCHEMA_VERSION, TriggerInfo,
    Workflow, validate,
};
use das_store::{DATABASE_FILE, ExecutionSummary, RetentionPolicy, WorkflowSummary};
use serde_json::{Value, json};
use tauri::Manager;

use super::commands::{
    AppSettings, PathPick, StorageInfo, dialog_start, export_to_file, import_from_file,
};
use super::templates::{self, TEMPLATES, Template};
use super::transfer::{self, FORMAT, ImportError, MAX_IMPORT_BYTES};
use crate::error::ErrorCode;
use crate::state::{AppState, build_registry};
use crate::tests::{TestApp, demo_workflow, runtime, test_app};

fn templates_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../templates")
}

// --- templates ----------------------------------------------------------------------------------

/// The templates built around a trigger, with the trigger type each starts from and a payload
/// like the one that trigger delivers. Every other template starts with `trigger.manual`.
const TRIGGER_TEMPLATES: &[(&str, &str)] = &[
    ("sort-new-downloads", "trigger.file_watch"),
    ("resize-dropped-images", "trigger.file_watch"),
    ("nightly-zip-backup", "trigger.schedule"),
    ("uptime-check-every-5-minutes", "trigger.schedule"),
    ("hotkey-run-a-script", "trigger.hotkey"),
    ("note-when-an-app-starts", "trigger.app_launched"),
];

fn trigger_of(template_id: &str) -> &'static str {
    TRIGGER_TEMPLATES
        .iter()
        .find(|(id, _)| *id == template_id)
        .map_or("trigger.manual", |(_, type_id)| type_id)
}

#[test]
fn templates_on_disk_and_in_the_binary_are_the_same_set() {
    let on_disk: BTreeSet<String> = std::fs::read_dir(templates_dir())
        .expect("templates folder exists")
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            name.strip_suffix(".json").map(str::to_owned)
        })
        .collect();
    let embedded: BTreeSet<String> = TEMPLATES.iter().map(|(id, _)| (*id).to_owned()).collect();
    assert_eq!(
        embedded, on_disk,
        "list every templates/*.json in TEMPLATES (src-tauri/src/library/templates.rs)"
    );
    assert_eq!(embedded.len(), TEMPLATES.len(), "template ids are unique");
}

#[test]
fn every_template_is_complete_and_valid_for_the_real_registry() {
    let registry = build_registry();
    assert!(
        (8..=20).contains(&TEMPLATES.len()),
        "the library ships 8 to 20 templates"
    );
    let mut names = BTreeSet::new();
    for (id, source) in TEMPLATES {
        let template = templates::parse(id, source).unwrap_or_else(|err| panic!("{err}"));
        let workflow = &template.workflow;

        assert!(source.len() < 8 * 1024, "{id}: keep templates small");
        assert!(
            id.chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-'),
            "{id}: ids are kebab-case"
        );
        assert!(names.insert(template.name.clone()), "{id}: duplicate name");
        assert!(
            template.name.len() >= 5 && template.name.len() <= 40,
            "{id}: name length"
        );
        assert!(
            template.description.len() >= 60,
            "{id}: describe what it does"
        );
        assert!(
            template.description.contains("Trigger: "),
            "{id}: the description says which trigger the workflow is meant for"
        );
        assert!(!template.category.trim().is_empty(), "{id}: category");

        let raw: Value = serde_json::from_str(source).expect("parsed above");
        for local in ["id", "enabled", "schema_version"] {
            assert!(raw.get(local).is_none(), "{id}: must not contain `{local}`");
        }
        assert_eq!(workflow.schema_version, SCHEMA_VERSION);
        assert!(workflow.id.is_empty() && !workflow.enabled);

        let issues = validate::validate(workflow, &registry);
        assert!(issues.is_empty(), "{id} does not validate: {issues:#?}");

        let triggers = workflow.triggers(|type_id| registry.is_trigger(type_id));
        assert_eq!(triggers.len(), 1, "{id}: exactly one trigger");
        assert_eq!(
            triggers[0].type_id,
            trigger_of(id),
            "{id}: starts manually unless it is listed in TRIGGER_TEMPLATES"
        );

        let positions: BTreeSet<(i64, i64)> = workflow
            .nodes
            .iter()
            .map(|node| (node.position.x as i64, node.position.y as i64))
            .collect();
        assert_eq!(positions.len(), workflow.nodes.len(), "{id}: nodes overlap");
        for edge in &workflow.edges {
            assert_eq!(
                edge.id,
                format!(
                    "{}:{}->{}:{}",
                    edge.source, edge.source_port, edge.target, edge.target_port
                ),
                "{id}: edge ids follow the editor's convention"
            );
        }
    }
}

#[test]
fn templates_are_listed_and_instantiated_through_ipc() {
    let app = test_app();
    let listed: Vec<Template> = app.invoke("list_templates", json!({}));
    assert_eq!(listed.len(), TEMPLATES.len());
    assert_eq!(listed[0].id, TEMPLATES[0].0);
    assert!(listed.iter().all(|t| !t.workflow.nodes.is_empty()));

    let created: Workflow = app.invoke(
        "create_from_template",
        json!({ "template_id": "filter-and-count" }),
    );
    assert_eq!(created.name, "Filter a list and count");
    assert!(!created.id.is_empty());
    assert!(!created.enabled);

    let renamed: Workflow = app.invoke(
        "create_from_template",
        json!({ "template_id": "filter-and-count", "name": "  My filter " }),
    );
    assert_eq!(renamed.name, "My filter");
    assert_ne!(renamed.id, created.id);

    let stored: Vec<WorkflowSummary> = app.invoke("list_workflows", json!({}));
    assert_eq!(stored.len(), 2);
    assert!(stored.iter().all(|summary| !summary.enabled));

    let err = app.invoke_err("create_from_template", json!({ "template_id": "nope" }));
    assert_eq!(err.code, ErrorCode::NotFound);
}

/// Runs a template that has no waiting and no side effects, and returns its log messages.
fn run_template(app: &TestApp, template_id: &str) -> Vec<String> {
    let workflow: Workflow = app.invoke(
        "create_from_template",
        json!({ "template_id": template_id }),
    );
    run_to_success(app, &workflow.id, template_id)
}

/// Runs a stored workflow, expects it to succeed and returns its log messages.
fn run_to_success(app: &TestApp, workflow_id: &str, template_id: &str) -> Vec<String> {
    let _: String = app.invoke("run_workflow", json!({ "id": workflow_id }));
    let events = app.events_until_finished();
    assert!(
        matches!(
            events.last(),
            Some(ExecutionEvent::ExecutionFinished {
                status: ExecutionStatus::Success,
                ..
            })
        ),
        "{template_id} did not succeed: {events:#?}"
    );
    events
        .into_iter()
        .filter_map(|event| match event {
            ExecutionEvent::Log { entry, .. } => Some(entry.message),
            _ => None,
        })
        .collect()
}

#[test]
fn the_logic_templates_run_as_described() {
    let app = test_app();
    assert_eq!(
        run_template(&app, "filter-and-count"),
        ["2 tasks are still open"]
    );
    assert_eq!(
        run_template(&app, "loop-over-a-list"),
        [
            "holiday.mp4 is large (700 MB)",
            "notes.txt is small",
            "backup.zip is large (50 MB)",
            "Checked 3 files"
        ]
    );
}

/// Stores a template with its `/path/to` placeholders pointing into `folder`, runs it and
/// returns what the nodes and the workflow logged.
fn run_template_in(app: &TestApp, template_id: &str, folder: &Path) -> Vec<String> {
    let (_, source) = TEMPLATES
        .iter()
        .find(|(id, _)| *id == template_id)
        .expect("template exists");
    assert!(
        source.contains("/path/to"),
        "{template_id}: has a placeholder path"
    );
    let root = folder.to_string_lossy().replace('\\', "/");
    let template = templates::parse(template_id, &source.replace("/path/to", &root))
        .unwrap_or_else(|err| panic!("{err}"));
    let saved: WorkflowSummary =
        app.invoke("save_workflow", json!({ "workflow": template.workflow }));
    run_to_success(app, &saved.id, template_id)
}

#[test]
fn the_file_templates_work_on_a_real_folder() {
    let app = test_app();
    let root = app.data_dir.join("playground");
    let write = |relative: &str, content: &str| {
        let path = root.join(relative);
        std::fs::create_dir_all(path.parent().expect("has a parent")).expect("folder");
        std::fs::write(path, content).expect("file");
    };
    write("Downloads/photo.jpg", "not really a photo");
    write("Downloads/report.pdf", "pdf");
    write("Downloads/notes.txt", "notes");
    write("Documents/plan.md", "plan");
    write("Documents/drafts/idea.txt", "idea");

    // Preview mode: the report says what would happen and nothing moves.
    let logs = run_template_in(&app, "organize-downloads", &root);
    assert_eq!(
        logs.last().map(String::as_str),
        Some("3 files sorted into 2 folders (0 skipped, preview: true)")
    );
    assert!(root.join("Downloads/photo.jpg").is_file());

    // Nothing here is 30 days old, so nothing goes to the trash.
    let logs = run_template_in(&app, "trash-old-files", &root);
    assert_eq!(logs.last().map(String::as_str), Some("Checked 3 files"));
    assert_eq!(
        std::fs::read_dir(root.join("Downloads"))
            .expect("folder")
            .count(),
        3
    );

    // The archive ends up with the date in its name, and a second run replaces it.
    for _ in 0..2 {
        let logs = run_template_in(&app, "zip-folder-with-date", &root);
        let report = logs.last().expect("a report");
        assert!(
            report.starts_with("Backup written to ") && report.contains("(2 files, 0 MB)"),
            "{report}"
        );
    }
    let archives: Vec<String> = std::fs::read_dir(root.join("Backups"))
        .expect("backup folder was created")
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(archives.len(), 1, "{archives:?}");
    let name = &archives[0];
    assert!(
        name.starts_with("Documents_20")
            && name.ends_with(".zip")
            && name.len() == "Documents_2026-03-14.zip".len(),
        "{name}"
    );

    // The copy keeps the folder's name and its contents, also when it runs again.
    for _ in 0..2 {
        run_template_in(&app, "mirror-folder", &root);
    }
    assert_eq!(
        std::fs::read_to_string(root.join("Backups/Documents/drafts/idea.txt")).expect("copied"),
        "idea"
    );
    assert!(!root.join("Backups/Documents (1)").exists());

    // Each run appends the command's output to the file.
    for _ in 0..2 {
        let logs = run_template_in(&app, "run-a-script", &root);
        assert!(
            logs.last().expect("a report").starts_with("Saved "),
            "{logs:?}"
        );
    }
    let output = std::fs::read_to_string(root.join("script-output.txt")).expect("written");
    assert_eq!(output.lines().count(), 2, "{output:?}");
    assert!(output.lines().all(|line| !line.trim().is_empty()));

    // No images in the folder: the loop has nothing to do and the summary still runs.
    write("Pictures/readme.txt", "no images here");
    let logs = run_template_in(&app, "resize-images", &root);
    assert_eq!(logs.last().map(String::as_str), Some("Resized 0 images"));
}

// --- path dialogs -------------------------------------------------------------------------------

#[test]
fn fields_a_node_writes_to_are_marked_so_the_picker_can_name_new_files() {
    use das_core::{FieldType, PathMode};
    let registry = build_registry();
    let path_field = |type_id: &str, key: &str| {
        let meta = registry
            .meta(type_id)
            .unwrap_or_else(|| panic!("{type_id} is registered"));
        let field = meta
            .config
            .iter()
            .find(|field| field.key == key)
            .unwrap_or_else(|| panic!("{type_id} has a {key} field"));
        match field.field_type {
            FieldType::Path { mode, for_writing } => (mode, for_writing),
            ref other => panic!("{type_id}.{key} is not a path field: {other:?}"),
        }
    };
    // Output files and destinations: the file need not exist, and a destination may be a folder.
    assert_eq!(
        path_field("files.write_text", "path"),
        (PathMode::File, true)
    );
    assert_eq!(
        path_field("archive.compress", "destination"),
        (PathMode::File, true)
    );
    for type_id in [
        "files.copy",
        "files.move",
        "image.resize",
        "image.convert",
        "media.convert",
    ] {
        assert_eq!(
            path_field(type_id, "destination"),
            (PathMode::Any, true),
            "{type_id}"
        );
    }
    // Things that are read must exist, so they keep the open dialogs.
    assert_eq!(path_field("files.copy", "source"), (PathMode::Any, false));
    assert_eq!(path_field("files.delete", "path"), (PathMode::Any, false));
    assert_eq!(
        path_field("files.read_text", "path"),
        (PathMode::File, false)
    );
    assert_eq!(
        path_field("archive.extract", "archive"),
        (PathMode::File, false)
    );
    assert_eq!(
        path_field("files.list", "folder"),
        (PathMode::Directory, false)
    );

    // Every destination that can be a file is marked, whichever node it belongs to.
    for meta in registry.metadata() {
        for field in &meta.config {
            if let FieldType::Path { mode, for_writing } = field.field_type
                && field.key == "destination"
                && mode != PathMode::Directory
            {
                assert!(for_writing, "{}.destination is written to", meta.id);
            }
        }
    }
}

#[test]
fn a_path_dialog_starts_where_the_field_points() {
    let app = test_app();
    let folder = app.data_dir.join("picker");
    std::fs::create_dir_all(&folder).expect("folder");
    let file = folder.join("report.txt");
    std::fs::write(&file, "x").expect("file");
    let text = |path: &Path| path.to_string_lossy().into_owned();

    // A folder opens itself; a file opens its folder.
    for pick in [PathPick::File, PathPick::NewFile, PathPick::Folder] {
        assert_eq!(
            dialog_start(Some(&text(&folder)), pick),
            (Some(folder.clone()), None)
        );
    }
    for pick in [PathPick::File, PathPick::Folder] {
        assert_eq!(
            dialog_start(Some(&text(&file)), pick),
            (Some(folder.clone()), None)
        );
    }

    // A save dialog proposes the file name, also for a file that does not exist yet.
    let new_file = folder.join("backup.zip");
    assert_eq!(
        dialog_start(Some(&text(&new_file)), PathPick::NewFile),
        (Some(folder.clone()), Some("backup.zip".to_owned()))
    );
    assert_eq!(
        dialog_start(Some("/no/such/place/backup.zip"), PathPick::NewFile),
        (None, Some("backup.zip".to_owned()))
    );
    // A path ending in a slash names a folder to put things in, not a file.
    assert_eq!(
        dialog_start(Some("/no/such/Backups/"), PathPick::NewFile),
        (None, None)
    );

    // Nothing useful to start from.
    for current in [
        None,
        Some(""),
        Some("   "),
        Some("{{ input.path }}"),
        Some("/x/{{ item.name }}"),
    ] {
        assert_eq!(
            dialog_start(current, PathPick::NewFile),
            (None, None),
            "{current:?}"
        );
    }
}

// --- file format --------------------------------------------------------------------------------

fn sample() -> Workflow {
    let mut workflow = demo_workflow("wf-local-id");
    workflow.enabled = true;
    workflow.variables.insert("greeting".into(), json!("hi"));
    workflow.nodes[1].position.x = 260.0;
    workflow
}

#[test]
fn an_export_carries_the_workflow_and_nothing_local() {
    let text = transfer::export(&sample());
    let file: Value = serde_json::from_str(&text).expect("export is JSON");

    assert_eq!(file["format"], FORMAT);
    assert_eq!(file["schema_version"], SCHEMA_VERSION);
    assert_eq!(file["app_version"], env!("CARGO_PKG_VERSION"));
    let keys: Vec<&String> = file.as_object().expect("object").keys().collect();
    assert_eq!(
        keys,
        ["app_version", "format", "schema_version", "workflow"]
    );
    let workflow = file["workflow"].as_object().expect("workflow object");
    let keys: Vec<&String> = workflow.keys().collect();
    assert_eq!(keys, ["description", "edges", "name", "nodes", "variables"]);
    assert!(!text.contains("wf-local-id"), "the local id stays here");
    assert!(
        text.starts_with("{\n  \"format\""),
        "the marker comes first"
    );
    assert!(text.ends_with("}\n"));
}

#[test]
fn export_then_import_gives_the_same_workflow_without_id_or_enabled() {
    let original = sample();
    let imported = transfer::import(&transfer::export(&original)).expect("imports");
    assert_eq!(imported.id, "");
    assert!(!imported.enabled);
    let mut expected = original;
    expected.id.clear();
    expected.enabled = false;
    assert_eq!(imported, expected);
}

#[test]
fn import_accepts_bare_documents_and_ignores_local_fields() {
    let bare =
        r#"{"id":"theirs","enabled":true,"name":"Bare","nodes":[{"id":"a","type":"util.log"}]}"#;
    let workflow = transfer::import(bare).expect("imports");
    assert_eq!(workflow.name, "Bare");
    assert_eq!(workflow.id, "");
    assert!(!workflow.enabled);
    assert_eq!(workflow.schema_version, SCHEMA_VERSION);

    // A byte order mark (Notepad) and ids smuggled into the envelope are tolerated.
    let enveloped = format!(
        "\u{feff}{}",
        json!({
            "format": FORMAT,
            "schema_version": 1,
            "app_version": "0.0.1",
            "workflow": { "id": "theirs", "enabled": true, "name": "Wrapped", "nodes": [] }
        })
    );
    let workflow = transfer::import(&enveloped).expect("imports");
    assert_eq!(
        (workflow.name.as_str(), workflow.id.as_str()),
        ("Wrapped", "")
    );
    assert!(!workflow.enabled);
}

#[test]
fn import_rejects_what_it_cannot_read_with_a_clear_reason() {
    let message = |text: &str| transfer::import(text).expect_err("rejected").to_string();

    assert!(matches!(
        transfer::import("not json"),
        Err(ImportError::NotJson(_))
    ));
    assert!(message("not json").starts_with("this is not a workflow file"));
    for other in ["[1, 2]", "42", r#"{"some":"json"}"#, r#"{"name":"x"}"#] {
        assert_eq!(
            transfer::import(other),
            Err(ImportError::UnknownFormat),
            "{other}"
        );
    }
    assert_eq!(
        transfer::import(r#"{"format":"n8n/workflow","workflow":{"name":"x","nodes":[]}}"#),
        Err(ImportError::UnknownFormat)
    );
    assert!(message(r#"{"x":1}"#).contains("not exported by Desktop Automation Studio"));

    let newer = json!({
        "format": FORMAT,
        "schema_version": SCHEMA_VERSION + 1,
        "app_version": "9.0.0",
        "workflow": { "name": "Future", "nodes": [] }
    })
    .to_string();
    assert_eq!(
        transfer::import(&newer),
        Err(ImportError::Newer {
            found: SCHEMA_VERSION + 1,
            supported: SCHEMA_VERSION
        })
    );
    assert!(message(&newer).contains("newer version of the app"));
    assert!(message(&newer).contains("Update the app"));
    assert!(matches!(
        transfer::import(r#"{"schema_version":7,"name":"x","nodes":[]}"#),
        Err(ImportError::Newer { found: 7, .. })
    ));

    let envelope = |workflow: Value| json!({ "format": FORMAT, "workflow": workflow }).to_string();
    assert!(matches!(
        transfer::import(&json!({ "format": FORMAT }).to_string()),
        Err(ImportError::Malformed(_))
    ));
    assert!(matches!(
        transfer::import(&envelope(json!({ "name": "x", "nodes": "oops" }))),
        Err(ImportError::Malformed(_))
    ));
    assert!(matches!(
        transfer::import(&envelope(json!({ "name": "  ", "nodes": [] }))),
        Err(ImportError::Malformed(_))
    ));
    assert!(message(&envelope(json!({ "nodes": [] }))).starts_with("the workflow file is damaged"));
}

#[test]
fn export_file_names_are_safe_on_every_file_system() {
    assert_eq!(transfer::file_name("Resize photos"), "Resize photos.json");
    assert_eq!(
        transfer::file_name("a/b\\c:d*e?f\"g<h>i|j"),
        "a-b-c-d-e-f-g-h-i-j.json"
    );
    assert_eq!(transfer::file_name("  .. "), "workflow.json");
    assert_eq!(transfer::file_name("tab\there"), "tab here.json");
    assert_eq!(transfer::file_name(&"x".repeat(300)).len(), 85);
}

// --- import / export through the application state ---------------------------------------------

fn block_on<T>(future: impl std::future::Future<Output = T>) -> T {
    runtime().block_on(future)
}

#[test]
fn a_workflow_round_trips_through_a_file() {
    let app = test_app();
    let mut original = sample();
    original.name = "Round trip".into();
    let _: WorkflowSummary = app.invoke("save_workflow", json!({ "workflow": original }));
    let _: String = app.invoke("run_workflow", json!({ "id": original.id }));
    app.events_until_finished();

    let state = app.app.state::<AppState>();
    let file = app.data_dir.join("export.json");
    block_on(export_to_file(&state, &original.id, &file)).expect("exports");
    let text = std::fs::read_to_string(&file).expect("file was written");
    assert!(text.contains(FORMAT));
    assert!(!text.contains(&original.id));

    let result = block_on(import_from_file(&state, &file)).expect("imports");
    assert_eq!(result.workflow.name, "Round trip");
    assert_ne!(result.workflow.id, original.id, "an import gets a new id");
    assert!(!result.workflow.enabled, "an import starts disabled");
    assert_eq!(result.workflow.last_run_at, None, "history does not travel");
    assert!(result.missing_node_types.is_empty());
    assert!(result.issues.is_empty());

    let copy: Workflow = app.invoke("get_workflow", json!({ "id": result.workflow.id }));
    assert_eq!(copy.nodes, original.nodes);
    assert_eq!(copy.edges, original.edges);
    assert_eq!(copy.variables, original.variables);
    let all: Vec<WorkflowSummary> = app.invoke("list_workflows", json!({}));
    assert_eq!(all.len(), 2);

    // The copy runs like the original.
    let _: String = app.invoke("run_workflow", json!({ "id": copy.id }));
    assert!(matches!(
        app.events_until_finished().last(),
        Some(ExecutionEvent::ExecutionFinished {
            status: ExecutionStatus::Success,
            ..
        })
    ));

    let missing = block_on(export_to_file(&state, "no-such-workflow", &file)).expect_err("fails");
    assert_eq!(missing.code, ErrorCode::NotFound);
    let unwritable = app.data_dir.join("no-such-folder").join("export.json");
    let err = block_on(export_to_file(&state, &original.id, &unwritable)).expect_err("fails");
    assert_eq!(err.code, ErrorCode::Invalid);
    assert!(err.message.starts_with("the file could not be written"));
}

#[test]
fn unknown_node_types_import_as_a_draft_that_cannot_run() {
    let app = test_app();
    let mut workflow = sample();
    workflow.name = "From the future".into();
    workflow
        .nodes
        .push(NodeInstance::new("beam", "teleport.send"));
    workflow
        .nodes
        .push(NodeInstance::new("beam_2", "teleport.send"));
    workflow.nodes.push(NodeInstance::new("mail", "email.send"));
    let file = app.data_dir.join("future.json");
    std::fs::write(&file, transfer::export(&workflow)).expect("writes");

    let state = app.app.state::<AppState>();
    let result = block_on(import_from_file(&state, &file)).expect("imports as a draft");
    assert_eq!(result.missing_node_types, ["email.send", "teleport.send"]);
    assert_eq!(
        result
            .issues
            .iter()
            .filter(|issue| issue.code == IssueCode::UnknownNodeType)
            .count(),
        3
    );
    assert_eq!(result.workflow.node_count, 5, "the unknown steps are kept");

    let err = app.invoke_err("run_workflow", json!({ "id": result.workflow.id }));
    assert_eq!(err.code, ErrorCode::Validation);
}

#[test]
fn unreadable_files_are_rejected_and_nothing_is_stored() {
    let app = test_app();
    let state = app.app.state::<AppState>();
    let import = |name: &str, content: &[u8]| {
        let file = app.data_dir.join(name);
        std::fs::write(&file, content).expect("writes");
        block_on(import_from_file(&state, &file)).expect_err("rejected")
    };

    let err = import("notes.json", b"just some notes");
    assert_eq!(err.code, ErrorCode::Invalid);
    assert!(err.message.starts_with("this is not a workflow file"));
    assert!(
        import("other.json", br#"{"format":"other"}"#)
            .message
            .contains("not exported by")
    );
    assert!(
        import("binary.json", &[0xff, 0xfe, 0x00])
            .message
            .contains("not UTF-8")
    );
    let newer = json!({ "format": FORMAT, "schema_version": 99, "workflow": { "name": "x" } });
    assert!(
        import("newer.json", newer.to_string().as_bytes())
            .message
            .contains("newer version")
    );

    let missing = block_on(import_from_file(&state, &app.data_dir.join("gone.json")));
    assert!(
        missing
            .expect_err("rejected")
            .message
            .starts_with("the file could not be read")
    );

    let huge = app.data_dir.join("huge.json");
    let file = std::fs::File::create(&huge).expect("creates");
    file.set_len(MAX_IMPORT_BYTES + 1).expect("grows");
    drop(file);
    assert_eq!(transfer::import_file(&huge), Err(ImportError::TooLarge));

    let stored: Vec<WorkflowSummary> = app.invoke("list_workflows", json!({}));
    assert!(stored.is_empty());
}

// --- settings and storage -----------------------------------------------------------------------

fn history(app: &TestApp) -> Vec<ExecutionSummary> {
    app.invoke("list_executions", json!({}))
}

#[test]
fn retention_is_stored_applied_at_once_and_to_later_runs() {
    let app = test_app();
    let settings: AppSettings = app.invoke("get_settings", json!({}));
    assert_eq!(settings.retention, RetentionPolicy::default());

    let workflow = demo_workflow("wf1");
    let _: WorkflowSummary = app.invoke("save_workflow", json!({ "workflow": workflow }));
    for _ in 0..4 {
        let _: String = app.invoke("run_workflow", json!({ "id": "wf1" }));
        app.events_until_finished();
    }
    assert_eq!(history(&app).len(), 4);

    let policy = json!({ "max_age_days": null, "max_per_workflow": 2, "max_total": null });
    let deleted: u32 = app.invoke("set_retention", json!({ "retention": policy }));
    assert_eq!(deleted, 2, "the new limit is applied right away");
    assert_eq!(history(&app).len(), 2);
    let settings: AppSettings = app.invoke("get_settings", json!({}));
    assert_eq!(
        settings.retention,
        RetentionPolicy {
            max_per_workflow: Some(2),
            ..RetentionPolicy::KEEP_ALL
        }
    );

    // …and by the recorder when later executions finish.
    let _: String = app.invoke("run_workflow", json!({ "id": "wf1" }));
    app.events_until_finished();
    assert_eq!(history(&app).len(), 2);

    let zero = json!({ "max_age_days": 0, "max_per_workflow": null, "max_total": null });
    let err = app.invoke_err("set_retention", json!({ "retention": zero }));
    assert_eq!(err.code, ErrorCode::Invalid);
    assert!(err.message.contains("at least 1"));
    let settings: AppSettings = app.invoke("get_settings", json!({}));
    assert_eq!(settings.retention.max_per_workflow, Some(2), "unchanged");
}

#[test]
fn storage_info_reports_the_data_folder_and_history_size() {
    let app = test_app();
    let info: StorageInfo = app.invoke("storage_info", json!({}));
    let same_place = |reported: &str, expected: &Path| {
        Path::new(reported).canonicalize().expect("exists")
            == expected.canonicalize().expect("exists")
    };
    assert!(same_place(&info.data_dir, &app.data_dir), "{info:?}");
    assert!(same_place(
        &info.database_file,
        &app.data_dir.join(DATABASE_FILE)
    ));
    assert_eq!(info.history.execution_count, 0);
    assert!(info.history.database_bytes > 0);

    let _: WorkflowSummary =
        app.invoke("save_workflow", json!({ "workflow": demo_workflow("wf1") }));
    let _: String = app.invoke("run_workflow", json!({ "id": "wf1" }));
    app.events_until_finished();
    let info: StorageInfo = app.invoke("storage_info", json!({}));
    assert_eq!(info.history.execution_count, 1);
    assert!(info.history.oldest_started_at.is_some());
}

/// What a folder watch delivers for `path` inside the watched `folder`.
fn file_event(folder: &Path, name: &str) -> Value {
    let path = folder.join(name);
    let part =
        |text: Option<&std::ffi::OsStr>| text.unwrap_or_default().to_string_lossy().to_string();
    json!({
        "path": path.to_string_lossy(),
        "name": name,
        "stem": part(path.file_stem()),
        "extension": part(path.extension()).to_lowercase(),
        "parent": folder.to_string_lossy(),
        "event": "created",
        "old_path": null,
        "folder": folder.to_string_lossy(),
        "size": std::fs::metadata(&path).map(|meta| meta.len()).ok(),
    })
}

/// Stores a trigger template with its placeholders pointing into `folder` and runs it the way
/// its trigger would: from the trigger node, with `payload`. Returns the log messages.
fn fire_template(app: &TestApp, template_id: &str, folder: &Path, payload: Value) -> Vec<String> {
    fire_template_with(app, template_id, folder, payload, ("", ""))
}

/// Like [`fire_template`], with one more piece of the template text replaced first.
fn fire_template_with(
    app: &TestApp,
    template_id: &str,
    folder: &Path,
    payload: Value,
    (find, replacement): (&str, &str),
) -> Vec<String> {
    let (_, source) = TEMPLATES
        .iter()
        .find(|(id, _)| *id == template_id)
        .expect("template exists");
    let root = folder.to_string_lossy().replace('\\', "/");
    let mut source = source.replace("/path/to", &root);
    if !find.is_empty() {
        assert!(source.contains(find), "{template_id} has no `{find}`");
        source = source.replace(find, replacement);
    }
    let template = templates::parse(template_id, &source).unwrap_or_else(|err| panic!("{err}"));
    let registry = build_registry();
    let trigger = template
        .workflow
        .triggers(|type_id| registry.is_trigger(type_id))
        .remove(0);
    let state = app.app.state::<AppState>();
    let report = runtime()
        .block_on(state.engine.run(
            &template.workflow,
            TriggerInfo::fired(&trigger.type_id, &trigger.node_id, payload),
        ))
        .unwrap_or_else(|err| panic!("{template_id} did not start: {err}"));
    assert_eq!(
        report.status,
        ExecutionStatus::Success,
        "{template_id}: {:?}",
        report.error
    );
    app.events_until_finished()
        .into_iter()
        .filter_map(|event| match event {
            ExecutionEvent::Log { entry, .. } => Some(entry.message),
            _ => None,
        })
        .collect()
}

#[test]
fn the_trigger_templates_do_their_job_when_the_trigger_fires() {
    let app = test_app();
    let root = app.data_dir.join("triggered");
    let write = |relative: &str, content: &[u8]| {
        let path = root.join(relative);
        std::fs::create_dir_all(path.parent().expect("has a parent")).expect("folder");
        std::fs::write(path, content).expect("file");
    };

    // A finished download goes into a folder named after its type; an unfinished one stays.
    let downloads = root.join("Downloads");
    write("Downloads/report.pdf", b"pdf");
    write("Downloads/movie.mkv.crdownload", b"half");
    let logs = fire_template(
        &app,
        "sort-new-downloads",
        &root,
        file_event(&downloads, "report.pdf"),
    );
    assert!(last(&logs).starts_with("Moved report.pdf to "), "{logs:?}");
    assert!(downloads.join("PDF/report.pdf").is_file());
    let logs = fire_template(
        &app,
        "sort-new-downloads",
        &root,
        file_event(&downloads, "movie.mkv.crdownload"),
    );
    assert!(logs.is_empty(), "{logs:?}");
    assert!(downloads.join("movie.mkv.crdownload").is_file());
    // Chrome and Edge then rename the finished file to its final name.
    std::fs::rename(
        downloads.join("movie.mkv.crdownload"),
        downloads.join("movie.mkv"),
    )
    .expect("rename");
    let mut renamed = file_event(&downloads, "movie.mkv");
    renamed["event"] = json!("renamed");
    let logs = fire_template(&app, "sort-new-downloads", &root, renamed);
    assert!(last(&logs).starts_with("Moved movie.mkv to "), "{logs:?}");
    assert!(downloads.join("MKV/movie.mkv").is_file());

    // Firefox creates the final name empty next to `name.part`. The placeholder must stay, or
    // the finished download would land beside the moved one as `setup (1).zip`.
    write("Downloads/setup.zip", b"");
    write("Downloads/setup.zip.part", b"half");
    for name in ["setup.zip", "setup.zip.part"] {
        let logs = fire_template(
            &app,
            "sort-new-downloads",
            &root,
            file_event(&downloads, name),
        );
        assert!(logs.is_empty(), "{name}: {logs:?}");
        assert!(downloads.join(name).is_file(), "{name} stays");
    }
    assert!(!downloads.join("ZIP").exists());
    // The download finishes: the part file replaces the placeholder.
    std::fs::write(downloads.join("setup.zip.part"), b"whole").expect("write");
    std::fs::rename(
        downloads.join("setup.zip.part"),
        downloads.join("setup.zip"),
    )
    .expect("rename");
    let mut finished = file_event(&downloads, "setup.zip");
    finished["event"] = json!("renamed");
    let logs = fire_template(&app, "sort-new-downloads", &root, finished);
    assert!(last(&logs).starts_with("Moved setup.zip to "), "{logs:?}");
    let sorted: Vec<String> = std::fs::read_dir(downloads.join("ZIP"))
        .expect("type folder")
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(sorted, ["setup.zip"], "one file, under its own name");
    assert_eq!(
        std::fs::read(downloads.join("ZIP/setup.zip")).expect("moved"),
        b"whole"
    );

    // A dropped image gets a resized copy in the other folder; the original stays.
    write("Inbox/pixel.bmp", ONE_PIXEL_BMP);
    let logs = fire_template(
        &app,
        "resize-dropped-images",
        &root,
        file_event(&root.join("Inbox"), "pixel.bmp"),
    );
    assert!(last(&logs).starts_with("Resized pixel.bmp to "), "{logs:?}");
    assert!(root.join("Resized/pixel.bmp").is_file());
    assert!(root.join("Inbox/pixel.bmp").is_file());

    // The scheduled backup leaves one dated archive.
    write("Documents/plan.md", b"plan");
    let due = json!({ "scheduled_at": 0, "fired_at": 0, "scheduled_time": "", "fired_time": "" });
    let logs = fire_template(&app, "nightly-zip-backup", &root, due);
    assert!(last(&logs).starts_with("Backup written to "), "{logs:?}");
    let archives: Vec<_> = std::fs::read_dir(root.join("Backups"))
        .expect("backup folder was created")
        .flatten()
        .collect();
    assert_eq!(archives.len(), 1);

    // The uptime check reports a site that does not answer at all, instead of failing the run:
    // a notification the user puts on that branch must fire for a real outage.
    let closed_port = std::net::TcpListener::bind("127.0.0.1:0")
        .expect("bind")
        .local_addr()
        .expect("address")
        .port();
    let unreachable = format!("http://127.0.0.1:{closed_port}/");
    let due = json!({ "scheduled_at": 0, "fired_at": 0, "scheduled_time": "", "fired_time": "" });
    let logs = fire_template_with(
        &app,
        "uptime-check-every-5-minutes",
        &root,
        due,
        ("https://example.com", &unreachable),
    );
    let report = last(&logs);
    assert!(
        report.starts_with(&format!(
            "{unreachable} is down: status 0 could not connect"
        )),
        "{logs:?}"
    );

    // Each start of the program adds a line to the file.
    for _ in 0..2 {
        let started = json!({
            "name": "notepad.exe",
            "event": "started",
            "count": 1,
            "detected_at": 0,
            "detected_time": "2026-03-14T09:30:00+01:00",
        });
        fire_template(&app, "note-when-an-app-starts", &root, started);
    }
    let noted = std::fs::read_to_string(root.join("app-log.txt")).expect("written");
    assert_eq!(noted.lines().count(), 2, "{noted:?}");
    assert!(
        noted.starts_with("notepad.exe started at 2026-03-14T09:30:00+01:00\n"),
        "a readable time, not milliseconds: {noted:?}"
    );

    // The hotkey template reports what the command printed.
    let pressed = json!({ "shortcut": "Ctrl+Alt+R", "pressed_at": 0, "pressed_time": "" });
    let logs = fire_template(&app, "hotkey-run-a-script", &root, pressed);
    assert!(last(&logs).starts_with("Exit code 0: "), "{logs:?}");
}

/// The last log message: the template's own report (steps may log before it).
fn last(logs: &[String]) -> &str {
    logs.last().map_or("", String::as_str)
}

/// A 1x1 BMP: the simplest image file to write out by hand. (The watch pattern of the template is
/// not involved here; the trigger is fired directly.)
const ONE_PIXEL_BMP: &[u8] = &[
    b'B', b'M', 58, 0, 0, 0, 0, 0, 0, 0, 54, 0, 0, 0, // file header: size 58, pixels at 54
    40, 0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0, 1, 0, 24, 0, // info header: 1 x 1, 1 plane, 24 bit
    0, 0, 0, 0, 4, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, // no compression
    255, 0, 0, 0, // one blue pixel, padded to 4 bytes
];
