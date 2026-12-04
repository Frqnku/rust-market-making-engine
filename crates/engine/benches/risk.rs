//! Release timings for the offline risk writer. No transport or durable I/O.
#[path = "../tests/pricing_support/inventory.rs"]
mod inventory_support;
#[path = "../tests/pricing_support/mod.rs"]
mod pricing_support;
#[path = "../tests/risk_support/mod.rs"]
mod risk_support;

use mm_domain::{Side, SignedQuantity};
use mm_engine::inventory::InventoryPolicy;
use mm_engine::pricing::InventoryPricingEngine;
use mm_engine::pricing::strategy::{FixedSpreadConfig, SpreadDistance, StrategyConfig};
use mm_engine::pricing::volatility::{ObservationOutcome, ObservationRefusal};
use mm_engine::risk::{ExposureMetrics, JournalLimits, Rejection, RiskEngine, RiskEvent};
use mm_engine::{ExecutionEvent, GenerationGate, Input};
use risk_support::*;
use std::hint::black_box;
use std::sync::Arc;
use std::time::{Duration, Instant};

const WARM: usize = 1_000;

fn report(operation: &str, occupancy: &str, samples: &mut [u128], mean: f64) {
    samples.sort_unstable();
    let percentile = |per_mille| samples[(samples.len() * per_mille as usize).div_ceil(1000) - 1];
    println!(
        "{operation},{occupancy},{},{mean:.3},{},{},{},{},{:.3}",
        samples.len(),
        percentile(500),
        percentile(950),
        percentile(990),
        percentile(999),
        1000.0 / mean
    );
}

fn measure(operation: &str, occupancy: &str, n: usize, mut run: impl FnMut(usize)) {
    for index in 0..WARM {
        run(index);
    }
    let mut samples = Vec::with_capacity(n);
    for index in WARM..WARM + n {
        let start = Instant::now();
        run(index);
        samples.push(start.elapsed().as_nanos());
    }
    let start = Instant::now();
    for index in WARM + n..WARM + 2 * n {
        run(index);
    }
    report(
        operation,
        occupancy,
        &mut samples,
        start.elapsed().as_nanos() as f64 / n as f64,
    );
}

fn staged<Fixture, Work, Result>(
    operation: &str,
    n: usize,
    mut fixture: Fixture,
    mut setup: impl FnMut(&mut Fixture, usize) -> Work,
    mut run: impl FnMut(&mut Fixture, Work) -> Result,
    mut finish: impl FnMut(&mut Fixture, Result, usize),
) {
    let mut samples = Vec::with_capacity(n);
    for index in 0..WARM + n {
        let work = setup(&mut fixture, index);
        let start = Instant::now();
        let result = black_box(run(&mut fixture, work));
        let elapsed = start.elapsed().as_nanos();
        if index >= WARM {
            samples.push(elapsed);
        }
        finish(&mut fixture, result, index);
    }
    let mean = samples.iter().sum::<u128>() as f64 / n as f64;
    report(operation, "low", &mut samples, mean);
}

fn engine(capacity: usize, records: usize) -> RiskEngine {
    let (mut trading, mut risk, _) = settings();
    trading.orders.order_capacity = capacity;
    trading.orders.tombstone_capacity = capacity * 2;
    trading.orders.execution_capacity = capacity * 4;
    risk.max_long = qty_wide(1_000_000);
    risk.max_short = qty_wide(1_000_000);
    risk.max_retained = capacity;
    risk.max_per_side = capacity;
    risk.max_outstanding_buy = qty_wide(1_000_000);
    risk.max_outstanding_sell = qty_wide(1_000_000);
    risk.max_outstanding_notional = money(1_000_000_000);
    risk.max_position_notional = money(1_000_000_000);
    risk.max_market_age = Duration::from_secs(60);
    risk.max_valuation_age = Duration::from_secs(60);
    risk.max_private_age = Duration::from_millis(10);
    risk.collateral = None;
    let limit = rate(1_000_000, 1);
    risk.requests.exposure = limit;
    risk.requests.placement = limit;
    risk.requests.amendment = limit;
    let gate = Arc::new(GenerationGate::new());
    let mut engine = RiskEngine::new(
        trading,
        risk,
        JournalLimits::new(records, records, 16, capacity),
        Arc::clone(&gate),
    )
    .unwrap();
    activate(&mut engine, &gate);
    engine
}

