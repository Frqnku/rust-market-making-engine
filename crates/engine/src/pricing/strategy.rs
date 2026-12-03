//! Pricing strategies. Each turns a fair value, an inventory deviation and
//! (when needed) a volatility estimate into a [`StrategicQuote`]: an
//! inventory shift of the reservation price and one half-spread per side, in
//! integer price atoms rounded away from the fair value. Pure, O(1),
//! allocation-free, closed-enum dispatch ([`Strategy`]).
//!
//! Units: prices in atoms (10⁻⁶ quote per base), quantities in atoms
//! (10⁻⁶ base), time in seconds of monotonic time inside formulas.
//! Exact strategies (fixed spread, inventory skew, the exact components of
//! the dynamic spread) use integer arithmetic only; model terms (volatility,
//! Avellaneda–Stoikov) use `f64` inside this module and are converted with
//! checked, conservative rounding ([ADR 0011](../../../../docs/adr/0011-pricing-numerical-policy.md)).
//!
//! Inventory: every strategy uses the **filled position minus the target
//! inventory**. Outstanding orders are never treated as executed inventory;
//! worst-case positions are reported in the diagnostics only (limits are
//! Lot 06 and Lot 07).

use super::detmath;
use super::volatility::VolatilityState;
use crate::MonotonicNanos;
use mm_domain::{FairValue, FeeRate, PartsPerMillion, Quantity, SignedQuantity, Spread};
use std::fmt;
use std::time::Duration;

/// Price atoms per quote unit, and quantity atoms per base unit.
const ATOMS: f64 = 1e6;
const ATOMS_I: i128 = 1_000_000;
/// Largest model value converted to atoms: well inside `u64` and `i128`,
/// and exactly representable in `f64`.
const MAX_MODEL_ATOMS: f64 = (1_u64 << 62) as f64;

/// A distance from the fair value, explicitly a **half**-spread when used as
/// one.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SpreadDistance {
    /// Absolute price atoms.
    Atoms(u64),
    /// Relative to the fair value, in parts per million (100 per basis
    /// point).
    Relative(PartsPerMillion),
}

impl SpreadDistance {
    /// The distance in atoms at `fair`, rounded up.
    pub const fn atoms_at(self, fair: FairValue) -> u128 {
        match self {
            Self::Atoms(atoms) => atoms as u128,
            Self::Relative(rate) => fair.relative_ceil(rate),
        }
    }

    const fn is_positive(self) -> bool {
        match self {
            Self::Atoms(atoms) => atoms > 0,
            Self::Relative(rate) => rate.get() > 0,
        }
    }

    /// Below 100 % (a relative half-spread of 100 % would quote a zero bid).
    const fn is_sane(self) -> bool {
        match self {
            Self::Atoms(_) => true,
            Self::Relative(rate) => rate.get() < PartsPerMillion::SCALE,
        }
    }
}

impl fmt::Display for SpreadDistance {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Atoms(atoms) => write!(f, "{}.{:06}", atoms / 1_000_000, atoms % 1_000_000),
            Self::Relative(rate) => write!(f, "{rate}"),
        }
    }
}

/// Linear inventory skew of the reservation price:
/// `shift = sensitivity × (position − target)`, bounded by `max_shift`.
///
/// Units: `sensitivity` in price atoms per base unit of inventory (so a long
/// deviation of 1 base unit lowers the reservation price by `sensitivity`
/// atoms), `target` and position in quantity atoms, `max_shift` in price
/// atoms.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct InventorySkewConfig {
    pub target: SignedQuantity,
    pub sensitivity: u64,
    pub max_shift: u64,
}

/// Maker and taker fee assumptions (configuration, never a venue
/// schedule). Passive quotes pay the maker rate; the taker rate is recorded
/// for consistency checks and later inventory exits (Lot 06). A rebate
/// (negative maker rate) never tightens a spread.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FeeAssumptions {
    pub maker: FeeRate,
    pub taker: FeeRate,
}

/// What to do without a usable volatility estimate.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum VolatilityFallback {
    /// No quote.
    NoQuote,
    /// Use this configured return variance per second (never zero).
    VarianceRate(f64),
}

