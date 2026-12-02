//! Allocation behavior of order and position management, by origin:
//! initialization, steady-state processing (registration, lookups, slot
//! reuse, acknowledgements, fills, duplicates, position increases,
//! reductions and flips, exposure, cancellations, amendments,
//! cancel-replace, tombstone and execution-identity eviction, funding,
//! valuation), fault transitions, reconciliation, the journal adapter and
//! diagnostic formatting.
//!
//! This binary holds a single test so that no other thread allocates while
//! counting. Run with `--nocapture` to print the measured figures.

use mm_domain::{
    ClientOrderId, CurrencyId, ExchangeOrderId, ExecutionId, Fee, Funding, FundingId, MidPrice,
    OrderParams, Price, Quantity, ReportedStatus, SessionId, Side, ValuationPrice,
};
use mm_engine::{
    AccountHistory, ExecutionEvent, Fill, FundingEvent, HistoryExecution, Input, JournaledState,
    MonotonicNanos, OrderRef, Outcome, ReconciliationEvidence, ReportedOrder, TradingConfig,
    TradingState, Valuation, ValuationSource,
};
use std::hint::black_box;
use std::time::Duration;

#[global_allocator]
static ALLOCATOR: dhat::Alloc = dhat::Alloc;

const CYCLES: u64 = 25_000;

/// Heap blocks and bytes allocated by `work`.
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

fn price(atoms: u64) -> Price {
    Price::from_atoms(atoms).expect("positive")
}

fn fill(execution: u128, client_id: ClientOrderId, side: Side, p: u64, q: u64) -> Input {
    Input::Execution(ExecutionEvent::Fill(Fill {
        execution_id: ExecutionId::new(execution),
        order: OrderRef::client(client_id),
        side,
        price: price(p),
        quantity: Quantity::from_atoms(q),
        fee: Fee::from_atoms(q as i128 * 3 - 7),
        fee_currency: usd(),
    }))
}

fn ok(state: &mut TradingState, input: &Input) -> Outcome {
    match state.process(input) {
        Ok(outcome) => outcome,
        Err(error) => panic!("{input:?} refused: {error}"),
    }
}

/// One full order lifecycle; returns the number of inputs processed.
fn cycle(state: &mut TradingState, i: u64, execution: &mut u128) -> u64 {
    let side = if i.is_multiple_of(2) {
        Side::Buy
    } else {
        Side::Sell
    };
    // Sizes grow with alternation, so fills increase, reduce and flip.
    let size = 2 + (i % 7) * 2;
    let p = 60_000_000_000 + (i % 1_000) * 1_000_000;
    let Outcome::Placed { handle, client_id } = ok(
        state,
        &Input::Place(OrderParams {
            side,
            price: price(p),
            quantity: Quantity::from_atoms(size),
        }),
    ) else {
        unreachable!()
    };
    let exchange_id = ExchangeOrderId::new(1_000_000 + i);
    ok(
        state,
        &Input::Execution(ExecutionEvent::Acknowledged {
            client_id,
            exchange_id,
        }),
    );
    black_box(state.orders().get(handle));
    black_box(state.orders().by_client(client_id));
    black_box(state.orders().by_exchange(exchange_id));
    *execution += 1;
    let partial = fill(*execution, client_id, side, p, size / 2);
    ok(state, &partial);
    // Duplicate execution.
    assert_eq!(ok(state, &partial), Outcome::DuplicateExecution);
    black_box(state.exposure().maximum_position());
    black_box(state.exposure().minimum_position());
    let mut inputs = 5;
    match i % 3 {
        0 => {
            let Outcome::AmendRequested { request_id } = ok(
                state,
                &Input::Amend {
                    client_id,
                    price: price(p + 1),
                    quantity: Quantity::from_atoms(size + 2),
                },
            ) else {
                unreachable!()
            };
            let accepted = Input::Execution(ExecutionEvent::AmendAccepted {
                client_id,
                request_id,
            });
            ok(state, &accepted);
            // A duplicated answer: correlated with the ledger, unchanged.
            ok(state, &accepted);
            let Outcome::CancelRequested { request_id } = ok(state, &Input::Cancel { client_id })
            else {
                unreachable!()
            };
            ok(
                state,
                &Input::Execution(ExecutionEvent::CancelConfirmed {
                    client_id,
                    request_id: Some(request_id),
                    cumulative_filled: Quantity::from_atoms(size / 2),
                }),
            );
            inputs += 5;
        }
        1 => {
            *execution += 1;
            ok(
                state,
                &fill(*execution, client_id, side, p, size - size / 2),
            );
            inputs += 1;
        }
        _ => {
            let Outcome::Replaced {
                client_id: replacement,
                cancel_request,
                ..
            } = ok(
                state,
                &Input::CancelReplace {
                    client_id,
                    replacement: OrderParams {
                        side,
                        price: price(p),
                        quantity: Quantity::from_atoms(1),
                    },
                },
            )
            else {
                unreachable!()
            };
            ok(
                state,
                &Input::Execution(ExecutionEvent::CancelConfirmed {
                    client_id,
                    request_id: Some(cancel_request),
                    cumulative_filled: Quantity::from_atoms(size / 2),
                }),
            );
            ok(
                state,
                &Input::Execution(ExecutionEvent::PlacementRejected {
                    client_id: replacement,
                }),
            );
            inputs += 3;
        }
    }
    let funding = Input::Funding(FundingEvent {
        id: FundingId::new(i + 1),
        amount: Funding::from_atoms(i as i128 % 11 - 5),
        currency: usd(),
    });
    ok(state, &funding);
    ok(state, &funding);
    let valuation = Valuation {
        source: ValuationSource::Mid,
        price: ValuationPrice::from_mid(MidPrice::between(price(p), price(p + 1))),
        observed_at: MonotonicNanos::new(i),
    };
    black_box(state.pnl(
        Some(&valuation),
        MonotonicNanos::new(i),
        Duration::from_secs(1),
    ));
    inputs + 2
}

