//! Lock-free diagnostic counters and latency histograms.
//!
//! Values are independent relaxed atomics. A snapshot taken while the source
//! runs is approximate across fields and exact once the source has stopped.

use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use std::time::Duration;

#[derive(Debug, Default)]
pub struct Counter(AtomicU64);

impl Counter {
    pub fn increment(&self) {
        self.0.fetch_add(1, Ordering::Relaxed);
    }

    pub fn add(&self, amount: u64) {
        self.0.fetch_add(amount, Ordering::Relaxed);
    }

    pub fn get(&self) -> u64 {
        self.0.load(Ordering::Relaxed)
    }
}

macro_rules! counters {
    ($($(#[$doc:meta])* $name:ident,)*) => {
        #[derive(Debug, Default)]
        pub struct FeedStats {
            $($(#[$doc])* pub $name: Counter,)*
            /// Receipt of a message to its publication on both queues.
            pub publish_latency: LatencyHistogram,
            /// Local UTC minus venue time of every book for this symbol.
            pub source_age: SignedRange,
        }

        #[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
        pub struct StatsSnapshot {
            $(pub $name: u64,)*
        }

        impl FeedStats {
            pub fn snapshot(&self) -> StatsSnapshot {
                StatsSnapshot {
                    $($name: self.$name.get(),)*
                }
            }
        }
    };
}

counters! {
    /// Text messages received.
    frames_received,
    books_received,
    /// Snapshots published to both queues.
    accepted,
    accepted_one_sided,
    duplicates,
    reordered,
    /// Messages rejected by decoding or validation.
    malformed,
    other_symbol,
    pre_ack_books,
    unrelated_messages,
    venue_errors,
    ack_mismatches,
    profile_mismatches,
    /// Venue timestamps older than the maximum source age.
    source_stale,
    /// Venue timestamps beyond the future tolerance.
    source_future,
    clock_faults,
    /// First-snapshot or accepted-update deadlines that elapsed.
    freshness_expired,
    pings_sent,
    pongs_received,
    unsolicited_pongs,
    control_pings,
    control_pongs,
    connection_attempts,
    reconnects,
    connect_failures,
    subscribe_failures,
    transport_closes,
    heartbeat_timeouts,
    stale_generations,
    invalid_generations,
    market_overflows,
    capture_overflows,
}

/// Smallest and largest signed observation. A negative source age means the
/// venue clock is ahead of the host clock.
#[derive(Debug)]
pub struct SignedRange {
    min: AtomicI64,
    max: AtomicI64,
}

impl Default for SignedRange {
    fn default() -> Self {
        Self {
            min: AtomicI64::new(i64::MAX),
            max: AtomicI64::new(i64::MIN),
        }
    }
}

impl SignedRange {
    pub fn record(&self, value: i64) {
        self.min.fetch_min(value, Ordering::Relaxed);
        self.max.fetch_max(value, Ordering::Relaxed);
    }

    /// `(min, max)`, or `None` before the first observation.
    pub fn get(&self) -> Option<(i64, i64)> {
        let range = (
            self.min.load(Ordering::Relaxed),
            self.max.load(Ordering::Relaxed),
        );
        (range.0 <= range.1).then_some(range)
    }
}

const SUB_BUCKET_BITS: u32 = 3;
const SUB_BUCKETS: u64 = 1 << SUB_BUCKET_BITS;
const BUCKETS: usize = 496;

/// Log-linear histogram of nanoseconds with at most 12.5 % bucket width.
#[derive(Debug)]
pub struct LatencyHistogram {
    buckets: [AtomicU64; BUCKETS],
    max: AtomicU64,
}

/// Percentiles are bucket upper bounds, clamped to the exact maximum.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct LatencySummary {
    pub count: u64,
    pub p50: Duration,
    pub p99: Duration,
    pub max: Duration,
}

impl Default for LatencyHistogram {
    fn default() -> Self {
        Self {
            buckets: std::array::from_fn(|_| AtomicU64::new(0)),
            max: AtomicU64::new(0),
        }
    }
}

fn bucket_index(nanos: u64) -> usize {
    if nanos < SUB_BUCKETS {
        return nanos as usize;
    }
    let exponent = nanos.ilog2();
    let sub = (nanos >> (exponent - SUB_BUCKET_BITS)) - SUB_BUCKETS;
    (u64::from(exponent - SUB_BUCKET_BITS + 1) * SUB_BUCKETS + sub) as usize
}

fn bucket_upper_bound(index: usize) -> u64 {
    let index = index as u64;
    if index < SUB_BUCKETS {
        return index;
    }
    let shift = index / SUB_BUCKETS - 1;
    let lower = (SUB_BUCKETS + index % SUB_BUCKETS) << shift;
    lower + ((1u64 << shift) - 1)
}

impl LatencyHistogram {
    pub fn record(&self, latency: Duration) {
        let nanos = u64::try_from(latency.as_nanos()).unwrap_or(u64::MAX);
        self.buckets[bucket_index(nanos)].fetch_add(1, Ordering::Relaxed);
        self.max.fetch_max(nanos, Ordering::Relaxed);
    }

    pub fn summary(&self) -> LatencySummary {
        let counts: [u64; BUCKETS] =
            std::array::from_fn(|index| self.buckets[index].load(Ordering::Relaxed));
        let count: u64 = counts.iter().sum();
        let max = self.max.load(Ordering::Relaxed);
        let quantile = |per_mille: u64| {
            let rank = (u128::from(count) * u128::from(per_mille)).div_ceil(1_000);
            let mut seen = 0u128;
            for (index, &bucket) in counts.iter().enumerate() {
                seen += u128::from(bucket);
                if seen >= rank && bucket > 0 {
                    return Duration::from_nanos(bucket_upper_bound(index).min(max));
                }
            }
            Duration::ZERO
        };
        LatencySummary {
            count,
            p50: quantile(500),
            p99: quantile(990),
            max: Duration::from_nanos(max),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{BUCKETS, FeedStats, LatencyHistogram, bucket_index, bucket_upper_bound};
    use std::time::Duration;

    #[test]
    fn buckets_are_contiguous_and_cover_the_range() {
        for index in 0..BUCKETS {
            let upper = bucket_upper_bound(index);
            assert_eq!(bucket_index(upper), index);
            if index + 1 < BUCKETS {
                assert_eq!(bucket_index(upper + 1), index + 1);
            }
        }
        assert_eq!(bucket_index(u64::MAX), BUCKETS - 1);
        assert_eq!(bucket_upper_bound(BUCKETS - 1), u64::MAX);
    }

    #[test]
    fn summarizes_within_bucket_resolution() {
        let histogram = LatencyHistogram::default();
        assert_eq!(histogram.summary().count, 0);
        assert_eq!(histogram.summary().p99, Duration::ZERO);
        for micros in 1..=1_000 {
            histogram.record(Duration::from_micros(micros));
        }
        let summary = histogram.summary();
        assert_eq!(summary.count, 1_000);
        assert_eq!(summary.max, Duration::from_millis(1));
        for (value, exact) in [(summary.p50, 500), (summary.p99, 990)] {
            let micros = value.as_micros();
            assert!(micros >= exact && micros <= exact * 9 / 8, "{micros}");
        }
    }

    #[test]
    fn signed_range_tracks_both_extremes() {
        let range = super::SignedRange::default();
        assert_eq!(range.get(), None);
        range.record(-350);
        assert_eq!(range.get(), Some((-350, -350)));
        range.record(24);
        range.record(-1);
        assert_eq!(range.get(), Some((-350, 24)));
    }

    #[test]
    fn snapshot_reflects_counters() {
        let stats = FeedStats::default();
        stats.accepted.increment();
        stats.duplicates.add(3);
        let snapshot = stats.snapshot();
        assert_eq!((snapshot.accepted, snapshot.duplicates), (1, 3));
        assert_eq!(snapshot.malformed, 0);
    }
}
