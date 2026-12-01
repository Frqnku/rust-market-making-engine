//! Capped exponential reconnect delay with jitter.

use crate::config::BackoffPolicy;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Source of reconnect jitter. Tests inject a deterministic one.
pub trait Jitter: Send {
    /// A value in `0..=bound`.
    fn sample(&mut self, bound: u64) -> u64;
}

/// SplitMix64 seeded from the host clock and process ID. It spreads reconnects
/// and has no security role.
#[derive(Debug)]
pub struct RandomJitter(u64);

impl RandomJitter {
    pub fn from_seed(seed: u64) -> Self {
        Self(seed)
    }

    pub fn from_host() -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_nanos() as u64);
        Self(nanos ^ (u64::from(std::process::id()) << 32))
    }
}

impl Jitter for RandomJitter {
    fn sample(&mut self, bound: u64) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut mixed = self.0;
        mixed = (mixed ^ (mixed >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        mixed = (mixed ^ (mixed >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        mixed ^= mixed >> 31;
        // Multiply-shift maps the full word onto the inclusive range.
        ((u128::from(mixed) * (u128::from(bound) + 1)) >> 64) as u64
    }
}

#[derive(Debug)]
pub(crate) struct Backoff {
    policy: BackoffPolicy,
    attempt: u32,
}

impl Backoff {
    pub(crate) fn new(policy: BackoffPolicy) -> Self {
        Self { policy, attempt: 0 }
    }

    pub(crate) fn reset(&mut self) {
        self.attempt = 0;
    }

    /// Draws uniformly from half to one and a half times the exponential
    /// nominal delay, restricted to the policy floor and cap.
    pub(crate) fn next_delay(&mut self, jitter: &mut impl Jitter) -> Duration {
        let BackoffPolicy { min, max, .. } = self.policy;
        let nominal = 2u32
            .checked_pow(self.attempt)
            .and_then(|factor| min.checked_mul(factor))
            .map_or(max, |delay| delay.min(max));
        self.attempt = self.attempt.saturating_add(1);
        let low = (nominal / 2).max(min);
        let high = nominal.saturating_add(nominal / 2).min(max);
        let spread = u64::try_from(high.saturating_sub(low).as_nanos()).unwrap_or(u64::MAX);
        low + Duration::from_nanos(jitter.sample(spread).min(spread))
    }
}

#[cfg(test)]
mod tests {
    use super::{Backoff, Jitter, RandomJitter};
    use crate::config::BackoffPolicy;
    use std::time::Duration;

    struct Low;
    impl Jitter for Low {
        fn sample(&mut self, _: u64) -> u64 {
            0
        }
    }

    struct High;
    impl Jitter for High {
        fn sample(&mut self, bound: u64) -> u64 {
            bound
        }
    }

    fn delays(jitter: &mut impl Jitter, count: usize) -> Vec<u128> {
        let mut backoff = Backoff::new(BackoffPolicy::default());
        (0..count)
            .map(|_| backoff.next_delay(jitter).as_millis())
            .collect()
    }

    #[test]
    fn doubles_between_floor_and_cap_under_deterministic_jitter() {
        assert_eq!(
            delays(&mut Low, 8),
            [1_000, 1_000, 2_000, 4_000, 8_000, 15_000, 15_000, 15_000]
        );
        assert_eq!(
            delays(&mut High, 8),
            [1_500, 3_000, 6_000, 12_000, 24_000, 30_000, 30_000, 30_000]
        );
    }

    #[test]
    fn reset_returns_to_the_floor() {
        let mut backoff = Backoff::new(BackoffPolicy::default());
        for _ in 0..5 {
            backoff.next_delay(&mut Low);
        }
        backoff.reset();
        assert_eq!(backoff.next_delay(&mut Low), Duration::from_secs(1));
    }

    #[test]
    fn large_attempt_counts_stay_capped() {
        let mut backoff = Backoff::new(BackoffPolicy::default());
        for _ in 0..100 {
            let delay = backoff.next_delay(&mut High);
            assert!(delay <= Duration::from_secs(30));
        }
    }

    #[test]
    fn random_jitter_is_bounded_seeded_and_spread() {
        let mut first = RandomJitter::from_seed(7);
        let mut second = RandomJitter::from_seed(7);
        let samples: Vec<_> = (0..1_000).map(|_| first.sample(100)).collect();
        assert!(samples.iter().all(|&value| value <= 100));
        assert!(samples.iter().any(|&value| value < 10));
        assert!(samples.iter().any(|&value| value > 90));
        assert!(samples.iter().all(|&value| value == second.sample(100)));
        assert_eq!(first.sample(0), 0);
        let _ = first.sample(u64::MAX);
    }
}