/// What to do when the required half-spread exceeds the maximum.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SpreadCapPolicy {
    /// No quote: the economically required spread is not allowed.
    Suppress,
    /// Quote at the maximum (tighter than required: explicit opt-in).
    Clamp,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FixedSpreadConfig {
    pub half_spread: SpreadDistance,
    pub inventory: Option<InventorySkewConfig>,
}

/// Dynamic half-spread (see [`DynamicSpread`] for the formula).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DynamicSpreadConfig {
    pub min_half_spread: SpreadDistance,
    pub max_half_spread: SpreadDistance,
    pub fees: FeeAssumptions,
    pub adverse_selection: SpreadDistance,
    /// Multiplier of the one-standard-deviation price move over the horizon.
    pub volatility_multiplier: f64,
    /// Horizon of the volatility component (expected holding time).
    pub volatility_horizon: Duration,
    /// Fraction of the observed market half-spread used as a floor (0
    /// disables it).
    pub market_spread_fraction: PartsPerMillion,
    pub volatility_fallback: VolatilityFallback,
    pub cap: SpreadCapPolicy,
    pub inventory: Option<InventorySkewConfig>,
}

/// Time horizon of the Avellaneda–Stoikov model.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AsHorizon {
    /// Rolling-horizon adaptation for a perpetual: a constant risk horizon
    /// `T − t = τ` at every decision. Not the original finite-horizon
    /// model.
    Rolling(Duration),
    /// The original finite-horizon model: `T − t` shrinks to zero at `end`
    /// (monotonic time), after which only the arrival term remains.
    SessionEnd(MonotonicNanos),
}

/// Avellaneda–Stoikov parameters. Every value is a model input to calibrate
/// (Lot 09); none is a calibrated value.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AvellanedaStoikovConfig {
    /// γ, risk aversion of the exponential utility, per quote unit
    /// (1 / USD for BTC-USD): finite, positive.
    pub risk_aversion: f64,
    /// κ, decay of the order arrival intensity `λ(δ) = A·e^(−κδ)` with the
    /// quote distance δ in quote units per base unit: per (quote / base),
    /// finite, positive.
    pub arrival_decay: f64,
    pub horizon: AsHorizon,
    pub target: SignedQuantity,
    /// Bound of the reservation shift, price atoms.
    pub max_shift: u64,
    /// Maximum half-spread, price atoms.
    pub max_half_spread: u64,
    pub volatility_fallback: VolatilityFallback,
    pub cap: SpreadCapPolicy,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum StrategyConfig {
    FixedSpread(FixedSpreadConfig),
    DynamicSpread(DynamicSpreadConfig),
    AvellanedaStoikov(AvellanedaStoikovConfig),
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum StrategyKind {
    FixedSpread,
    DynamicSpread,
    AvellanedaStoikov,
}

impl StrategyKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::FixedSpread => "fixed_spread",
            Self::DynamicSpread => "dynamic_spread",
            Self::AvellanedaStoikov => "avellaneda_stoikov",
        }
    }
}

/// Why a strategy configuration is refused (before activation).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StrategyConfigError {
    HalfSpread,
    SpreadBounds,
    InventorySkew,
    Fees,
    VolatilityComponent,
    VolatilityFallback,
    RiskAversion,
    ArrivalDecay,
    Horizon,
    ShiftBound,
    QuoteSize,
    /// The arrival term alone exceeds the maximum half-spread: every quote
    /// would be suppressed.
    SpreadTermExceedsMaximum,
}

/// Why a strategy produced no quote at one decision.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StrategyError {
    /// Volatility is required and unavailable, without a fallback.
    VolatilityUnavailable,
    /// The required half-spread exceeds the maximum (suppress policy).
    SpreadAboveMaximum,
    /// A model value is not finite or outside the convertible range.
    NumericalFailure,
    /// Integer arithmetic beyond its range.
    ArithmeticOverflow,
}

/// The reservation-price shift: `reservation = fair − shift`, positive when
/// long relative to the target. `floor` and `ceil` bracket the exact (or
/// model) value; the bid uses `ceil` and the ask `floor`, so rounding widens
/// both sides.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct InventoryShift {
    /// `position − target`, quantity atoms.
    pub deviation: SignedQuantity,
    pub floor: i128,
    pub ceil: i128,
    /// The bound was applied.
    pub bounded: bool,
}

