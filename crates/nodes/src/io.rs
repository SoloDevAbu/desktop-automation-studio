//! A small IO-enabled runtime for nodes that talk to processes and sockets.
//!
//! The application runtime (`das_core::build_runtime`) enables timers only, so `tokio::process`
//! and HTTP clients cannot run on it. Rather than keep a second runtime alive forever, this one
//! exists only while a process or HTTP node is running: one extra thread that goes away when the
//! last such node finishes, so the idle footprint stays at zero.

use std::future::Future;
use std::sync::{Arc, Mutex, Weak};

use das_core::{NodeContext, NodeError};
use tokio::runtime::{Builder, Handle, Runtime};
use tokio::task::JoinHandle;

struct IoRuntime(Option<Runtime>);

impl IoRuntime {
    fn handle(&self) -> &Handle {
        self.0
            .as_ref()
            .expect("runtime is present until drop")
            .handle()
    }
}

impl Drop for IoRuntime {
    fn drop(&mut self) {
        // May run on an async worker, where a blocking shutdown is not allowed.
        if let Some(runtime) = self.0.take() {
            runtime.shutdown_background();
        }
    }
}

fn acquire() -> Result<Arc<IoRuntime>, NodeError> {
    static CURRENT: Mutex<Weak<IoRuntime>> = Mutex::new(Weak::new());
    let mut current = CURRENT
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(runtime) = current.upgrade() {
        return Ok(runtime);
    }
    let runtime = Builder::new_multi_thread()
        .worker_threads(1)
        // On Windows every pipe of a child process is served by a blocking thread, so several
        // running programs need several threads each. They exit soon after they fall idle.
        .thread_keep_alive(std::time::Duration::from_secs(2))
        .thread_name("das-io")
        .enable_all()
        .build()
        .map_err(|err| NodeError::new(format!("cannot start the IO runtime: {err}")))?;
    let runtime = Arc::new(IoRuntime(Some(runtime)));
    *current = Arc::downgrade(&runtime);
    Ok(runtime)
}

/// Aborts the task when dropped, so cancelling a node drops the future it spawned (and with it
/// any guard that kills a child process).
struct AbortOnDrop<T>(JoinHandle<T>);

impl<T> Drop for AbortOnDrop<T> {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Runs `future` on the IO runtime and waits for it, returning early (and dropping the future)
/// when the execution is cancelled.
pub(crate) async fn run<T, F>(ctx: &NodeContext<'_>, future: F) -> Result<T, NodeError>
where
    T: Send + 'static,
    F: Future<Output = T> + Send + 'static,
{
    let runtime = acquire()?;
    let mut task = AbortOnDrop(runtime.handle().spawn(future));
    ctx.until_cancelled(&mut task.0)
        .await?
        .map_err(|err| NodeError::new(format!("the step crashed: {err}")))
}
