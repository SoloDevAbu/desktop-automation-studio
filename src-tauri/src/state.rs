//! Application state: the node registry, the database and the engine, wired together once at
//! startup.

use std::path::Path;
use std::sync::Arc;

use das_core::{Engine, EngineOptions, EventSink, NodeRegistry};
use das_store::{DATABASE_FILE, HistoryRecorder, Store, StoreError};
use tokio::runtime::Handle;

/// Everything the commands need. Managed by Tauri, shared by all windows.
pub struct AppState {
    pub engine: Engine,
    pub store: Store,
    /// Kept so shutdown code can flush pending history writes.
    pub recorder: Arc<HistoryRecorder>,
}

/// Builds the registry of every node type the application knows.
///
/// Crates that provide nodes add one line here: `das_nodes::register(&mut registry);`
pub fn build_registry() -> NodeRegistry {
    let mut registry = NodeRegistry::with_builtins();
    das_nodes::register(&mut registry);
    das_triggers::register(&mut registry);
    registry
}

impl AppState {
    /// Opens the database in `data_dir` and starts the engine on `handle`.
    ///
    /// Execution events flow engine → history recorder → `ui_sink`, so the UI only hears about
    /// things that are already queryable.
    pub fn init(
        data_dir: &Path,
        handle: &Handle,
        ui_sink: Arc<dyn EventSink>,
    ) -> Result<Self, StoreError> {
        std::fs::create_dir_all(data_dir).map_err(|err| {
            StoreError::Invalid(format!("cannot create {}: {err}", data_dir.display()))
        })?;
        let store = Store::open(data_dir.join(DATABASE_FILE))?;
        let retention = store.call_blocking(|db| {
            // Nothing can be running yet: whatever is still marked so was cut short last time.
            db.mark_interrupted()?;
            db.retention_policy()
        })?;
        // Old history is pruned in the background: now, and then a few times a day.
        das_store::spawn_pruner(handle, store.clone());

        let recorder = HistoryRecorder::spawn(handle, store.clone(), retention, Some(ui_sink));
        let engine = Engine::new(
            handle.clone(),
            Arc::new(build_registry()),
            recorder.clone(),
            EngineOptions::default(),
        );
        Ok(Self {
            engine,
            store,
            recorder,
        })
    }
}