fn evaluate(n: usize) {
    for (occupancy, retained, historical) in
        [("low", 1, 1), ("released", 1, 768), ("retained", 768, 768)]
    {
        let mut engine = engine(1024, 800);
        let mut ids = Vec::with_capacity(historical);
        for index in 0..historical {
            let client =
                handoff(&mut engine, place(Side::Buy, 980 + index as u64 % 8, 1), 2).client_id();
            ids.push(client);
        }
        for client_id in &ids[retained..] {
            fact(
                &mut engine,
                Input::Execution(ExecutionEvent::PlacementRejected {
                    client_id: *client_id,
                }),
                2,
            )
            .unwrap();
        }
        if historical != retained {
            // Fixture-only rejections drove the failure limit. Restore a
            // qualified state before evaluating the released-arena case.
            ack(&mut engine, ids[0], 2);
            reconcile(&mut engine, empty_history(), 2);
            observed(&mut engine, RiskEvent::ResetExecutionFailures, 2);
        }
        let orders = engine.reservations();
        measure("snapshot", occupancy, n, |index| {
            black_box(engine.snapshot(time(3 + index as u64)));
        });
        measure("position_and_notional", occupancy, n, |index| {
            let position = SignedQuantity::from_atoms((index % 127) as i128 - 63);
            black_box(ExposureMetrics::from_reservations(
                black_box(position),
                black_box(orders),
                price(1000),
            ))
            .unwrap();
        });
        assert!(
            engine
                .evaluate(place(Side::Sell, 1010, 10), time(3))
                .is_ok()
        );
        measure("pretrade_passed", occupancy, n, |index| {
            black_box(engine.evaluate(
                black_box(place(Side::Sell, 1010 + index as u64 % 7, 10)),
                time(3),
            ))
            .unwrap();
        });
        for (name, proposal, now, reason) in [
            (
                "reject_quantity",
                place(Side::Sell, 1010, 51),
                3,
                Rejection::OrderQuantity,
            ),
            (
                "reject_deviation",
                place(Side::Sell, 1026, 10),
                3,
                Rejection::PriceDeviation,
            ),
            (
                "reject_notional",
                place(Side::Sell, 1010, 50),
                3,
                Rejection::OrderNotional,
            ),
            (
                "reject_private_age",
                place(Side::Sell, 1010, 10),
                10_000_001,
                Rejection::PrivateHealth,
            ),
        ] {
            assert_eq!(engine.evaluate(proposal, time(now)), Err(reason));
            measure(name, occupancy, n, |index| {
                let _ =
                    black_box(engine.evaluate(black_box(proposal), time(now + (index % 2) as u64)));
            });
        }
        observed(&mut engine, RiskEvent::Halt, 3);
        measure("emergency_scan", occupancy, n, |index| {
            black_box(engine.plan_emergency((index % 3) as u32, 256, time(3)));
        });
        eprintln!(
            "occupancy={occupancy} retained={retained} historical={historical} engine_heap_bytes={}",
            engine.heap_bytes()
        );
    }
}

