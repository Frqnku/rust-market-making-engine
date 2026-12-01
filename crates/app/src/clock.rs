//! The session monotonic timeline shared by the source and the consumer.

use mm_engine::{Clock, MonotonicNanos};
use tokio::time::Instant;

/// Nanoseconds since the session started. It follows the runtime timer, so
/// deadlines and timestamps share one timeline, including under paused time.
#[derive(Clone, Copy, Debug)]
pub struct SessionClock {
    epoch: Instant,
}

impl SessionClock {
    pub fn start() -> Self {
        Self {
            epoch: Instant::now(),
        }
    }
}

impl Clock for SessionClock {
    fn now(&self) -> MonotonicNanos {
        // Saturation needs a session of about 584 years. Every comparison then
        // reads as expired.
        let nanos = u64::try_from(self.epoch.elapsed().as_nanos()).unwrap_or(u64::MAX);
        MonotonicNanos::new(nanos)
    }
}
