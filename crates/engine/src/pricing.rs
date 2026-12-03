//! Pricing and quote generation (Lot 05;
//! [specification](../../../docs/specs/05-pricing-market-making.md),
//! [ADR 0010](../../../docs/adr/0010-pricing-pipeline-and-quote-intentions.md)).
//!
//! ```text
//! OrderBook ─quotable_view─▶ MarketFeatures ─▶ FairValue ─┐
//!                  └─▶ VolatilityEstimator ─▶ state ──────┤
//! TradingState (&, read only) ─▶ position, exposure ──────┼─▶ Strategy ─▶ StrategicQuote
//!                                                         │      (raw prices, atoms)
//! InstrumentConstraints ─▶ build_quotes (normalize, passive, size) ─▶ QuoteSet
//! QuoteSet + live orders + authorization() ─▶ RepricingState ─▶ RepricingPlan
//! ```
//!
//! The engine writer owns one [`PricingEngine`] next to the order book and
//! the trading state. Pricing reads the book only through
//! `OrderBook::quotable_view` and the trading state only by shared
//! reference: it cannot mutate orders, accounting or execution state, and
//! its outputs (quote intentions, recommendations) authorize nothing. Every
//! decision is O(1) in the book depth (prefix sums) and O(orders) in
//! repricing, allocation-free, and deterministic: the same inputs give
//! bit-identical outputs on every IEEE 754 platform (ADR 0011).

pub mod detmath;
pub mod features;
mod inventory;
pub mod quote;
pub mod repricing;
pub mod strategy;
pub mod volatility;

use crate::trading::TradingState;
use crate::{BookState, Exposure, GenerationGate, MonotonicNanos, OrderBook};
use features::{FairValueSource, FeatureConfig, FeatureConfigError, FeatureError, MarketFeatures};
use inventory::InventoryQuoteInputs;
pub use inventory::{
    AmendmentCredit, InventoryPricingConfigError, InventoryPricingEngine, InventoryPricingReport,
    InventoryValuation,
};
use mm_domain::{FairValue, InstrumentConstraints, InstrumentId, Quantity, Side, SignedQuantity};
use quote::{
    CrossingPolicy, QuoteProvenance, QuoteQuantityConfig, QuoteSet, QuoteShape, SuppressionReason,
};
use repricing::{RepricingConfig, RepricingConfigError, RepricingPlan, RepricingState};
use std::fmt::Write as _;
use std::time::Duration;
use strategy::{
    PricingModel, StrategicQuote, Strategy, StrategyConfig, StrategyConfigError, StrategyInput,
    StrategyKind,
};
use volatility::{
    ObservationOutcome, PriceObservation, VolatilityConfig, VolatilityConfigError,
    VolatilityEstimator, VolatilityState,
};

/// Every pricing parameter: a reproducible snapshot (its digest is carried
/// by every quote intention).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PricingConfig {
    pub instrument: InstrumentId,
    pub features: FeatureConfig,
    pub fair_value: FairValueSource,
    pub volatility: VolatilityConfig,
    pub strategy: StrategyConfig,
    pub quantity: QuoteQuantityConfig,
    pub constraints: InstrumentConstraints,
    pub crossing: CrossingPolicy,
    /// How long a quote intention stays valid after its decision (also
    /// bounded by the book's quoting freshness).
    pub quote_validity: Duration,
    pub repricing: RepricingConfig,
}

/// Why a pricing configuration is refused before activation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PricingConfigError {
    InstrumentMismatch,
    Features(FeatureConfigError),
    Volatility(VolatilityConfigError),
    Strategy(StrategyConfigError),
    /// The configured size of this side normalizes below the minimum.
    Quantity(Side),
    QuoteValidity,
    Repricing(RepricingConfigError),
}

/// FNV-1a 64 of a configuration's canonical rendering (its `Debug` form,
/// which prints every field, `f64` values in shortest round-trip form).
/// Identifies a snapshot; not cryptographic.
pub fn config_digest(config: &PricingConfig) -> u64 {
    let mut text = String::new();
    let _ = write!(text, "{config:?}");
    text.bytes().fold(0xcbf2_9ce4_8422_2325, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01b3)
    })
}

/// Inventory as pricing sees it (read from the trading state, never
/// changed). Only `position` drives the strategies.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct InventorySnapshot {
    /// Filled position.
    pub position: SignedQuantity,
    /// Position and outstanding reservations (pending, open, uncertain
    /// orders and unapplied executions): the worst-case range is
    /// `[minimum_position, maximum_position]`. Diagnostics only.
    pub exposure: Exposure,
}

impl InventorySnapshot {
    pub fn of(trading: &TradingState) -> Self {
        Self::from_exposure(trading.exposure())
    }

    fn from_exposure(exposure: Exposure) -> Self {
        Self {
            position: exposure.position,
            exposure,
        }
    }
}