fn lifecycle(n: usize) {
    let records = 2 * n + 4 * WARM + 20;
    measure("timer", "none", n, |index| {
        black_box(index);
    });
    let (trading, mut risk, journal) = settings();
    risk.requests.exposure = rate(1, 100);
    let gate = Arc::new(GenerationGate::new());
    let mut limited = RiskEngine::new(trading, risk, journal, Arc::clone(&gate)).unwrap();
    activate(&mut limited, &gate);
    let _ = handoff(&mut limited, place(Side::Buy, 990, 1), 2);
    measure("reject_rate", "low", n, |index| {
        assert_eq!(
            black_box(limited.evaluate(place(Side::Sell, 1010, 10), time(2 + index as u64 % 8))),
            Err(Rejection::RateLimited)
        );
    });
    let candidate =
        |index: usize| place(Side::Buy, 980 + index as u64 % 10, 10 + index as u64 % 10);
    staged(
        "reserve_and_issue",
        n,
        engine(16, records),
        |_, index| (candidate(index), time(index as u64 * 32 + 2)),
        |engine, (proposal, at)| (engine.authorize(proposal, at).unwrap(), at),
        |engine, (permit, at), _| engine.abandon(permit, at).unwrap(),
    );
    staged(
        "consume",
        n,
        engine(16, records),
        |engine, index| {
            let at = time(index as u64 * 32 + 2);
            (engine.authorize(candidate(index), at).unwrap(), at)
        },
        |engine, (permit, at)| (engine.consume(permit, at).unwrap(), at),
        |engine, (handoff, at), _| {
            let client_id = handoff.client_id();
            fact(
                engine,
                Input::Execution(ExecutionEvent::CancelConfirmed {
                    client_id,
                    request_id: None,
                    cumulative_filled: qty(0),
                }),
                at.get(),
            )
            .unwrap();
        },
    );
    staged(
        "expire_and_release",
        n,
        engine(16, records),
        |engine, index| {
            let at = time(index as u64 * 32 + 2);
            (
                engine.authorize(candidate(index), at).unwrap(),
                time(at.get() + 10),
            )
        },
        |engine, (permit, at)| engine.consume(permit, at).unwrap_err(),
        |_, reason, _| assert_eq!(reason, Rejection::Expired),
    );
    staged(
        "abandon",
        n,
        engine(16, records),
        |engine, index| {
            let at = time(index as u64 * 32 + 2);
            (engine.authorize(candidate(index), at).unwrap(), at)
        },
        |engine, (permit, at)| engine.abandon(permit, at).unwrap(),
        |_, _, _| {},
    );
    let mut state = engine(16, records);
    let permit = state.authorize(candidate(0), time(2)).unwrap();
    measure("permit_revalidation", "low", n, |index| {
        black_box(state.permit_status(black_box(&permit), time(2 + index as u64 % 8))).unwrap();
    });
    state.abandon(permit, time(2)).unwrap();
    staged(
        "kill_switch_activation",
        n,
        engine(16, records),
        |_, index| index as u64 + 2,
        |engine, now| {
            observed(engine, RiskEvent::Halt, now);
            now
        },
        |engine, now, _| {
            observed(engine, RiskEvent::ResetManualHalt, now);
        },
    );
    staged(
        "posttrade_mark",
        n,
        engine(16, records),
        |_, index| account(1, index as u64 + 2, Some(price(1000 + index as u64 % 7))),
        |engine, mark| {
            engine
                .observe(RiskEvent::Account(mark), mark.observed_at)
                .unwrap()
        },
        |_, _, _| {},
    );
    let mut state = engine(16, records);
    measure("posttrade_timer", "low", n, |index| {
        observed(&mut state, RiskEvent::Timer, index as u64 + 2);
    });
}

fn recovery(n: usize) {
    use mm_engine::Outcome;
    use mm_engine::risk::EventOutcome;
    let cold_samples = (n / 10).max(1000);
    let mut example = setup().0;
    let original_bytes = example.heap_bytes();
    observed(&mut example, RiskEvent::QueueFault, 2);
    example.reconstruct(time(2)).unwrap();
    let replacement_bytes = example.heap_bytes();
    eprintln!(
        "cold_samples={cold_samples} original_heap_bytes={original_bytes} replacement_heap_bytes={replacement_bytes}"
    );
    staged(
        "writer_replacement",
        cold_samples,
        None,
        |fixture, index| {
            let mut engine = setup().0;
            let now = 2 + index as u64 % 7;
            observed(&mut engine, RiskEvent::QueueFault, now);
            *fixture = Some(engine);
            time(now)
        },
        |fixture, now| fixture.as_mut().unwrap().reconstruct(now).unwrap(),
        |_, _, _| {},
    );
    staged(
        "recovery_restatement_empty",
        cold_samples,
        None,
        |fixture, index| {
            let mut engine = setup().0;
            let now = 2 + index as u64 % 7;
            observed(&mut engine, RiskEvent::QueueFault, now);
            engine.reconstruct(time(now)).unwrap();
            let proof = empty_post_replacement_proof(&mut engine, now);
            *fixture = Some(engine);
            (proof, time(now))
        },
        |fixture, (event, now)| fixture.as_mut().unwrap().observe(event, now).unwrap(),
        |_, outcome, _| {
            assert!(matches!(
                outcome,
                EventOutcome::Trading(Ok(Outcome::Restated { .. }))
            ))
        },
    );
}