#[test]
fn steady_state_order_and_position_paths_do_not_allocate() {
    let _profiler = dhat::Profiler::builder().testing().build();
    let session = SessionId::new(0x0123_4567).expect("nonzero");
    let config = TradingConfig {
        mode: mm_engine::ExecutionMode::Simulation,
        ..TradingConfig::new(
            mm_domain::InstrumentId::new(1).expect("nonzero"),
            session,
            usd(),
        )
    };

    let (init, mut state) = count(|| TradingState::new(config).expect("valid"));
    println!(
        "initialization (default capacities): {} blocks, {} bytes; heap_bytes() reports {} bytes",
        init.0,
        init.1,
        state.heap_bytes()
    );
    assert!(init.0 > 0);
    println!(
        "inline sizes: TradingState {} B, Order {} B, Input {} B, Outcome {} B, Fill {} B",
        size_of::<TradingState>(),
        size_of::<mm_domain::Order>(),
        size_of::<Input>(),
        size_of::<Outcome>(),
        size_of::<Fill>()
    );

    // Warm-up: one cycle of every kind.
    let mut execution = 0;
    for i in 0..3 {
        cycle(&mut state, i, &mut execution);
    }
    let (steady, inputs) = count(|| {
        let mut inputs = 0;
        for i in 3..CYCLES {
            inputs += cycle(&mut state, i, &mut execution);
        }
        inputs
    });
    let counters = state.orders().counters();
    println!(
        "steady state: {inputs} inputs over {} cycles: {} blocks, {} bytes; \
         released {}, tombstones evicted {}, execution identities evicted {}, fills {}, fundings {}",
        CYCLES - 3,
        steady.0,
        steady.1,
        counters.released,
        counters.tombstones_evicted,
        counters.executions_evicted,
        state.position().fills_applied(),
        state.position().fundings_applied()
    );
    assert_eq!(steady, (0, 0), "steady-state processing allocates nothing");
    assert!(
        counters.tombstones_evicted > 0,
        "tombstone eviction exercised"
    );
    assert!(
        counters.executions_evicted > 0,
        "execution eviction exercised"
    );
    assert!(state.reconciliation().required().is_empty());

    // Fault transition: a contradictory fill is quarantined in preallocated
    // storage.
    let (faulting, refused) = count(|| {
        let Outcome::Placed { client_id, .. } = ok(
            &mut state,
            &Input::Place(OrderParams {
                side: Side::Buy,
                price: price(1_000_000),
                quantity: Quantity::from_atoms(1),
            }),
        ) else {
            unreachable!()
        };
        state.process(&fill(u128::MAX, client_id, Side::Buy, 1_000_000, 5))
    });
    assert!(refused.is_err());
    assert_eq!(faulting, (0, 0), "fault transitions allocate nothing");

    for (handle_client, exchange) in state
        .orders()
        .orders()
        .filter(|(_, order)| order.exchange_id().is_none())
        .map(|(_, order)| order.client_id())
        .collect::<Vec<_>>()
        .into_iter()
        .zip(9_000_000_u64..)
    {
        ok(
            &mut state,
            &Input::Execution(ExecutionEvent::Acknowledged {
                client_id: handle_client,
                exchange_id: ExchangeOrderId::new(exchange),
            }),
        );
    }
    // Cold path: evidence is an owned vector built by the caller (counted
    // separately); verifying position and complete open-order evidence
    // allocates nothing.
    let (evidence_build, evidence) = count(|| {
        let mut open_orders: Vec<ReportedOrder> = state
            .orders()
            .orders()
            .filter_map(|(_, order)| {
                Some(ReportedOrder {
                    client_id: order.client_id(),
                    exchange_id: order.exchange_id()?,
                    side: order.side(),
                    price: order.price(),
                    quantity: order.quantity(),
                    cumulative_filled: order.filled(),
                    remaining: None,
                    status: ReportedStatus::Open,
                })
            })
            .collect();
        open_orders.sort_unstable_by_key(|reported| reported.client_id);
        Input::Reconcile(ReconciliationEvidence {
            venue_sequence: state.venue_sequence(),
            provenance: mm_engine::HistoryProvenance::SimulatedVenue,
            position: state.position().quantity(),
            open_orders,
            history: None,
        })
    });
    let (reconciling, result) = count(|| state.process(&evidence));
    assert!(
        matches!(
            result,
            Ok(Outcome::Reconciled {
                history_verified: false,
                ..
            })
        ),
        "{result:?}"
    );
    println!(
        "fault transition: {} blocks; snapshot evidence construction {} blocks, {} bytes; \
         snapshot verification {} blocks, {} bytes",
        faulting.0, evidence_build.0, evidence_build.1, reconciling.0, reconciling.1
    );
    assert_eq!(reconciling, (0, 0));

    // Cold path: complete-history verification sorts copies of the
    // identifiers (measured, not hidden), here for 1,000 executions.
    let mut small = TradingState::new(config).expect("valid");
    let mut executions = Vec::new();
    for i in 0..1_000_u64 {
        let Outcome::Placed { client_id, .. } = ok(
            &mut small,
            &Input::Place(OrderParams {
                side: Side::Buy,
                price: price(1_000_000),
                quantity: Quantity::from_atoms(1),
            }),
        ) else {
            unreachable!()
        };
        ok(
            &mut small,
            &fill(u128::from(i) + 1, client_id, Side::Buy, 1_000_000, 1),
        );
        executions.push(HistoryExecution {
            execution_id: ExecutionId::new(u128::from(i) + 1),
            client_id,
            side: Side::Buy,
            price: price(1_000_000),
            quantity: Quantity::from_atoms(1),
            fee: Fee::from_atoms(3 - 7),
            fee_currency: usd(),
        });
    }
    let history = Input::Reconcile(ReconciliationEvidence {
        venue_sequence: small.venue_sequence(),
        provenance: mm_engine::HistoryProvenance::SimulatedVenue,
        position: small.position().quantity(),
        open_orders: Vec::new(),
        history: Some(AccountHistory {
            executions,
            fundings: Vec::new(),
        }),
    });
    let (verifying, verified) = count(|| small.process(&history));
    assert!(
        matches!(
            verified,
            Ok(Outcome::Reconciled {
                history_verified: true,
                ..
            })
        ),
        "{verified:?}"
    );
    println!(
        "history verification of 1,000 executions (cold path): {} blocks, {} bytes",
        verifying.0, verifying.1
    );

    // Journal qualification adapter: records are reserved up front.
    let (journal_init, mut writer) = count(|| JournaledState::new(config, 1_024).expect("valid"));
    let (journaling, ()) = count(|| {
        for i in 0..1_000 {
            let input = Input::Funding(FundingEvent {
                id: FundingId::new(i + 1),
                amount: Funding::from_atoms(1),
                currency: usd(),
            });
            black_box(writer.submit(input).expect("room").ok());
        }
    });
    println!(
        "journal: initialization {} blocks, {} bytes; 1,000 appends and inputs {} blocks",
        journal_init.0, journal_init.1, journaling.0
    );
    assert_eq!(journaling, (0, 0));

    // Diagnostic formatting (outside the engine).
    let (formatting, text) = count(|| {
        format!(
            "position={} entry_cost={} realized={} fees={} funding={} client={}",
            state.position().quantity(),
            state.position().entry_cost(),
            state.position().realized(),
            state.position().fees(),
            state.position().funding(),
            ClientOrderId::new(session, 1).to_hex()
        )
    });
    println!(
        "diagnostic formatting of one line: {} blocks, {} bytes ({text})",
        formatting.0, formatting.1
    );
    assert!(formatting.0 > 0);
}
