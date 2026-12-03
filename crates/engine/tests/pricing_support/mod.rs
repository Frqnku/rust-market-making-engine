//! Builders shared by the pricing tests: a market (book and gate) driven in
//! virtual time, the documented BTC perpetual constraints and illustrative
//! (not calibrated) configurations.

#![allow(dead_code)]

use mm_domain::{
    BookLevel, FeeRate, InstrumentConstraints, InstrumentId, MAX_BOOK_DEPTH, PartsPerMillion,
    Price, PriceRules, Quantity, QuantityRules, SignedQuantity, UnixMillis, ValidatedBookSnapshot,
};
use mm_engine::pricing::features::{FairValueSource, FeatureConfig};
use mm_engine::pricing::quote::{CrossingPolicy, QuoteQuantityConfig};
use mm_engine::pricing::repricing::{ReplaceMode, RepricingConfig};
use mm_engine::pricing::strategy::{
    AsHorizon, AvellanedaStoikovConfig, DynamicSpreadConfig, FeeAssumptions, FixedSpreadConfig,
    InventorySkewConfig, SpreadCapPolicy, SpreadDistance, StrategyConfig, VolatilityFallback,
};
use mm_engine::pricing::volatility::VolatilityConfig;
use mm_engine::pricing::{PricingConfig, PricingEngine};
use mm_engine::{GenerationGate, MarketDataUpdate, MonotonicNanos, OrderBook};
use std::num::{NonZeroU8, NonZeroU64};
use std::time::Duration;

pub const USD: u64 = 1_000_000;
pub const SECOND: u64 = 1_000_000_000;

pub fn instrument() -> InstrumentId {
    InstrumentId::new(1).expect("nonzero")
}

pub fn price(atoms: u64) -> Price {
    Price::from_atoms(atoms).expect("positive")
}

pub fn qty(atoms: u64) -> Quantity {
    Quantity::from_atoms(atoms)
}

pub fn at(seconds: u64) -> MonotonicNanos {
    MonotonicNanos::new(seconds * SECOND)
}

pub fn level(p: u64, q: u64) -> BookLevel {
    BookLevel {
        price: price(p),
        quantity: qty(q),
        order_count: 1,
    }
}

/// BTC perpetual (szDecimals 5): one fractional digit, five significant
/// figures, integer exception; 0.00001 BTC lots; no minimum notional.
pub fn btc_constraints() -> InstrumentConstraints {
    InstrumentConstraints {
        instrument: instrument(),
        price: PriceRules::new(1, NonZeroU8::new(5), true).expect("valid"),
        quantity: QuantityRules::from_decimals(5).expect("valid"),
        min_notional: None,
    }
}

/// A book and its gate, updated in virtual time.
pub struct Market {
    pub book: OrderBook,
    pub gate: GenerationGate,
    pub generation: u64,
    pub sequence: u64,
}

impl Market {
    pub fn new() -> Self {
        let gate = GenerationGate::new();
        gate.open(NonZeroU64::MIN).expect("open");
        Self {
            book: OrderBook::new(instrument(), Duration::from_secs(10)).expect("positive"),
            gate,
            generation: 1,
            sequence: 0,
        }
    }

    /// Applies a snapshot of the current generation received at `time`.
    pub fn push(&mut self, bids: &[BookLevel], asks: &[BookLevel], time: MonotonicNanos) {
        self.sequence += 1;
        let update = MarketDataUpdate {
            generation: NonZeroU64::new(self.generation).expect("nonzero"),
            sequence: NonZeroU64::new(self.sequence).expect("nonzero"),
            received_at: time,
            snapshot: ValidatedBookSnapshot::new(
                instrument(),
                UnixMillis::new(1_800_000_000_000 + self.sequence),
                bids.to_vec(),
                asks.to_vec(),
            )
            .expect("valid"),
        };
        self.book.apply(&update, &self.gate).expect("accepted");
    }

    /// A one-level book around `bid` and `ask` (atoms) with quantities.
    pub fn top(&mut self, bid: u64, bid_qty: u64, ask: u64, ask_qty: u64, time: MonotonicNanos) {
        self.push(&[level(bid, bid_qty)], &[level(ask, ask_qty)], time);
    }

