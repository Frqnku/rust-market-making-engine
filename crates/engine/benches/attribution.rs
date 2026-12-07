//! Lot 08-C-R2: release cost of funding attribution on the engine path.
//!
//! `fill_cycle`: one order placed, acknowledged, filled and closed, with the
//! fill delivered as `Execution(Fill)` (the pre-R2 path, still used by the
//! simulator) or as `VenueFill` (the R2 venue path, which also traces the
//! fill). The two variants alternate run by run in one process so that host
//! drift affects both equally.
//!
//! `settlement`: `Timeline::attribute` against a full ring (1,024 retained
//! fills) for a settlement after the newest fill, the worst-case scan, and
//! one attributed `VenueFunding` through the trading state.
//!
//! Run with `cargo bench -p mm-engine --bench attribution --locked`. Output:
//! one CSV line per metric (`r2_attribution,<metric>,<runs>,<median ns per
//! operation>,<p90>,<min>,<max>`).

use mm_domain::{
    CurrencyId, ExchangeOrderId, ExecutionId, Fee, Funding, FundingId, InstrumentId, OrderParams,
    Price, Quantity, ReportedStatus, SessionId, Side, SignedQuantity,
};
use mm_engine::attribution::{FundingSettlement, TIMELINE_CAPACITY, TimedFill, Timeline};
use mm_engine::{
    ExecutionEvent, ExecutionMode, Fill, FundingEvent, Input, OrderRef, Outcome, TradingConfig,
    TradingState,
};
use std::hint::black_box;
use std::time::Instant;

const RUNS: usize = 31;
const CYCLES: u64 = 20_000;

fn usd() -> CurrencyId {
    CurrencyId::new(1).expect("nonzero")
}

fn state() -> TradingState {
    TradingState::new(TradingConfig {
        mode: ExecutionMode::Simulation,
        ..TradingConfig::new(
            InstrumentId::new(1).expect("nonzero"),
            SessionId::new(1).expect("nonzero"),
            usd(),
        )
    })
    .expect("valid")
}

fn fill(oid: u64, client_id: mm_domain::ClientOrderId, side: Side) -> Fill {
    Fill {
        execution_id: ExecutionId::new(u128::from(oid)),
        order: OrderRef::client(client_id),
        side,
        price: Price::from_atoms(100).expect("positive"),
        quantity: Quantity::from_atoms(10),
        fee: Fee::from_atoms(1),
        fee_currency: usd(),
    }
}

/// One buy and one sell round trip; returns nanoseconds per cycle.
fn cycles(venue: bool) -> f64 {
    let mut state = state();
    let mut position: i128 = 0;
    let started = Instant::now();
    for cycle in 0..CYCLES {
        for (offset, side) in [(0, Side::Buy), (1, Side::Sell)] {
            let oid = 2 * cycle + offset + 1;
            let Ok(Outcome::Placed { client_id, .. }) = state.process(&Input::Place(OrderParams {
                side,
                price: Price::from_atoms(100).expect("positive"),
                quantity: Quantity::from_atoms(10),
            })) else {
                panic!("placement refused")
            };
            state
                .process(&Input::Execution(ExecutionEvent::Acknowledged {
                    client_id,
                    exchange_id: ExchangeOrderId::new(oid),
                }))
                .expect("acknowledged");
            let fill = fill(oid, client_id, side);
            let input = if venue {
                Input::VenueFill(TimedFill {
                    fill,
                    venue_time_ms: 1_000 + oid,
                    venue_start_position: SignedQuantity::from_atoms(position),
                })
            } else {
                Input::Execution(ExecutionEvent::Fill(fill))
            };
            black_box(state.process(&input).expect("filled"));
            position += if side == Side::Buy { 10 } else { -10 };
            state
                .process(&Input::Execution(ExecutionEvent::OrderReport {
                    client_id: Some(client_id),
                    exchange_id: ExchangeOrderId::new(oid),
                    status: ReportedStatus::Filled,
                    cumulative_filled: Quantity::from_atoms(10),
                }))
                .expect("closed");
        }
    }
    started.elapsed().as_nanos() as f64 / CYCLES as f64
}