impl InventoryShift {
    const NONE: Self = Self {
        deviation: SignedQuantity::ZERO,
        floor: 0,
        ceil: 0,
        bounded: false,
    };
}

/// Components of a half-spread, price atoms (rounded up), for diagnostics.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum SpreadDetail {
    Fixed,
    Dynamic {
        minimum: u128,
        fee: u128,
        adverse_selection: u128,
        volatility: u128,
        market: u128,
        /// `fee + adverse_selection + volatility`.
        model: u128,
        maximum: u128,
        clamped: bool,
    },
    AvellanedaStoikov {
        /// `T − t`, seconds.
        horizon_seconds: f64,
        /// Absolute price variance rate, (quote / base)² per second.
        price_variance_rate: f64,
        /// Reservation shift before rounding, atoms.
        shift_atoms: f64,
        /// Half-spreads before rounding, atoms (bid, ask).
        half_spread_atoms: (f64, f64),
        clamped: bool,
    },
}

/// A strategy's result for one decision.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct StrategicQuote {
    pub fair_value: FairValue,
    pub shift: InventoryShift,
    /// Half-spreads in atoms, rounded up (away from the fair value).
    pub bid_half_spread: u64,
    pub ask_half_spread: u64,
    /// The return variance rate used (estimate or fallback), if any.
    pub variance_rate: Option<f64>,
    pub detail: SpreadDetail,
}

impl StrategicQuote {
    /// Raw strategic prices in atoms, before venue normalization:
    /// `bid = ⌊fair⌋ − ⌈shift⌉ − bid_half`, `ask = ⌈fair⌉ − ⌊shift⌋ + ask_half`.
    /// Checked; may be nonpositive or beyond `u64` (refused downstream).
    pub fn raw_prices(&self) -> Result<(i128, i128), StrategyError> {
        let floor = i128::from(self.fair_value.floor_atoms());
        let ceil = self
            .fair_value
            .ceil_atoms()
            .map(i128::from)
            .ok_or(StrategyError::ArithmeticOverflow)?;
        let bid = floor
            .checked_sub(self.shift.ceil)
            .and_then(|v| v.checked_sub(i128::from(self.bid_half_spread)))
            .ok_or(StrategyError::ArithmeticOverflow)?;
        let ask = ceil
            .checked_sub(self.shift.floor)
            .and_then(|v| v.checked_add(i128::from(self.ask_half_spread)))
            .ok_or(StrategyError::ArithmeticOverflow)?;
        Ok((bid, ask))
    }
}

/// What a strategy sees at one decision.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct StrategyInput {
    pub fair_value: FairValue,
    /// Observed best-level spread.
    pub market_spread: Spread,
    /// Filled position (quantity atoms).
    pub position: SignedQuantity,
    pub volatility: VolatilityState,
    pub now: MonotonicNanos,
}

/// The interface shared by the strategies; [`Strategy`] dispatches over it
/// with a closed enum (static dispatch; the benchmark compares it with a
/// trait object and a monomorphized call).
pub trait PricingModel {
    fn kind(&self) -> StrategyKind;
    fn price(&self, input: &StrategyInput) -> Result<StrategicQuote, StrategyError>;
}

/// The fair value in price atoms as `f64` (relative error below 2⁻⁵²): the
/// only conversion of a fair value into floating point, at the model
/// boundary (the domain holds no floating point).
pub fn fair_value_f64(fair: FairValue) -> f64 {
    fair.floor_atoms() as f64 + fair.numerator() as f64 / fair.denominator() as f64
}

/// `ceil(value)` as atoms: finite, nonnegative, below 2⁶².
fn ceil_atoms(value: f64) -> Result<u64, StrategyError> {
    if !(0.0..MAX_MODEL_ATOMS).contains(&value) {
        return Err(StrategyError::NumericalFailure);
    }
    Ok(value.ceil() as u64)
}

fn half_spread_atoms(value: u128) -> Result<u64, StrategyError> {
    u64::try_from(value).map_err(|_| StrategyError::ArithmeticOverflow)
}

fn deviation(position: SignedQuantity, target: SignedQuantity) -> Result<i128, StrategyError> {
    position
        .atoms()
        .checked_sub(target.atoms())
        .ok_or(StrategyError::ArithmeticOverflow)
}

