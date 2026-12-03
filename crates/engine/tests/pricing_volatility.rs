//! Lot 05: the volatility estimator against an independent direct
//! computation, warm-up, irregular intervals and every discontinuity rule.

mod pricing_support;

use mm_domain::{MidPrice, Price};
use mm_engine::MonotonicNanos;
use mm_engine::pricing::volatility::{
    ObservationOutcome, ObservationRefusal, PriceObservation, ResetReason, Unavailable,
    VolatilityConfig, VolatilityEstimator, VolatilityState,
};
use pricing_support::*;
use std::num::NonZeroU64;
use std::time::Duration;

fn observation(generation: u64, sequence: u64, nanos: u64, twice_mid: u64) -> PriceObservation {
    // A midpoint with exactly the requested numerator over 2.
    let (bid, ask) = if twice_mid % 2 == 1 {
        (twice_mid / 2, twice_mid / 2 + 1)
    } else {
        (twice_mid / 2 - 1, twice_mid / 2 + 1)
    };
    PriceObservation {
        generation: NonZeroU64::new(generation).expect("nonzero"),
        sequence: NonZeroU64::new(sequence).expect("nonzero"),
        received_at: MonotonicNanos::new(nanos),
        mid: MidPrice::between(
            Price::from_atoms(bid).expect("positive"),
            Price::from_atoms(ask).expect("positive"),
        ),
    }
}

/// Independent reference: the non-recursive definition
/// `Σ wᵢ rᵢ² / Σ wᵢ Δtᵢ`, `wᵢ = exp(−(tₙ − tᵢ)/τ)`, with the standard library
/// `ln` and `exp`.
fn reference(points: &[(u64, f64)], half_life: f64) -> f64 {
    let tau = half_life / std::f64::consts::LN_2;
    let last = points.last().expect("points").0 as f64 / 1e9;
    let (mut s, mut t) = (0.0, 0.0);
    for pair in points.windows(2) {
        let (t0, p0) = (pair[0].0 as f64 / 1e9, pair[0].1);
        let (t1, p1) = (pair[1].0 as f64 / 1e9, pair[1].1);
        let w = (-(last - t1) / tau).exp();
        let r = (p1 / p0).ln();
        s += w * r * r;
        t += w * (t1 - t0);
    }
    s / t
}

fn estimator() -> VolatilityEstimator {
    VolatilityEstimator::new(volatility_config()).expect("valid")
}

