//! Memory of the cold restatement path (Lot 04-R2, extended by Lot 04-R3):
//! blocks, bytes and peak heap during qualification and restatement of
//! 1,000, 10,000 and 100,000 executions against the recovery budget's byte
//! model; zero allocation for recovery inputs, stale refusals and oversized
//! evidence refused at admission.
//!
//! This binary holds a single test so that no other thread allocates while
//! counting. Run with `--nocapture` to print the figures.

use mm_domain::{
    ClientOrderId, CurrencyId, ExchangeOrderId, ExecutionId, Fee, InstrumentId, OrderParams, Price,
    Quantity, SessionId, Side, SignedQuantity,
};
use mm_engine::{
    BudgetError, EvidenceBoundary, ExecutionEvent, ExecutionMode, Fill, HistoryExecution,
    HistoryProvenance, Input, OrderRef, OrderedExecution, Outcome, ProcessError, RecoveryBudget,
    RecoveryDemand, RestatementError, RestatementEvidence, RestatementHistory, TradingConfig,
    TradingState,
};

#[global_allocator]
static ALLOCATOR: dhat::Alloc = dhat::Alloc;

fn usd() -> CurrencyId {
    CurrencyId::new(1).expect("nonzero")
}

fn instrument() -> InstrumentId {
    InstrumentId::new(1).expect("nonzero")
}

fn session() -> SessionId {
    SessionId::new(0x0042_0002).expect("nonzero")
}

/// Offline simulation with the default recovery budget.
fn simulation_config() -> TradingConfig {
    TradingConfig {
        mode: ExecutionMode::Simulation,
        ..TradingConfig::new(instrument(), session(), usd())
    }
}

/// The executions of a deterministic workload: one per order, sides and
/// prices varying so that the application order changes WAC accounting.
fn workload(n: usize) -> Vec<(Side, u64, u64)> {
    (0..n as u64)
        .map(|i| {
            let side = if i % 3 == 2 { Side::Sell } else { Side::Buy };
            (
                side,
                60_000_000_000 + (i * 7_919 % 1_000) * 1_000_000,
                1 + i % 5,
            )
        })
        .collect()
}

/// A state that applied the workload with adjacent executions swapped
/// (engine order), in recovery, and the evidence in venue order.
pub fn diverged_state(n: usize) -> (TradingState, RestatementEvidence) {
    let mut state = TradingState::new(simulation_config()).expect("valid");
    let trades = workload(n);
    let mut clients = Vec::with_capacity(n);
    let mut history = Vec::with_capacity(n);
    let mut position: i128 = 0;
    // Place and acknowledge each order, then deliver its execution, pairs
    // of orders swapped: order 2k+1 executes before 2k at the engine.
    for pair in trades.chunks(2).enumerate() {
        let (k, chunk) = pair;
        let mut placed = Vec::new();
        for (j, &(side, price, quantity)) in chunk.iter().enumerate() {
            let i = 2 * k + j;
            let Ok(Outcome::Placed { client_id, .. }) = state.process(&Input::Place(OrderParams {
                side,
                price: Price::from_atoms(price).expect("positive"),
                quantity: Quantity::from_atoms(quantity),
            })) else {
                panic!("placement refused")
            };
            state
                .process(&Input::Execution(ExecutionEvent::Acknowledged {
                    client_id,
                    exchange_id: ExchangeOrderId::new(i as u64 + 1),
                }))
                .expect("ack");
            placed.push((i, client_id, side, price, quantity));
        }
        for &(i, client_id, side, price, quantity) in placed.iter().rev() {
            state
                .process(&Input::Execution(ExecutionEvent::Fill(Fill {
                    execution_id: ExecutionId::new(i as u128 + 1),
                    order: OrderRef::client(client_id),
                    side,
                    price: Price::from_atoms(price).expect("positive"),
                    quantity: Quantity::from_atoms(quantity),
                    fee: Fee::from_atoms(quantity as i128),
                    fee_currency: usd(),
                })))
                .expect("fill");
        }
        for &(i, client_id, side, price, quantity) in &placed {
            clients.push(client_id);
            position += if side == Side::Buy {
                i128::from(quantity)
            } else {
                -i128::from(quantity)
            };
            history.push(OrderedExecution {
                sequence: i as u64 + 1,
                execution: HistoryExecution {
                    execution_id: ExecutionId::new(i as u128 + 1),
                    client_id,
                    side,
                    price: Price::from_atoms(price).expect("positive"),
                    quantity: Quantity::from_atoms(quantity),
                    fee: Fee::from_atoms(quantity as i128),
                    fee_currency: usd(),
                },
            });
        }
    }
    let Ok(Outcome::RecoveryStarted { boundary }) = state.process(&Input::BeginRecovery) else {
        panic!("recovery")
    };
    let evidence = RestatementEvidence {
        boundary: EvidenceBoundary {
            recovery: boundary.recovery,
            venue_sequence: state.venue_sequence(),
        },
        session: session(),
        instrument: instrument(),
        currency: usd(),
        provenance: HistoryProvenance::SimulatedVenue,
        position: SignedQuantity::from_atoms(position),
        open_orders: Vec::new(),
        history: RestatementHistory {
            opening_position: SignedQuantity::ZERO,
            declared_executions: n as u64,
            declared_fundings: 0,
            executions: history,
            fundings: Vec::new(),
        },
    };
    let _ = ClientOrderId::from_u128(0);
    (state, evidence)
}