impl InventorySkewConfig {
    fn check(&self) -> Result<(), StrategyConfigError> {
        if self.sensitivity == 0 || self.max_shift == 0 || self.max_shift > (1 << 62) {
            return Err(StrategyConfigError::InventorySkew);
        }
        Ok(())
    }

    /// Exact linear shift `sensitivity × deviation / 10⁶`, bounded.
    pub fn shift(&self, position: SignedQuantity) -> Result<InventoryShift, StrategyError> {
        let deviation = deviation(position, self.target)?;
        let bound = i128::from(self.max_shift);
        // The product exceeds the bound (or overflows) beyond this magnitude.
        let product = i128::from(self.sensitivity).checked_mul(deviation);
        let limit = bound * ATOMS_I;
        let (floor, ceil, bounded) = match product {
            Some(product) if product.unsigned_abs() < limit.unsigned_abs() => (
                product.div_euclid(ATOMS_I),
                -(-product).div_euclid(ATOMS_I),
                false,
            ),
            _ => {
                let value = if deviation > 0 { bound } else { -bound };
                (value, value, true)
            }
        };
        Ok(InventoryShift {
            deviation: SignedQuantity::from_atoms(deviation),
            floor,
            ceil,
            bounded,
        })
    }
}

fn skew(
    inventory: Option<InventorySkewConfig>,
    position: SignedQuantity,
) -> Result<InventoryShift, StrategyError> {
    match inventory {
        Some(config) => config.shift(position),
        None => Ok(InventoryShift::NONE),
    }
}

/// `bid = fair − shift − h`, `ask = fair − shift + h`, with a constant
/// half-spread `h` (absolute or relative to the fair value) and an optional
/// inventory skew. Exact integer arithmetic. The baseline for backtesting.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FixedSpread {
    config: FixedSpreadConfig,
}

impl FixedSpread {
    pub fn new(config: FixedSpreadConfig) -> Result<Self, StrategyConfigError> {
        if !(config.half_spread.is_positive() && config.half_spread.is_sane()) {
            return Err(StrategyConfigError::HalfSpread);
        }
        if let Some(skew) = config.inventory {
            skew.check()?;
        }
        Ok(Self { config })
    }

    pub const fn config(&self) -> &FixedSpreadConfig {
        &self.config
    }
}

impl PricingModel for FixedSpread {
    fn kind(&self) -> StrategyKind {
        StrategyKind::FixedSpread
    }

    fn price(&self, input: &StrategyInput) -> Result<StrategicQuote, StrategyError> {
        let half = half_spread_atoms(self.config.half_spread.atoms_at(input.fair_value))?;
        Ok(StrategicQuote {
            fair_value: input.fair_value,
            shift: skew(self.config.inventory, input.position)?,
            bid_half_spread: half,
            ask_half_spread: half,
            variance_rate: None,
            detail: SpreadDetail::Fixed,
        })
    }
}

/// Dynamic half-spread, price atoms:
///
/// ```text
/// fee        = ⌈fair × max(maker, 0)⌉                 one maker fee per side
/// adverse    = adverse_selection buffer at fair       (absolute or relative)
/// volatility = ⌈m × σ × √h × fair⌉                    σ per √s, h seconds
/// model      = fee + adverse + volatility             distinct costs: additive
/// market     = ⌈f × observed spread / 2⌉              a floor from the market
/// half       = max(minimum, model, market)
/// half > maximum → suppress (default) or clamp
/// ```
///
/// The observed spread already prices the market's view of volatility and
/// adverse selection, so it enters as a floor (`max`), never as an addend:
/// adding it to the model terms would count the same risk twice. Inventory
/// moves the reservation price (optional skew), not the width. A
/// fee-covering spread does not guarantee profitability (adverse selection,
/// fill probability and inventory risk remain).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DynamicSpread {
    config: DynamicSpreadConfig,
    /// `m × √h` (precomputed), per √s × s = √s.
    volatility_scale: f64,
}

/// Fee rates beyond ±10 % are refused as configuration errors.
const MAX_FEE_PPM: i32 = 100_000;

