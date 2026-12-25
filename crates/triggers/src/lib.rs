//! Workflow triggers (file watch, schedule, hotkey bridge, app launch, manual).
//!
//! Triggers are implemented in Phase 4. They must be event-driven: no polling loops.

/// Version of the engine these triggers are built against.
pub fn engine_version() -> &'static str {
    das_core::VERSION
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_against_core() {
        assert!(!engine_version().is_empty());
    }
}