fn pipeline(n: usize) {
    for path in ["accepted", "duplicate", "older"] {
        let mut risk = engine(16, 2 * n + WARM + 20);
        let mut pricing =
            pricing_support::pricing_config(StrategyConfig::FixedSpread(FixedSpreadConfig {
                half_spread: SpreadDistance::Atoms(12),
                inventory: None,
            }));
        pricing.constraints = risk.config().constraints;
        let mut inventory = inventory_support::config(InventoryPolicy::Static);
        inventory.quantity.base.buy = qty(10);
        inventory.quantity.base.sell = qty(10);
        inventory.quantity.minimum = qty(1);
        inventory.quantity.maximum = qty(20);
        let mut pricing = InventoryPricingEngine::new(pricing, inventory).unwrap();
        let mut previous = risk.book().clone();
        let mut updates = Vec::new();
        if path == "accepted" {
            updates = (0..WARM + 2 * n)
                .map(|index| market(1, index as u64 + 2, index as u64 + 2))
                .collect();
        } else {
            observed(&mut risk, RiskEvent::Market(market(1, 2, 2)), 2);
            pricing.evaluate(risk.book(), risk.gate(), risk.state(), time(2));
            if path == "duplicate" {
                previous = risk.book().clone();
            }
        }
        let operation = format!("pipeline_{path}");
        let mut observation = None;
        let mut admissions = 0;
        let mut evaluations = 0;
        measure(&operation, "low", n, |index| {
            let (book, at) = if path == "accepted" {
                let at = index as u64 + 2;
                observed(
                    &mut risk,
                    RiskEvent::Market(Arc::clone(&updates[index])),
                    at,
                );
                (risk.book(), at)
            } else {
                (&previous, 2)
            };
            let report = pricing.evaluate(book, risk.gate(), risk.state(), time(at));
            let proposals = risk.repricing_proposals(report.pricing.plan);
            for proposal in proposals.into_iter().flatten() {
                evaluations += 1;
                admissions += usize::from(black_box(risk.evaluate(proposal, time(at))).is_ok());
            }
            observation = black_box(report.pricing.observation);
        });
        assert!(matches!(
            (path, observation),
            ("accepted", Some(ObservationOutcome::Updated { .. }))
                | ("duplicate", Some(ObservationOutcome::Duplicate))
                | (
                    "older",
                    Some(ObservationOutcome::Refused(
                        ObservationRefusal::SequenceRegression
                    ))
                )
        ));
        assert!(evaluations > 0);
        assert_eq!(admissions > 0, path != "older");
        eprintln!(
            "pipeline={path} updates={} sample_bytes={} evaluations={evaluations} admissions={admissions}",
            updates.len(),
            n * size_of::<u128>()
        );
    }
}

fn main() {
    let n: usize = std::env::args()
        .nth(1)
        .map(|value| value.parse().unwrap())
        .unwrap_or(10_000);
    assert!(n >= 1000);
    println!("operation,occupancy,count,mean_ns,p50_ns,p95_ns,p99_ns,p99_9_ns,m_ops_s");
    eprintln!(
        "engine_inline_bytes={} warm_per_workload={WARM}",
        size_of::<RiskEngine>()
    );
    lifecycle(n);
    evaluate(n);
    pipeline(n);
    recovery(n);
}