#[test]
fn constant_prices_measure_zero_volatility_once_warm() {
    let mut v = estimator();
    for i in 0..10_u64 {
        v.observe(&observation(1, i + 1, i * SECOND, 194_000 * USD + 1));
    }
    match v.state(MonotonicNanos::new(9 * SECOND)) {
        VolatilityState::Ready(estimate) => {
            assert_eq!(estimate.variance_rate, 0.0);
            assert_eq!(estimate.samples, 9);
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn known_irregular_sequences_match_the_direct_definition() {
    let mut rng = Rng(42);
    for _ in 0..200 {
        let mut v = estimator();
        let mut points = Vec::new();
        let mut time = 0;
        let mut twice = 194_000 * USD;
        for sequence in 1..=60 {
            v.observe(&observation(1, sequence, time, twice));
            points.push((time, twice as f64 / 2.0));
            // Irregular spacing from 50 ms to 9 s, moves up to ±20 USD.
            time += 50_000_000 + rng.below(9 * SECOND);
            let step = rng.below(40 * USD);
            twice = twice + step - 20 * USD;
        }
        let estimate = v
            .state(MonotonicNanos::new(points.last().expect("points").0))
            .estimate()
            .expect("ready");
        let expected = reference(&points, 60.0);
        let relative = (estimate.variance_rate - expected).abs() / expected;
        assert!(relative < 1e-12, "{} vs {expected}", estimate.variance_rate);
    }
}

#[test]
fn warm_up_needs_samples_and_observed_time() {
    let mut v = estimator();
    assert_eq!(
        v.state(MonotonicNanos::new(0)),
        VolatilityState::Unavailable(Unavailable::NoObservation)
    );
    assert_eq!(
        v.observe(&observation(1, 1, 0, 194_000 * USD)),
        ObservationOutcome::Started
    );
    // Five returns over 0.5 s: enough samples, not enough time.
    for i in 1..=5_u64 {
        v.observe(&observation(1, i + 1, i * 100_000_000, 194_000 * USD + i));
    }
    assert!(matches!(
        v.state(MonotonicNanos::new(SECOND)),
        VolatilityState::Warming { samples: 5, .. }
    ));
    v.observe(&observation(1, 7, 5 * SECOND, 194_000 * USD));
    assert!(
        v.state(MonotonicNanos::new(5 * SECOND))
            .estimate()
            .is_some()
    );
    // Fewer samples than required, whatever the time.
    let mut v = estimator();
    v.observe(&observation(1, 1, 0, 194_000 * USD));
    v.observe(&observation(1, 2, 20 * SECOND, 194_000 * USD));
    assert!(matches!(
        v.state(MonotonicNanos::new(20 * SECOND)),
        VolatilityState::Warming { samples: 1, .. }
    ));
}

fn warm() -> VolatilityEstimator {
    let mut v = estimator();
    for i in 0..10_u64 {
        v.observe(&observation(
            1,
            i + 1,
            i * SECOND,
            194_000 * USD + (i % 3) * USD,
        ));
    }
    assert!(
        v.state(MonotonicNanos::new(9 * SECOND))
            .estimate()
            .is_some()
    );
    v
}

#[test]
fn duplicates_equal_times_and_regressions_change_nothing_or_are_coalesced() {
    let mut v = warm();
    let before = v;
    // Same sequence: duplicate.
    assert_eq!(
        v.observe(&observation(1, 10, 9 * SECOND, 194_000 * USD)),
        ObservationOutcome::Duplicate
    );
    // Older sequence, older generation, earlier time: refused.
    assert_eq!(
        v.observe(&observation(1, 3, 10 * SECOND, 194_000 * USD)),
        ObservationOutcome::Refused(ObservationRefusal::SequenceRegression)
    );
    assert_eq!(
        v.observe(&observation(1, 11, 8 * SECOND, 194_000 * USD)),
        ObservationOutcome::Refused(ObservationRefusal::TimeRegression)
    );
    assert_eq!(
        v.state(MonotonicNanos::new(9 * SECOND)),
        before.state(MonotonicNanos::new(9 * SECOND))
    );
    assert_eq!(v.sums(), before.sums());
    assert_eq!(v.counters().duplicates, 1);
    assert_eq!(v.counters().refused, 2);
    // A newer sequence at the same time keeps the anchor: the move is
    // measured at the next observation.
    assert_eq!(
        v.observe(&observation(1, 11, 9 * SECOND, 194_100 * USD)),
        ObservationOutcome::Coalesced
    );
    assert_eq!(v.sums(), before.sums());
    let anchor_twice = 194_000 * USD; // i = 9: 9 % 3 == 0
    match v.observe(&observation(1, 12, 10 * SECOND, 194_100 * USD)) {
        ObservationOutcome::Updated { log_return } => {
            let expected = (194_100.0 / (anchor_twice as f64 / USD as f64)).ln();
            assert!((log_return - expected).abs() < 1e-15);
        }
        other => panic!("{other:?}"),
    }
    // The coalesced sequence (11) is now in the past.
    assert_eq!(
        v.observe(&observation(1, 11, 11 * SECOND, 194_000 * USD)),
        ObservationOutcome::Refused(ObservationRefusal::SequenceRegression)
    );
}

#[test]
fn discontinuities_reset_and_never_report_zero_volatility() {
    // Long gap.
    let mut v = warm();
    assert_eq!(
        v.observe(&observation(1, 11, 9 * SECOND + 30 * SECOND, 194_000 * USD)),
        ObservationOutcome::Reset(ResetReason::Gap)
    );
    assert!(matches!(
        v.state(MonotonicNanos::new(39 * SECOND)),
        VolatilityState::Warming { samples: 0, .. }
    ));
    // Generation change (reconnection).
    let mut v = warm();
    assert_eq!(
        v.observe(&observation(2, 1, 10 * SECOND, 194_000 * USD)),
        ObservationOutcome::Reset(ResetReason::GenerationChanged)
    );
    assert_eq!(v.samples(), 0);
    assert_eq!(
        v.observe(&observation(1, 50, 11 * SECOND, 194_000 * USD)),
        ObservationOutcome::Refused(ObservationRefusal::GenerationRegression)
    );
    // Implausible return (10 % in one step).
    let mut v = warm();
    assert_eq!(
        v.observe(&observation(1, 11, 10 * SECOND, 213_400 * USD)),
        ObservationOutcome::Reset(ResetReason::InvalidReturn)
    );
    assert_eq!(v.counters().resets, 1);
}

#[test]
fn estimates_go_stale_and_detect_clock_faults() {
    let v = warm();
    assert!(
        v.state(MonotonicNanos::new(23 * SECOND))
            .estimate()
            .is_some()
    );
    assert_eq!(
        v.state(MonotonicNanos::new(24 * SECOND)),
        VolatilityState::Stale {
            age: Duration::from_secs(15)
        }
    );
    assert_eq!(
        v.state(MonotonicNanos::new(8 * SECOND)),
        VolatilityState::Unavailable(Unavailable::ClockFault)
    );
}

#[test]
fn long_runs_stay_finite_and_scale_correctly() {
    // One million updates at 0.5 s with alternating ±1 USD moves: the
    // estimate converges to r²/Δt for the constant |r|.
    let mut v = estimator();
    let mut twice = 194_000 * USD;
    let mut rng = Rng(9);
    for sequence in 1..=1_000_000_u64 {
        v.observe(&observation(1, sequence, sequence * 500_000_000, twice));
        twice = if rng.below(2) == 0 {
            194_000 * USD
        } else {
            194_002 * USD
        };
    }
    let estimate = v
        .state(MonotonicNanos::new(1_000_000 * 500_000_000))
        .estimate()
        .expect("ready");
    assert!(estimate.variance_rate.is_finite() && estimate.variance_rate > 0.0);
    let (s, t) = v.sums();
    assert!(s.is_finite() && t.is_finite() && t > 0.0);
    // Effective window: τ = 60/ln 2 ≈ 86.6 s ⇒ T ≈ τ (geometric sum).
    assert!((t - 60.0 / std::f64::consts::LN_2).abs() < 0.5);
    let r = (194_002.0_f64 / 194_000.0).ln();
    // About half the steps move: σ² ≈ r²/2 per 0.5 s = r² per second.
    assert!((estimate.variance_rate / (r * r) - 1.0).abs() < 0.25);
}

#[test]
fn invalid_configurations_are_refused() {
    let base = volatility_config();
    for config in [
        VolatilityConfig {
            half_life: Duration::ZERO,
            ..base
        },
        VolatilityConfig {
            min_samples: 0,
            ..base
        },
        VolatilityConfig {
            max_gap: Duration::ZERO,
            ..base
        },
        VolatilityConfig {
            max_staleness: Duration::ZERO,
            ..base
        },
        VolatilityConfig {
            max_abs_return: f64::NAN,
            ..base
        },
        VolatilityConfig {
            max_abs_return: 0.0,
            ..base
        },
        VolatilityConfig {
            half_life: Duration::MAX,
            ..base
        },
    ] {
        assert!(VolatilityEstimator::new(config).is_err(), "{config:?}");
    }
}
