//! Incremental, allocation-free volatility estimator for irregularly spaced
//! book snapshots.
//!
//! **Return.** `rᵢ = ln(Pᵢ / Pᵢ₋₁)` of the exact midpoint between two
//! consecutive accepted observations of one market data generation,
//! computed as `ln_1p((Pᵢ − Pᵢ₋₁) / Pᵢ₋₁)` (deterministic, accurate for small
//! moves).
//!
//! **Variance rate.** A time-decayed ratio of realized variance to elapsed
//! time:
//!
//! ```text
//! Sₙ = e^(−Δtₙ/τ)·Sₙ₋₁ + rₙ²        Tₙ = e^(−Δtₙ/τ)·Tₙ₋₁ + Δtₙ
//! σ²  = Sₙ / Tₙ                      (return variance per second)
//! ```
//!
//! with `Δt` in seconds of monotonic receipt time and `τ = half_life / ln 2`.
//! For a Brownian log price, `E[r²] = σ²·Δt` whatever the spacing, so the
//! ratio is unbiased for irregular intervals and gives each return a weight
//! proportional to the time it covers: a short interval with a large move
//! cannot dominate, as it would with `r²/Δt`. A common decay factor cancels in
//! the ratio, so the estimate does not decay between observations; staleness
//! is a separate, explicit state. Units: `σ²` is per second (dimensionless
//! return variance over one second), `σ` per square-root second; over a
//! horizon `h` seconds the return standard deviation is `σ·√h`.
//!
//! **Discontinuities reset the estimator** (decision of ADR 0011): a new
//! generation (reconnection: the prices on either side are not contiguous),
//! a gap of at least `max_gap` (a return over an unobserved period of unknown
//! content), and a non-finite or implausible return (`|r| > max_abs_return`)
//! clear the sums and restart the warm-up from the new observation. The
//! estimate is then unavailable, never zero, until `min_samples` returns
//! covering `min_elapsed` have been observed again.
//!
//! **Other inputs.** A repeated sequence is a duplicate (ignored). An older
//! sequence or an earlier receipt time is refused without effect. A newer
//! sequence at the same receipt time is coalesced: the anchor price and time
//! are kept, so the move is measured at the next observation instead of over
//! zero time. Unchanged prices are genuine zero returns.

use super::detmath;
use crate::MonotonicNanos;
use mm_domain::MidPrice;
use std::num::NonZeroU64;
use std::time::Duration;

/// Estimator configuration. Validated by [`VolatilityConfig::check`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct VolatilityConfig {
    /// Time for a return's weight to halve.
    pub half_life: Duration,
    /// Returns required before an estimate is available.
    pub min_samples: u32,
    /// Observed time (sum of return intervals since the last reset)
    /// required before an estimate is available.
    pub min_elapsed: Duration,
    /// An interval of at least this between observations is a
    /// discontinuity (reset).
    pub max_gap: Duration,
    /// An estimate whose last observation is at least this old is stale.
    pub max_staleness: Duration,
    /// A larger absolute log return is treated as invalid (reset).
    pub max_abs_return: f64,
}

/// Why a volatility configuration is refused.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum VolatilityConfigError {
    HalfLife,
    MinSamples,
    MaxGap,
    MaxStaleness,
    MaxAbsReturn,
}

impl VolatilityConfig {
    pub fn check(&self) -> Result<(), VolatilityConfigError> {
        use VolatilityConfigError as E;
        let nanos = |d: Duration| u64::try_from(d.as_nanos()).ok();
        if self.half_life.is_zero() || nanos(self.half_life).is_none() {
            return Err(E::HalfLife);
        }
        if self.min_samples == 0 {
            return Err(E::MinSamples);
        }
        if self.max_gap.is_zero() || nanos(self.max_gap).is_none() {
            return Err(E::MaxGap);
        }
        if self.max_staleness.is_zero() || nanos(self.max_staleness).is_none() {
            return Err(E::MaxStaleness);
        }
        if !(self.max_abs_return.is_finite() && self.max_abs_return > 0.0) {
            return Err(E::MaxAbsReturn);
        }
        Ok(())
    }
}

/// One observation: the exact midpoint of an accepted, quotable snapshot.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PriceObservation {
    pub generation: NonZeroU64,
    pub sequence: NonZeroU64,
    pub received_at: MonotonicNanos,
    pub mid: MidPrice,
}

