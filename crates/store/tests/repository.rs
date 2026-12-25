//! Integration tests of the repository on temporary databases.

mod common;

use common::*;
use das_core::{ExecutionStatus, NodeInstance, NodeStatus, now_ms};
use das_store::{Db, ExecutionQuery, RetentionPolicy, Store, StoreError};
use serde_json::json;

fn count(db: &Db, table: &str) -> i64 {
    db.connection()
        .query_row(&format!("SELECT count(*) FROM {table}"), [], |row| {
            row.get(0)
        })
        .expect("count")
}

#[test]
fn file_database_uses_wal_and_survives_reopening() {
    let dir = TempDir::new("reopen");
    let path = dir.file("db.sqlite3");
    {
        let mut db = Db::open(&path).expect("opens");
        let mode: String = db
            .connection()
            .pragma_query_value(None, "journal_mode", |row| row.get(0))
            .expect("pragma");
        assert_eq!(mode, "wal");
        let auto_vacuum: i64 = db
            .connection()
            .pragma_query_value(None, "auto_vacuum", |row| row.get(0))
            .expect("pragma");
        assert_eq!(auto_vacuum, 2, "incremental");
        db.save_workflow(&workflow("wf1", "Persisted"))
            .expect("saves");
        db.apply_events(&simple_run("e1", "wf1", 1_000))
            .expect("records");
    }
    let db = Db::open(&path).expect("reopens without re-running migrations");
    assert_eq!(db.list_workflows().expect("lists")[0].name, "Persisted");
    assert!(db.get_execution("e1").expect("reads").is_some());
    assert_eq!(
        db.search("persist", 10).expect("searches").workflows.len(),
        1
    );
}

#[test]
fn workflow_crud_round_trip() {
    let mut db = Db::open_in_memory().expect("opens");
    assert!(db.list_workflows().expect("lists").is_empty());
    assert!(db.get_workflow("nope").expect("reads").is_none());

    let mut wf = workflow("wf1", "Resize images");
    wf.description = "Watches a folder".into();
    wf.variables.insert("quality".into(), json!(80));
    let created = db.save_workflow(&wf).expect("saves");
    assert_eq!(
        (created.name.as_str(), created.node_count, created.enabled),
        ("Resize images", 2, false)
    );
    assert_eq!(created.created_at, created.updated_at);
    assert_eq!(created.last_run_at, None);
    assert_eq!(db.get_workflow("wf1").expect("reads").as_ref(), Some(&wf));

    wf.name = "Resize photos".into();
    wf.nodes.push(NodeInstance::new("extra", "util.log"));
    std::thread::sleep(std::time::Duration::from_millis(3));
    let updated = db.save_workflow(&wf).expect("updates");
    assert_eq!(
        updated.created_at, created.created_at,
        "creation time is kept"
    );
    assert!(updated.updated_at > created.updated_at);
    assert_eq!(updated.node_count, 3);
    assert_eq!(count(&db, "workflows"), 1);

    db.save_workflow(&workflow("wf2", "Backup")).expect("saves");
    let names: Vec<String> = db
        .list_workflows()
        .expect("lists")
        .into_iter()
        .map(|w| w.name)
        .collect();
    assert_eq!(
        names,
        ["Backup", "Resize photos"],
        "most recently edited first"
    );

    assert!(db.list_enabled_workflows().expect("lists").is_empty());
    let enabled = db
        .set_workflow_enabled("wf1", true)
        .expect("enables")
        .expect("exists");
    assert!(enabled.enabled);
    let armed = db.list_enabled_workflows().expect("lists");
    assert_eq!(armed.len(), 1);
    assert!(armed[0].enabled && armed[0].id == "wf1");
    assert!(
        db.set_workflow_enabled("ghost", true)
            .expect("runs")
            .is_none()
    );

    assert!(db.delete_workflow("wf1").expect("deletes"));
    assert!(!db.delete_workflow("wf1").expect("deletes"));
    assert!(db.get_workflow("wf1").expect("reads").is_none());
}

#[test]
fn rejects_workflows_without_id_or_name() {
    let mut db = Db::open_in_memory().expect("opens");
    assert!(matches!(
        db.save_workflow(&workflow("", "x")),
        Err(StoreError::Invalid(_))
    ));
    assert!(matches!(
        db.save_workflow(&workflow("id", "  ")),
        Err(StoreError::Invalid(_))
    ));
}

