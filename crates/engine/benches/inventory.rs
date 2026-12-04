//! Allocation-free decision measurements with explicit observation paths.

#[path = "../tests/pricing_support/mod.rs"]
mod pricing_support;
#[path = "../tests/pricing_support/inventory.rs"]
mod settings;

use mm_domain::{CumulativeQuantity, CurrencyId, ExchangeOrderId, OrderParams, SessionId, Side};
use mm_engine::inventory::{
    InventoryAnalytics, InventoryEngine, InventoryInput, InventoryPolicy, Regime, Utilization,
    capacity, pressure_ppm, price_adjustment, unwinding,
};
use mm_engine::pricing::repricing::{CancelReason, Recommendation, ReplaceMode, ReplaceReason};
use mm_engine::pricing::strategy::{StrategyConfig, VolatilityFallback, arrival_term_atoms};
use mm_engine::pricing::volatility::{ObservationOutcome, ObservationRefusal};
use mm_engine::pricing::{InventoryPricingEngine, PricingEngine};
use mm_engine::{
    AccountingStatus, ExecutionEvent, ExecutionMode, Exposure, Input, MonotonicNanos, Outcome,
    TradingConfig, TradingState,
};
use pricing_support::{Market, Rng, USD, as_config, instrument, pricing_config, qty};
use settings::{config, position};
use std::hint::black_box;
use std::mem::size_of;
use std::time::Instant;

const WARM: usize = 5_000;
const MASK: usize = 511;

fn measure(name: &str, occupancy: &str, n: usize, mut run: impl FnMut(usize)) {
    for i in 0..WARM {
        run(i);
    }
    let mut samples = Vec::with_capacity(n);
    for i in WARM..WARM + n {
        let start = Instant::now();
        run(i);
        samples.push(start.elapsed().as_nanos());
    }
    let start = Instant::now();
    for i in WARM + n..WARM + 2 * n {
        run(i);
    }
    let mean = start.elapsed().as_nanos() as f64 / n as f64;
    samples.sort_unstable();
    let percentile = |per_mille: usize| samples[(n * per_mille).div_ceil(1000) - 1];
    println!(
        "{name},{occupancy},{n},{mean:.3},{},{},{},{},{:.3}",
        percentile(500),
        percentile(950),
        percentile(990),
        percentile(999),
        1000.0 / mean,
    );
}

fn trading(count: usize, release: bool, size: u64) -> TradingState {
    let mut cfg = TradingConfig::new(
        instrument(),
        SessionId::new(1).unwrap(),
        CurrencyId::new(1).unwrap(),
    );
    cfg.mode = ExecutionMode::Simulation;
    let mut trading = TradingState::new(cfg).unwrap();
    let mut ids = Vec::with_capacity(count);
    for i in 0..count {
        let params = OrderParams {
            side: if i % 2 == 0 { Side::Buy } else { Side::Sell },
            price: pricing_support::price((100_000 + i as u64 % 8) * USD),
            quantity: qty(size),
        };
        let Outcome::Placed { client_id, .. } = trading.process(&Input::Place(params)).unwrap()
        else {
            unreachable!("benchmark placement");
        };
        ids.push(client_id);
        if !release || i < 2 {
            trading
                .process(&Input::Execution(ExecutionEvent::Acknowledged {
                    client_id,
                    exchange_id: ExchangeOrderId::new(i as u64 + 1),
                }))
                .unwrap();
        }
    }
    if release {
        for &client_id in &ids[2..] {
            trading
                .process(&Input::Execution(ExecutionEvent::PlacementRejected {
                    client_id,
                }))
                .unwrap();
        }
    }
    trading
}

fn input(q: i128, buy: u128, sell: u128) -> InventoryInput {
    InventoryInput {
        exposure: Exposure {
            position: position(q),
            reserved_buy: CumulativeQuantity::from_atoms(buy),
            reserved_sell: CumulativeQuantity::from_atoms(sell),
        },
        accounting: AccountingStatus::Provisional,
        block: None,
        fills: 0,
        restatements: 0,
    }
}

