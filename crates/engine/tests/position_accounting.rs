//! Position accounting through the engine: weighted average cost across
//! multiple prices, fees, funding, valuation, extreme values, and atomicity:
//! a refused event leaves orders, position, fees, funding, reservations and
//! execution identities unchanged.

mod support;

use mm_domain::{
    ClientOrderId, Fee, Funding, FundingId, MidPrice, Notional, Pnl, QUOTE_AMOUNT_SCALE, Side,
    ValuationPrice,
};
use mm_engine::position::{FundingError, FundingOutcome};
use mm_engine::{
    EventFault, ExecutionEvent, Fill, FundingEvent, Input, MonotonicNanos, OrderRef, Outcome,
    ProcessError, ReconciliationReason, TradingConfig, TradingState, Valuation, ValuationError,
    ValuationSource,
};
use std::time::Duration;
use support::*;

const BTC: u64 = 1_000_000;
const USD: u64 = 1_000_000;

fn funding(id: u64, amount: i128) -> Input {
    Input::Funding(FundingEvent {
        id: FundingId::new(id),
        amount: Funding::from_atoms(amount),
        currency: usd(),
    })
}

fn valuation(source: ValuationSource, price: ValuationPrice, at: u64) -> Valuation {
    Valuation {
        source,
        price,
        observed_at: MonotonicNanos::new(at),
    }
}

#[test]
fn weighted_average_cost_across_prices_with_partial_close_and_flip() {
    let mut h = Harness::new();
    // Buy 1 BTC at 60,000 and 0.5 BTC at 61,000.
    let a = h.open(buy(60_000 * USD, 2 * BTC), 1);
    h.fill(1, a, Side::Buy, 60_000 * USD, BTC).expect("fill");
    h.fill(2, a, Side::Buy, 61_000 * USD, BTC / 2)
        .expect("fill");
    let position = h.state.position();
    assert_eq!(position.quantity().atoms(), 1_500_000);
    let cost = 60_000 * USD as i128 * BTC as i128 + 61_000 * USD as i128 * (BTC / 2) as i128;
    assert_eq!(position.entry_cost().atoms(), cost);
    // Average entry 60,333.333… is never stored; its exact ratio is.
    assert_eq!(
        position.accounting().average_entry_price(),
        Some((Notional::from_atoms(cost).expect("positive"), 1_500_000))
    );
    // Sell 0.7 BTC at 62,000: allocated ⌊cost × 0.7 / 1.5⌋.
    let s = h.open(sell(62_000 * USD, 2 * BTC), 2);
    let outcome = h
        .fill(3, s, Side::Sell, 62_000 * USD, 700_000)
        .expect("fill");
    let Outcome::Filled { effect, .. } = outcome else {
        panic!("filled");
    };
    let allocated = cost * 700_000 / 1_500_000;
    assert_eq!(effect.allocated_cost.atoms(), allocated);
    assert_eq!(
        effect.realized.atoms(),
        62_000 * USD as i128 * 700_000 - allocated
    );
    assert_eq!(
        h.state.position().entry_cost().atoms(),
        cost - allocated,
        "residual kept"
    );
    // Sell 1.3 BTC at 59,000: closes 0.8 (all remaining cost) and opens 0.5 short.
    let Outcome::Filled { effect, .. } = h
        .fill(4, s, Side::Sell, 59_000 * USD, 1_300_000)
        .expect("fill")
    else {
        panic!("filled");
    };
    assert_eq!((effect.closed, effect.opened), (800_000, 500_000));
    assert_eq!(effect.allocated_cost.atoms(), cost - allocated);
    let position = h.state.position();
    assert_eq!(position.quantity().atoms(), -500_000);
    assert_eq!(
        position.entry_cost().atoms(),
        59_000 * USD as i128 * 500_000
    );
    // Conservation: R − sign(q)·C equals the signed cash flow.
    let flow = 62_000 * USD as i128 * 700_000 + 59_000 * USD as i128 * 1_300_000 - cost;
    assert_eq!(
        position.realized().atoms() + position.entry_cost().atoms(),
        flow
    );
    // Buy 0.5 back at 58,000: flat, zero cost, everything realized.
    let b = h.open(buy(58_000 * USD, BTC), 3);
    h.fill(5, b, Side::Buy, 58_000 * USD, 500_000)
        .expect("fill");
    let position = h.state.position();
    assert!(position.quantity().is_zero());
    assert!(position.entry_cost().is_zero());
    assert_eq!(
        position.realized().atoms(),
        flow - 58_000 * USD as i128 * 500_000
    );
}

