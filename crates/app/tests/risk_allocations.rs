//! One test process, so allocator measurements exclude concurrent test code.
#[path = "../../engine/tests/risk_support/mod.rs"]
mod risk_support;

use mm_domain::Side;
use mm_engine::GenerationGate;
use mm_engine::risk::{JournalLimits, Rejection, RiskEngine, RiskEvent};
use risk_support::{activate, cancel, market, place, settings, time};
use std::hint::black_box;
use std::sync::Arc;
use std::time::Duration;

#[global_allocator]
static ALLOCATOR: dhat::Alloc = dhat::Alloc;

#[test]
fn steady_state_risk_evaluation_monitoring_and_permits_allocate_nothing() {
    const CYCLES: usize = 4_000;
    let (trading, mut risk, _) = settings();
    risk.max_market_age = Duration::from_secs(5);
    risk.max_valuation_age = Duration::from_secs(5);
    risk.max_private_age = Duration::from_secs(5);
    let journal = JournalLimits::new(
        2 * CYCLES + 10,
        2 * CYCLES + 1,
        1,
        trading.orders.order_capacity,
    );
    let _profiler = dhat::Profiler::builder().testing().build();
    let gate = Arc::new(GenerationGate::new());
    let mut engine = RiskEngine::new(trading, risk, journal, Arc::clone(&gate)).unwrap();
    activate(&mut engine, &gate);
    let events: Vec<_> = (0..CYCLES)
        .map(|i| market(1, i as u64 + 2, i as u64 * 32 + 3))
        .collect();
    let noncurrent = market(2, 1, 1);
    let baseline = dhat::HeapStats::get();
    let working = engine.authorize(place(Side::Buy, 990, 1), time(2)).unwrap();
    let working = engine.consume(working, time(2)).unwrap().client_id();
    for (i, update) in events.iter().enumerate() {
        let nanos = i as u64 * 32 + 3;
        let now = time(nanos);
        engine
            .observe(RiskEvent::Market(Arc::clone(&noncurrent)), now)
            .unwrap();
        engine
            .observe(RiskEvent::Market(Arc::clone(update)), now)
            .unwrap();
        let config = black_box(place(Side::Sell, 1002, 20 + i as u64 % 8));
        black_box(engine.snapshot(now));
        black_box(engine.evaluate(config, now)).unwrap();
        assert_eq!(
            engine.evaluate(place(Side::Sell, 1002, 51), now),
            Err(Rejection::OrderQuantity)
        );
        let unused = engine.authorize(config, now).unwrap();
        engine.abandon(unused, now).unwrap();
        let expires = engine.authorize(config, now).unwrap();
        assert_eq!(
            engine.consume(expires, time(nanos + 10)).unwrap_err(),
            Rejection::Expired
        );
    }
    let now = time(CYCLES as u64 * 32 + 3);
    engine.observe(RiskEvent::Halt, now).unwrap();
    let proposal = engine.plan_emergency(0, 4, now).proposal.unwrap();
    let permit = engine.authorize(proposal, now).unwrap();
    let cancelled = engine.consume(permit, now).unwrap();
    assert_eq!(cancelled.client_id(), working);
    assert!(matches!(
        engine.evaluate(cancel(working), now),
        Err(Rejection::Order(_))
    ));
    let end = dhat::HeapStats::get();
    assert_eq!(end.total_blocks - baseline.total_blocks, 0);
    assert_eq!(end.total_bytes - baseline.total_bytes, 0);
    println!(
        "risk cycles={CYCLES} allocations=0 bytes=0 engine_inline={} engine_heap={}",
        size_of::<RiskEngine>(),
        engine.heap_bytes()
    );

    let (mut recovering, _gate) = risk_support::setup();
    risk_support::observed(&mut recovering, RiskEvent::QueueFault, 2);
    let before = dhat::HeapStats::get();
    recovering.reconstruct(time(2)).unwrap();
    let after = dhat::HeapStats::get();
    println!(
        "writer replacement allocations={} bytes={} heap={}",
        after.total_blocks - before.total_blocks,
        after.total_bytes - before.total_bytes,
        recovering.heap_bytes()
    );
    let proof = risk_support::empty_post_replacement_proof(&mut recovering, 2);
    let before = dhat::HeapStats::get();
    let outcome = recovering.observe(proof, time(2)).unwrap();
    let after = dhat::HeapStats::get();
    assert!(matches!(
        outcome,
        mm_engine::risk::EventOutcome::Trading(Ok(mm_engine::Outcome::Restated { .. }))
    ));
    println!(
        "empty recovery restatement allocations={} bytes={} heap={}",
        after.total_blocks - before.total_blocks,
        after.total_bytes - before.total_bytes,
        recovering.heap_bytes()
    );
}
