//! Applies the history retention policy in the background.

use std::time::Duration;

use tokio::runtime::Handle;
use tokio::task::JoinHandle;

use crate::Store;

/// How often the whole history is pruned while the application runs.
pub const PRUNE_INTERVAL: Duration = Duration::from_secs(6 * 60 * 60);

/// Prunes history once right away and then every [`PRUNE_INTERVAL`].
///
/// The policy is read from the settings before each pass, so a change takes effect at the next
/// one. Between passes the task sleeps on a timer: no polling, no idle CPU. The age and total
/// limits are applied here; the per-workflow limit is also applied by the
/// [`crate::HistoryRecorder`] whenever an execution finishes.
pub fn spawn_pruner(handle: &Handle, store: Store) -> JoinHandle<()> {
    spawn_pruner_every(handle, store, PRUNE_INTERVAL)
}

/// [`spawn_pruner`] with a custom pause between passes.
pub fn spawn_pruner_every(handle: &Handle, store: Store, interval: Duration) -> JoinHandle<()> {
    handle.spawn(async move {
        loop {
            let pruned = store
                .call(|db| {
                    let policy = db.retention_policy()?;
                    db.prune(&policy)
                })
                .await;
            if let Err(err) = pruned {
                // Best effort, like recording: try again at the next pass.
                eprintln!("das-store: could not prune execution history: {err}");
            }
            tokio::time::sleep(interval).await;
        }
    })
}
