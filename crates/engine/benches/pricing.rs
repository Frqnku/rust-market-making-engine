//! Release-mode measurements of the Lot 05 pricing subsystem.
//!
//! ```text
//! cargo bench -p mm-engine --bench pricing -- [OPS]
//! ```
//!
//! Each operation cycles over a pool of distinct, preconstructed inputs
//! (books, observations, positions, prices) so that results are not
//! constant-folded and branches are not trivially predicted. It is warmed up
//! 20,000 times, timed individually `OPS` times (default 100,000) for
//! nearest-rank percentiles, then `OPS` times under one timer for the mean.
//! Individually timed samples include the timer cost (`timer` row): for
//! operations of a few nanoseconds the mean is the meaningful figure. Output
//! is CSV on stdout; `memory` rows give `size_of` of the pricing types.
//! Standard library only.

use mm_domain::{
    BookLevel, ExchangeOrderId, FairValue, FeeRate, InstrumentConstraints, InstrumentId,
    MAX_BOOK_DEPTH, MidPrice, OrderParams, PartsPerMillion, Price, PriceRules, Quantity,
    QuantityRules, Rounding, SignedQuantity, Spread, UnixMillis, ValidatedBookSnapshot,
};
use mm_engine::pricing::features::{FairValueSource, FeatureConfig, MarketFeatures};
use mm_engine::pricing::quote::{
    CrossingPolicy, QuoteProvenance, QuoteQuantityConfig, QuoteSet, build_quotes,
};
use mm_engine::pricing::repricing::{ReplaceMode, RepricingConfig, RepricingState};
use mm_engine::pricing::strategy::{
    AsHorizon, AvellanedaStoikov, AvellanedaStoikovConfig, DynamicSpread, DynamicSpreadConfig,
    FeeAssumptions, FixedSpread, FixedSpreadConfig, InventorySkewConfig, PricingModel,
    SpreadCapPolicy, SpreadDistance, Strategy, StrategyConfig, StrategyInput, StrategyKind,
    VolatilityFallback, arrival_term_atoms,
};
use mm_engine::pricing::volatility::{
    PriceObservation, VolatilityConfig, VolatilityEstimate, VolatilityEstimator, VolatilityState,
};
use mm_engine::pricing::{PricingConfig, PricingDecision, PricingEngine, PricingReport};
use mm_engine::{
    ExecutionEvent, ExecutionMode, GenerationGate, Input, MarketDataUpdate, MonotonicNanos,
    OrderBook, Outcome, TradingConfig, TradingState,
};
use std::hint::black_box;
use std::num::{NonZeroU8, NonZeroU64};
use std::time::{Duration, Instant};

const POOL: usize = 4_096;
const BOOKS: usize = 256;
const WARMUP: usize = 20_000;
const DEPTHS: [usize; 3] = [5, 20, MAX_BOOK_DEPTH];
const USD: u64 = 1_000_000;
const SECOND: u64 = 1_000_000_000;

/// SplitMix64.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn below(&mut self, bound: u64) -> u64 {
        self.next() % bound
    }
}

fn price(atoms: u64) -> Price {
    Price::from_atoms(atoms).expect("positive")
}

fn instrument() -> InstrumentId {
    InstrumentId::new(1).expect("nonzero")
}

fn percentile(sorted: &[u64], fraction: f64) -> u64 {
    let rank = ((fraction * sorted.len() as f64).ceil() as usize).clamp(1, sorted.len());
    sorted[rank - 1]
}

fn measure(name: &str, depth: usize, ops: usize, pool: usize, mut operation: impl FnMut(usize)) {
    for i in 0..WARMUP {
        operation(i % pool);
    }
    let mut samples = Vec::with_capacity(ops);
    for i in 0..ops {
        let started = Instant::now();
        operation(i % pool);
        samples.push(started.elapsed().as_nanos() as u64);
    }
    samples.sort_unstable();
    let started = Instant::now();
    for i in 0..ops {
        operation(i % pool);
    }
    let mean = started.elapsed().as_nanos() as f64 / ops as f64;
    println!(
        "pricing,{name},{depth},{ops},{},{},{},{},{mean:.2},{:.2}",
        percentile(&samples, 0.50),
        percentile(&samples, 0.95),
        percentile(&samples, 0.99),
        percentile(&samples, 0.999),
        1_000.0 / mean
    );
}

fn constraints() -> InstrumentConstraints {
    InstrumentConstraints {
        instrument: instrument(),
        price: PriceRules::new(1, NonZeroU8::new(5), true).expect("valid"),
        quantity: QuantityRules::from_decimals(5).expect("valid"),
        min_notional: None,
    }
}

