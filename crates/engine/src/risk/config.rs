use crate::orders::{ConfigError, MAX_STORE_CAPACITY};
use crate::{DEFAULT_JOURNAL_MEMORY_BYTES, TradingConfig};
use mm_domain::{CumulativeQuantity, InstrumentConstraints, Notional, Quantity};
use std::num::{NonZeroU32, NonZeroU64};
use std::time::Duration;

/// One token refills per interval. A new session starts with a full burst.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RateLimit {
    pub burst: NonZeroU32,
    pub interval_nanos: NonZeroU64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RequestLimits {
    pub exposure: RateLimit,
    pub placement: RateLimit,
    pub amendment: RateLimit,
    pub cancellation: RateLimit,
    pub emergency: RateLimit,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct LossLimits {
    pub realized: Notional,
    pub marked: Notional,
    pub drawdown: Notional,
}

/// Filled and outstanding position consume this locally estimated margin.
/// Leverage is an integer multiple.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CollateralLimits {
    pub leverage: NonZeroU32,
    pub minimum_available: Notional,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EmergencyPolicy {
    OperatorHalt,
    AnyHaltOrRecovery,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RecoveryPolicy {
    RestartAfterCriticalHalt,
    OperatorMayRestartLossAndFailureLimits,
}

/// Required financial limits have no defaults. Zero directional and loss
/// limits deliberately allow no position and no loss in that dimension.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RiskConfig {
    pub constraints: InstrumentConstraints,
    pub max_long: CumulativeQuantity,
    pub max_short: CumulativeQuantity,
    pub max_order_quantity: Quantity,
    pub max_order_notional: Notional,
    pub max_position_notional: Notional,
    pub max_outstanding_buy: CumulativeQuantity,
    pub max_outstanding_sell: CumulativeQuantity,
    pub max_outstanding_notional: Notional,
    pub max_retained: usize,
    pub max_per_side: usize,
    pub max_deviation_ppm: NonZeroU32,
    pub max_market_age: Duration,
    pub max_private_age: Duration,
    pub max_valuation_age: Duration,
    /// Full spread. For a single quote, two times its distance from the
    /// independent midpoint, expressed in price atoms.
    pub max_spread: NonZeroU64,
    pub min_spread: Option<NonZeroU64>,
    pub loss: LossLimits,
    pub collateral: Option<CollateralLimits>,
    pub requests: RequestLimits,
    pub max_execution_failures: NonZeroU32,
    pub permit_lifetime: Duration,
    pub emergency: EmergencyPolicy,
    pub recovery: RecoveryPolicy,
}

/// Default session-wide reserve of execution restart records.
pub const DEFAULT_RESTART_RESERVE: usize = 16;

/// Each intent reserves three records: the intent, its terminal record and
/// one correlated transport outcome. Trading facts and observations cannot
/// consume either cancellation lane, an outcome record or a restart record.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct JournalLimits {
    pub facts: usize,
    pub exposure_attempts: usize,
    pub cancellation_attempts: usize,
    pub emergency_attempts: usize,
    pub fact_heap_bytes: u64,
    /// Maximum additional fact segments in the same risk session. Order,
    /// request and cancellation budgets are shared across all segments.
    pub recovery_segments: usize,
    /// Execution restarts the session can record. Shared across segments and
    /// never renewed by writer reconstruction.
    pub restarts: usize,
}

impl JournalLimits {
    pub const fn new(
        facts: usize,
        exposure_attempts: usize,
        cancellation_attempts: usize,
        emergency_attempts: usize,
    ) -> Self {
        Self {
            facts,
            exposure_attempts,
            cancellation_attempts,
            emergency_attempts,
            fact_heap_bytes: DEFAULT_JOURNAL_MEMORY_BYTES,
            recovery_segments: 1,
            restarts: DEFAULT_RESTART_RESERVE,
        }
    }

    pub(super) fn capacity(self, trading: TradingConfig) -> Result<usize, ActivationError> {
        let limits = [
            self.facts,
            self.exposure_attempts,
            self.cancellation_attempts,
            self.emergency_attempts,
            self.restarts,
        ];
        if limits
            .into_iter()
            .any(|limit| limit == 0 || limit > MAX_STORE_CAPACITY)
            || self.emergency_attempts < trading.orders.order_capacity
            || self.fact_heap_bytes == 0
        {
            return Err(ActivationError::JournalLimits);
        }
        // Intent, terminal record and at most one correlated outcome per attempt.
        let capacity = 3
            + self.facts
            + self.restarts
            + 3 * (self.exposure_attempts + self.cancellation_attempts + self.emergency_attempts);
        // Each replacement includes its marker and its own three critical
        // records. Lost segments are retained for deterministic replay.
        let total_capacity = (self.facts + 4)
            .checked_mul(self.recovery_segments)
            .and_then(|additional| capacity.checked_add(additional));
        let total_heap = u64::try_from(self.recovery_segments)
            .ok()
            .and_then(|segments| segments.checked_add(1))
            .and_then(|segments| self.fact_heap_bytes.checked_mul(segments));
        if total_capacity.is_none_or(|total| total > MAX_STORE_CAPACITY) || total_heap.is_none() {
            return Err(ActivationError::JournalLimits);
        }
        Ok(capacity)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ActivationError {
    Trading(ConfigError),
    Instrument,
    Quantity,
    Notional,
    Count,
    Spread,
    PriceDeviation,
    Time,
    JournalLimits,
}

impl RiskConfig {
    pub(super) fn validate(self, trading: TradingConfig) -> Result<(), ActivationError> {
        if self.constraints.instrument != trading.instrument {
            return Err(ActivationError::Instrument);
        }
        if self.max_order_quantity < self.constraints.quantity.minimum()
            || !self.constraints.quantity.is_valid(self.max_order_quantity)
            || self.max_long.atoms() > i128::MAX as u128
            || self.max_short.atoms() > i128::MIN.unsigned_abs()
        {
            return Err(ActivationError::Quantity);
        }
        if self.max_order_notional.is_zero()
            || self.max_position_notional.is_zero()
            || self.max_order_notional > self.max_outstanding_notional
            || self
                .constraints
                .min_notional
                .is_some_and(|minimum| minimum > self.max_order_notional)
        {
            return Err(ActivationError::Notional);
        }
        if self.max_per_side == 0
            || self.max_per_side > self.max_retained
            || self.max_retained > trading.orders.order_capacity
        {
            return Err(ActivationError::Count);
        }
        if self
            .min_spread
            .is_some_and(|minimum| minimum > self.max_spread)
        {
            return Err(ActivationError::Spread);
        }
        if self.max_deviation_ppm.get() > 1_000_000 {
            return Err(ActivationError::PriceDeviation);
        }
        let ages = [
            self.max_market_age,
            self.max_private_age,
            self.max_valuation_age,
            self.permit_lifetime,
        ];
        if ages
            .into_iter()
            .any(|age| age.is_zero() || age.as_nanos() > u128::from(u64::MAX))
            || self.permit_lifetime > self.max_market_age
            || self.permit_lifetime > self.max_private_age
            || self.permit_lifetime > self.max_valuation_age
        {
            return Err(ActivationError::Time);
        }
        Ok(())
    }
}
