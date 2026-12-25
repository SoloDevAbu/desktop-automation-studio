//! SQLite persistence: schema, migrations, workflows, execution history and FTS5 search.
//!
//! - [`Db`] is the repository: blocking methods over one connection.
//! - [`Store`] is the handle the rest of the application holds. It is cheap to clone and runs
//!   repository calls on tokio's blocking pool, so database work never stalls the async runtime:
//!
//!   ```no_run
//!   # async fn demo(store: das_store::Store) -> das_store::Result<()> {
//!   let workflows = store.call(|db| db.list_workflows()).await?;
//!   # Ok(()) }
//!   ```
//! - [`HistoryRecorder`] is the [`das_core::EventSink`] that writes execution history.
//!
//! The database runs in WAL mode with bundled SQLite. History is bounded: node outputs are
//! size-capped and [`RetentionPolicy`] prunes old executions.

use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard};

mod db;
mod error;
mod migrations;
mod pruner;
mod recorder;
mod types;

pub use db::{DEFAULT_MAX_OUTPUT_BYTES, Db};
pub use error::{Result, StoreError};
pub use pruner::{PRUNE_INTERVAL, spawn_pruner, spawn_pruner_every};
pub use recorder::HistoryRecorder;
pub use types::{
    ExecutionDetail, ExecutionQuery, ExecutionSummary, HistoryStats, RetentionPolicy,
    SearchResults, WorkflowSummary,
};

/// File name of the database inside the application data directory.
pub const DATABASE_FILE: &str = "automation.sqlite3";

/// A shareable handle to the database.
#[derive(Clone)]
pub struct Store {
    db: Arc<Mutex<Db>>,
}

impl Store {
    /// Opens (creating and migrating if needed) the database at `path`. Blocking: call it during
    /// startup or from `spawn_blocking`.
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        Db::open(path).map(Self::from_db)
    }

    /// Opens a private in-memory database. Used by tests.
    pub fn open_in_memory() -> Result<Self> {
        Db::open_in_memory().map(Self::from_db)
    }

    fn from_db(db: Db) -> Self {
        Self {
            db: Arc::new(Mutex::new(db)),
        }
    }

    fn lock(&self) -> MutexGuard<'_, Db> {
        // A panic inside a query leaves no partial state behind (transactions roll back on
        // drop), so a poisoned lock is safe to keep using.
        self.db
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Runs `f` against the database on the blocking thread pool. Must be called from within a
    /// tokio runtime.
    pub async fn call<R, F>(&self, f: F) -> Result<R>
    where
        F: FnOnce(&mut Db) -> Result<R> + Send + 'static,
        R: Send + 'static,
    {
        let store = self.clone();
        tokio::task::spawn_blocking(move || f(&mut store.lock()))
            .await
            .map_err(|err| StoreError::Task(err.to_string()))?
    }

    /// Runs `f` against the database on the current thread. For startup code and tests; never
    /// call it from async code.
    pub fn call_blocking<R>(&self, f: impl FnOnce(&mut Db) -> Result<R>) -> Result<R> {
        f(&mut self.lock())
    }
}