fn side(rng: &mut Rng, top: u64, depth: usize, up: bool) -> Vec<BookLevel> {
    let mut p = top;
    (0..depth)
        .map(|_| {
            let magnitude = 10_u64.pow(1 + rng.below(6) as u32);
            let level = BookLevel {
                price: price(p),
                quantity: Quantity::from_atoms(10 * (1 + rng.below(magnitude))),
                order_count: 1 + rng.below(30) as u32,
            };
            let step = (1 + rng.below(3)) * USD;
            p = if up { p + step } else { p - step };
            level
        })
        .collect()
}

/// `BOOKS` distinct fresh books of `depth` levels (generation 1, received
/// at 10.5 s).
fn books(depth: usize, gate: &GenerationGate) -> Vec<OrderBook> {
    let mut rng = Rng(0x05_B00C + depth as u64);
    (0..BOOKS)
        .map(|i| {
            let mid = 90_000 * USD + rng.below(15_000) * USD;
            let spread = (1 + rng.below(4)) * USD;
            let mut book = OrderBook::new(instrument(), Duration::from_secs(10)).expect("book");
            let update = MarketDataUpdate {
                generation: NonZeroU64::MIN,
                sequence: NonZeroU64::MIN,
                received_at: MonotonicNanos::new(10 * SECOND + SECOND / 2),
                snapshot: ValidatedBookSnapshot::new(
                    instrument(),
                    UnixMillis::new(1_800_000_000_000 + i as u64),
                    side(&mut rng, mid, depth, false),
                    side(&mut rng, mid + spread, depth, true),
                )
                .expect("valid"),
            };
            book.apply(&update, gate).expect("accepted");
            book
        })
        .collect()
}

fn volatility_config() -> VolatilityConfig {
    VolatilityConfig {
        half_life: Duration::from_secs(60),
        min_samples: 5,
        min_elapsed: Duration::from_secs(5),
        max_gap: Duration::from_secs(30),
        max_staleness: Duration::from_secs(15),
        max_abs_return: 0.05,
    }
}

fn skew() -> InventorySkewConfig {
    InventorySkewConfig {
        target: SignedQuantity::ZERO,
        sensitivity: 20 * USD,
        max_shift: 50 * USD,
    }
}

fn dynamic_config() -> DynamicSpreadConfig {
    DynamicSpreadConfig {
        min_half_spread: SpreadDistance::Atoms(5 * USD),
        max_half_spread: SpreadDistance::Atoms(400 * USD),
        fees: FeeAssumptions {
            maker: FeeRate::from_ppm(150),
            taker: FeeRate::from_ppm(450),
        },
        adverse_selection: SpreadDistance::Relative(PartsPerMillion::new(50)),
        volatility_multiplier: 1.0,
        volatility_horizon: Duration::from_secs(30),
        market_spread_fraction: PartsPerMillion::new(500_000),
        volatility_fallback: VolatilityFallback::NoQuote,
        cap: SpreadCapPolicy::Clamp,
        inventory: Some(skew()),
    }
}

fn as_config() -> AvellanedaStoikovConfig {
    AvellanedaStoikovConfig {
        risk_aversion: 0.01,
        arrival_decay: 0.5,
        horizon: AsHorizon::Rolling(Duration::from_secs(60)),
        target: SignedQuantity::ZERO,
        max_shift: 500 * USD,
        max_half_spread: 500 * USD,
        volatility_fallback: VolatilityFallback::NoQuote,
        cap: SpreadCapPolicy::Clamp,
    }
}

fn pricing_config(strategy: StrategyConfig, depth: usize) -> PricingConfig {
    PricingConfig {
        instrument: instrument(),
        features: FeatureConfig {
            depth_levels: NonZeroU8::new(depth as u8).expect("nonzero"),
            max_book_age: Duration::from_secs(10),
        },
        fair_value: FairValueSource::Microprice,
        volatility: volatility_config(),
        strategy,
        quantity: QuoteQuantityConfig {
            bid: Quantity::from_atoms(1_000),
            ask: Quantity::from_atoms(1_000),
        },
        constraints: constraints(),
        crossing: CrossingPolicy::Suppress,
        quote_validity: Duration::from_secs(5),
        repricing: RepricingConfig {
            risk_tolerance: 0,
            opportunity_tolerance: 2 * USD,
            quantity_tolerance: Quantity::from_atoms(0),
            min_interval: Duration::from_secs(2),
            max_order_age: Duration::from_secs(60),
            replace_mode: ReplaceMode::CancelReplace,
        },
    }
}