#[test]
fn records_an_execution_with_nodes_and_logs() {
    let mut db = Db::open_in_memory().expect("opens");
    db.save_workflow(&workflow("wf1", "Demo")).expect("saves");

    // Written in two batches, as the recorder would while the execution is still running.
    db.apply_events(&[
        started("e1", "wf1", 1_000),
        node_finished("e1", "first", NodeStatus::Success),
        log("e1", Some("first"), "step one"),
    ])
    .expect("records");
    let running = db.get_execution("e1").expect("reads").expect("exists");
    assert_eq!(running.execution.status, ExecutionStatus::Running);
    assert_eq!(running.execution.ended_at, None);
    assert_eq!(running.nodes.len(), 1);

    db.apply_events(&[
        node_finished("e1", "second", NodeStatus::Failed),
        log("e1", None, "Node second: kaboom happened"),
        finished(
            "e1",
            "wf1",
            ExecutionStatus::Failed,
            Some("Node second: kaboom happened"),
        ),
        // Events of unknown executions are ignored rather than failing the batch.
        node_finished("ghost", "x", NodeStatus::Success),
    ])
    .expect("records");

    let detail = db.get_execution("e1").expect("reads").expect("exists");
    assert_eq!(detail.execution.status, ExecutionStatus::Failed);
    assert_eq!(detail.execution.workflow_name, "Workflow wf1");
    assert_eq!(detail.execution.trigger_kind, "manual");
    assert_eq!(detail.execution.duration_ms, Some(1_000));
    assert_eq!(
        detail.execution.error.as_deref(),
        Some("Node second: kaboom happened")
    );
    let nodes: Vec<(&str, NodeStatus)> = detail
        .nodes
        .iter()
        .map(|n| (n.node_id.as_str(), n.status))
        .collect();
    assert_eq!(
        nodes,
        [
            ("first", NodeStatus::Success),
            ("second", NodeStatus::Failed)
        ]
    );
    assert_eq!(detail.nodes[0].output, json!({ "node": "first" }));
    assert_eq!(detail.nodes[1].error.as_deref(), Some("kaboom happened"));
    assert_eq!(detail.nodes[0].node_name, "Node first");
    let logs: Vec<(Option<&str>, &str)> = detail
        .logs
        .iter()
        .map(|l| (l.node_id.as_deref(), l.message.as_str()))
        .collect();
    assert_eq!(
        logs,
        [
            (Some("first"), "step one"),
            (None, "Node second: kaboom happened")
        ]
    );

    let summary = db.workflow_summary("wf1").expect("reads").expect("exists");
    assert_eq!(summary.last_run_at, Some(1_000));
    assert_eq!(summary.last_run_status, Some(ExecutionStatus::Failed));
    assert!(db.get_execution("ghost").expect("reads").is_none());
}

#[test]
fn a_node_keeps_one_row_however_often_it_runs() {
    let mut db = Db::open_in_memory().expect("opens");
    let mut events = vec![started("e1", "wf1", 1_000)];
    for run in 1..=50u32 {
        let mut node = node_run("body", NodeStatus::Success, json!({ "run": run }));
        node.run_count = run;
        node.duration_ms = u64::from(run) * 10;
        events.push(das_core::ExecutionEvent::NodeFinished {
            execution_id: "e1".into(),
            iteration: Some(run - 1),
            node,
        });
    }
    db.apply_events(&events).expect("records");
    assert_eq!(count(&db, "node_runs"), 1);
    let detail = db.get_execution("e1").expect("reads").expect("exists");
    assert_eq!(detail.nodes[0].run_count, 50);
    assert_eq!(detail.nodes[0].duration_ms, 500);
    assert_eq!(detail.nodes[0].output, json!({ "run": 50 }));
}