fn check_fallback(fallback: VolatilityFallback) -> Result<(), StrategyConfigError> {
    match fallback {
        VolatilityFallback::NoQuote => Ok(()),
        VolatilityFallback::VarianceRate(rate) if rate.is_finite() && rate > 0.0 => Ok(()),
        VolatilityFallback::VarianceRate(_) => Err(StrategyConfigError::VolatilityFallback),
    }
}

/// The variance rate to use: the estimate, or the configured fallback.
fn variance_rate(
    state: &VolatilityState,
    fallback: VolatilityFallback,
) -> Result<f64, StrategyError> {
    match (state.estimate(), fallback) {
        (Some(estimate), _) => Ok(estimate.variance_rate),
        (None, VolatilityFallback::VarianceRate(rate)) => Ok(rate),
        (None, VolatilityFallback::NoQuote) => Err(StrategyError::VolatilityUnavailable),
    }
}

impl DynamicSpread {
    pub fn new(config: DynamicSpreadConfig) -> Result<Self, StrategyConfigError> {
        use StrategyConfigError as E;
        if !(config.min_half_spread.is_positive()
            && config.min_half_spread.is_sane()
            && config.max_half_spread.is_sane()
            && config.adverse_selection.is_sane())
        {
            return Err(E::HalfSpread);
        }
        match (config.min_half_spread, config.max_half_spread) {
            (SpreadDistance::Atoms(min), SpreadDistance::Atoms(max)) if max < min => {
                return Err(E::SpreadBounds);
            }
            (SpreadDistance::Relative(min), SpreadDistance::Relative(max)) if max < min => {
                return Err(E::SpreadBounds);
            }
            _ => {}
        }
        let (maker, taker) = (config.fees.maker.ppm(), config.fees.taker.ppm());
        if maker.abs() > MAX_FEE_PPM || taker.abs() > MAX_FEE_PPM || taker < maker {
            return Err(E::Fees);
        }
        let multiplier = config.volatility_multiplier;
        if !(multiplier.is_finite() && multiplier >= 0.0)
            || (multiplier > 0.0 && config.volatility_horizon.is_zero())
        {
            return Err(E::VolatilityComponent);
        }
        check_fallback(config.volatility_fallback)?;
        if let Some(skew) = config.inventory {
            skew.check()?;
        }
        let volatility_scale = multiplier * config.volatility_horizon.as_secs_f64().sqrt();
        if !volatility_scale.is_finite() {
            return Err(E::VolatilityComponent);
        }
        Ok(Self {
            config,
            volatility_scale,
        })
    }

    pub const fn config(&self) -> &DynamicSpreadConfig {
        &self.config
    }

    fn needs_volatility(&self) -> bool {
        self.volatility_scale > 0.0
    }
}

impl PricingModel for DynamicSpread {
    fn kind(&self) -> StrategyKind {
        StrategyKind::DynamicSpread
    }

    fn price(&self, input: &StrategyInput) -> Result<StrategicQuote, StrategyError> {
        let config = &self.config;
        let fair = input.fair_value;
        let overflow = StrategyError::ArithmeticOverflow;
        let (variance, volatility) = if self.needs_volatility() {
            let variance = variance_rate(&input.volatility, config.volatility_fallback)?;
            let atoms = self.volatility_scale * variance.sqrt() * fair_value_f64(fair);
            (Some(variance), u128::from(ceil_atoms(atoms)?))
        } else {
            (None, 0)
        };
        let minimum = config.min_half_spread.atoms_at(fair);
        let maximum = config.max_half_spread.atoms_at(fair);
        if minimum > maximum {
            return Err(StrategyError::SpreadAboveMaximum);
        }
        let fee = fair.relative_ceil(config.fees.maker.cost());
        let adverse_selection = config.adverse_selection.atoms_at(fair);
        // ⌈spread × f / (2 × 10^6)⌉: spread < 2^64, f < 2^32.
        let market = {
            let numerator = u128::from(input.market_spread.atoms())
                * u128::from(config.market_spread_fraction.get());
            numerator.div_ceil(2 * u128::from(PartsPerMillion::SCALE))
        };
        let model = fee
            .checked_add(adverse_selection)
            .and_then(|v| v.checked_add(volatility))
            .ok_or(overflow)?;
        let required = minimum.max(model).max(market);
        let (half, clamped) = if required > maximum {
            match config.cap {
                SpreadCapPolicy::Suppress => return Err(StrategyError::SpreadAboveMaximum),
                SpreadCapPolicy::Clamp => (maximum, true),
            }
        } else {
            (required, false)
        };
        let half = half_spread_atoms(half)?;
        Ok(StrategicQuote {
            fair_value: fair,
            shift: skew(config.inventory, input.position)?,
            bid_half_spread: half,
            ask_half_spread: half,
            variance_rate: variance,
            detail: SpreadDetail::Dynamic {
                minimum,
                fee,
                adverse_selection,
                volatility,
                market,
                model,
                maximum,
                clamped,
            },
        })
    }
}

