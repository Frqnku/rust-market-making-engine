//! Venue-independent inventory policy. The decision path reads Lot 04 aggregates only.

mod analytics;
mod policy;

pub use analytics::{AnalyticsError, InventoryAnalytics, InventoryMetrics};
pub use policy::{
    InventorySizing, PriceAdjustment, SideLimits, Unwinding, UnwindingMode, price_adjustment,
    unwinding,
};

use crate::{AccountingStatus, Exposure, MonotonicNanos, PlacementBlock, TradingState};
use mm_domain::wide::{mul_div_floor, widening_mul};
use mm_domain::{Quantity, Side, SignedQuantity};
use std::hash::Hasher;

pub const SCALE: u32 = 1_000_000;

#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub struct Directions<T> {
    pub buy: T,
    pub sell: T,
}

impl<T: Copy> Directions<T> {
    pub const fn get(self, side: Side) -> T {
        match side {
            Side::Buy => self.buy,
            Side::Sell => self.sell,
        }
    }

    pub fn map<U>(self, mut f: impl FnMut(T) -> U) -> Directions<U> {
        Directions {
            buy: f(self.buy),
            sell: f(self.sell),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum InventoryPolicy {
    Static,
    Linear,
    Nonlinear,
    Unwind,
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct RegimeThresholds {
    pub enter: u32,
    pub exit: u32,
    pub critical_enter: u32,
    pub critical_exit: u32,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct QuantityPolicy {
    pub base: Directions<Quantity>,
    pub minimum: Quantity,
    pub maximum: Quantity,
    /// Parts per million of the base size, at least SCALE.
    pub max_multiplier: u32,
    /// Maximum fractional cut at full same-side pressure, in ppm.
    pub cut: Directions<u32>,
    /// Maximum fractional boost at full opposing pressure, in ppm.
    pub boost: Directions<u32>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct InventoryConfig {
    pub policy: InventoryPolicy,
    pub target: SignedQuantity,
    pub minimum_position: SignedQuantity,
    pub maximum_position: SignedQuantity,
    /// Inclusive band half-widths in quantity atoms.
    pub neutral: Directions<Quantity>,
    pub thresholds: RegimeThresholds,
    /// Quadratic weight in ppm. Zero is linear, SCALE is quadratic.
    pub curvature: u32,
    pub max_price_shift_atoms: u64,
    pub quantity: QuantityPolicy,
    pub unwind: UnwindingMode,
    pub analytics: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum InventoryConfigError {
    Boundaries,
    NeutralBand,
    Thresholds,
    Pressure,
    Quantity,
}

impl InventoryConfig {
    fn validate(self) -> Result<(), InventoryConfigError> {
        use InventoryConfigError as E;
        let (minimum, target, maximum) = (
            self.minimum_position.atoms(),
            self.target.atoms(),
            self.maximum_position.atoms(),
        );
        if minimum > target || target > maximum {
            return Err(E::Boundaries);
        }
        let widths = self.widths();
        if u128::from(self.neutral.buy.atoms()) > widths.buy
            || u128::from(self.neutral.sell.atoms()) > widths.sell
        {
            return Err(E::NeutralBand);
        }
        let t = self.thresholds;
        if !(t.exit < t.enter
            && t.enter <= t.critical_exit
            && t.critical_exit < t.critical_enter
            && t.critical_enter <= SCALE)
        {
            return Err(E::Thresholds);
        }
        if self.curvature > SCALE
            || (matches!(
                self.policy,
                InventoryPolicy::Nonlinear | InventoryPolicy::Unwind
            ) && self.curvature == 0)
        {
            return Err(E::Pressure);
        }
        let q = self.quantity;
        if q.minimum.is_zero()
            || !(q.minimum..=q.maximum).contains(&q.base.buy)
            || !(q.minimum..=q.maximum).contains(&q.base.sell)
            || q.max_multiplier < SCALE
            || q.cut.buy > SCALE
            || q.cut.sell > SCALE
            || q.boost.buy > q.max_multiplier - SCALE
            || q.boost.sell > q.max_multiplier - SCALE
        {
            return Err(E::Quantity);
        }
        Ok(())
    }

    fn widths(self) -> Directions<u128> {
        let target = self.target.atoms();
        Directions {
            buy: self.maximum_position.atoms().abs_diff(target),
            sell: self.minimum_position.atoms().abs_diff(target),
        }
    }

    fn digest(self) -> u64 {
        // Explicit encoding so Rust's generic Hash representation is outside the replay contract.
        let mut hash = Digest::new();
        hash.write(&[
            1,
            self.policy as u8,
            self.unwind as u8,
            u8::from(self.analytics),
        ]);
        for value in [self.target, self.minimum_position, self.maximum_position] {
            hash.write(&value.atoms().to_le_bytes());
        }
        for value in [
            self.neutral.buy.atoms(),
            self.neutral.sell.atoms(),
            self.max_price_shift_atoms,
            self.quantity.base.buy.atoms(),
            self.quantity.base.sell.atoms(),
            self.quantity.minimum.atoms(),
            self.quantity.maximum.atoms(),
        ] {
            hash.write(&value.to_le_bytes());
        }
        for value in [
            self.thresholds.enter,
            self.thresholds.exit,
            self.thresholds.critical_enter,
            self.thresholds.critical_exit,
            self.curvature,
            self.quantity.max_multiplier,
            self.quantity.cut.buy,
            self.quantity.cut.sell,
            self.quantity.boost.buy,
            self.quantity.boost.sell,
        ] {
            hash.write(&value.to_le_bytes());
        }
        hash.finish()
    }
}

pub(crate) struct Digest(u64);

impl Digest {
    pub(crate) const fn new() -> Self {
        Self(0xcbf2_9ce4_8422_2325)
    }
}

impl Hasher for Digest {
    fn finish(&self) -> u64 {
        self.0
    }

    fn write(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            self.0 = (self.0 ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
}

/// Read-only sample. Counters qualify the analytics interval between samples.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct InventoryInput {
    pub exposure: Exposure,
    pub accounting: AccountingStatus,
    pub block: Option<PlacementBlock>,
    pub fills: u64,
    pub restatements: u64,
}

impl InventoryInput {
    pub fn of(trading: &TradingState) -> Self {
        Self {
            exposure: trading.exposure(),
            accounting: trading.accounting_status(),
            block: trading.placement_block(),
            fills: trading.position().fills_applied(),
            restatements: trading.restatement_counters().committed,
        }
    }
}

/// Exact directional distance from the target. An extreme difference can
/// occupy all 128 unsigned bits even when both endpoint positions are valid.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Deviation {
    pub side: Option<Side>,
    pub atoms: u128,
}

impl Deviation {
    pub fn between(position: SignedQuantity, target: SignedQuantity) -> Self {
        use std::cmp::Ordering::*;
        let side = match position.atoms().cmp(&target.atoms()) {
            Greater => Some(Side::Buy),
            Less => Some(Side::Sell),
            Equal => None,
        };
        Self {
            side,
            atoms: position.atoms().abs_diff(target.atoms()),
        }
    }
}

/// Exact fraction. Positive numerator with zero width is explicitly unbounded.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Utilization {
    Ratio { distance: u128, width: u128 },
    ZeroWidthUnused,
    BeyondZeroWidth { distance: u128 },
}

impl Utilization {
    pub const fn new(distance: u128, width: u128) -> Self {
        match (distance, width) {
            (0, 0) => Self::ZeroWidthUnused,
            (_, 0) => Self::BeyondZeroWidth { distance },
            _ => Self::Ratio { distance, width },
        }
    }

    pub const fn breached(self) -> bool {
        match self {
            Self::Ratio { distance, width } => distance > width,
            Self::BeyondZeroWidth { .. } => true,
            Self::ZeroWidthUnused => false,
        }
    }

    fn at_least(self, threshold: u32) -> bool {
        match self {
            Self::Ratio { distance, width } => {
                let left = widening_mul(distance, u128::from(SCALE));
                let right = widening_mul(width, u128::from(threshold));
                (left.high, left.low) >= (right.high, right.low)
            }
            Self::BeyondZeroWidth { .. } => true,
            Self::ZeroWidthUnused => threshold == 0,
        }
    }
}

/// Buy and sell regimes may be active at the same time.
#[derive(Clone, Copy, Debug, Default, Eq, Ord, PartialEq, PartialOrd)]
pub enum Regime {
    #[default]
    Neutral,
    Elevated,
    Critical,
    Breached,
}

impl Regime {
    pub fn transition(self, utilization: Utilization, in_band: bool, t: RegimeThresholds) -> Self {
        if utilization.breached() {
            Self::Breached
        } else if utilization.at_least(t.critical_enter)
            || (self >= Self::Critical && utilization.at_least(t.critical_exit))
        {
            Self::Critical
        } else if !in_band
            && (utilization.at_least(t.enter)
                || (self >= Self::Elevated && utilization.at_least(t.exit)))
        {
            Self::Elevated
        } else {
            Self::Neutral
        }
    }
}

/// Normalized pressure in ppm with intentional saturation at the boundary.
pub fn pressure_ppm(distance: u128, width: u128, band: u128, curvature: u32) -> u32 {
    if distance == 0 {
        return 0;
    }
    if distance >= width {
        return SCALE;
    }
    if distance <= band {
        return 0;
    }
    // Both differences are positive here. The ratio is floored to ppm once.
    let x = mul_div_floor(distance - band, u128::from(SCALE), width - band)
        .expect("bounded pressure ratio") as u64;
    let scale = u64::from(SCALE);
    let weight = u64::from(curvature.min(SCALE));
    // Convex blend of x and x², with one final floor.
    (((scale - weight) * x * scale + weight * x * x) / (scale * scale)) as u32
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct InventoryState {
    pub actual: SignedQuantity,
    pub target: SignedQuantity,
    pub deviation: Deviation,
    pub outstanding: Directions<u128>,
    pub projected: Directions<SignedQuantity>,
    pub remaining: Directions<u128>,
    pub actual_utilization: Utilization,
    pub projected_utilization: Directions<Utilization>,
    pub actual_regime: Directions<Regime>,
    pub projected_regime: Directions<Regime>,
    pub outside_neutral: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum InventoryError {
    ProjectionOverflow,
    ClockRegression,
    InstrumentMismatch,
    TradingBlocked(PlacementBlock),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct InventoryDecision {
    pub input: InventoryInput,
    /// Local known numbers remain diagnostic during a business block.
    pub state: Result<InventoryState, InventoryError>,
    pub policy: Result<InventorySizing, InventoryError>,
    pub config_digest: u64,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
struct Regimes {
    actual: Directions<Regime>,
    projected: Directions<Regime>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct InventoryEngine {
    config: InventoryConfig,
    digest: u64,
    regimes: Regimes,
    last_time: Option<MonotonicNanos>,
    analytics: Option<InventoryAnalytics>,
}

impl InventoryEngine {
    pub fn new(config: InventoryConfig) -> Result<Self, InventoryConfigError> {
        config.validate()?;
        Ok(Self {
            config,
            digest: config.digest(),
            regimes: Regimes::default(),
            last_time: None,
            analytics: config.analytics.then(InventoryAnalytics::default),
        })
    }

    pub const fn config(&self) -> &InventoryConfig {
        &self.config
    }

    pub const fn digest(&self) -> u64 {
        self.digest
    }

    pub const fn analytics(&self) -> Option<&InventoryAnalytics> {
        self.analytics.as_ref()
    }

    /// Starts a new replay segment with neutral hysteresis and empty analytics.
    pub fn reset(&mut self) {
        self.regimes = Regimes::default();
        self.last_time = None;
        self.analytics = self.config.analytics.then(InventoryAnalytics::default);
    }

    pub fn evaluate(&mut self, trading: &TradingState, now: MonotonicNanos) -> InventoryDecision {
        self.evaluate_sample(InventoryInput::of(trading), now)
    }

    pub fn evaluate_sample(
        &mut self,
        input: InventoryInput,
        now: MonotonicNanos,
    ) -> InventoryDecision {
        let state = if self.last_time.is_some_and(|last| now < last) {
            Err(InventoryError::ClockRegression)
        } else {
            self.last_time = Some(now);
            self.snapshot(input.exposure)
        };
        let policy = state.and_then(|state| match input.block {
            Some(block) => Err(InventoryError::TradingBlocked(block)),
            None => Ok(InventorySizing::new(self.config, state)),
        });
        if let Some(analytics) = &mut self.analytics {
            analytics.observe(now, state, input);
        }
        InventoryDecision {
            input,
            state,
            policy,
            config_digest: self.digest,
        }
    }

    fn snapshot(&mut self, exposure: Exposure) -> Result<InventoryState, InventoryError> {
        let actual = exposure.position;
        let outstanding = Directions {
            buy: exposure.reserved_buy.atoms(),
            sell: exposure.reserved_sell.atoms(),
        };
        let (Some(buy), Some(sell)) = (exposure.maximum_position(), exposure.minimum_position())
        else {
            self.regimes = Regimes::default();
            return Err(InventoryError::ProjectionOverflow);
        };
        let projected = Directions {
            buy: SignedQuantity::from_atoms(buy),
            sell: SignedQuantity::from_atoms(sell),
        };
        let cfg = self.config;
        let target = cfg.target;
        let widths = cfg.widths();
        let deviation = Deviation::between(actual, target);
        let distance = |position: SignedQuantity, side: Side| {
            let d = Deviation::between(position, target);
            if d.side == Some(side) { d.atoms } else { 0 }
        };
        let utilization =
            |position, side| Utilization::new(distance(position, side), widths.get(side));
        let actual_utilization = deviation.side.map_or(
            Utilization::Ratio {
                distance: 0,
                width: 1,
            },
            |side| utilization(actual, side),
        );
        let advance = |previous: Regime, position, side| {
            let in_band = distance(position, side) <= u128::from(cfg.neutral.get(side).atoms());
            previous.transition(utilization(position, side), in_band, cfg.thresholds)
        };
        let actual_regime = Directions {
            buy: advance(self.regimes.actual.buy, actual, Side::Buy),
            sell: advance(self.regimes.actual.sell, actual, Side::Sell),
        };
        let projected_regime = Directions {
            buy: advance(self.regimes.projected.buy, projected.buy, Side::Buy),
            sell: advance(self.regimes.projected.sell, projected.sell, Side::Sell),
        };
        self.regimes = Regimes {
            actual: actual_regime,
            projected: projected_regime,
        };
        let remaining = Directions {
            buy: capacity(
                projected.buy.atoms(),
                cfg.maximum_position.atoms(),
                Side::Buy,
            ),
            sell: capacity(
                projected.sell.atoms(),
                cfg.minimum_position.atoms(),
                Side::Sell,
            ),
        };
        Ok(InventoryState {
            actual,
            target,
            deviation,
            outstanding,
            projected,
            remaining,
            actual_utilization,
            projected_utilization: Directions {
                buy: utilization(projected.buy, Side::Buy),
                sell: utilization(projected.sell, Side::Sell),
            },
            actual_regime,
            projected_regime,
            outside_neutral: deviation
                .side
                .is_some_and(|s| deviation.atoms > u128::from(cfg.neutral.get(s).atoms())),
        })
    }
}

/// Independent incremental capacity in quantity atoms. Equality gives zero.
pub fn capacity(projected: i128, boundary: i128, side: Side) -> u128 {
    match side {
        Side::Buy if projected < boundary => projected.abs_diff(boundary),
        Side::Sell if projected > boundary => projected.abs_diff(boundary),
        _ => 0,
    }
}
