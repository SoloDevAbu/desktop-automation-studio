//! Expression/template rendering and running a 50-node workflow of built-in nodes.

use std::hint::black_box;
use std::sync::Arc;

use criterion::{Criterion, criterion_group, criterion_main};
use das_benches::{chain_workflow, payload};
use das_core::expr::{self, Expr, Scope};
use das_core::{Engine, EngineOptions, ExecutionStatus, NodeRegistry, NullSink, TriggerInfo};
use serde_json::json;

fn expressions(c: &mut Criterion) {
    let trigger = payload();
    let vars = json!({ "base": 1, "dry": false, "target": "/data/out" });
    let scope = Scope::new()
        .with("trigger", &trigger)
        .with("input", &trigger)
        .with("vars", &vars);

    let mut group = c.benchmark_group("expr");
    let condition = "input.size > 1024 && !vars.dry && lower(input.extension) == \"jpg\"";
    group.bench_function("parse_and_eval_condition", |b| {
        b.iter(|| expr::evaluate_condition(black_box(condition), &scope).unwrap())
    });
    let parsed = Expr::parse(condition).unwrap();
    group.bench_function("eval_parsed_condition", |b| {
        b.iter(|| parsed.eval(&scope).unwrap())
    });

    let template =
        "{{ vars.target }}/{{ input.stem }}_{{ len(input.files) }}.{{ upper(input.extension) }}";
    group.bench_function("render_template_4_placeholders", |b| {
        b.iter(|| expr::render(black_box(template), &scope).unwrap())
    });
    group.bench_function("render_plain_text", |b| {
        b.iter(|| expr::render(black_box("/data/out/no-placeholders-here.jpg"), &scope).unwrap())
    });
    let config = json!({
        "source": "{{ input.path }}",
        "destination": "{{ vars.target }}/{{ input.name }}",
        "on_conflict": "rename",
        "create_folders": true,
        "headers": { "X-File": "{{ input.name }}", "X-Count": "{{ len(input.files) }}" },
    });
    group.bench_function("render_node_config_5_fields", |b| {
        b.iter(|| expr::render_value(black_box(&config), &scope).unwrap())
    });
    group.finish();
}

fn workflow(c: &mut Criterion) {
    let runtime = das_core::build_runtime().expect("runtime");
    let engine = Engine::new(
        runtime.handle().clone(),
        Arc::new(NodeRegistry::with_builtins()),
        Arc::new(NullSink),
        EngineOptions::default(),
    );
    let workflow = chain_workflow("bench", 50);
    assert!(
        engine.validate(&workflow).is_empty(),
        "{:?}",
        engine.validate(&workflow)
    );
    let report = runtime
        .block_on(engine.run(&workflow, TriggerInfo::manual(payload())))
        .unwrap();
    assert_eq!(
        report.status,
        ExecutionStatus::Success,
        "{:?}",
        report.error
    );

    let mut group = c.benchmark_group("engine");
    group.bench_function("validate_50_nodes", |b| {
        b.iter(|| engine.validate(black_box(&workflow)))
    });
    group.bench_function("run_50_builtin_nodes", |b| {
        b.iter(|| {
            runtime
                .block_on(engine.run(&workflow, TriggerInfo::manual(payload())))
                .unwrap()
        })
    });
    group.finish();
}

criterion_group!(benches, expressions, workflow);
criterion_main!(benches);
