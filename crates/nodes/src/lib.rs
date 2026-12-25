//! Action nodes (files, archives, media, app control, HTTP, scripts).
//!
//! Nodes are implemented in Phase 3 against the node trait defined by `das-core`.

/// Version of the engine these nodes are built against.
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