/// A simulation trading state with one acknowledged order per side.
fn trading() -> TradingState {
    let mut state = TradingState::new(TradingConfig {
        mode: ExecutionMode::Simulation,
        ..TradingConfig::new(
            instrument(),
            mm_domain::SessionId::new(5).expect("nonzero"),
            mm_domain::CurrencyId::new(1).expect("nonzero"),
        )
    })
    .expect("valid");
    for (i, (side, p)) in [
        (mm_domain::Side::Buy, 97_000 * USD),
        (mm_domain::Side::Sell, 97_010 * USD),
    ]
    .into_iter()
    .enumerate()
    {
        let Ok(Outcome::Placed { client_id, .. }) = state.process(&Input::Place(OrderParams {
            side,
            price: price(p),
            quantity: Quantity::from_atoms(1_000),
        })) else {
            panic!("placed");
        };
        state
            .process(&Input::Execution(ExecutionEvent::Acknowledged {
                client_id,
                exchange_id: ExchangeOrderId::new(i as u64 + 1),
            }))
            .expect("ack");
    }
    state
}

/// An engine whose volatility estimate is ready at 11 s.
fn warm_engine(strategy: StrategyConfig, depth: usize, gate: &GenerationGate) -> PricingEngine {
    let mut engine = PricingEngine::new(pricing_config(strategy, depth)).expect("valid");
    let mut book = OrderBook::new(instrument(), Duration::from_secs(10)).expect("book");
    let mut rng = Rng(9);
    for sequence in 1..=10_u64 {
        let mid = 97_000 * USD + rng.below(20) * USD;
        let update = MarketDataUpdate {
            generation: NonZeroU64::MIN,
            sequence: NonZeroU64::new(sequence).expect("nonzero"),
            received_at: MonotonicNanos::new(sequence * SECOND),
            snapshot: ValidatedBookSnapshot::new(
                instrument(),
                UnixMillis::new(sequence),
                side(&mut rng, mid, 5, false),
                side(&mut rng, mid + USD, 5, true),
            )
            .expect("valid"),
        };
        book.apply(&update, gate).expect("accepted");
        engine.observe(&book, gate, MonotonicNanos::new(sequence * SECOND));
    }
    assert!(
        engine
            .volatility()
            .state(MonotonicNanos::new(11 * SECOND))
            .estimate()
            .is_some()
    );
    engine
}

fn inputs(rng: &mut Rng) -> Vec<StrategyInput> {
    (0..POOL)
        .map(|_| {
            let bid = 90_000 * USD + rng.below(15_000 * USD);
            let ask = bid + 1 + rng.below(4 * USD);
            StrategyInput {
                fair_value: FairValue::microprice(
                    BookLevel {
                        price: price(bid),
                        quantity: Quantity::from_atoms(1 + rng.below(1 << 30)),
                        order_count: 1,
                    },
                    BookLevel {
                        price: price(ask),
                        quantity: Quantity::from_atoms(1 + rng.below(1 << 30)),
                        order_count: 1,
                    },
                )
                .expect("defined"),
                market_spread: Spread::between(price(bid), price(ask)).expect("positive"),
                position: SignedQuantity::from_atoms(rng.below(4_000_000) as i128 - 2_000_000),
                volatility: VolatilityState::Ready(VolatilityEstimate {
                    variance_rate: 1e-9 * (1.0 + rng.below(1_000) as f64 / 100.0),
                    samples: 10,
                    last_observation: MonotonicNanos::new(0),
                }),
                now: MonotonicNanos::new(0),
            }
        })
        .collect()
}

/// A trait object hidden from the optimizer.
fn dynamic_model(model: &FixedSpread) -> &dyn PricingModel {
    black_box(model as &dyn PricingModel)
}

#[inline(never)]
fn generic_price<M: PricingModel>(model: &M, input: &StrategyInput) -> bool {
    model.price(input).is_ok()
}