#[test]
fn fees_are_applied_exactly_once_with_rebates_negative() {
    let mut h = Harness::new();
    let order = h.open(buy(100, 10), 1);
    h.event(fill_event(
        1,
        OrderRef::client(order),
        Side::Buy,
        100,
        4,
        250,
    ))
    .expect("fill");
    h.event(fill_event(
        2,
        OrderRef::client(order),
        Side::Buy,
        100,
        4,
        -100,
    ))
    .expect("rebate");
    assert_eq!(
        h.event(fill_event(
            2,
            OrderRef::client(order),
            Side::Buy,
            100,
            4,
            -100
        )),
        Ok(Outcome::DuplicateExecution)
    );
    assert_eq!(h.state.position().fees(), Fee::from_atoms(150));
    assert_eq!(h.state.position().fills_applied(), 2);
    // A conflicting payload under the same identity is refused.
    let conflict = h.event(fill_event(
        2,
        OrderRef::client(order),
        Side::Buy,
        100,
        4,
        -99,
    ));
    assert!(matches!(
        conflict,
        Err(ProcessError::Event {
            reason: ReconciliationReason::ContradictoryEvent,
            fault: EventFault::ExecutionConflict,
            ..
        })
    ));
    assert_eq!(h.state.position().fees(), Fee::from_atoms(150));
}

#[test]
fn funding_is_signed_and_deduplicated_by_identity() {
    let mut h = Harness::new();
    assert_eq!(
        h.run(funding(1, 500)),
        Ok(Outcome::Funding(FundingOutcome::Applied))
    );
    assert_eq!(
        h.run(funding(2, -200)),
        Ok(Outcome::Funding(FundingOutcome::Applied))
    );
    assert_eq!(
        h.run(funding(1, 500)),
        Ok(Outcome::Funding(FundingOutcome::Duplicate))
    );
    assert_eq!(h.state.position().funding(), Funding::from_atoms(300));
    let conflict = h.run(funding(1, 501));
    assert!(matches!(
        conflict,
        Err(ProcessError::Event {
            reason: ReconciliationReason::ContradictoryEvent,
            fault: EventFault::Funding(FundingError::Conflict),
            ..
        })
    ));
    let mismatch = h.run(Input::Funding(FundingEvent {
        id: FundingId::new(3),
        amount: Funding::from_atoms(1),
        currency: other_currency(),
    }));
    assert!(matches!(
        mismatch,
        Err(ProcessError::Event {
            reason: ReconciliationReason::CurrencyMismatch,
            ..
        })
    ));
    assert_eq!(h.state.position().funding(), Funding::from_atoms(300));
}

#[test]
fn funding_below_the_eviction_watermark_cannot_be_proven_new() {
    let config = TradingConfig {
        funding_capacity: 2,
        ..config()
    };
    let mut h = Harness::with(config);
    for id in [10, 20, 30] {
        h.run(funding(id, 1)).expect("applied");
    }
    // 10 was evicted: the watermark is 10.
    let old = h.run(funding(10, 1));
    assert!(matches!(
        old,
        Err(ProcessError::Event {
            reason: ReconciliationReason::DeduplicationUncertain,
            fault: EventFault::Funding(FundingError::Unverifiable),
            ..
        })
    ));
    let older = h.run(funding(5, 1));
    assert!(older.is_err(), "never seen, but not provably new");
    assert_eq!(
        h.run(funding(20, 1)),
        Ok(Outcome::Funding(FundingOutcome::Duplicate))
    );
    // Above the watermark, an out-of-order new identifier is accepted; it
    // evicts 20, which moves the watermark to 20.
    assert_eq!(
        h.run(funding(15, 1)),
        Ok(Outcome::Funding(FundingOutcome::Applied))
    );
    assert!(
        h.run(funding(20, 1)).is_err(),
        "evicted: no longer provable"
    );
    assert_eq!(
        h.run(funding(30, 1)),
        Ok(Outcome::Funding(FundingOutcome::Duplicate))
    );
    assert_eq!(h.state.position().funding(), Funding::from_atoms(4));
}

