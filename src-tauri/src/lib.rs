//! Thin Tauri shell: window lifecycle now; commands, events, tray and autostart in later phases.
//!
//! Business logic belongs in `crates/*`, which never depend on Tauri.

/// Starts the desktop application and blocks until it exits.
pub fn run() {
    tauri::Builder::default()
        .run(tauri::generate_context!())
        .expect("failed to run Desktop Automation Studio");
}

/// Version of the headless engine this shell was built with.
pub fn engine_version() -> &'static str {
    das_core::VERSION
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shell_links_the_engine() {
        assert_eq!(engine_version(), env!("CARGO_PKG_VERSION"));
    }
}