fn main() {
    let ops = std::env::args()
        .skip(1)
        .find_map(|a| a.parse().ok())
        .unwrap_or(100_000);
    println!("kind,operation,depth,ops,p50_ns,p95_ns,p99_ns,p99_9_ns,mean_ns,m_ops_per_s");
    measure("timer", 0, ops, POOL, |_| {
        black_box(());
    });
    let gate = GenerationGate::new();
    gate.open(NonZeroU64::MIN).expect("open");
    let now = MonotonicNanos::new(11 * SECOND);
    let mut rng = Rng(0x05);
    let pool = inputs(&mut rng);
    let constraints = constraints();

    // Market features, per depth (depth levels = book depth).
    for depth in DEPTHS {
        let books = books(depth, &gate);
        let config = FeatureConfig {
            depth_levels: NonZeroU8::new(depth as u8).expect("nonzero"),
            max_book_age: Duration::from_secs(10),
        };
        measure("features", depth, ops, BOOKS, |i| {
            let view = books[i].quotable_view(&gate, now).expect("quotable");
            black_box(MarketFeatures::extract(&view, &config, now).is_ok());
        });
    }

    let tops: Vec<(BookLevel, BookLevel)> = (0..POOL)
        .map(|_| {
            let bid = 90_000 * USD + rng.below(15_000 * USD);
            // Bid quantities over many magnitudes, at least one atom.
            let shift = rng.below(40);
            let bid_quantity = (rng.next() >> shift).max(1);
            (
                BookLevel {
                    price: price(bid),
                    quantity: Quantity::from_atoms(bid_quantity),
                    order_count: 1,
                },
                BookLevel {
                    price: price(bid + 1 + rng.below(4 * USD)),
                    quantity: Quantity::from_atoms(1 + rng.below(1 << 40)),
                    order_count: 1,
                },
            )
        })
        .collect();
    measure("microprice", 0, ops, POOL, |i| {
        let (bid, ask) = black_box(tops[i]);
        black_box(FairValue::microprice(bid, ask));
    });

    // Volatility: update with a continuing sequence, and query.
    let mids: Vec<MidPrice> = (0..POOL)
        .map(|_| {
            let bid = 97_000 * USD + rng.below(50 * USD);
            MidPrice::between(price(bid), price(bid + USD))
        })
        .collect();
    let mut estimator = VolatilityEstimator::new(volatility_config()).expect("valid");
    let mut sequence = 0_u64;
    measure("volatility_update", 0, ops, POOL, |i| {
        sequence += 1;
        black_box(estimator.observe(&PriceObservation {
            generation: NonZeroU64::MIN,
            sequence: NonZeroU64::new(sequence).expect("nonzero"),
            received_at: MonotonicNanos::new(sequence * 400_000_000 + (i as u64 % 7) * 1_000),
            mid: mids[i],
        }));
    });
    let last = MonotonicNanos::new(sequence * 400_000_000);
    measure("volatility_query", 0, ops, POOL, |i| {
        let at = MonotonicNanos::new(last.get() + (i as u64 % 1_000) * 1_000);
        black_box(estimator.state(black_box(at)));
    });

    // Strategies.
    let fixed = FixedSpread::new(FixedSpreadConfig {
        half_spread: SpreadDistance::Relative(PartsPerMillion::new(300)),
        inventory: None,
    })
    .expect("valid");
    let fixed_skew = FixedSpread::new(FixedSpreadConfig {
        half_spread: SpreadDistance::Relative(PartsPerMillion::new(300)),
        inventory: Some(skew()),
    })
    .expect("valid");
    let dynamic = DynamicSpread::new(dynamic_config()).expect("valid");
    let size = Quantity::from_atoms(1_000);
    let avellaneda = AvellanedaStoikov::new(as_config(), size, size).expect("valid");
    measure("fixed_spread", 0, ops, POOL, |i| {
        black_box(fixed.price(&pool[i]).is_ok());
    });
    let skew = skew();
    measure("inventory_adjustment", 0, ops, POOL, |i| {
        black_box(skew.shift(pool[i].position).is_ok());
    });
    measure("fixed_spread_skew", 0, ops, POOL, |i| {
        black_box(fixed_skew.price(&pool[i]).is_ok());
    });
    measure("dynamic_spread", 0, ops, POOL, |i| {
        black_box(dynamic.price(&pool[i]).is_ok());
    });
    measure("avellaneda_stoikov", 0, ops, POOL, |i| {
        black_box(avellaneda.price(&pool[i]).is_ok());
    });
    let config = as_config();
    measure("avellaneda_stoikov_uncached", 0, ops, POOL, |i| {
        let term = arrival_term_atoms(
            black_box(config.risk_aversion),
            black_box(config.arrival_decay),
            black_box(size.atoms()),
        );
        black_box(avellaneda.price_with_terms(&pool[i], (term, term)).is_ok());
    });

    // Dispatch: closed enum, trait object, monomorphized generic.
    let as_enum =
        Strategy::new(StrategyConfig::AvellanedaStoikov(as_config()), size, size).expect("valid");
    let fixed_enum = Strategy::FixedSpread(fixed_skew);
    let enums = [fixed_enum, as_enum];
    measure("dispatch_enum_mixed", 0, ops, POOL, |i| {
        black_box(enums[i & 1].price(&pool[i]).is_ok());
    });
    measure("dispatch_enum_fixed", 0, ops, POOL, |i| {
        black_box(black_box(&fixed_enum).price(&pool[i]).is_ok());
    });
    measure("dispatch_dyn_fixed", 0, ops, POOL, |i| {
        black_box(dynamic_model(&fixed_skew).price(&pool[i]).is_ok());
    });
    measure("dispatch_generic_fixed", 0, ops, POOL, |i| {
        black_box(generic_price(&fixed_skew, &pool[i]));
    });

    // Normalization.
    let raw: Vec<u64> = (0..POOL)
        .map(|_| 1_000 * USD + rng.below(150_000 * USD))
        .collect();
    measure("price_normalization", 0, ops, POOL, |i| {
        let rounding = if i & 1 == 0 {
            Rounding::Down
        } else {
            Rounding::Up
        };
        black_box(
            constraints
                .price
                .normalize(black_box(raw[i]), rounding)
                .is_ok(),
        );
    });

    // Quote generation from features and raw prices.
    let books5 = books(5, &gate);
    let feature_config = FeatureConfig {
        depth_levels: NonZeroU8::new(5).expect("nonzero"),
        max_book_age: Duration::from_secs(10),
    };
    let features: Vec<MarketFeatures> = books5
        .iter()
        .map(|b| {
            MarketFeatures::extract(
                &b.quotable_view(&gate, now).expect("q"),
                &feature_config,
                now,
            )
            .expect("features")
        })
        .collect();
    let provenance = QuoteProvenance {
        instrument: instrument(),
        generation: NonZeroU64::MIN,
        sequence: NonZeroU64::MIN,
        book_received_at: now,
        created_at: now,
        valid_until: now,
        strategy: StrategyKind::FixedSpread,
        config_digest: 0,
    };
    let sizes = (Some(size), Some(size));
    measure("quote_generation", 0, ops, BOOKS, |i| {
        let f = &features[i];
        let mid = i128::from(f.mid.integer_atoms() as u64);
        let half = (i as i128 % 40 + 1) * USD as i128;
        black_box(build_quotes(
            &constraints,
            f,
            (mid - half, mid + half),
            sizes,
            CrossingPolicy::Suppress,
            provenance,
        ));
    });

    // Repricing: two live orders, default capacity (4,096 slots).
    let state = trading();
    let engine = warm_engine(StrategyConfig::AvellanedaStoikov(as_config()), 5, &gate);
    let decisions: Vec<PricingDecision> = books5
        .iter()
        .map(|b| engine.quote(b, &gate, &state, now))
        .collect();
    let repricing_config = engine.config().repricing;
    let mut repricing = RepricingState::new();
    measure("repricing", 0, ops, BOOKS, |i| {
        let d = &decisions[i];
        let best = d.features.map(|f| (f.best_bid.price, f.best_ask.price));
        black_box(repricing.evaluate(&repricing_config, &d.quotes, &state, best, now));
    });

    // Complete pipeline per depth: observation (refused as older here),
    // features, fair value, volatility state, strategy, quotes, repricing.
    for depth in DEPTHS {
        let books = books(depth, &gate);
        for (name, strategy) in [
            (
                "pipeline_fixed",
                StrategyConfig::FixedSpread(FixedSpreadConfig {
                    half_spread: SpreadDistance::Relative(PartsPerMillion::new(300)),
                    inventory: Some(skew),
                }),
            ),
            (
                "pipeline_dynamic",
                StrategyConfig::DynamicSpread(dynamic_config()),
            ),
            (
                "pipeline_avellaneda",
                StrategyConfig::AvellanedaStoikov(as_config()),
            ),
        ] {
            let mut engine = warm_engine(strategy, depth, &gate);
            measure(name, depth, ops, BOOKS, |i| {
                black_box(engine.evaluate(&books[i], &gate, &state, now));
            });
        }
    }

    for (name, size) in [
        ("PricingEngine", size_of::<PricingEngine>()),
        ("PricingConfig", size_of::<PricingConfig>()),
        ("Strategy", size_of::<Strategy>()),
        ("VolatilityEstimator", size_of::<VolatilityEstimator>()),
        ("RepricingState", size_of::<RepricingState>()),
        ("MarketFeatures", size_of::<MarketFeatures>()),
        ("QuoteSet", size_of::<QuoteSet>()),
        ("PricingDecision", size_of::<PricingDecision>()),
        ("PricingReport", size_of::<PricingReport>()),
        ("StrategyInput", size_of::<StrategyInput>()),
    ] {
        println!("memory,{name},{size}");
    }
}