/// Everything one decision computed, for the quote set and diagnostics.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PricingDecision {
    pub now: MonotonicNanos,
    pub book: BookState,
    pub features: Option<MarketFeatures>,
    pub fair_value: Option<FairValue>,
    pub volatility: VolatilityState,
    pub inventory: InventorySnapshot,
    pub strategic: Option<StrategicQuote>,
    /// Raw strategic prices (atoms) before venue normalization.
    pub raw: Option<(i128, i128)>,
    pub quotes: QuoteSet,
}

/// One full evaluation: observation, decision and repricing plan.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PricingReport {
    pub observation: Option<ObservationOutcome>,
    pub decision: PricingDecision,
    pub plan: RepricingPlan,
}

/// Counters; they saturate.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct PricingCounters {
    pub decisions: u64,
    pub two_sided: u64,
    pub one_sided: u64,
    pub no_quote: u64,
}

/// The pricing subsystem of one instrument, owned by the engine writer.
/// About 600 bytes, no heap after construction.
#[derive(Clone, Debug, PartialEq)]
pub struct PricingEngine {
    config: PricingConfig,
    strategy: Strategy,
    /// Configured sizes normalized down to the instrument rules (bid, ask).
    sizes: (Quantity, Quantity),
    volatility: VolatilityEstimator,
    repricing: RepricingState,
    digest: u64,
    counters: PricingCounters,
}

impl PricingEngine {
    /// Validates every part of `config` and precomputes the strategy
    /// coefficients. The only allocation of pricing (the digest rendering).
    pub fn new(config: PricingConfig) -> Result<Self, PricingConfigError> {
        use PricingConfigError as E;
        if config.constraints.instrument != config.instrument {
            return Err(E::InstrumentMismatch);
        }
        config.features.check().map_err(E::Features)?;
        let volatility = VolatilityEstimator::new(config.volatility).map_err(E::Volatility)?;
        let rules = &config.constraints.quantity;
        let bid = rules
            .normalize_down(config.quantity.bid)
            .ok_or(E::Quantity(Side::Buy))?;
        let ask = rules
            .normalize_down(config.quantity.ask)
            .ok_or(E::Quantity(Side::Sell))?;
        if config.quote_validity.is_zero() {
            return Err(E::QuoteValidity);
        }
        config.repricing.check().map_err(E::Repricing)?;
        let strategy = Strategy::new(config.strategy, bid, ask).map_err(E::Strategy)?;
        Ok(Self {
            config,
            strategy,
            sizes: (bid, ask),
            volatility,
            repricing: RepricingState::new(),
            digest: config_digest(&config),
            counters: PricingCounters::default(),
        })
    }

    pub const fn config(&self) -> &PricingConfig {
        &self.config
    }

    pub const fn strategy(&self) -> &Strategy {
        &self.strategy
    }

    pub const fn sizes(&self) -> (Quantity, Quantity) {
        self.sizes
    }

    pub const fn volatility(&self) -> &VolatilityEstimator {
        &self.volatility
    }

    pub const fn digest(&self) -> u64 {
        self.digest
    }

    pub const fn counters(&self) -> PricingCounters {
        self.counters
    }

    /// Feeds the volatility estimator from the current quotable book (an
    /// observation per accepted snapshot; duplicates are ignored). The
    /// engine calls it after each accepted snapshot. `None` when the book
    /// is not quotable: no observation, never a zero return.
    pub fn observe(
        &mut self,
        book: &OrderBook,
        gate: &GenerationGate,
        now: MonotonicNanos,
    ) -> Option<ObservationOutcome> {
        let view = book.quotable_view(gate, now)?;
        let meta = view.book();
        Some(self.volatility.observe(&PriceObservation {
            generation: meta.generation(),
            sequence: meta.sequence(),
            received_at: meta.received_at(),
            mid: view.mid(),
        }))
    }

    /// Computes the desired quotes. Pure (`&self`), O(1), allocation-free.
    pub fn quote(
        &self,
        book: &OrderBook,
        gate: &GenerationGate,
        trading: &TradingState,
        now: MonotonicNanos,
    ) -> PricingDecision {
        self.quote_with_inventory(book, gate, trading, now, None)
    }