#[test]
fn stored_outputs_are_size_capped() {
    let mut db = Db::open_in_memory().expect("opens");
    db.set_max_output_bytes(1_000);
    let big = json!({ "blob": "x".repeat(100_000) });
    db.apply_events(&[
        started("e1", "wf1", 1_000),
        das_core::ExecutionEvent::NodeFinished {
            execution_id: "e1".into(),
            iteration: None,
            node: node_run("big", NodeStatus::Success, big),
        },
    ])
    .expect("records");
    let stored: i64 = db
        .connection()
        .query_row("SELECT length(output) FROM node_runs", [], |row| row.get(0))
        .expect("length");
    assert!(stored < 1_300, "stored {stored} bytes");
    let detail = db.get_execution("e1").expect("reads").expect("exists");
    assert_eq!(detail.nodes[0].output["truncated"], true);
    assert_eq!(detail.nodes[0].output["size"], 100_011);
}

#[test]
fn lists_history_with_filters_and_paging() {
    let mut db = Db::open_in_memory().expect("opens");
    for i in 0..7 {
        let workflow = if i % 2 == 0 { "even" } else { "odd" };
        let id = format!("e{i}");
        let mut events = simple_run(&id, workflow, 1_000 + i);
        if i == 3 {
            events[2] = finished(&id, workflow, ExecutionStatus::Failed, Some("nope"));
        }
        db.apply_events(&events).expect("records");
    }
    let ids = |query: ExecutionQuery| -> Vec<String> {
        db.list_executions(&query)
            .expect("lists")
            .into_iter()
            .map(|e| e.id)
            .collect()
    };

    assert_eq!(
        ids(ExecutionQuery::default()),
        ["e6", "e5", "e4", "e3", "e2", "e1", "e0"]
    );
    let page = |before: Option<&str>| ExecutionQuery {
        limit: Some(3),
        before: before.map(str::to_owned),
        ..ExecutionQuery::default()
    };
    assert_eq!(ids(page(None)), ["e6", "e5", "e4"]);
    assert_eq!(ids(page(Some("e4"))), ["e3", "e2", "e1"]);
    assert_eq!(ids(page(Some("e1"))), ["e0"]);
    assert!(ids(page(Some("e0"))).is_empty());
    assert_eq!(
        ids(ExecutionQuery {
            workflow_id: Some("odd".into()),
            ..ExecutionQuery::default()
        }),
        ["e5", "e3", "e1"]
    );
    assert_eq!(
        ids(ExecutionQuery {
            status: Some(ExecutionStatus::Failed),
            ..ExecutionQuery::default()
        }),
        ["e3"]
    );
    assert_eq!(
        ids(ExecutionQuery {
            workflow_id: Some("even".into()),
            status: Some(ExecutionStatus::Failed),
            ..ExecutionQuery::default()
        }),
        Vec::<String>::new()
    );
}

#[test]
fn searches_workflows_and_history() {
    let mut db = Db::open_in_memory().expect("opens");
    let mut resize = workflow("wf1", "Resize images");
    resize.description = "Shrinks every photo dropped into Pictures".into();
    resize
        .nodes
        .push(NodeInstance::new("r", "media.image_resize"));
    resize.nodes[2].name = "Make thumbnail".into();
    db.save_workflow(&resize).expect("saves");
    db.save_workflow(&workflow("wf2", "Backup documents"))
        .expect("saves");

    db.apply_events(&simple_run("ok", "wf1", 1_000))
        .expect("records");
    db.apply_events(&[
        started("bad", "wf2", 2_000),
        node_finished("bad", "upload", NodeStatus::Failed),
        finished(
            "bad",
            "wf2",
            ExecutionStatus::Failed,
            Some("Upload: connection refused"),
        ),
    ])
    .expect("records");

    let workflows = |db: &Db, q: &str| -> Vec<String> {
        db.search(q, 10)
            .expect("searches")
            .workflows
            .into_iter()
            .map(|w| w.id)
            .collect()
    };
    let executions = |db: &Db, q: &str| -> Vec<String> {
        db.search(q, 10)
            .expect("searches")
            .executions
            .into_iter()
            .map(|e| e.id)
            .collect()
    };

    assert_eq!(workflows(&db, "resize"), ["wf1"]);
    assert_eq!(workflows(&db, "RES"), ["wf1"], "prefix, case-insensitive");
    assert_eq!(
        workflows(&db, "photo pictures"),
        ["wf1"],
        "all words must match (description)"
    );
    assert_eq!(
        workflows(&db, "thumbnail"),
        ["wf1"],
        "node names are indexed"
    );
    assert_eq!(
        workflows(&db, "image_resize"),
        ["wf1"],
        "node types are indexed"
    );
    assert_eq!(workflows(&db, "backup"), ["wf2"]);
    assert!(workflows(&db, "resize backup").is_empty());
    assert!(workflows(&db, "zzz").is_empty());

    assert_eq!(executions(&db, "refused"), ["bad"]);
    assert_eq!(
        executions(&db, "kaboom"),
        ["bad"],
        "node errors are indexed"
    );
    assert_eq!(executions(&db, "failed"), ["bad"]);
    assert_eq!(executions(&db, "workflow"), ["bad", "ok"], "newest first");
    assert_eq!(executions(&db, "success wf1"), ["ok"]);

    // Hostile input is treated as words, never as FTS syntax.
    for query in [
        "\"",
        "a\" OR \"b",
        "*",
        "NEAR(",
        "name:resize",
        "-resize",
        "",
        "   ",
    ] {
        db.search(query, 10).expect("does not error");
    }
    assert_eq!(workflows(&db, "name:resize"), Vec::<String>::new());

    // Renames and deletions are reflected.
    resize.name = "Shrink pictures".into();
    db.save_workflow(&resize).expect("saves");
    assert!(workflows(&db, "resize images").is_empty());
    assert_eq!(workflows(&db, "shrink"), ["wf1"]);
    db.delete_execution("bad").expect("deletes");
    assert!(executions(&db, "refused").is_empty());
    db.delete_workflow("wf1").expect("deletes");
    assert!(workflows(&db, "shrink").is_empty());
    assert!(
        executions(&db, "workflow").is_empty(),
        "history went with the workflow"
    );
}