fn primitives(n: usize) {
    let cfg = config(InventoryPolicy::Nonlinear);
    let mut rng = Rng(0x0006_BEAC);
    let inputs: Vec<_> = (0..=MASK)
        .map(|_| {
            input(
                i128::from(rng.below(25_000)) - 12_500,
                u128::from(rng.below(5_000)),
                u128::from(rng.below(5_000)),
            )
        })
        .collect();
    let distances: Vec<_> = inputs
        .iter()
        .map(|sample| sample.exposure.position.magnitude())
        .collect();
    let mut engine = InventoryEngine::new(cfg).unwrap();
    let decisions: Vec<_> = inputs
        .iter()
        .map(|input| engine.evaluate_sample(*input, MonotonicNanos::new(0)))
        .collect();
    let rules = pricing_support::btc_constraints().quantity;
    measure("timer", "none", n, |i| {
        black_box(i);
    });
    measure("capacity", "none", n, |i| {
        let q = black_box(inputs[i & MASK].exposure.position.atoms());
        black_box((
            capacity(q, 10_000, Side::Buy),
            capacity(q, -10_000, Side::Sell),
        ));
    });
    measure("utilization", "none", n, |i| {
        black_box(Utilization::new(black_box(distances[i & MASK]), 10_000));
    });
    let mut regime = Regime::Neutral;
    measure("regime_transition", "none", n, |i| {
        let distance = black_box(distances[i & MASK]);
        regime = regime.transition(
            Utilization::new(distance, 10_000),
            distance <= 100,
            cfg.thresholds,
        );
        black_box(regime);
    });
    for (name, weight) in [
        ("linear_pressure", 0),
        ("nonlinear_pressure", cfg.curvature),
    ] {
        measure(name, "none", n, |i| {
            black_box(pressure_ppm(
                black_box(distances[i & MASK]),
                10_000,
                100,
                black_box(weight),
            ));
        });
    }
    measure("price_adjustment", "none", n, |i| {
        let pressure = black_box(decisions[i & MASK].policy.unwrap().pressure);
        black_box(price_adjustment(pressure, cfg.max_price_shift_atoms));
    });
    measure("quantity_adjustment", "none", n, |i| {
        let policy = black_box(decisions[i & MASK].policy.unwrap());
        black_box((
            policy.size(Side::Buy, rules, 0),
            policy.size(Side::Sell, rules, 40),
        ));
    });
    measure("unwinding", "none", n, |i| {
        black_box(unwinding(
            cfg,
            black_box(decisions[i & MASK].state.unwrap().projected_regime),
        ));
    });
    let mut analytics = InventoryAnalytics::default();
    let mut original = input(7_500, 300, 600);
    measure("analytics_update", "none", n, |i| {
        original.fills = i as u64;
        original.exposure.position = position(if i % 2 == 0 { 7_500 } else { 7_501 });
        let mut state = decisions[i & MASK].state.unwrap();
        state.actual = original.exposure.position;
        black_box(&mut analytics).observe(MonotonicNanos::new(i as u64), Ok(state), original);
    });
    assert!(analytics.metrics().is_ok());
    measure("inventory_varied", "none", n, |i| {
        black_box(
            engine.evaluate_sample(black_box(inputs[i & MASK]), MonotonicNanos::new(i as u64)),
        );
    });

    let sizes: Vec<_> = (0..=MASK).map(|_| 10 + rng.below(50_000) * 10).collect();
    let term = |q| arrival_term_atoms(0.8, 0.1, q);
    let full_width = |q, arrival| 12.0 * (q as f64 / 1e6) / 2.0 * 1e6 + arrival;
    let exact: Vec<_> = (1..=50_000).map(|i| term(10 * i)).collect();
    let buckets: [f64; 126] = std::array::from_fn(|i| term(10 + 4_000 * i as u64));
    let err = sizes
        .iter()
        .map(|&q| {
            let bucket = ((q - 10) / 4_000) as usize;
            let bucket_size = 10 + 4_000 * bucket as u64;
            (full_width(q, exact[(q / 10 - 1) as usize]) - full_width(bucket_size, buckets[bucket]))
                .abs()
        })
        .fold(0.0, f64::max);
    eprintln!(
        "bucket_max_half_spread_error_atoms={err:.3} bucket_bytes={} exact_table_bytes={}",
        size_of::<[f64; 126]>(),
        exact.capacity() * size_of::<f64>()
    );
    measure("as_recompute", "none", n, |i| {
        black_box(term(black_box(sizes[i & MASK])));
    });
    measure("as_bucket_lookup", "none", n, |i| {
        black_box(buckets[((black_box(sizes[i & MASK]) - 10) / 4_000) as usize]);
    });
    measure("as_exact_table_lookup", "none", n, |i| {
        black_box(exact[(black_box(sizes[i & MASK]) / 10 - 1) as usize]);
    });
}

