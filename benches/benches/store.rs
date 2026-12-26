//! Store hot paths on a real database file (WAL, the same pragmas as the application):
//! recording a run, history list and full-text search over 10,000 executions, workflow save/load.

use std::hint::black_box;
use std::time::Duration;

use criterion::{BatchSize, Criterion, criterion_group, criterion_main};
use das_benches::{chain_workflow, execution_events};
use das_store::{Db, ExecutionQuery};

const HISTORY_SIZE: usize = 10_000;
const NODES_PER_SEEDED_RUN: usize = 5;

fn record_run(c: &mut Criterion) {
    let dir = tempfile::tempdir().unwrap();
    let mut db = Db::open(dir.path().join("record.sqlite3")).unwrap();
    let mut next = 0usize;

    let mut group = c.benchmark_group("store");
    // One transaction per run: what the recorder does when a short run's events arrive together.
    group.bench_function("record_run_50_node_records", |b| {
        b.iter_batched(
            || {
                next += 1;
                execution_events(next, 50, 1_700_000_000_000 + next as i64 * 1000)
            },
            |events| db.apply_events(&events).unwrap(),
            BatchSize::SmallInput,
        )
    });
    group.finish();
}

fn history(c: &mut Criterion) {
    let dir = tempfile::tempdir().unwrap();
    let mut db = Db::open(dir.path().join("history.sqlite3")).unwrap();
    for chunk in (0..HISTORY_SIZE).collect::<Vec<_>>().chunks(500) {
        let events: Vec<_> = chunk
            .iter()
            .flat_map(|&n| {
                execution_events(
                    n,
                    NODES_PER_SEEDED_RUN,
                    1_700_000_000_000 + n as i64 * 60_000,
                )
            })
            .collect();
        db.apply_events(&events).unwrap();
    }
    assert_eq!(
        db.history_stats().unwrap().execution_count,
        HISTORY_SIZE as u64
    );

    let first_page = ExecutionQuery {
        limit: Some(50),
        ..Default::default()
    };
    let one_workflow = ExecutionQuery {
        workflow_id: Some("wf-3".into()),
        limit: Some(50),
        ..Default::default()
    };
    let searched = ExecutionQuery {
        search: Some("backup success".into()),
        limit: Some(50),
        ..Default::default()
    };
    let rare = ExecutionQuery {
        search: Some("denied uptime".into()),
        limit: Some(50),
        ..Default::default()
    };
    assert_eq!(db.list_executions(&first_page).unwrap().len(), 50);
    assert_eq!(db.list_executions(&searched).unwrap().len(), 50);
    assert!(!db.list_executions(&rare).unwrap().is_empty());
    let middle = format!("exec-{:06}", HISTORY_SIZE / 2);
    assert_eq!(
        db.get_execution(&middle).unwrap().unwrap().nodes.len(),
        NODES_PER_SEEDED_RUN
    );

    let mut group = c.benchmark_group("history_10k");
    group.bench_function("list_first_page_50", |b| {
        b.iter(|| db.list_executions(black_box(&first_page)).unwrap())
    });
    group.bench_function("list_one_workflow_50", |b| {
        b.iter(|| db.list_executions(black_box(&one_workflow)).unwrap())
    });
    group.bench_function("list_full_text_2_words", |b| {
        b.iter(|| db.list_executions(black_box(&searched)).unwrap())
    });
    group.bench_function("list_full_text_error_text", |b| {
        b.iter(|| db.list_executions(black_box(&rare)).unwrap())
    });
    group.bench_function("global_search", |b| {
        b.iter(|| db.search(black_box("resize"), 50).unwrap())
    });
    group.bench_function("get_execution_detail", |b| {
        b.iter(|| db.get_execution(black_box(&middle)).unwrap())
    });
    group.bench_function("history_stats", |b| b.iter(|| db.history_stats().unwrap()));
    group.finish();
}

fn workflows(c: &mut Criterion) {
    let dir = tempfile::tempdir().unwrap();
    let mut db = Db::open(dir.path().join("workflows.sqlite3")).unwrap();
    // A realistic list around the one being measured.
    for n in 0..100 {
        db.save_workflow(&chain_workflow(&format!("other-{n}"), 8))
            .unwrap();
    }
    let workflow = chain_workflow("bench", 50);
    db.save_workflow(&workflow).unwrap();

    let mut group = c.benchmark_group("workflows");
    group.bench_function("save_50_nodes", |b| {
        b.iter(|| db.save_workflow(black_box(&workflow)).unwrap())
    });
    group.bench_function("load_50_nodes", |b| {
        b.iter(|| db.get_workflow(black_box("bench")).unwrap().unwrap())
    });
    group.bench_function("list_101_workflows", |b| {
        b.iter(|| db.list_workflows().unwrap())
    });
    group.finish();
}

criterion_group! {
    name = benches;
    config = Criterion::default().measurement_time(Duration::from_secs(4)).warm_up_time(Duration::from_secs(1));
    targets = record_run, history, workflows
}
criterion_main!(benches);