/// Avellaneda–Stoikov quotes with an explicit quote size (dimensionally
/// consistent form; [ADR 0012](../../../../docs/adr/0012-avellaneda-stoikov-adaptation.md)):
///
/// ```text
/// reservation = s − q·γ·σ²·τ
/// half-spread = γ·σ²·τ·Q / 2 + ln(1 + γQ/κ) / (γQ)
/// ```
///
/// `s` fair value (quote/base), `q` position minus target (base), `Q` the
/// side's quote size (base), `σ² = σ²_return × s²` the absolute price
/// variance rate ((quote/base)²/s), `τ` the horizon (s), `γ` per quote unit,
/// `κ` per (quote/base). With `Q = 1` it is the classical
/// `γσ²τ/2 + ln(1 + γ/κ)/γ`. As `γ → 0` the half-spread tends to `1/κ`
/// (`ln_1p(x)/x → 1`, evaluated without cancellation). The arrival term is
/// precomputed per side at activation.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AvellanedaStoikov {
    config: AvellanedaStoikovConfig,
    /// Normalized quote sizes in quantity atoms (bid, ask).
    quote_size: (Quantity, Quantity),
    /// `ln(1 + γQ/κ) / (γQ)` in atoms, per side (bid, ask).
    arrival_term: (f64, f64),
}

#[derive(Clone, Copy)]
struct AvellanedaSideTerm {
    size: Quantity,
    arrival_atoms: f64,
}

/// `ln(1 + γQ/κ) / (γQ)` in price atoms for a quote size of `quote_atoms`.
/// Computed as `ln_1p_over_x(γQ/κ) / κ`, stable as `γ → 0`.
pub fn arrival_term_atoms(risk_aversion: f64, arrival_decay: f64, quote_atoms: u64) -> f64 {
    let quote = quote_atoms as f64 / ATOMS;
    let x = risk_aversion * quote / arrival_decay;
    detmath::ln_1p_over_x(x) / arrival_decay * ATOMS
}

/// Longest rolling horizon accepted: one day.
const MAX_HORIZON: Duration = Duration::from_secs(86_400);

impl AvellanedaStoikov {
    /// `bid_size` and `ask_size` are the normalized quote sizes (quantity
    /// atoms), the `Q` of each side.
    pub fn new(
        config: AvellanedaStoikovConfig,
        bid_size: Quantity,
        ask_size: Quantity,
    ) -> Result<Self, StrategyConfigError> {
        use StrategyConfigError as E;
        let (gamma, kappa) = (config.risk_aversion, config.arrival_decay);
        if !(gamma.is_finite() && gamma > 0.0) {
            return Err(E::RiskAversion);
        }
        if !(kappa.is_finite() && kappa > 0.0) {
            return Err(E::ArrivalDecay);
        }
        if let AsHorizon::Rolling(tau) = config.horizon
            && (tau.is_zero() || tau > MAX_HORIZON)
        {
            return Err(E::Horizon);
        }
        if config.max_shift == 0 || config.max_shift > (1 << 62) {
            return Err(E::ShiftBound);
        }
        if config.max_half_spread == 0 || config.max_half_spread > (1 << 62) {
            return Err(E::SpreadBounds);
        }
        if bid_size.is_zero() || ask_size.is_zero() {
            return Err(E::QuoteSize);
        }
        check_fallback(config.volatility_fallback)?;
        let term = |size: Quantity| {
            let value = arrival_term_atoms(gamma, kappa, size.atoms());
            if !(value.is_finite() && value > 0.0) {
                return Err(E::RiskAversion);
            }
            if value > config.max_half_spread as f64 {
                return Err(E::SpreadTermExceedsMaximum);
            }
            Ok(value)
        };
        let arrival_term = (term(bid_size)?, term(ask_size)?);
        Ok(Self {
            config,
            quote_size: (bid_size, ask_size),
            arrival_term,
        })
    }