#[test]
fn deleting_cascades_to_node_rows_logs_and_index() {
    let mut db = Db::open_in_memory().expect("opens");
    db.save_workflow(&workflow("wf1", "Demo")).expect("saves");
    for i in 0..3 {
        let id = format!("e{i}");
        let mut events = simple_run(&id, "wf1", 1_000 + i);
        events.insert(1, log(&id, None, "line"));
        db.apply_events(&events).expect("records");
    }
    assert_eq!(
        (
            count(&db, "executions"),
            count(&db, "node_runs"),
            count(&db, "logs")
        ),
        (3, 3, 3)
    );

    assert!(db.delete_execution("e1").expect("deletes"));
    assert!(!db.delete_execution("e1").expect("deletes"));
    assert_eq!(
        (
            count(&db, "executions"),
            count(&db, "node_runs"),
            count(&db, "logs")
        ),
        (2, 2, 2)
    );

    assert!(db.delete_workflow("wf1").expect("deletes"));
    assert_eq!(
        (
            count(&db, "executions"),
            count(&db, "node_runs"),
            count(&db, "logs")
        ),
        (0, 0, 0)
    );
    assert!(
        db.search("workflow", 10)
            .expect("searches")
            .executions
            .is_empty()
    );
}

#[test]
fn prunes_by_count_per_workflow_and_in_total() {
    let mut db = Db::open_in_memory().expect("opens");
    for i in 0..10 {
        let workflow = if i < 6 { "a" } else { "b" };
        db.apply_events(&simple_run(&format!("e{i}"), workflow, now_ms()))
            .expect("records");
    }
    // A running execution is never pruned, however old.
    db.apply_events(&[started("running", "a", 5)])
        .expect("records");

    let per_workflow = RetentionPolicy {
        max_per_workflow: Some(2),
        ..RetentionPolicy::KEEP_ALL
    };
    assert_eq!(db.prune(&per_workflow).expect("prunes"), 7);
    let left: Vec<String> = db
        .list_executions(&ExecutionQuery::default())
        .expect("lists")
        .into_iter()
        .map(|e| e.id)
        .collect();
    // For `a` the running one counts as the newest, so only one finished execution stays.
    assert_eq!(left, ["running", "e9", "e8", "e5"]);
    assert_eq!(count(&db, "node_runs"), 3);

    let total = RetentionPolicy {
        max_total: Some(2),
        ..RetentionPolicy::KEEP_ALL
    };
    assert_eq!(db.prune(&total).expect("prunes"), 2);
    assert_eq!(db.prune(&total).expect("prunes"), 0);
    assert_eq!(db.prune(&RetentionPolicy::KEEP_ALL).expect("prunes"), 0);
    assert_eq!(count(&db, "executions"), 2);
}