#[test]
fn net_pnl_uses_an_exact_fresh_valuation_and_refuses_missing_or_stale_ones() {
    let mut h = Harness::new();
    let order = h.open(buy(100, 3), 1);
    h.event(fill_event(1, OrderRef::client(order), Side::Buy, 100, 3, 7))
        .expect("fill");
    h.run(funding(1, 2)).expect("funding");
    let max_age = Duration::from_nanos(1_000);
    let mid = ValuationPrice::from_mid(MidPrice::between(price(100), price(101)));
    let fresh = valuation(ValuationSource::Mid, mid, 5_000);
    let report = h
        .state
        .pnl(Some(&fresh), MonotonicNanos::new(5_999), max_age);
    // 100.5 × 3 − 300 = 1.5 → 1 (rounded down); net = 0 + 1 − 7 + 2.
    assert_eq!(report.unrealized, Ok(Pnl::from_atoms(1)));
    assert_eq!(report.net, Ok(Pnl::from_atoms(-4)));
    assert_eq!(
        report.valuation.map(|v| v.source),
        Some(ValuationSource::Mid)
    );
    let stale = h
        .state
        .pnl(Some(&fresh), MonotonicNanos::new(6_000), max_age);
    assert_eq!(
        stale.unrealized,
        Err(ValuationError::Stale {
            age: Duration::from_nanos(1_000)
        })
    );
    assert!(stale.net.is_err(), "no net PnL without a current valuation");
    assert_eq!(stale.realized, Pnl::ZERO);
    let missing = h.state.pnl(None, MonotonicNanos::new(6_000), max_age);
    assert_eq!(missing.unrealized, Err(ValuationError::Missing));
    let future = h
        .state
        .pnl(Some(&fresh), MonotonicNanos::new(4_999), max_age);
    assert_eq!(future.unrealized, Err(ValuationError::ClockFault));
    let mark = valuation(
        ValuationSource::Mark,
        ValuationPrice::from_price(price(90)),
        5_000,
    );
    let marked = h
        .state
        .pnl(Some(&mark), MonotonicNanos::new(5_000), max_age);
    assert_eq!(marked.unrealized, Ok(Pnl::from_atoms(-30)));
}

/// Asserts that `input` is refused and leaves every financial structure
/// identical, then returns the refusal reason.
fn refused_without_mutation(h: &mut Harness, input: Input) -> ReconciliationReason {
    let before = h.state.clone();
    let result = h.run(input);
    let Err(ProcessError::Event { reason, .. }) = result else {
        panic!("expected a refused event, got {result:?}");
    };
    assert!(h.state.orders() == before.orders(), "orders changed");
    assert!(h.state.position() == before.position(), "position changed");
    assert_eq!(h.state.exposure(), before.exposure());
    assert!(h.state.reconciliation().required().contains(reason));
    reason
}