    pub const fn config(&self) -> &AvellanedaStoikovConfig {
        &self.config
    }

    /// Precomputed arrival terms (bid, ask), atoms.
    pub const fn arrival_term(&self) -> (f64, f64) {
        self.arrival_term
    }

    /// `T − t` in seconds at `now`.
    fn horizon_seconds(&self, now: MonotonicNanos) -> f64 {
        match self.config.horizon {
            AsHorizon::Rolling(tau) => tau.as_secs_f64(),
            AsHorizon::SessionEnd(end) => end
                .checked_duration_since(now)
                .map_or(0.0, |remaining| remaining.as_secs_f64()),
        }
    }

    /// The model with explicit arrival terms (the benchmark passes freshly
    /// computed terms to measure the precomputation).
    pub fn price_with_terms(
        &self,
        input: &StrategyInput,
        arrival_term: (f64, f64),
    ) -> Result<StrategicQuote, StrategyError> {
        self.price_for(
            input,
            (
                Some(AvellanedaSideTerm {
                    size: self.quote_size.0,
                    arrival_atoms: arrival_term.0,
                }),
                Some(AvellanedaSideTerm {
                    size: self.quote_size.1,
                    arrival_atoms: arrival_term.1,
                }),
            ),
            None,
        )
    }

    fn price_for(
        &self,
        input: &StrategyInput,
        terms: (Option<AvellanedaSideTerm>, Option<AvellanedaSideTerm>),
        centralized: Option<InventoryShift>,
    ) -> Result<StrategicQuote, StrategyError> {
        let config = &self.config;
        let gamma = config.risk_aversion;
        let variance = variance_rate(&input.volatility, config.volatility_fallback)?;
        let fair = input.fair_value;
        let price = fair_value_f64(fair) / ATOMS;
        // Return variance per second → absolute price variance per second.
        let price_variance = variance * price * price;
        let tau = self.horizon_seconds(input.now);
        let deviation = if centralized.is_some() {
            0
        } else {
            deviation(input.position, config.target)?
        };
        let risk = gamma * price_variance * tau;
        // q (base) × γσ²τ (quote/base per base) × 10^6 atoms = deviation atoms × γσ²τ.
        let shift = deviation as f64 * risk;
        // γσ²τ·Q/2 in quote/base, × 10^6 atoms, plus the arrival term (atoms).
        let half = |term: AvellanedaSideTerm| {
            risk * (term.size.atoms() as f64 / ATOMS) / 2.0 * ATOMS + term.arrival_atoms
        };
        let half_spread_atoms = (terms.0.map_or(0.0, half), terms.1.map_or(0.0, half));
        if !(shift.is_finite()
            && half_spread_atoms.0.is_finite()
            && half_spread_atoms.1.is_finite())
        {
            return Err(StrategyError::NumericalFailure);
        }
        let bound = config.max_shift as f64;
        let (floor, ceil, bounded) = if shift.abs() >= bound {
            let value = if shift > 0.0 {
                i128::from(config.max_shift)
            } else {
                -i128::from(config.max_shift)
            };
            (value, value, true)
        } else {
            (shift.floor() as i128, shift.ceil() as i128, false)
        };
        let maximum = config.max_half_spread;
        let mut clamped = false;
        let mut cap = |value: f64| -> Result<u64, StrategyError> {
            let atoms = ceil_atoms(value)?;
            if atoms <= maximum {
                return Ok(atoms);
            }
            match config.cap {
                SpreadCapPolicy::Suppress => Err(StrategyError::SpreadAboveMaximum),
                SpreadCapPolicy::Clamp => {
                    clamped = true;
                    Ok(maximum)
                }
            }
        };
        let bid_half_spread = cap(half_spread_atoms.0)?;
        let ask_half_spread = cap(half_spread_atoms.1)?;
        Ok(StrategicQuote {
            fair_value: fair,
            shift: centralized.unwrap_or(InventoryShift {
                deviation: SignedQuantity::from_atoms(deviation),
                floor,
                ceil,
                bounded,
            }),
            bid_half_spread,
            ask_half_spread,
            variance_rate: Some(variance),
            detail: SpreadDetail::AvellanedaStoikov {
                horizon_seconds: tau,
                price_variance_rate: price_variance,
                // This field traces the native model contribution.
                shift_atoms: shift,
                half_spread_atoms,
                clamped,
            },
        })
    }

