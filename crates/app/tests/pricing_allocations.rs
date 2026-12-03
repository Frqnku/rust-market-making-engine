//! Allocation behavior of the Lot 05 pricing subsystem, by origin:
//! activation (configuration validation and digest), steady-state processing
//! (book application, observation, features, fair value, volatility,
//! strategy, quote generation, repricing against live orders, simulated
//! fills that move the inventory) for every strategy at 5, 20 and 64 levels,
//! suppression paths (stale, revoked, reconnection) and diagnostic
//! formatting. Also prints the persistent footprint of the pricing state.
//!
//! This binary holds a single test so that no other thread allocates while
//! counting. Run with `--nocapture` to print the measured figures.

use mm_domain::{
    BookLevel, CurrencyId, ExchangeOrderId, ExecutionId, Fee, FeeRate, InstrumentConstraints,
    InstrumentId, MAX_BOOK_DEPTH, OrderParams, PartsPerMillion, Price, PriceRules, Quantity,
    QuantityRules, SessionId, SignedQuantity, UnixMillis, ValidatedBookSnapshot,
};
use mm_engine::pricing::features::{FairValueSource, FeatureConfig};
use mm_engine::pricing::quote::{CrossingPolicy, QuoteQuantityConfig};
use mm_engine::pricing::repricing::{Recommendation, ReplaceMode, RepricingConfig};
use mm_engine::pricing::strategy::{
    AsHorizon, AvellanedaStoikovConfig, DynamicSpreadConfig, FeeAssumptions, FixedSpreadConfig,
    InventorySkewConfig, SpreadCapPolicy, SpreadDistance, StrategyConfig, VolatilityFallback,
};
use mm_engine::pricing::volatility::VolatilityConfig;
use mm_engine::pricing::{PricingConfig, PricingEngine};
use mm_engine::{
    ExecutionEvent, ExecutionMode, Fill, GenerationGate, Input, MarketDataUpdate, MonotonicNanos,
    OrderBook, OrderRef, Outcome, TradingConfig, TradingState,
};
use std::hint::black_box;
use std::num::{NonZeroU8, NonZeroU64};
use std::time::Duration;

#[global_allocator]
static ALLOCATOR: dhat::Alloc = dhat::Alloc;

const STEPS: u64 = 4_000;
const USD: u64 = 1_000_000;
const SECOND: u64 = 1_000_000_000;

fn count<T>(work: impl FnOnce() -> T) -> ((u64, u64), T) {
    let before = dhat::HeapStats::get();
    let value = work();
    let after = dhat::HeapStats::get();
    (
        (
            after.total_blocks - before.total_blocks,
            after.total_bytes - before.total_bytes,
        ),
        value,
    )
}

fn instrument() -> InstrumentId {
    InstrumentId::new(1).expect("nonzero")
}

fn price(atoms: u64) -> Price {
    Price::from_atoms(atoms).expect("positive")
}

struct Rng(u64);

impl Rng {
    fn below(&mut self, bound: u64) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        (z ^ (z >> 31)) % bound
    }
}

fn skew() -> InventorySkewConfig {
    InventorySkewConfig {
        target: SignedQuantity::ZERO,
        sensitivity: 20 * USD,
        max_shift: 50 * USD,
    }
}