fn report(metric: &str, samples: &mut [f64]) {
    samples.sort_by(f64::total_cmp);
    let at = |fraction: f64| samples[((samples.len() - 1) as f64 * fraction).round() as usize];
    println!(
        "r2_attribution,{metric},{},{:.1},{:.1},{:.1},{:.1}",
        samples.len(),
        at(0.5),
        at(0.9),
        samples[0],
        samples[samples.len() - 1]
    );
}

fn main() {
    println!("r2_attribution,metric,runs,median_ns,p90_ns,min_ns,max_ns");
    let (mut exact, mut venue) = (Vec::new(), Vec::new());
    cycles(false);
    cycles(true);
    for run in 0..RUNS {
        if run % 2 == 0 {
            exact.push(cycles(false));
            venue.push(cycles(true));
        } else {
            venue.push(cycles(true));
            exact.push(cycles(false));
        }
    }
    report("fill_cycle_execution_fill", &mut exact);
    report("fill_cycle_venue_fill", &mut venue);

    // Worst-case attribution scan: a full ring, settlement after the newest.
    let mut timeline = Timeline::new();
    let client = mm_domain::ClientOrderId::from_u128(1);
    for index in 0..TIMELINE_CAPACITY as u64 + 8 {
        let before = SignedQuantity::from_atoms(i128::from(index));
        black_box(timeline.fill(
            &TimedFill {
                fill: fill(index + 1, client, Side::Buy),
                venue_time_ms: 1_000 + 10 * index,
                venue_start_position: before,
            },
            before,
            SignedQuantity::from_atoms(i128::from(index) + 1),
        ));
    }
    let last = 1_000 + 10 * (TIMELINE_CAPACITY as u64 + 7);
    let settlement = FundingSettlement {
        funding: FundingEvent {
            id: FundingId::new(last + 5),
            amount: Funding::from_atoms(-1),
            currency: usd(),
        },
        venue_position: SignedQuantity::from_atoms(TIMELINE_CAPACITY as i128 + 8),
    };
    let mut scans = Vec::new();
    for _ in 0..RUNS {
        let started = Instant::now();
        for _ in 0..10_000 {
            assert!(
                black_box(&timeline)
                    .attribute(black_box(&settlement), false)
                    .is_ok()
            );
        }
        scans.push(started.elapsed().as_nanos() as f64 / 10_000.0);
    }
    report("attribute_full_ring", &mut scans);

    // One attributed settlement through the trading state (after one
    // anchoring fill), including the funding ledger.
    let mut settle = Vec::new();
    for _ in 0..RUNS {
        let mut state = state();
        let Ok(Outcome::Placed { client_id, .. }) = state.process(&Input::Place(OrderParams {
            side: Side::Buy,
            price: Price::from_atoms(100).expect("positive"),
            quantity: Quantity::from_atoms(10),
        })) else {
            panic!("placement refused")
        };
        state
            .process(&Input::Execution(ExecutionEvent::Acknowledged {
                client_id,
                exchange_id: ExchangeOrderId::new(1),
            }))
            .expect("acknowledged");
        state
            .process(&Input::VenueFill(TimedFill {
                fill: fill(1, client_id, Side::Buy),
                venue_time_ms: 1_000,
                venue_start_position: SignedQuantity::from_atoms(0),
            }))
            .expect("filled");
        state
            .process(&Input::Execution(ExecutionEvent::OrderReport {
                client_id: Some(client_id),
                exchange_id: ExchangeOrderId::new(1),
                status: ReportedStatus::Filled,
                cumulative_filled: Quantity::from_atoms(10),
            }))
            .expect("closed");
        let started = Instant::now();
        for index in 0..1_000u64 {
            let outcome = state.process(&Input::VenueFunding(FundingSettlement {
                funding: FundingEvent {
                    id: FundingId::new(1_001 + index),
                    amount: Funding::from_atoms(-1),
                    currency: usd(),
                },
                venue_position: SignedQuantity::from_atoms(10),
            }));
            assert!(black_box(outcome).is_ok());
        }
        settle.push(started.elapsed().as_nanos() as f64 / 1_000.0);
    }
    report("venue_funding_attributed", &mut settle);
}
