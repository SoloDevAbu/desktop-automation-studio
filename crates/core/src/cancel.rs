//! Cooperative cancellation of a running execution.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use tokio::sync::Notify;

/// A cheap, cloneable flag that tells a running execution to stop.
///
/// Nodes that wait (process exit, network, sleep) should race their work against
/// [`CancellationToken::cancelled`] or use [`crate::NodeContext::sleep`]; nodes that loop should
/// check [`CancellationToken::is_cancelled`] between steps. The executor additionally stops
/// awaiting a node as soon as the token fires, so a node's future must be safe to drop.
#[derive(Debug, Clone, Default)]
pub struct CancellationToken {
    inner: Arc<Inner>,
}

#[derive(Debug, Default)]
struct Inner {
    cancelled: AtomicBool,
    notify: Notify,
}

impl CancellationToken {
    pub fn new() -> Self {
        Self::default()
    }

    /// Requests cancellation. Idempotent.
    pub fn cancel(&self) {
        self.inner.cancelled.store(true, Ordering::SeqCst);
        self.inner.notify.notify_waiters();
    }

    pub fn is_cancelled(&self) -> bool {
        self.inner.cancelled.load(Ordering::SeqCst)
    }

    /// Completes once cancellation has been requested.
    pub async fn cancelled(&self) {
        loop {
            let notified = self.inner.notify.notified();
            tokio::pin!(notified);
            // Register before checking the flag so a concurrent `cancel` cannot be missed.
            notified.as_mut().enable();
            if self.is_cancelled() {
                return;
            }
            notified.await;
        }
    }
}

/// Outcome of [`race`].
pub(crate) enum Raced<T> {
    Done(T),
    Cancelled,
}

/// Drives `future` until it completes or `token` is cancelled, whichever comes first.
pub(crate) async fn race<T>(
    token: &CancellationToken,
    future: impl Future<Output = T>,
) -> Raced<T> {
    let cancelled = token.cancelled();
    tokio::pin!(cancelled);
    tokio::pin!(future);
    std::future::poll_fn(|cx| {
        if cancelled.as_mut().poll(cx).is_ready() {
            return std::task::Poll::Ready(Raced::Cancelled);
        }
        future.as_mut().poll(cx).map(Raced::Done)
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn runtime() -> tokio::runtime::Runtime {
        crate::build_runtime().expect("runtime builds")
    }

    #[test]
    fn cancelled_resolves_after_cancel_from_another_task() {
        let rt = runtime();
        let token = CancellationToken::new();
        let waiter = token.clone();
        rt.block_on(async move {
            let handle = tokio::spawn(async move { waiter.cancelled().await });
            tokio::time::sleep(Duration::from_millis(10)).await;
            assert!(!token.is_cancelled());
            token.cancel();
            handle.await.expect("waiter finishes");
            // Already-cancelled tokens resolve immediately.
            token.cancelled().await;
        });
    }

    #[test]
    fn race_prefers_cancellation() {
        let rt = runtime();
        rt.block_on(async {
            let token = CancellationToken::new();
            let done = race(&token, async { 7 }).await;
            assert!(matches!(done, Raced::Done(7)));

            token.cancel();
            let raced = race(&token, tokio::time::sleep(Duration::from_secs(60))).await;
            assert!(matches!(raced, Raced::Cancelled));
        });
    }
}