#[test]
fn failures_during_preparation_mutate_no_financial_state() {
    let mut h = Harness::with(small_config(8, 8, 3));
    let order = h.open(buy(100, 10), 1);
    h.fill(1, order, Side::Buy, 100, 2).expect("fill");
    let fill = |execution, order_ref, side, p, q| fill_event(execution, order_ref, side, p, q, 0);
    let cases = [
        // Invalid identities.
        (
            Input::Execution(fill(
                10,
                OrderRef {
                    client_id: None,
                    exchange_id: None,
                },
                Side::Buy,
                100,
                1,
            )),
            ReconciliationReason::InvalidEvent,
        ),
        (
            Input::Execution(fill(11, OrderRef::both(order, xid(2)), Side::Buy, 100, 1)),
            ReconciliationReason::ConflictingIdentifiers,
        ),
        // Invalid quantity.
        (
            Input::Execution(fill(12, OrderRef::client(order), Side::Buy, 100, 0)),
            ReconciliationReason::InvalidEvent,
        ),
        // Contradictory execution data.
        (
            Input::Execution(fill(13, OrderRef::client(order), Side::Buy, 100, 9)),
            ReconciliationReason::ContradictoryEvent,
        ),
        (
            Input::Execution(fill(14, OrderRef::client(order), Side::Sell, 100, 1)),
            ReconciliationReason::ContradictoryEvent,
        ),
        (
            Input::Execution(fill(1, OrderRef::client(order), Side::Buy, 101, 2)),
            ReconciliationReason::ContradictoryEvent,
        ),
        // Currency.
        (
            Input::Execution(ExecutionEvent::Fill(Fill {
                fee_currency: other_currency(),
                ..match fill(15, OrderRef::client(order), Side::Buy, 100, 1) {
                    ExecutionEvent::Fill(fill) => fill,
                    _ => unreachable!(),
                }
            })),
            ReconciliationReason::CurrencyMismatch,
        ),
        // Unknown order.
        (
            Input::Execution(fill(
                16,
                OrderRef::client(ClientOrderId::from_u128(1)),
                Side::Buy,
                100,
                1,
            )),
            ReconciliationReason::UnknownOrder,
        ),
    ];
    for (input, expected) in cases {
        assert_eq!(refused_without_mutation(&mut h, input), expected);
    }

    // Arithmetic overflow: price × quantity beyond i128.
    let mut h = Harness::new();
    let huge = h.open(buy(u64::MAX, u64::MAX), 1);
    let reason = refused_without_mutation(
        &mut h,
        Input::Execution(fill_event(
            1,
            OrderRef::client(huge),
            Side::Buy,
            u64::MAX,
            u64::MAX,
            0,
        )),
    );
    assert_eq!(reason, ReconciliationReason::ArithmeticOverflow);

    // Fee overflow refuses the whole fill, although its accounting fits.
    let mut h = Harness::new();
    let order = h.open(buy(100, 10), 1);
    h.event(fill_event(
        1,
        OrderRef::client(order),
        Side::Buy,
        100,
        1,
        i128::MAX,
    ))
    .expect("fill");
    let reason = refused_without_mutation(
        &mut h,
        Input::Execution(fill_event(2, OrderRef::client(order), Side::Buy, 100, 1, 1)),
    );
    assert_eq!(reason, ReconciliationReason::ArithmeticOverflow);
    assert_eq!(h.position(), 1);

    // Deduplication capacity and uncertainty.
    let mut h = Harness::with(small_config(4, 4, 1));
    let order = h.open(buy(100, 10), 1);
    h.fill(1, order, Side::Buy, 100, 1).expect("fill");
    let reason = refused_without_mutation(
        &mut h,
        Input::Execution(fill_event(2, OrderRef::client(order), Side::Buy, 100, 1, 0)),
    );
    assert_eq!(reason, ReconciliationReason::DeduplicationUncertain);
    assert!(
        h.run(Input::Place(buy(100, 1))).is_err(),
        "placement blocked"
    );
}

#[test]
fn extreme_positions_and_signed_bounds_are_exact_or_refused() {
    // The largest single notional that fits: (2^63 − 1) × 2^64-ish stays below i128.
    let mut h = Harness::new();
    let p = u64::MAX / 2;
    let order = h.open(sell(p, u64::MAX), 1);
    h.fill(1, order, Side::Sell, p, u64::MAX)
        .expect("fits i128");
    let position = h.state.position();
    assert_eq!(position.quantity().atoms(), -(u64::MAX as i128));
    assert_eq!(position.entry_cost().atoms(), p as i128 * u64::MAX as i128);
    // Marking at the highest price: the valuation (2^64 − 1)^2 exceeds
    // i128::MAX but C − value = −2^127 + 2^63 is representable and exact
    // (Lot 04 refused it: the defect corrected in Lot 04-R1).
    let top = valuation(
        ValuationSource::Mark,
        ValuationPrice::from_price(price(u64::MAX)),
        0,
    );
    let report = h
        .state
        .pnl(Some(&top), MonotonicNanos::new(0), Duration::from_secs(1));
    assert_eq!(
        report.unrealized,
        Ok(Pnl::from_atoms(i128::MIN + (1_i128 << 63)))
    );
    // Genuinely unrepresentable: short 2^64 − 1 at cost 2^64 − 1, marked at
    // 2^64 − 1: C − value is about −2^128. An error, never a saturated number.
    let mut h = Harness::new();
    let order = h.open(sell(1, u64::MAX), 1);
    h.fill(1, order, Side::Sell, 1, u64::MAX).expect("fits");
    let report = h
        .state
        .pnl(Some(&top), MonotonicNanos::new(0), Duration::from_secs(1));
    assert_eq!(report.unrealized, Err(ValuationError::Overflow));
    // A quote scale sanity check for documentation examples.
    assert_eq!(QUOTE_AMOUNT_SCALE, 10_i128.pow(12));
    let state = TradingState::new(config()).expect("valid");
    assert_eq!(state.position().realized(), Pnl::ZERO);
}