fn pipelines(n: usize) {
    let mut market = Market::new();
    let books: Vec<_> = (0..WARM + 2 * n)
        .map(|i| {
            let time = MonotonicNanos::new((i as u64 + 1) * 5_000_000);
            let center = (100_000 + (i % 17) as u64) * USD;
            market.deep(center - 100 * USD, center + 100 * USD, 5, time);
            (market.book.clone(), time)
        })
        .collect();
    let mut cfg = config(InventoryPolicy::Nonlinear);
    cfg.analytics = true;
    cfg.maximum_position = position(1_000_000);
    cfg.minimum_position = position(-1_000_000);
    let mut strategy = as_config();
    strategy.volatility_fallback = VolatilityFallback::VarianceRate(1e-8);
    let pricing = pricing_config(StrategyConfig::AvellanedaStoikov(strategy));
    for (occupancy, count, release) in [
        ("low", 2, false),
        ("released", 3_000, true),
        ("retained", 3_000, false),
    ] {
        let trading = trading(count, release, 20);
        let mut inventory = InventoryEngine::new(cfg).unwrap();
        measure("snapshot_extraction", occupancy, n, |i| {
            black_box(InventoryInput::of(black_box(&trading)));
            black_box(i);
        });
        measure("inventory_decision", occupancy, n, |i| {
            black_box(inventory.evaluate(black_box(&trading), MonotonicNanos::new(i as u64)));
        });
        let mut legacy = PricingEngine::new(pricing).unwrap();
        legacy.observe(&books[0].0, &market.gate, books[0].1);
        let decision = legacy.quote(&books[0].0, &market.gate, &trading, books[0].1);
        measure("legacy_repricing", occupancy, n, |_| {
            black_box(legacy.reprice(black_box(&decision), &trading));
        });
        for path in ["accepted", "duplicate", "older"] {
            let mut pipeline = InventoryPricingEngine::new(pricing, cfg).unwrap();
            let seed = usize::from(path == "older");
            if path != "accepted" {
                pipeline.evaluate(&books[seed].0, &market.gate, &trading, books[seed].1);
            }
            let mut observed = None;
            let name = format!("pipeline_{path}");
            measure(&name, occupancy, n, |i| {
                let (book, time) = if path == "accepted" {
                    (&books[i].0, books[i].1)
                } else {
                    (&books[0].0, books[seed].1)
                };
                observed = black_box(pipeline.evaluate(book, &market.gate, &trading, time))
                    .pricing
                    .observation;
            });
            assert!(matches!(
                (path, observed),
                ("accepted", Some(ObservationOutcome::Updated { .. }))
                    | ("duplicate", Some(ObservationOutcome::Duplicate))
                    | (
                        "older",
                        Some(ObservationOutcome::Refused(
                            ObservationRefusal::SequenceRegression
                        ))
                    )
            ));
        }
        eprintln!(
            "occupancy={occupancy} historically_occupied={count} retained={} trading_heap_bytes={}",
            trading.orders().retained(),
            trading.heap_bytes()
        );
    }
    let trading = trading(2, false, 1_000);
    let mut cfg = config(InventoryPolicy::Static);
    cfg.quantity.base.buy = qty(950);
    cfg.quantity.base.sell = qty(950);
    cfg.quantity.maximum = qty(950);
    let mut pricing = pricing;
    pricing.repricing.quantity_tolerance = qty(100);
    pricing.repricing.min_interval = std::time::Duration::from_secs(5);
    let (book, time) = &books[0];
    for (name, mode) in [
        ("pipeline_inventory_amend", ReplaceMode::Amend),
        ("pipeline_inventory_cancel", ReplaceMode::CancelReplace),
    ] {
        pricing.repricing.replace_mode = mode;
        let mut pipeline = InventoryPricingEngine::new(pricing, cfg).unwrap();
        let mut action = None;
        measure(name, "low", n, |_| {
            action = Some(
                black_box(pipeline.evaluate(book, &market.gate, &trading, *time))
                    .pricing
                    .plan
                    .bid,
            );
        });
        assert!(matches!(
            (mode, action),
            (
                ReplaceMode::Amend,
                Some(Recommendation::Amend {
                    reason: ReplaceReason::InventoryCapacity,
                    ..
                })
            ) | (
                ReplaceMode::CancelReplace,
                Some(Recommendation::Cancel {
                    reason: CancelReason::BeforeReplacement(ReplaceReason::InventoryCapacity),
                    ..
                })
            )
        ));
    }
    eprintln!(
        "bench_books_bytes={} sample_bytes={}",
        books.capacity() * size_of::<(mm_engine::OrderBook, MonotonicNanos)>(),
        n * size_of::<u128>()
    );
}

fn main() {
    let n: usize = std::env::args()
        .nth(1)
        .map(|arg| arg.parse().unwrap())
        .unwrap_or(10_000);
    assert!(n > 0);
    println!("operation,occupancy,n,mean_ns,p50_ns,p95_ns,p99_ns,p99_9_ns,m_ops_s");
    primitives(n);
    pipelines(n);
    eprintln!(
        "inventory_engine_bytes={} inventory_decision_bytes={} pipeline_bytes={} pipeline_report_bytes={} analytics_bytes={}",
        size_of::<InventoryEngine>(),
        size_of::<mm_engine::inventory::InventoryDecision>(),
        size_of::<InventoryPricingEngine>(),
        size_of::<mm_engine::pricing::InventoryPricingReport>(),
        size_of::<InventoryAnalytics>(),
    );
}
