//! Workflow model, DAG executor, expressions and node registry.
//!
//! This crate is headless: it must never depend on Tauri, so the engine can be tested with plain
//! `cargo test` and can run in tray mode without a webview.
//!
//! The pieces, in the order a workflow passes through them:
//!
//! - [`Workflow`] is the document the editor saves ([`model`]).
//! - [`NodeRegistry`] holds every node type: a [`Node`] implementation plus the [`NodeMeta`]
//!   schema the UI renders ([`registry`], [`node`], [`meta`]).
//! - [`Engine`] validates a workflow against the registry and runs it, reporting progress as
//!   [`ExecutionEvent`]s to an [`EventSink`] ([`engine`], [`validate`], [`event`]).
//! - Config values are templates in a small expression language ([`expr`]).
//!
//! `docs/NODES.md` explains how to add a node type.

pub mod builtin;
mod cancel;
mod config;
pub mod engine;
pub mod event;
mod executor;
pub mod expr;
pub mod meta;
pub mod model;
pub mod node;
pub mod registry;
pub mod testing;
mod util;
pub mod validate;

pub use async_trait::async_trait;
pub use cancel::CancellationToken;
pub use engine::{
    Engine, EngineError, EngineOptions, ExecutionHandle, ExecutionReport, RunningExecution,
};
pub use event::{
    EventSink, ExecutionEvent, ExecutionStatus, LogEntry, LogLevel, MemorySink, NodeRun,
    NodeStatus, NullSink, TriggerInfo,
};
pub use meta::{
    ConfigField, FieldType, LOOP_DONE_PORT, LOOP_ITEM_PORT, NodeBehavior, NodeCategory, NodeMeta,
    OutputField, PathMode, PortMeta, SelectOption, ShowWhen,
};
pub use model::{
    DEFAULT_INPUT_PORT, DEFAULT_OUTPUT_PORT, Edge, NodeInstance, Position, SCHEMA_VERSION,
    TriggerConfig, Workflow, WorkflowParseError,
};
pub use node::{Node, NodeContext, NodeError, NodeOutput};
pub use registry::{NodeRegistry, RegistryError, TriggerNode};
pub use util::{cap_json, cap_text, new_id, now_ms};
pub use validate::{IssueCode, ValidationIssue};

/// Version of the engine crate, surfaced by the shell for diagnostics.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Number of worker threads of the engine runtime. Automations mostly wait on the OS (files,
/// processes, network), so two workers are plenty and keep idle memory low.
pub const WORKER_THREADS: usize = 2;

/// Builds the async runtime the whole application shares: two worker threads, timers enabled.
///
/// Blocking work (SQLite, heavy file operations) belongs on `spawn_blocking`; those threads are
/// created on demand and exit again after a few seconds of idleness.
pub fn build_runtime() -> std::io::Result<tokio::runtime::Runtime> {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(WORKER_THREADS)
        .max_blocking_threads(8)
        .thread_keep_alive(std::time::Duration::from_secs(5))
        .thread_name("das-worker")
        .enable_time()
        .build()
}

#[cfg(test)]
mod executor_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_matches_manifest() {
        assert_eq!(VERSION, "0.1.0");
    }

    #[test]
    fn runtime_drives_a_future() {
        let runtime = build_runtime().expect("runtime builds");
        let value = runtime.block_on(async {
            let (tx, rx) = tokio::sync::oneshot::channel();
            tx.send(42).expect("receiver alive");
            rx.await.expect("sender alive")
        });
        assert_eq!(value, 42);
    }
}
