//! The two clocks the triggers read.

use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// One reading of both clocks, taken together.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Reading {
    /// Wall-clock time in milliseconds since the Unix epoch. Jumps when the user or the network
    /// sets the clock.
    pub wall_ms: i64,
    /// Monotonic time since an arbitrary start. Never goes back; on Linux and macOS it stands
    /// still while the computer sleeps.
    pub mono: Duration,
}

/// Source of time. Injectable so schedules can be tested without waiting.
pub trait Clock: Send + Sync + 'static {
    fn now(&self) -> Reading;
}

/// The operating system's clocks.
#[derive(Debug)]
pub struct SystemClock {
    start: Instant,
}

impl SystemClock {
    pub fn new() -> Self {
        Self {
            start: Instant::now(),
        }
    }
}

impl Default for SystemClock {
    fn default() -> Self {
        Self::new()
    }
}

impl Clock for SystemClock {
    fn now(&self) -> Reading {
        let wall = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default();
        Reading {
            wall_ms: i64::try_from(wall.as_millis()).unwrap_or(i64::MAX),
            mono: self.start.elapsed(),
        }
    }
}