    fn price_at_sizes(
        &self,
        input: &StrategyInput,
        sizes: (Option<Quantity>, Option<Quantity>),
        shift: Option<InventoryShift>,
    ) -> Result<StrategicQuote, StrategyError> {
        let term = |size: Quantity, cached_size, cached_term| {
            let term = if size == cached_size {
                cached_term
            } else {
                arrival_term_atoms(
                    self.config.risk_aversion,
                    self.config.arrival_decay,
                    size.atoms(),
                )
            };
            if term.is_finite() && term > 0.0 {
                Ok(AvellanedaSideTerm {
                    size,
                    arrival_atoms: term,
                })
            } else {
                Err(StrategyError::NumericalFailure)
            }
        };
        self.price_for(
            input,
            (
                sizes
                    .0
                    .map(|size| term(size, self.quote_size.0, self.arrival_term.0))
                    .transpose()?,
                sizes
                    .1
                    .map(|size| term(size, self.quote_size.1, self.arrival_term.1))
                    .transpose()?,
            ),
            shift,
        )
    }
}

impl PricingModel for AvellanedaStoikov {
    fn kind(&self) -> StrategyKind {
        StrategyKind::AvellanedaStoikov
    }

    fn price(&self, input: &StrategyInput) -> Result<StrategicQuote, StrategyError> {
        self.price_with_terms(input, self.arrival_term)
    }
}

/// A validated strategy with its precomputed coefficients.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Strategy {
    FixedSpread(FixedSpread),
    DynamicSpread(DynamicSpread),
    AvellanedaStoikov(AvellanedaStoikov),
}

impl Strategy {
    /// Prices the exact normalized model sizes using one reservation shift.
    pub(crate) fn price_adjusted(
        self,
        input: &StrategyInput,
        sizes: (Option<Quantity>, Option<Quantity>),
        shift: Option<InventoryShift>,
    ) -> Result<StrategicQuote, StrategyError> {
        let mut quote = match (self, shift) {
            (Self::FixedSpread(mut model), Some(_)) => {
                model.config.inventory = None;
                model.price(input)?
            }
            (Self::DynamicSpread(mut model), Some(_)) => {
                model.config.inventory = None;
                model.price(input)?
            }
            (Self::AvellanedaStoikov(model), _) => {
                return model.price_at_sizes(input, sizes, shift);
            }
            _ => self.price(input)?,
        };
        if let Some(shift) = shift {
            quote.shift = shift;
        }
        Ok(quote)
    }

    /// Validates `config`; the quote sizes are the normalized sizes (the
    /// Avellaneda–Stoikov `Q`).
    pub fn new(
        config: StrategyConfig,
        bid_size: Quantity,
        ask_size: Quantity,
    ) -> Result<Self, StrategyConfigError> {
        Ok(match config {
            StrategyConfig::FixedSpread(c) => Self::FixedSpread(FixedSpread::new(c)?),
            StrategyConfig::DynamicSpread(c) => Self::DynamicSpread(DynamicSpread::new(c)?),
            StrategyConfig::AvellanedaStoikov(c) => {
                Self::AvellanedaStoikov(AvellanedaStoikov::new(c, bid_size, ask_size)?)
            }
        })
    }
}

impl PricingModel for Strategy {
    fn kind(&self) -> StrategyKind {
        match self {
            Self::FixedSpread(s) => s.kind(),
            Self::DynamicSpread(s) => s.kind(),
            Self::AvellanedaStoikov(s) => s.kind(),
        }
    }

    #[inline]
    fn price(&self, input: &StrategyInput) -> Result<StrategicQuote, StrategyError> {
        match self {
            Self::FixedSpread(s) => s.price(input),
            Self::DynamicSpread(s) => s.price(input),
            Self::AvellanedaStoikov(s) => s.price(input),
        }
    }
}
