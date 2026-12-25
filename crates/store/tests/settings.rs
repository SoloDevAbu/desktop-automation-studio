//! Settings, the history filters added for the history page, and background pruning.

mod common;

use std::time::Duration;

use common::*;
use das_core::{EventSink, ExecutionStatus, NodeStatus, now_ms};
use das_store::{
    DATABASE_FILE, Db, ExecutionQuery, HistoryRecorder, RetentionPolicy, Store, StoreError,
    spawn_pruner_every,
};

const DAY: i64 = 86_400_000;

fn ids(db: &Db, query: ExecutionQuery) -> Vec<String> {
    db.list_executions(&query)
        .expect("lists")
        .into_iter()
        .map(|execution| execution.id)
        .collect()
}

#[test]
fn settings_round_trip_and_survive_reopening() {
    let dir = TempDir::new("settings");
    let path = dir.file(DATABASE_FILE);
    {
        let mut db = Db::open(&path).expect("opens");
        assert_eq!(db.setting::<bool>("ui.flag").expect("reads"), None);
        db.set_setting("ui.flag", &true).expect("writes");
        db.set_setting("ui.flag", &false).expect("overwrites");
        db.set_setting("ui.name", &"hello").expect("writes");
        assert_eq!(db.setting::<bool>("ui.flag").expect("reads"), Some(false));
    }
    let mut db = Db::open(&path).expect("reopens");
    assert_eq!(db.setting::<bool>("ui.flag").expect("reads"), Some(false));
    assert_eq!(
        db.setting::<String>("ui.name").expect("reads").as_deref(),
        Some("hello")
    );
    assert!(matches!(
        db.setting::<u32>("ui.name"),
        Err(StoreError::Json(_))
    ));
    assert!(db.remove_setting("ui.name").expect("removes"));
    assert!(!db.remove_setting("ui.name").expect("removes again"));
    assert_eq!(db.setting::<String>("ui.name").expect("reads"), None);
}

#[test]
fn retention_policy_defaults_persists_and_rejects_zero() {
    let mut db = Db::open_in_memory().expect("opens");
    assert_eq!(
        db.retention_policy().expect("reads"),
        RetentionPolicy::default()
    );

    let policy = RetentionPolicy {
        max_age_days: Some(7),
        max_per_workflow: None,
        max_total: Some(100),
    };
    db.set_retention_policy(&policy).expect("stores");
    assert_eq!(db.retention_policy().expect("reads"), policy);

    for bad in [
        RetentionPolicy {
            max_age_days: Some(0),
            ..policy
        },
        RetentionPolicy {
            max_per_workflow: Some(0),
            ..policy
        },
        RetentionPolicy {
            max_total: Some(0),
            ..policy
        },
    ] {
        let err = db.set_retention_policy(&bad).expect_err("zero is refused");
        assert!(matches!(err, StoreError::Invalid(_)), "{err}");
        assert!(err.to_string().contains("at least 1"), "{err}");
    }
    assert_eq!(db.retention_policy().expect("unchanged"), policy);

    // A value written by some other build falls back to the default instead of failing startup.
    db.set_setting("history.retention", &"forever")
        .expect("writes");
    assert_eq!(
        db.retention_policy().expect("reads"),
        RetentionPolicy::default()
    );
}

#[test]
fn database_path_is_reported_for_files_only() {
    let dir = TempDir::new("path");
    let path = dir.file(DATABASE_FILE);
    let db = Db::open(&path).expect("opens");
    let reported = db.path().expect("has a path");
    assert_eq!(reported.file_name(), path.file_name());
    assert_eq!(
        reported.parent().and_then(|p| p.canonicalize().ok()),
        dir.0.canonicalize().ok()
    );
    assert_eq!(Db::open_in_memory().expect("opens").path(), None);
}