#[derive(Clone, Copy)]
struct Heap {
    blocks: u64,
    bytes: u64,
    peak_extra: Option<u64>,
}

/// Allocations by `work`, and the heap peak it reached above the bytes
/// live before it (only when it set a new process peak, the only case dhat
/// can attribute).
fn measure<T>(work: impl FnOnce() -> T) -> (Heap, T) {
    let before = dhat::HeapStats::get();
    let value = work();
    let after = dhat::HeapStats::get();
    let peak_extra =
        (after.max_bytes > before.max_bytes).then(|| (after.max_bytes - before.curr_bytes) as u64);
    (
        Heap {
            blocks: after.total_blocks - before.total_blocks,
            bytes: after.total_bytes - before.total_bytes,
            peak_extra,
        },
        value,
    )
}

#[test]
fn restatement_memory_is_bounded_and_recovery_inputs_do_not_allocate() {
    let _profiler = dhat::Profiler::builder().testing().build();
    let (state, evidence) = diverged_state(1_000);
    let mut state = state;
    println!(
        "live state heap_bytes: {} (TradingState inline {} B, RestatementEvidence inline {} B)",
        state.heap_bytes(),
        size_of::<TradingState>(),
        size_of::<RestatementEvidence>()
    );

    // Recovery inputs and inconclusive refusals allocate nothing.
    let stale = RestatementEvidence {
        boundary: EvidenceBoundary {
            venue_sequence: evidence.boundary.venue_sequence - 1,
            ..evidence.boundary
        },
        ..evidence.clone()
    };
    let stale = Input::Restate(Box::new(stale));
    let (refusal, result) = measure(|| state.process(&stale));
    assert!(result.is_err());
    let (recovery, _) = measure(|| {
        state.process(&Input::AbandonRecovery).expect("open");
        state.process(&Input::BeginRecovery).expect("begin")
    });
    println!(
        "stale restatement refusal: {} blocks, {} bytes; abandon and begin recovery: {} blocks",
        refusal.blocks, refusal.bytes, recovery.blocks
    );
    assert_eq!((refusal.blocks, refusal.bytes), (0, 0));
    assert_eq!(recovery.blocks, 0);

    drop(state);

    for n in [1_000, 10_000, 100_000] {
        let (state, evidence) = diverged_state(n);
        let demand =
            RecoveryDemand::restatement(&evidence, state.orders().capacity(), state.heap_bytes());
        let footprint = RecoveryBudget::DEFAULT
            .admit(&demand)
            .expect("within the default budget");
        let input = Input::Restate(Box::new(evidence));
        let Input::Restate(ref boxed) = input else {
            unreachable!()
        };
        let (qualifying, qualified) = measure(|| state.qualify_restatement(boxed));
        assert_eq!(qualified, Ok(()));
        let mut state = state;
        let (restating, result) = measure(|| state.process(&input));
        assert!(
            matches!(
                result,
                Ok(Outcome::Restated {
                    accounting_changed: true,
                    ..
                })
            ),
            "{result:?}"
        );
        let peak = |heap: Heap| {
            heap.peak_extra
                .map_or_else(|| "not attributable".to_owned(), |b| b.to_string())
        };
        println!(
            "restatement n={n}: evidence history {} bytes; qualification {} blocks, {} bytes, \
             peak above live {}; restatement {} blocks, {} bytes, peak above live {}; \
             heap_bytes after {}",
            n * size_of::<OrderedExecution>(),
            qualifying.blocks,
            qualifying.bytes,
            peak(qualifying),
            restating.blocks,
            restating.bytes,
            peak(restating),
            state.heap_bytes()
        );
        // The budget's byte model bounds what the restatement allocates
        // (qualification buffers and the candidate), and the dry run's
        // buffers.
        let modeled = footprint.qualification_bytes + footprint.candidate_bytes;
        println!(
            "model n={n}: evidence {} bytes, qualification {} bytes, candidate {} bytes, working {} bytes; measured restatement {} bytes ({:.3} of the model)",
            footprint.evidence_bytes,
            footprint.qualification_bytes,
            footprint.candidate_bytes,
            footprint.working_bytes,
            restating.bytes,
            restating.bytes as f64 / modeled as f64
        );
        assert!(
            restating.bytes <= modeled,
            "{} > {modeled}",
            restating.bytes
        );
        assert!(qualifying.bytes <= footprint.qualification_bytes);
        // Lot 08-C-R2 adds the funding attribution ring: 1,024 entries of
        // 32 bytes (5,046,272 + 32,768).
        assert_eq!(state.heap_bytes(), 5_079_040, "preallocated footprint kept");

        // The committed state processes the engine path without allocating:
        // placements, acknowledgements, fills, a retained refusal, a
        // cancellation, slot reuse.
        let (steady, inputs) = measure(|| steady_cycles(&mut state, n as u64));
        println!(
            "after restatement n={n}: {inputs} steady-state inputs, {} blocks, {} bytes",
            steady.blocks, steady.bytes
        );
        assert_eq!((steady.blocks, steady.bytes), (0, 0));
    }

    // Last, so that the large evidence built here does not hide the peaks
    // measured above (dhat attributes a peak only when it is a new maximum).
    let (mut state, evidence) = diverged_state(1_000);
    // Oversized evidence (beyond the default budget) is refused at
    // admission: no fingerprint, sort, clone or allocation, whatever its
    // size. The lists are built outside the measurement.
    for n in [300_000_usize, 1_000_000] {
        let boundary = state.recovery().expect("open");
        let execution = evidence.history.executions[0];
        let oversized = Input::Restate(Box::new(RestatementEvidence {
            boundary,
            history: RestatementHistory {
                declared_executions: n as u64,
                executions: vec![execution; n],
                ..evidence.history.clone()
            },
            ..evidence.clone()
        }));
        let (refusal, result) = measure(|| state.process(&oversized));
        assert!(matches!(
            result,
            Err(ProcessError::Restatement(RestatementError::Budget(
                BudgetError::Executions { .. }
            )))
        ));
        println!(
            "oversized evidence n={n} ({} evidence bytes) refused at admission: {} blocks, {} bytes",
            oversized.owned_bytes(),
            refusal.blocks,
            refusal.bytes
        );
        assert_eq!((refusal.blocks, refusal.bytes), (0, 0));
    }
}

