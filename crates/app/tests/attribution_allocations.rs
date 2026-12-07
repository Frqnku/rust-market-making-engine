//! Lot 08-C-R2: allocation behavior of funding attribution. The timeline
//! ring is allocated once with the trading state; venue fills (traced and
//! wrapping the ring), attributed, duplicate and retained settlements,
//! foreign activity and re-anchoring allocate nothing afterwards.
//!
//! This binary holds a single test so that no other thread allocates while
//! counting. Run with `--nocapture` to print the measured figures.

use mm_domain::{
    CurrencyId, ExchangeOrderId, ExecutionId, Fee, Funding, FundingId, OrderParams, Price,
    Quantity, ReportedStatus, SessionId, Side, SignedQuantity,
};
use mm_engine::attribution::{FundingSettlement, TIMELINE_CAPACITY, TimedFill};
use mm_engine::{
    ExecutionEvent, Fill, FundingEvent, Input, OrderRef, Outcome, TradingConfig, TradingState,
};
use std::hint::black_box;

#[global_allocator]
static ALLOCATOR: dhat::Alloc = dhat::Alloc;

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

fn usd() -> CurrencyId {
    CurrencyId::new(1).expect("nonzero")
}

fn settlement(time_ms: u64, position: i128) -> Input {
    Input::VenueFunding(FundingSettlement {
        funding: FundingEvent {
            id: FundingId::new(time_ms),
            amount: Funding::from_atoms(-3),
            currency: usd(),
        },
        venue_position: SignedQuantity::from_atoms(position),
    })
}

/// Places, acknowledges, fills (as a timed venue fill) and closes one
/// order. Returns the outcome of the venue fill.
fn round(state: &mut TradingState, oid: u64, side: Side, time_ms: u64, start: i128) -> Outcome {
    let placed = state
        .process(&Input::Place(OrderParams {
            side,
            price: Price::from_atoms(100).expect("positive"),
            quantity: Quantity::from_atoms(10),
        }))
        .expect("placed");
    let Outcome::Placed { client_id, .. } = placed else {
        panic!("{placed:?}")
    };
    state
        .process(&Input::Execution(ExecutionEvent::Acknowledged {
            client_id,
            exchange_id: ExchangeOrderId::new(oid),
        }))
        .expect("acknowledged");
    let filled = state
        .process(&Input::VenueFill(TimedFill {
            fill: Fill {
                execution_id: ExecutionId::new(u128::from(oid)),
                order: OrderRef::client(client_id),
                side,
                price: Price::from_atoms(100).expect("positive"),
                quantity: Quantity::from_atoms(10),
                fee: Fee::from_atoms(1),
                fee_currency: usd(),
            },
            venue_time_ms: time_ms,
            venue_start_position: SignedQuantity::from_atoms(start),
        }))
        .expect("filled");
    state
        .process(&Input::Execution(ExecutionEvent::OrderReport {
            client_id: Some(client_id),
            exchange_id: ExchangeOrderId::new(oid),
            status: ReportedStatus::Filled,
            cumulative_filled: Quantity::from_atoms(10),
        }))
        .expect("closed");
    filled
}

#[test]
fn attribution_allocates_only_at_construction() {
    let _profiler = dhat::Profiler::builder().testing().build();
    let config = TradingConfig {
        mode: mm_engine::ExecutionMode::Simulation,
        ..TradingConfig::new(
            mm_domain::InstrumentId::new(1).expect("nonzero"),
            SessionId::new(1).expect("nonzero"),
            usd(),
        )
    };
    let (init, mut state) = count(|| TradingState::new(config).expect("valid"));
    println!(
        "initialization: {} blocks, {} bytes; heap_bytes() {} bytes, of which the attribution \
         ring {} entries",
        init.0,
        init.1,
        state.heap_bytes(),
        TIMELINE_CAPACITY
    );
    assert_eq!(init.1, state.heap_bytes() as u64, "every store is counted");

    // Warm-up: one full cycle of each kind, so lazily sized internals (none
    // are expected) are excluded from the steady-state figure.
    round(&mut state, 1, Side::Buy, 1_000, 0);
    state.process(&settlement(1_001, 10)).expect("applied");
    round(&mut state, 2, Side::Sell, 1_002, 10);

    // Phase A: no break, the ring wraps (two traced fills per cycle).
    let cycles = 3 * TIMELINE_CAPACITY as u64;
    let (steady, applied) = count(|| {
        let mut applied = 0u64;
        for cycle in 1..=cycles {
            let time = 1_000 + 10 * cycle;
            let oid = 10 + 2 * cycle;
            black_box(round(&mut state, oid, Side::Buy, time, 0));
            if matches!(
                state.process(&settlement(time + 1, 10)),
                Ok(Outcome::Funding(
                    mm_engine::position::FundingOutcome::Applied
                ))
            ) {
                applied += 1;
            }
            black_box(state.process(&settlement(time + 1, 10)).ok());
            black_box(round(&mut state, oid + 1, Side::Sell, time + 2, 10));
        }
        applied
    });
    println!(
        "phase A ({cycles} cycles, {} traced fills, ring wrapped {}x): {} blocks, {} bytes; \
         {applied} settlements attributed",
        2 * cycles,
        2 * cycles / TIMELINE_CAPACITY as u64,
        steady.0,
        steady.1
    );
    assert_eq!(applied, cycles);
    assert_eq!(state.attribution().entries, TIMELINE_CAPACITY);
    assert_eq!(steady, (0, 0), "steady-state attribution allocates nothing");

    // Phase B: foreign activity breaks every cycle; each flat fill anchors
    // again (clearing the ring), each settlement is attributed.
    let base = 1_000 + 10 * (cycles + 1);
    state
        .process(&Input::ForeignActivity {
            venue_time_ms: base - 5,
        })
        .expect("recorded");
    let (breaking, anchored) = count(|| {
        let mut anchored = 0u64;
        for cycle in 0..1_000u64 {
            let time = base + 10 * cycle;
            let oid = 1_000_000 + 2 * cycle;
            black_box(round(&mut state, oid, Side::Buy, time, 0));
            if state.attribution().anchor_ms == Some(time) {
                anchored += 1;
            }
            state.process(&settlement(time + 1, 10)).expect("applied");
            black_box(round(&mut state, oid + 1, Side::Sell, time + 2, 10));
            state
                .process(&Input::ForeignActivity {
                    venue_time_ms: time + 3,
                })
                .expect("recorded");
        }
        anchored
    });
    println!(
        "phase B (1000 cycles with a break and a re-anchor each): {} blocks, {} bytes; \
         {anchored} anchors",
        breaking.0, breaking.1
    );
    assert_eq!(anchored, 1_000);
    assert_eq!(breaking, (0, 0));

    // Retained refusals use the preallocated unresolved store.
    let last = base + 10 * 1_000;
    let (refusals, retained) = count(|| {
        let mut retained = 0u64;
        for index in 0..100u64 {
            if state.process(&settlement(last + 100 + index, 0)).is_err() {
                retained += 1;
            }
            black_box(state.process(&settlement(last + 100 + index, 0)).ok());
        }
        retained
    });
    println!(
        "100 unattributed settlements retained, then redelivered: {} blocks, {} bytes",
        refusals.0, refusals.1
    );
    assert_eq!(retained, 100);
    assert_eq!(refusals, (0, 0));
    assert_eq!(
        state.heap_bytes() as u64,
        init.1,
        "the footprint never grows"
    );
}