    /// A `depth`-level book stepping one dollar away from the top.
    pub fn deep(&mut self, bid: u64, ask: u64, depth: usize, time: MonotonicNanos) {
        assert!(depth <= MAX_BOOK_DEPTH);
        let bids: Vec<_> = (0..depth as u64)
            .map(|i| level(bid - i * USD, 100_000 + i * 1_000))
            .collect();
        let asks: Vec<_> = (0..depth as u64)
            .map(|i| level(ask + i * USD, 120_000 + i * 1_000))
            .collect();
        self.push(&bids, &asks, time);
    }

    /// Reconnection: a new generation (no snapshot yet).
    pub fn reconnect(&mut self) {
        self.generation += 1;
        self.sequence = 0;
        self.gate
            .open(NonZeroU64::new(self.generation).expect("nonzero"))
            .expect("open");
    }
}

pub fn volatility_config() -> VolatilityConfig {
    VolatilityConfig {
        half_life: Duration::from_secs(60),
        min_samples: 5,
        min_elapsed: Duration::from_secs(5),
        max_gap: Duration::from_secs(30),
        max_staleness: Duration::from_secs(15),
        max_abs_return: 0.05,
    }
}

pub fn skew() -> InventorySkewConfig {
    InventorySkewConfig {
        target: SignedQuantity::ZERO,
        // 20 USD per BTC of deviation, at most 50 USD.
        sensitivity: 20 * USD,
        max_shift: 50 * USD,
    }
}

pub fn fixed(
    half_spread: SpreadDistance,
    inventory: Option<InventorySkewConfig>,
) -> StrategyConfig {
    StrategyConfig::FixedSpread(FixedSpreadConfig {
        half_spread,
        inventory,
    })
}

pub fn dynamic_config() -> DynamicSpreadConfig {
    DynamicSpreadConfig {
        min_half_spread: SpreadDistance::Atoms(5 * USD),
        max_half_spread: SpreadDistance::Atoms(200 * USD),
        fees: FeeAssumptions {
            maker: FeeRate::from_ppm(150),
            taker: FeeRate::from_ppm(450),
        },
        adverse_selection: SpreadDistance::Relative(PartsPerMillion::new(50)),
        volatility_multiplier: 1.0,
        volatility_horizon: Duration::from_secs(30),
        market_spread_fraction: PartsPerMillion::new(500_000),
        volatility_fallback: VolatilityFallback::NoQuote,
        cap: SpreadCapPolicy::Suppress,
        inventory: Some(skew()),
    }
}

pub fn as_config() -> AvellanedaStoikovConfig {
    AvellanedaStoikovConfig {
        risk_aversion: 0.01,
        arrival_decay: 0.5,
        horizon: AsHorizon::Rolling(Duration::from_secs(60)),
        target: SignedQuantity::ZERO,
        max_shift: 500 * USD,
        max_half_spread: 500 * USD,
        volatility_fallback: VolatilityFallback::NoQuote,
        cap: SpreadCapPolicy::Suppress,
    }
}

pub fn repricing_config() -> RepricingConfig {
    RepricingConfig {
        risk_tolerance: 0,
        opportunity_tolerance: 2 * USD,
        quantity_tolerance: qty(0),
        min_interval: Duration::from_secs(2),
        max_order_age: Duration::from_secs(60),
        replace_mode: ReplaceMode::CancelReplace,
    }
}

pub fn pricing_config(strategy: StrategyConfig) -> PricingConfig {
    PricingConfig {
        instrument: instrument(),
        features: FeatureConfig {
            depth_levels: NonZeroU8::new(5).expect("nonzero"),
            max_book_age: Duration::from_secs(10),
        },
        fair_value: FairValueSource::Midpoint,
        volatility: volatility_config(),
        strategy,
        quantity: QuoteQuantityConfig {
            bid: qty(1_000),
            ask: qty(1_000),
        },
        constraints: btc_constraints(),
        crossing: CrossingPolicy::Suppress,
        quote_validity: Duration::from_secs(5),
        repricing: repricing_config(),
    }
}

pub fn engine(strategy: StrategyConfig) -> PricingEngine {
    PricingEngine::new(pricing_config(strategy)).expect("valid configuration")
}

/// SplitMix64.
pub struct Rng(pub u64);

impl Rng {
    pub fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    pub fn below(&mut self, bound: u64) -> u64 {
        self.next() % bound
    }
}
