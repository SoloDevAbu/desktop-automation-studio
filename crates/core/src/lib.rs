//! Workflow model, DAG executor and node registry.
//!
//! This crate is headless: it must never depend on Tauri, so the engine can be tested with plain
//! `cargo test` and can run in tray mode without a webview. The real implementation lands in
//! Phase 1.

/// Version of the engine crate, surfaced by the shell for diagnostics.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Builds the engine's async runtime.
///
/// Phase 0 only proves that the chosen `tokio` feature set compiles on every platform. Phase 1
/// replaces this with the real two-worker runtime described in `docs/PLAN.md`.
pub fn build_runtime() -> std::io::Result<tokio::runtime::Runtime> {
    tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
}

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
