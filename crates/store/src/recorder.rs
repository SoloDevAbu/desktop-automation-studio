//! Records execution events into the history tables without blocking the executor.

use std::sync::Arc;

use das_core::{EventSink, ExecutionEvent};
use tokio::runtime::Handle;
use tokio::sync::{mpsc, oneshot};

use crate::Store;
use crate::types::RetentionPolicy;

enum Message {
    Event(ExecutionEvent),
    Flush(oneshot::Sender<()>),
    Retention(RetentionPolicy),
}

/// An [`EventSink`] that persists events and then forwards them.
///
/// `emit` only pushes onto a channel. A single background task drains the channel, writes each
/// batch of pending events in one transaction on the blocking pool, and then passes the events
/// on to the `downstream` sink (the UI). Forwarding happens after the commit, so by the time a
/// listener sees an event, a query for that execution already reflects it.
///
/// When an execution finishes, the per-workflow limit of the retention policy is applied to that
/// workflow. The task sleeps while there are no events; there is no polling.
pub struct HistoryRecorder {
    sender: mpsc::UnboundedSender<Message>,
}

impl HistoryRecorder {
    /// Starts the writer task on `handle`.
    pub fn spawn(
        handle: &Handle,
        store: Store,
        retention: RetentionPolicy,
        downstream: Option<Arc<dyn EventSink>>,
    ) -> Arc<Self> {
        let (sender, receiver) = mpsc::unbounded_channel();
        handle.spawn(write_loop(receiver, store, retention, downstream));
        Arc::new(Self { sender })
    }

    /// Changes the retention policy applied to executions that finish from now on.
    pub fn set_retention(&self, retention: RetentionPolicy) {
        let _ = self.sender.send(Message::Retention(retention));
    }

    /// Completes once every event emitted before this call has been written and forwarded.
    pub async fn flush(&self) {
        let (done, wait) = oneshot::channel();
        if self.sender.send(Message::Flush(done)).is_ok() {
            let _ = wait.await;
        }
    }
}

impl EventSink for HistoryRecorder {
    fn emit(&self, event: ExecutionEvent) {
        // The receiver only goes away when the runtime shuts down; nothing to record then.
        let _ = self.sender.send(Message::Event(event));
    }
}

async fn write_loop(
    mut receiver: mpsc::UnboundedReceiver<Message>,
    store: Store,
    mut retention: RetentionPolicy,
    downstream: Option<Arc<dyn EventSink>>,
) {
    while let Some(first) = receiver.recv().await {
        let mut events = Vec::new();
        let mut flushes = Vec::new();
        let mut next = Some(first);
        while let Some(message) = next {
            match message {
                Message::Event(event) => events.push(event),
                Message::Flush(done) => flushes.push(done),
                Message::Retention(next) => retention = next,
            }
            // Bound the batch so one transaction never grows without limit.
            next = if events.len() < 512 {
                receiver.try_recv().ok()
            } else {
                None
            };
        }

        if !events.is_empty() {
            let finished: Vec<String> = events
                .iter()
                .filter_map(|event| match event {
                    ExecutionEvent::ExecutionFinished { workflow_id, .. } => {
                        Some(workflow_id.clone())
                    }
                    _ => None,
                })
                .collect();
            let events = Arc::new(events);
            let batch = Arc::clone(&events);
            let written = store
                .call(move |db| {
                    db.apply_events(&batch)?;
                    if let Some(keep) = retention.max_per_workflow {
                        for workflow_id in &finished {
                            db.prune_workflow(workflow_id, keep)?;
                        }
                    }
                    Ok(())
                })
                .await;
            if let Err(err) = written {
                // History is best effort: a full disk must not stop automations from running.
                eprintln!("das-store: could not record execution history: {err}");
            }
            if let Some(downstream) = &downstream {
                for event in events.iter() {
                    downstream.emit(event.clone());
                }
            }
        }
        for done in flushes {
            let _ = done.send(());
        }
    }
}