/// Why the estimator restarted.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ResetReason {
    GenerationChanged,
    Gap,
    InvalidReturn,
    NonFiniteState,
}

impl ResetReason {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::GenerationChanged => "generation_changed",
            Self::Gap => "gap",
            Self::InvalidReturn => "invalid_return",
            Self::NonFiniteState => "non_finite_state",
        }
    }
}

/// What one observation did.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ObservationOutcome {
    /// The first observation (or the first after a reset): an anchor.
    Started,
    /// A return was accumulated.
    Updated { log_return: f64 },
    /// The same sequence again: nothing changed.
    Duplicate,
    /// A newer sequence at the anchor's receipt time: anchor kept.
    Coalesced,
    /// Older generation, older sequence or earlier time: refused, nothing
    /// changed.
    Refused(ObservationRefusal),
    /// A discontinuity: state cleared, this observation is the new anchor.
    Reset(ResetReason),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ObservationRefusal {
    GenerationRegression,
    SequenceRegression,
    TimeRegression,
}

/// Why no estimate is available.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Unavailable {
    NoObservation,
    /// `now` precedes the last observation.
    ClockFault,
}

/// A usable estimate.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct VolatilityEstimate {
    /// Return variance per second.
    pub variance_rate: f64,
    pub samples: u32,
    pub last_observation: MonotonicNanos,
}

impl VolatilityEstimate {
    /// Return standard deviation per square-root second.
    pub fn volatility(&self) -> f64 {
        self.variance_rate.sqrt()
    }
}

/// Readiness and freshness of the estimator at a given time.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum VolatilityState {
    Unavailable(Unavailable),
    /// Fewer than the required returns or observed time since the last
    /// reset.
    Warming {
        samples: u32,
        elapsed: Duration,
    },
    /// The last observation is too old.
    Stale {
        age: Duration,
    },
    Ready(VolatilityEstimate),
}

impl VolatilityState {
    pub const fn estimate(&self) -> Option<VolatilityEstimate> {
        match self {
            Self::Ready(estimate) => Some(*estimate),
            _ => None,
        }
    }

    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Unavailable(Unavailable::NoObservation) => "unavailable",
            Self::Unavailable(Unavailable::ClockFault) => "clock_fault",
            Self::Warming { .. } => "warming",
            Self::Stale { .. } => "stale",
            Self::Ready(_) => "ready",
        }
    }
}

/// Counters of estimator activity; they saturate.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct VolatilityCounters {
    pub updates: u64,
    pub duplicates: u64,
    pub coalesced: u64,
    pub refused: u64,
    pub resets: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Anchor {
    generation: NonZeroU64,
    sequence: NonZeroU64,
    received_at: MonotonicNanos,
    twice_mid: u128,
}

/// The estimator. About 100 bytes, no heap.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct VolatilityEstimator {
    config: VolatilityConfig,
    /// `ln 2 / half_life`, per nanosecond (precomputed).
    decay_per_nano: f64,
    anchor: Option<Anchor>,
    squared_returns: f64,
    seconds: f64,
    samples: u32,
    elapsed_nanos: u64,
    counters: VolatilityCounters,
}

const NANOS_PER_SECOND: f64 = 1e9;

impl VolatilityEstimator {
    pub fn new(config: VolatilityConfig) -> Result<Self, VolatilityConfigError> {
        config.check()?;
        Ok(Self {
            config,
            decay_per_nano: std::f64::consts::LN_2 / config.half_life.as_nanos() as f64,
            anchor: None,
            squared_returns: 0.0,
            seconds: 0.0,
            samples: 0,
            elapsed_nanos: 0,
            counters: VolatilityCounters::default(),
        })
    }

    pub const fn config(&self) -> &VolatilityConfig {
        &self.config
    }

    pub const fn counters(&self) -> VolatilityCounters {
        self.counters
    }

    pub const fn samples(&self) -> u32 {
        self.samples
    }

    fn restart(&mut self, observation: &PriceObservation) {
        self.anchor = Some(Anchor {
            generation: observation.generation,
            sequence: observation.sequence,
            received_at: observation.received_at,
            twice_mid: observation.mid.twice_atoms(),
        });
        self.squared_returns = 0.0;
        self.seconds = 0.0;
        self.samples = 0;
        self.elapsed_nanos = 0;
    }

    fn reset(&mut self, observation: &PriceObservation, reason: ResetReason) -> ObservationOutcome {
        self.counters.resets = self.counters.resets.saturating_add(1);
        self.restart(observation);
        ObservationOutcome::Reset(reason)
    }

