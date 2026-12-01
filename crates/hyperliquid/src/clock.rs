//! Local UTC and detection of wall-clock steps.
//!
//! Wall time is used only to bound the age of venue timestamps. Every elapsed
//! time and deadline uses the injected monotonic [`mm_engine::Clock`].

use mm_domain::UnixMillis;
use mm_engine::MonotonicNanos;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub trait WallClock: Send {
    /// Current UTC, or `None` when the host cannot provide it.
    fn unix_millis(&self) -> Option<UnixMillis>;
}

#[derive(Clone, Copy, Debug, Default)]
pub struct SystemWallClock;

impl WallClock for SystemWallClock {
    fn unix_millis(&self) -> Option<UnixMillis> {
        let since_epoch = SystemTime::now().duration_since(UNIX_EPOCH).ok()?;
        u64::try_from(since_epoch.as_millis())
            .ok()
            .map(UnixMillis::new)
    }
}

/// Compares wall and monotonic progress between successive observations, so
/// gradual clock slewing does not accumulate into a false step.
#[derive(Debug)]
pub(crate) struct StepDetector {
    tolerance: Duration,
    previous: Option<(UnixMillis, MonotonicNanos)>,
}

impl StepDetector {
    pub(crate) fn new(tolerance: Duration) -> Self {
        Self {
            tolerance,
            previous: None,
        }
    }

    /// Returns `false` when the clocks diverged beyond the tolerance since the
    /// previous observation. The new sample becomes the reference either way.
    pub(crate) fn observe(&mut self, wall: UnixMillis, now: MonotonicNanos) -> bool {
        let Some((previous_wall, previous_now)) = self.previous.replace((wall, now)) else {
            return true;
        };
        let wall_delta = i128::from(wall.get()) - i128::from(previous_wall.get());
        let monotonic_delta = (i128::from(now.get()) - i128::from(previous_now.get())) / 1_000_000;
        wall_delta.abs_diff(monotonic_delta) <= self.tolerance.as_millis()
    }
}

#[cfg(test)]
mod tests {
    use super::{StepDetector, SystemWallClock, WallClock};
    use mm_domain::UnixMillis;
    use mm_engine::MonotonicNanos;
    use std::time::Duration;

    fn observe(detector: &mut StepDetector, wall_ms: u64, mono_ms: u64) -> bool {
        detector.observe(
            UnixMillis::new(wall_ms),
            MonotonicNanos::new(mono_ms * 1_000_000),
        )
    }

    #[test]
    fn tolerates_consistent_progress_and_bounded_divergence() {
        let mut detector = StepDetector::new(Duration::from_secs(2));
        assert!(observe(&mut detector, 10_000, 0));
        assert!(observe(&mut detector, 15_000, 5_000));
        assert!(observe(&mut detector, 22_000, 10_000));
        // Slow accumulation stays within tolerance between samples.
        assert!(observe(&mut detector, 29_000, 15_000));
    }

    #[test]
    fn detects_steps_in_both_directions_and_rebases() {
        let mut detector = StepDetector::new(Duration::from_secs(2));
        assert!(observe(&mut detector, 10_000, 0));
        assert!(!observe(&mut detector, 12_002, 1));
        assert!(observe(&mut detector, 12_003, 2));
        assert!(!observe(&mut detector, 9_000, 3));
        assert!(observe(&mut detector, 9_001, 4));
    }

    #[test]
    fn host_clock_is_after_the_epoch() {
        assert!(SystemWallClock.unix_millis().is_some());
    }
}