/// Order lifecycles after a restatement; returns the inputs processed.
fn steady_cycles(state: &mut TradingState, base: u64) -> u64 {
    let mut inputs = 0;
    for i in 0..2_000_u64 {
        let id = base + 1_000_000 + i;
        let Ok(Outcome::Placed { client_id, .. }) = state.process(&Input::Place(OrderParams {
            side: Side::Buy,
            price: Price::from_atoms(60_000_000_000).expect("positive"),
            quantity: Quantity::from_atoms(4),
        })) else {
            panic!("placement refused after restatement")
        };
        state
            .process(&Input::Execution(ExecutionEvent::Acknowledged {
                client_id,
                exchange_id: ExchangeOrderId::new(id),
            }))
            .expect("ack");
        state
            .process(&Input::Execution(ExecutionEvent::Fill(Fill {
                execution_id: ExecutionId::new(u128::from(id)),
                order: OrderRef::client(client_id),
                side: Side::Buy,
                price: Price::from_atoms(60_000_000_000).expect("positive"),
                quantity: Quantity::from_atoms(1),
                fee: Fee::ZERO,
                fee_currency: usd(),
            })))
            .expect("fill");
        let Ok(Outcome::CancelRequested { request_id }) =
            state.process(&Input::Cancel { client_id })
        else {
            panic!("cancel")
        };
        state
            .process(&Input::Execution(ExecutionEvent::CancelConfirmed {
                client_id,
                request_id: Some(request_id),
                cumulative_filled: Quantity::from_atoms(1),
            }))
            .expect("confirmed");
        inputs += 5;
    }
    // One refused event retained in the (restored) unresolved store.
    assert!(
        state
            .process(&Input::Execution(ExecutionEvent::PlacementTimedOut {
                client_id: ClientOrderId::from_u128(3),
            }))
            .is_err()
    );
    inputs + 1
}