#[test]
fn prunes_by_age() {
    let mut db = Db::open_in_memory().expect("opens");
    let day = 86_400_000;
    db.apply_events(&simple_run("old", "a", now_ms() - 40 * day))
        .expect("records");
    db.apply_events(&simple_run("recent", "a", now_ms() - 2 * day))
        .expect("records");
    db.apply_events(&[started("old-running", "a", now_ms() - 40 * day)])
        .expect("records");

    assert_eq!(db.prune(&RetentionPolicy::default()).expect("prunes"), 1);
    assert!(db.get_execution("old").expect("reads").is_none());
    assert!(db.get_execution("recent").expect("reads").is_some());
    assert!(db.get_execution("old-running").expect("reads").is_some());
}

#[test]
fn prune_workflow_and_clear_history() {
    let mut db = Db::open_in_memory().expect("opens");
    for i in 0..5 {
        db.apply_events(&simple_run(&format!("a{i}"), "a", 1_000))
            .expect("records");
        db.apply_events(&simple_run(&format!("b{i}"), "b", 1_000))
            .expect("records");
    }
    assert_eq!(db.prune_workflow("a", 2).expect("prunes"), 3);
    assert_eq!(db.prune_workflow("a", 2).expect("prunes"), 0);
    assert_eq!(count(&db, "executions"), 7);

    assert_eq!(db.clear_history(Some("b")).expect("clears"), 5);
    db.apply_events(&[started("live", "a", 1)])
        .expect("records");
    assert_eq!(db.clear_history(None).expect("clears"), 2);
    assert_eq!(count(&db, "executions"), 1, "the running execution stays");
}

#[test]
fn interrupted_executions_are_closed_at_startup() {
    let mut db = Db::open_in_memory().expect("opens");
    db.apply_events(&simple_run("done", "a", 1_000))
        .expect("records");
    db.apply_events(&[
        started("cut", "a", 2_000),
        node_finished("cut", "n", NodeStatus::Success),
    ])
    .expect("records");

    assert_eq!(db.mark_interrupted().expect("marks"), 1);
    assert_eq!(db.mark_interrupted().expect("marks"), 0);
    let cut = db.get_execution("cut").expect("reads").expect("exists");
    assert_eq!(cut.execution.status, ExecutionStatus::Failed);
    assert!(
        cut.execution
            .error
            .expect("error")
            .starts_with("Interrupted")
    );
    assert!(cut.execution.ended_at.is_some());
    let done = db.get_execution("done").expect("reads").expect("exists");
    assert_eq!(done.execution.status, ExecutionStatus::Success);
    assert_eq!(
        db.search("interrupted", 5)
            .expect("searches")
            .executions
            .len(),
        1
    );
}

#[test]
fn store_handle_runs_queries_off_the_async_threads() {
    let runtime = das_core::build_runtime().expect("runtime builds");
    let store = Store::open_in_memory().expect("opens");
    store
        .call_blocking(|db| db.save_workflow(&workflow("wf1", "Demo")).map(|_| ()))
        .expect("saves");

    runtime.block_on(async {
        let async_thread = std::thread::current().id();
        let (name, db_thread) = store
            .call(move |db| {
                let name = db.list_workflows()?.remove(0).name;
                Ok((name, std::thread::current().id()))
            })
            .await
            .expect("queries");
        assert_eq!(name, "Demo");
        assert_ne!(db_thread, async_thread);

        // Many concurrent calls are serialised by the handle.
        let mut tasks = Vec::new();
        for i in 0..20 {
            let store = store.clone();
            tasks.push(tokio::spawn(async move {
                store
                    .call(move |db| {
                        db.save_workflow(&workflow(&format!("w{i}"), "Bulk"))
                            .map(|_| ())
                    })
                    .await
            }));
        }
        for task in tasks {
            task.await.expect("joins").expect("saves");
        }
        let total = store
            .call(|db| Ok(db.list_workflows()?.len()))
            .await
            .expect("counts");
        assert_eq!(total, 21);

        let err = store
            .call(|db| db.save_workflow(&workflow("", "No id")).map(|_| ()))
            .await
            .unwrap_err();
        assert!(matches!(err, StoreError::Invalid(_)));
    });
}