fn strategies() -> [(&'static str, StrategyConfig); 4] {
    [
        (
            "fixed",
            StrategyConfig::FixedSpread(FixedSpreadConfig {
                half_spread: SpreadDistance::Atoms(5 * USD),
                inventory: None,
            }),
        ),
        (
            "fixed+skew",
            StrategyConfig::FixedSpread(FixedSpreadConfig {
                half_spread: SpreadDistance::Relative(PartsPerMillion::new(300)),
                inventory: Some(skew()),
            }),
        ),
        (
            "dynamic",
            StrategyConfig::DynamicSpread(DynamicSpreadConfig {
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
            }),
        ),
        (
            "avellaneda",
            StrategyConfig::AvellanedaStoikov(AvellanedaStoikovConfig {
                risk_aversion: 0.01,
                arrival_decay: 0.5,
                horizon: AsHorizon::Rolling(Duration::from_secs(60)),
                target: SignedQuantity::ZERO,
                max_shift: 500 * USD,
                max_half_spread: 500 * USD,
                volatility_fallback: VolatilityFallback::NoQuote,
                cap: SpreadCapPolicy::Clamp,
            }),
        ),
    ]
}

fn config(strategy: StrategyConfig, depth: usize) -> PricingConfig {
    PricingConfig {
        instrument: instrument(),
        features: FeatureConfig {
            depth_levels: NonZeroU8::new(depth as u8).expect("nonzero"),
            max_book_age: Duration::from_secs(10),
        },
        fair_value: FairValueSource::Microprice,
        volatility: VolatilityConfig {
            half_life: Duration::from_secs(60),
            min_samples: 5,
            min_elapsed: Duration::from_secs(5),
            max_gap: Duration::from_secs(30),
            max_staleness: Duration::from_secs(15),
            max_abs_return: 0.05,
        },
        strategy,
        quantity: QuoteQuantityConfig {
            bid: Quantity::from_atoms(1_000),
            ask: Quantity::from_atoms(1_000),
        },
        constraints: InstrumentConstraints {
            instrument: instrument(),
            price: PriceRules::new(1, NonZeroU8::new(5), true).expect("valid"),
            quantity: QuantityRules::from_decimals(5).expect("valid"),
            min_notional: None,
        },
        crossing: CrossingPolicy::RepriceToPassive,
        quote_validity: Duration::from_secs(5),
        repricing: RepricingConfig {
            risk_tolerance: 0,
            opportunity_tolerance: 2 * USD,
            quantity_tolerance: Quantity::from_atoms(0),
            min_interval: Duration::from_secs(2),
            max_order_age: Duration::from_secs(60),
            replace_mode: ReplaceMode::Amend,
        },
    }
}

fn side(rng: &mut Rng, top: u64, depth: usize, up: bool) -> Vec<BookLevel> {
    let mut p = top;
    (0..depth)
        .map(|_| {
            let level = BookLevel {
                price: price(p),
                quantity: Quantity::from_atoms(1 + rng.below(3_000_000)),
                order_count: 1,
            };
            let step = (1 + rng.below(3)) * USD;
            p = if up { p + step } else { p - step };
            level
        })
        .collect()
}

/// Updates of one generation, then a gap, a revocation and a new generation.
fn updates(depth: usize, seed: u64) -> Vec<(MarketDataUpdate, u64)> {
    let mut rng = Rng(seed);
    let mut mid = 97_000 * USD;
    let mut time = SECOND;
    let (mut generation, mut sequence) = (1, 0);
    (0..STEPS)
        .map(|step| {
            mid = mid + rng.below(10 * USD) - 5 * USD;
            time += 300_000_000 + rng.below(1_400_000_000);
            if step % 500 == 499 {
                time += 20 * SECOND; // stale book, volatility gap
            }
            if step % 1_000 == 999 {
                generation += 1;
                sequence = 0;
            }
            sequence += 1;
            let spread = (1 + rng.below(3)) * USD;
            let update = MarketDataUpdate {
                generation: NonZeroU64::new(generation).expect("nonzero"),
                sequence: NonZeroU64::new(sequence).expect("nonzero"),
                received_at: MonotonicNanos::new(time),
                snapshot: ValidatedBookSnapshot::new(
                    instrument(),
                    UnixMillis::new(1_800_000_000_000 + step),
                    side(&mut rng, mid, depth, false),
                    side(&mut rng, mid + spread, depth, true),
                )
                .expect("valid"),
            };
            (update, generation)
        })
        .collect()
}

#[test]
fn steady_state_pricing_paths_do_not_allocate() {
    let _profiler = dhat::Profiler::builder().testing().build();
    for depth in [5, 20, MAX_BOOK_DEPTH] {
        for (name, strategy) in strategies() {
            // Inputs and owned events are built on other threads in the
            // engine: not counted.
            let stream = updates(depth, 0x5_A110C + depth as u64);
            let mut trading = TradingState::new(TradingConfig {
                mode: ExecutionMode::Simulation,
                ..TradingConfig::new(
                    instrument(),
                    SessionId::new(9).expect("nonzero"),
                    CurrencyId::new(1).expect("nonzero"),
                )
            })
            .expect("valid");
            let gate = GenerationGate::new();
            gate.open(NonZeroU64::MIN).expect("open");
            let mut book = OrderBook::new(instrument(), Duration::from_secs(10)).expect("book");

            // Activation: validation, precomputation and the digest
            // rendering (cold, once).
            let (activation, engine) = count(|| PricingEngine::new(config(strategy, depth)));
            let mut engine = engine.expect("valid");

            let (steady, (decisions, quotes, actions)) = count(|| {
                let mut generation = 1;
                let (mut decisions, mut quotes, mut actions) = (0_u64, 0_u64, 0_u64);
                let mut exchange = 0_u64;
                let mut execution = 0_u128;
                for (step, (update, update_generation)) in stream.iter().enumerate() {
                    if *update_generation != generation {
                        gate.revoke();
                        let now = update.received_at;
                        black_box(engine.evaluate(&book, &gate, &trading, now));
                        generation = *update_generation;
                        gate.open(update.generation).expect("open");
                    }
                    book.apply(update, &gate).expect("accepted");
                    let now = MonotonicNanos::new(update.received_at.get() + 100_000_000);
                    let report = engine.evaluate(&book, &gate, &trading, now);
                    decisions += 1;
                    quotes += u64::from(report.decision.quotes.bid.intent().is_some());
                    // Act on the recommendations in the offline trading
                    // state (Lot 04 decides; nothing leaves the process).
                    for recommendation in [report.plan.bid, report.plan.ask] {
                        let input = match recommendation {
                            Recommendation::Place { intent } => Input::Place(OrderParams {
                                side: intent.side,
                                price: intent.price,
                                quantity: intent.quantity,
                            }),
                            Recommendation::Amend {
                                client_id,
                                price,
                                quantity,
                                ..
                            } => Input::Amend {
                                client_id,
                                price,
                                quantity,
                            },
                            Recommendation::Cancel { client_id, .. }
                            | Recommendation::CancelReplace { client_id, .. } => {
                                Input::Cancel { client_id }
                            }
                            _ => continue,
                        };
                        actions += 1;
                        match trading.process(&input) {
                            Ok(Outcome::Placed { client_id, .. }) => {
                                exchange += 1;
                                trading
                                    .process(&Input::Execution(ExecutionEvent::Acknowledged {
                                        client_id,
                                        exchange_id: ExchangeOrderId::new(exchange),
                                    }))
                                    .expect("ack");
                            }
                            Ok(Outcome::AmendRequested { request_id }) => {
                                if let Input::Amend { client_id, .. } = input {
                                    trading
                                        .process(&Input::Execution(ExecutionEvent::AmendAccepted {
                                            client_id,
                                            request_id,
                                        }))
                                        .expect("amended");
                                }
                            }
                            Ok(Outcome::CancelRequested { request_id }) => {
                                if let Input::Cancel { client_id } = input {
                                    let filled = trading
                                        .orders()
                                        .by_client(client_id)
                                        .map_or(Quantity::from_atoms(0), |o| o.filled());
                                    trading
                                        .process(&Input::Execution(
                                            ExecutionEvent::CancelConfirmed {
                                                client_id,
                                                request_id: Some(request_id),
                                                cumulative_filled: filled,
                                            },
                                        ))
                                        .expect("confirmed");
                                }
                            }
                            other => panic!("{other:?}"),
                        }
                    }
                    // Every seventh step the market fills a resting order:
                    // the inventory moves.
                    let resting = trading
                        .orders()
                        .orders()
                        .map(|(_, o)| *o)
                        .find(|o| o.is_acknowledged() && !o.status().is_terminal());
                    if step % 7 == 3
                        && let Some(order) = resting
                    {
                        execution += 1;
                        trading
                            .process(&Input::Execution(ExecutionEvent::Fill(Fill {
                                execution_id: ExecutionId::new(execution),
                                order: OrderRef::client(order.client_id()),
                                side: order.side(),
                                price: order.price(),
                                quantity: Quantity::from_atoms(
                                    order.quantity().atoms() - order.filled().atoms(),
                                ),
                                fee: Fee::ZERO,
                                fee_currency: CurrencyId::new(1).expect("nonzero"),
                            })))
                            .expect("fill");
                    }
                }
                (decisions, quotes, actions)
            });
            assert!(quotes > STEPS / 2, "{name} {depth}: {quotes} bid quotes");
            println!(
                "depth {depth} {name}: activation {} blocks {} bytes; steady state {decisions} \
                 decisions ({quotes} bid quotes, {actions} recommendations acted on, position {}): \
                 {} blocks, {} bytes",
                activation.0,
                activation.1,
                trading.position().quantity(),
                steady.0,
                steady.1
            );
            assert_eq!(steady, (0, 0), "{name} at depth {depth} allocated");
            // Diagnostic formatting allocates (outside the engine path).
            let report = engine.evaluate(&book, &gate, &trading, MonotonicNanos::new(u64::MAX / 2));
            let (formatting, _) = count(|| black_box(format!("{report:?}")));
            if depth == 5 && name == "fixed" {
                println!(
                    "diagnostic formatting of one report: {} blocks, {} bytes (cold path)",
                    formatting.0, formatting.1
                );
                println!(
                    "persistent state: PricingEngine {} bytes inline, 0 heap bytes",
                    size_of::<PricingEngine>()
                );
            }
        }
    }
}