    /// Applies one observation. O(1), no allocation.
    pub fn observe(&mut self, observation: &PriceObservation) -> ObservationOutcome {
        let Some(anchor) = self.anchor else {
            self.restart(observation);
            return ObservationOutcome::Started;
        };
        let refuse = |this: &mut Self, why| {
            this.counters.refused = this.counters.refused.saturating_add(1);
            ObservationOutcome::Refused(why)
        };
        if observation.generation < anchor.generation {
            return refuse(self, ObservationRefusal::GenerationRegression);
        }
        if observation.generation > anchor.generation {
            return self.reset(observation, ResetReason::GenerationChanged);
        }
        if observation.sequence == anchor.sequence {
            self.counters.duplicates = self.counters.duplicates.saturating_add(1);
            return ObservationOutcome::Duplicate;
        }
        if observation.sequence < anchor.sequence {
            return refuse(self, ObservationRefusal::SequenceRegression);
        }
        let Some(interval) = observation
            .received_at
            .checked_duration_since(anchor.received_at)
        else {
            return refuse(self, ObservationRefusal::TimeRegression);
        };
        if interval.is_zero() {
            // Keep the anchor price and time; remember the sequence so the
            // coalesced snapshot is not mistaken for a later one.
            self.anchor = Some(Anchor {
                sequence: observation.sequence,
                ..anchor
            });
            self.counters.coalesced = self.counters.coalesced.saturating_add(1);
            return ObservationOutcome::Coalesced;
        }
        if interval >= self.config.max_gap {
            return self.reset(observation, ResetReason::Gap);
        }
        // Both midpoints are positive and below 2^65 (twice atoms): the
        // difference is exact in i128 and converted with one rounding.
        let difference = observation.mid.twice_atoms() as i128 - anchor.twice_mid as i128;
        let ratio = difference as f64 / anchor.twice_mid as f64;
        let log_return = detmath::ln_1p(ratio);
        if !log_return.is_finite() || log_return.abs() > self.config.max_abs_return {
            return self.reset(observation, ResetReason::InvalidReturn);
        }
        // interval < max_gap ≤ u64::MAX nanoseconds (checked by the config).
        let nanos = interval.as_nanos() as u64;
        let decay = detmath::exp(-(nanos as f64) * self.decay_per_nano);
        let squared_returns = decay * self.squared_returns + log_return * log_return;
        let seconds = decay * self.seconds + nanos as f64 / NANOS_PER_SECOND;
        if !(squared_returns.is_finite() && seconds.is_finite() && seconds > 0.0) {
            return self.reset(observation, ResetReason::NonFiniteState);
        }
        self.squared_returns = squared_returns;
        self.seconds = seconds;
        self.samples = self.samples.saturating_add(1);
        self.elapsed_nanos = self.elapsed_nanos.saturating_add(nanos);
        self.anchor = Some(Anchor {
            generation: observation.generation,
            sequence: observation.sequence,
            received_at: observation.received_at,
            twice_mid: observation.mid.twice_atoms(),
        });
        self.counters.updates = self.counters.updates.saturating_add(1);
        ObservationOutcome::Updated { log_return }
    }

    /// Readiness and freshness at `now`. O(1), pure.
    pub fn state(&self, now: MonotonicNanos) -> VolatilityState {
        let Some(anchor) = self.anchor else {
            return VolatilityState::Unavailable(Unavailable::NoObservation);
        };
        let Some(age) = now.checked_duration_since(anchor.received_at) else {
            return VolatilityState::Unavailable(Unavailable::ClockFault);
        };
        if age >= self.config.max_staleness {
            return VolatilityState::Stale { age };
        }
        let elapsed = Duration::from_nanos(self.elapsed_nanos);
        if self.samples < self.config.min_samples || elapsed < self.config.min_elapsed {
            return VolatilityState::Warming {
                samples: self.samples,
                elapsed,
            };
        }
        // samples ≥ 1 implies seconds > 0 (checked on update).
        VolatilityState::Ready(VolatilityEstimate {
            variance_rate: self.squared_returns / self.seconds,
            samples: self.samples,
            last_observation: anchor.received_at,
        })
    }

    /// Raw decayed sums (squared returns, seconds), for diagnostics and the
    /// independent oracle.
    pub const fn sums(&self) -> (f64, f64) {
        (self.squared_returns, self.seconds)
    }
}