#[test]
fn history_is_filtered_by_date_range_and_text() {
    let mut db = Db::open_in_memory().expect("opens");
    db.apply_events(&simple_run("e1", "backup", 1_000))
        .expect("records");
    db.apply_events(&simple_run("e2", "resize", 2_000))
        .expect("records");
    db.apply_events(&[
        started("e3", "backup", 3_000),
        node_finished("e3", "upload", NodeStatus::Failed),
        finished(
            "e3",
            "backup",
            ExecutionStatus::Failed,
            Some("disk is full"),
        ),
    ])
    .expect("records");
    db.apply_events(&simple_run("e4", "resize", 4_000))
        .expect("records");

    let query = ExecutionQuery::default;
    assert_eq!(
        ids(
            &db,
            ExecutionQuery {
                started_after: Some(2_000),
                ..query()
            }
        ),
        ["e4", "e3", "e2"],
        "the lower bound is inclusive"
    );
    assert_eq!(
        ids(
            &db,
            ExecutionQuery {
                started_before: Some(3_000),
                ..query()
            }
        ),
        ["e2", "e1"],
        "the upper bound is exclusive"
    );
    assert_eq!(
        ids(
            &db,
            ExecutionQuery {
                started_after: Some(2_000),
                started_before: Some(4_000),
                workflow_id: Some("backup".into()),
                ..query()
            }
        ),
        ["e3"]
    );

    let search = |text: &str| ExecutionQuery {
        search: Some(text.to_owned()),
        ..query()
    };
    assert_eq!(ids(&db, search("backup")), ["e3", "e1"]);
    assert_eq!(ids(&db, search("disk fu")), ["e3"], "prefixes of the error");
    assert_eq!(ids(&db, search("upload")), ["e3"], "step names are indexed");
    assert_eq!(
        ids(&db, search("kaboom")),
        ["e3"],
        "step errors are indexed"
    );
    assert_eq!(ids(&db, search("nothing-like-this")), Vec::<String>::new());
    assert_eq!(ids(&db, search("   ")).len(), 4, "blank text is no filter");
    assert!(ids(&db, search("\"--")).is_empty(), "only punctuation");

    // Text combines with the other filters and with paging.
    assert_eq!(
        ids(
            &db,
            ExecutionQuery {
                status: Some(ExecutionStatus::Success),
                ..search("backup")
            }
        ),
        ["e1"]
    );
    assert_eq!(
        ids(
            &db,
            ExecutionQuery {
                limit: Some(1),
                ..search("resize")
            }
        ),
        ["e4"]
    );
    assert_eq!(
        ids(
            &db,
            ExecutionQuery {
                limit: Some(1),
                before: Some("e4".into()),
                ..search("resize")
            }
        ),
        ["e2"]
    );
}

#[test]
fn history_stats_count_and_measure() {
    let mut db = Db::open_in_memory().expect("opens");
    let empty = db.history_stats().expect("stats");
    assert_eq!(empty.execution_count, 0);
    assert_eq!(empty.oldest_started_at, None);
    assert!(empty.database_bytes > 0);

    db.apply_events(&simple_run("e1", "a", 5_000))
        .expect("records");
    db.apply_events(&simple_run("e2", "a", 3_000))
        .expect("records");
    let stats = db.history_stats().expect("stats");
    assert_eq!(stats.execution_count, 2);
    assert_eq!(stats.oldest_started_at, Some(3_000));
    assert!(stats.database_bytes >= empty.database_bytes);
}

/// Waits (up to five seconds) until `check` holds.
async fn eventually(store: &Store, check: impl Fn(&Db) -> bool + Send + Clone + 'static) {
    for _ in 0..500 {
        let check = check.clone();
        if store.call(move |db| Ok(check(db))).await.expect("queries") {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("the condition never became true");
}

#[test]
fn the_pruner_runs_at_start_and_again_with_the_current_policy() {
    let runtime = das_core::build_runtime().expect("runtime builds");
    let store = Store::open_in_memory().expect("opens");
    store
        .call_blocking(|db| {
            db.apply_events(&simple_run("ancient", "a", now_ms() - 40 * DAY))?;
            db.apply_events(&simple_run("last-week", "a", now_ms() - 7 * DAY))?;
            db.apply_events(&simple_run("today", "a", now_ms()))
        })
        .expect("records");

    runtime.block_on(async {
        let pruner = spawn_pruner_every(runtime.handle(), store.clone(), Duration::from_millis(20));
        // First pass: the default policy keeps 30 days.
        eventually(&store, |db| {
            db.get_execution("ancient").expect("reads").is_none()
        })
        .await;
        assert!(
            store
                .call(|db| db.get_execution("last-week"))
                .await
                .expect("reads")
                .is_some()
        );

        // A changed policy is picked up by a later pass without restarting anything.
        store
            .call(|db| {
                db.set_retention_policy(&RetentionPolicy {
                    max_age_days: Some(3),
                    ..RetentionPolicy::KEEP_ALL
                })
            })
            .await
            .expect("stores");
        eventually(&store, |db| {
            db.get_execution("last-week").expect("reads").is_none()
        })
        .await;
        assert!(
            store
                .call(|db| db.get_execution("today"))
                .await
                .expect("reads")
                .is_some()
        );
        pruner.abort();
    });
}

#[test]
fn the_recorder_applies_a_changed_per_workflow_limit() {
    let runtime = das_core::build_runtime().expect("runtime builds");
    let store = Store::open_in_memory().expect("opens");
    let recorder = HistoryRecorder::spawn(
        runtime.handle(),
        store.clone(),
        RetentionPolicy::KEEP_ALL,
        None,
    );
    let count = |store: &Store| {
        store
            .call_blocking(|db| Ok(db.list_executions(&ExecutionQuery::default())?.len()))
            .expect("counts")
    };

    runtime.block_on(async {
        for i in 0..4 {
            for event in simple_run(&format!("e{i}"), "a", 1_000 + i) {
                recorder.emit(event);
            }
        }
        recorder.flush().await;
    });
    assert_eq!(
        count(&store),
        4,
        "nothing is pruned while everything is kept"
    );

    recorder.set_retention(RetentionPolicy {
        max_per_workflow: Some(2),
        ..RetentionPolicy::KEEP_ALL
    });
    runtime.block_on(async {
        for event in simple_run("e4", "a", 2_000) {
            recorder.emit(event);
        }
        recorder.flush().await;
    });
    assert_eq!(count(&store), 2);
}