    fn quote_with_inventory(
        &self,
        book: &OrderBook,
        gate: &GenerationGate,
        trading: &TradingState,
        now: MonotonicNanos,
        adjustments: Option<&InventoryQuoteInputs>,
    ) -> PricingDecision {
        let inventory = adjustments.map_or_else(
            || InventorySnapshot::of(trading),
            |adjustments| InventorySnapshot::from_exposure(adjustments.exposure),
        );
        let volatility = self.volatility.state(now);
        let mut decision = PricingDecision {
            now,
            book: book.state(gate, now),
            features: None,
            fair_value: None,
            volatility,
            inventory,
            strategic: None,
            raw: None,
            quotes: QuoteSet::none(SuppressionReason::BookNotQuotable(None)),
        };
        let Some(view) = book.quotable_view(gate, now) else {
            let reason = match decision.book {
                BookState::NonQuotable(reason) => Some(reason),
                _ => None,
            };
            decision.quotes = QuoteSet::none(SuppressionReason::BookNotQuotable(reason));
            return decision;
        };
        let none = |reason| QuoteSet::none(reason);
        let features = match MarketFeatures::extract(&view, &self.config.features, now) {
            Ok(features) => features,
            Err(error) => {
                decision.quotes = none(match error {
                    FeatureError::ClockFault => SuppressionReason::ClockFault,
                    FeatureError::BookTooOld { .. } => SuppressionReason::BookTooOld,
                    FeatureError::InvalidTop => SuppressionReason::InvalidFeatures,
                });
                return decision;
            }
        };
        decision.features = Some(features);
        if features.instrument != self.config.instrument
            || trading.instrument() != self.config.instrument
        {
            decision.quotes = none(SuppressionReason::InstrumentMismatch);
            return decision;
        }
        let fair_value = features.fair_value(self.config.fair_value);
        decision.fair_value = Some(fair_value);
        let input = StrategyInput {
            fair_value,
            market_spread: features.spread,
            position: inventory.position,
            volatility,
            now,
        };
        let strategic = match adjustments {
            Some(adjustments) => {
                let sizes = adjustments.sizes;
                if let (Err(bid), Err(ask)) = sizes {
                    decision.quotes = QuoteSet {
                        bid: quote::SideQuote::Suppressed(bid),
                        ask: quote::SideQuote::Suppressed(ask),
                    };
                    return decision;
                }
                adjustments.shift.and_then(|shift| {
                    self.strategy
                        .price_adjusted(&input, (sizes.0.ok(), sizes.1.ok()), shift)
                })
            }
            None => self.strategy.price(&input),
        };
        let strategic = match strategic {
            Ok(strategic) => strategic,
            Err(error) => {
                decision.quotes = none(error.into());
                return decision;
            }
        };
        decision.strategic = Some(strategic);
        let raw = match strategic.raw_prices() {
            Ok(raw) => raw,
            Err(error) => {
                decision.quotes = none(error.into());
                return decision;
            }
        };
        decision.raw = Some(raw);
        let Some(valid_until) = quote::valid_until(
            features.received_at,
            self.config.features.max_book_age,
            now,
            self.config.quote_validity,
        ) else {
            decision.quotes = none(SuppressionReason::ArithmeticOverflow);
            return decision;
        };
        let provenance = QuoteProvenance {
            instrument: self.config.instrument,
            generation: features.generation,
            sequence: features.sequence,
            book_received_at: features.received_at,
            created_at: now,
            valid_until,
            strategy: self.strategy.kind(),
            config_digest: adjustments.map_or(self.digest, |a| a.digest),
        };
        decision.quotes = match adjustments {
            Some(a) => quote::build_inventory_quotes(
                &self.config.constraints,
                &features,
                raw,
                a.sizes,
                self.config.crossing,
                provenance,
            ),
            None => quote::build_quotes(
                &self.config.constraints,
                &features,
                raw,
                (Some(self.sizes.0), Some(self.sizes.1)),
                self.config.crossing,
                provenance,
            ),
        };
        decision
    }

    /// Recommendations for the live orders given a decision. Updates only
    /// the repricing memory.
    pub fn reprice(&mut self, decision: &PricingDecision, trading: &TradingState) -> RepricingPlan {
        let best = decision
            .features
            .map(|f| (f.best_bid.price, f.best_ask.price));
        self.repricing.evaluate(
            &self.config.repricing,
            &decision.quotes,
            trading,
            best,
            decision.now,
        )
    }

    /// Observation, decision and repricing in one call (the engine path).
    pub fn evaluate(
        &mut self,
        book: &OrderBook,
        gate: &GenerationGate,
        trading: &TradingState,
        now: MonotonicNanos,
    ) -> PricingReport {
        let observation = self.observe(book, gate, now);
        let decision = self.quote(book, gate, trading, now);
        let plan = self.reprice(&decision, trading);
        self.count_decision(&decision);
        PricingReport {
            observation,
            decision,
            plan,
        }
    }

    fn count_decision(&mut self, decision: &PricingDecision) {
        let counters = &mut self.counters;
        counters.decisions = counters.decisions.saturating_add(1);
        let bucket = match decision.quotes.shape() {
            QuoteShape::TwoSided => &mut counters.two_sided,
            QuoteShape::BidOnly | QuoteShape::AskOnly => &mut counters.one_sided,
            QuoteShape::None => &mut counters.no_quote,
        };
        *bucket = bucket.saturating_add(1);
    }

    /// The strategy kind.
    pub fn kind(&self) -> StrategyKind {
        self.strategy.kind()
    }
}
