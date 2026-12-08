//! Release-mode measurements of the cold restatement path (Lot 04-R2,
//! extended by Lot 04-R3).
//!
//! ```text
//! cargo bench -p mm-engine --bench restatement -- [SIZES...]
//! ```
//!
//! For each history size (default 1,000, 10,000 and 100,000 executions), a
//! `TradingState` with the default capacities applies a deterministic
//! workload (one execution per order, sides and prices varying) with every
//! pair of adjacent executions swapped, so its WAC accounting differs from
//! the venue order. A recovery is opened and the evidence lists the history
//! in venue order. Two phases are timed, each in independent repetitions:
//!
//! - `qualification`: `TradingState::qualify_restatement` (pure dry run:
//!   boundary, identity, history, local cross-checks, order evidence);
//! - `restatement`: `process(&Input::Restate(..))` on a fresh copy of the
//!   state (qualification again, candidate clone, rebuild, verification,
//!   commit), the copy made outside the timer.
//!
//! Sizes beyond the default recovery budget (262,144 executions) run with an
//! explicitly larger budget, reported on a `budget` line; the default
//! refuses them (see the `oversized_refusal` phase).
//!
//! Lot 04-R3 adds constant-cost phases, timed in batches of 1,000 calls
//! (percentiles over the per-call means of the batches):
//!
//! - `oversized_refusal`: `process(&Input::Restate(..))` of evidence beyond
//!   the default budget (refused at admission, before any fingerprint or
//!   sort), at two sizes ten times apart;
//! - `budget_admission`: `RecoveryBudget::admit` of a restatement demand;
//! - `authorization`: `TradingState::authorization`;
//! - `begin_recovery`: `process(&Input::BeginRecovery)` (re-arming).
//!
//! Output is CSV on stdout: `restatement,phase,executions,runs,min_ns,
//! median_ns,mean_ns,max_ns,ns_per_execution` and `probe,phase,size,batches,
//! p50_ns,p95_ns,p99_ns,p999_ns,max_ns`. Standard library only.

use mm_domain::{
    CurrencyId, ExchangeOrderId, ExecutionId, Fee, InstrumentId, OrderParams, Price, Quantity,
    SessionId, Side, SignedQuantity,
};
use mm_engine::recovery_budget::{
    AUDIT_BYTES, EVIDENCE_EXECUTION_BYTES, QUALIFICATION_EXECUTION_BYTES,
};
use mm_engine::{
    EvidenceBoundary, ExecutionEvent, ExecutionMode, Fill, HistoryExecution, HistoryProvenance,
    Input, OrderRef, OrderedExecution, Outcome, RecoveryBudget, RecoveryDemand,
    RestatementEvidence, RestatementHistory, TradingConfig, TradingState,
};
use std::hint::black_box;
use std::time::Instant;

fn usd() -> CurrencyId {
    CurrencyId::new(1).expect("nonzero")
}

fn instrument() -> InstrumentId {
    InstrumentId::new(1).expect("nonzero")
}

fn session() -> SessionId {
    SessionId::new(0xBE7C_0402).expect("nonzero")
}

/// The default budget when it admits `n` executions; otherwise one sized
/// explicitly for `n` (the measurement of a larger session).
fn budget_for(n: usize) -> RecoveryBudget {
    let n = n as u64;
    let default = RecoveryBudget::DEFAULT;
    if n <= default.max_history_executions {
        return default;
    }
    let qualification = n * QUALIFICATION_EXECUTION_BYTES + (1 << 20);
    RecoveryBudget {
        max_history_executions: n,
        max_qualification_bytes: qualification,
        max_working_bytes: n * EVIDENCE_EXECUTION_BYTES
            + qualification
            + default.max_candidate_bytes
            + AUDIT_BYTES,
        ..default
    }
}

fn simulation_config(n: usize) -> TradingConfig {
    TradingConfig {
        mode: ExecutionMode::Simulation,
        recovery: budget_for(n),
        ..TradingConfig::new(instrument(), session(), usd())
    }
}

fn price(atoms: u64) -> Price {
    Price::from_atoms(atoms).expect("positive")
}

/// The diverged state, in recovery, and the venue-order evidence.
fn diverged(n: usize) -> (TradingState, RestatementEvidence) {
    let mut state = TradingState::new(simulation_config(n)).expect("valid");
    let mut history = Vec::with_capacity(n);
    let mut position: i128 = 0;
    let trades: Vec<(Side, u64, u64)> = (0..n as u64)
        .map(|i| {
            let side = if i % 3 == 2 { Side::Sell } else { Side::Buy };
            (
                side,
                60_000_000_000 + (i * 7_919 % 1_000) * 1_000_000,
                1 + i % 5,
            )
        })
        .collect();
    for (k, chunk) in trades.chunks(2).enumerate() {
        let mut placed = Vec::with_capacity(2);
        for (j, &(side, p, q)) in chunk.iter().enumerate() {
            let i = 2 * k + j;
            let Ok(Outcome::Placed { client_id, .. }) = state.process(&Input::Place(OrderParams {
                side,
                price: price(p),
                quantity: Quantity::from_atoms(q),
            })) else {
                panic!("placement refused")
            };
            state
                .process(&Input::Execution(ExecutionEvent::Acknowledged {
                    client_id,
                    exchange_id: ExchangeOrderId::new(i as u64 + 1),
                }))
                .expect("ack");
            placed.push((i, client_id, side, p, q));
        }
        // Engine order: the pair swapped.
        for &(i, client_id, side, p, q) in placed.iter().rev() {
            state
                .process(&Input::Execution(ExecutionEvent::Fill(Fill {
                    execution_id: ExecutionId::new(i as u128 + 1),
                    order: OrderRef::client(client_id),
                    side,
                    price: price(p),
                    quantity: Quantity::from_atoms(q),
                    fee: Fee::from_atoms(q as i128),
                    fee_currency: usd(),
                })))
                .expect("fill");
        }
        for &(i, client_id, side, p, q) in &placed {
            position += if side == Side::Buy {
                i128::from(q)
            } else {
                -i128::from(q)
            };
            history.push(OrderedExecution {
                sequence: i as u64 + 1,
                execution: HistoryExecution {
                    execution_id: ExecutionId::new(i as u128 + 1),
                    client_id,
                    side,
                    price: price(p),
                    quantity: Quantity::from_atoms(q),
                    fee: Fee::from_atoms(q as i128),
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
    (state, evidence)
}

fn report(phase: &str, n: usize, samples: &mut [u64]) {
    samples.sort_unstable();
    let runs = samples.len();
    let mean = samples.iter().sum::<u64>() as f64 / runs as f64;
    println!(
        "restatement,{phase},{n},{runs},{},{},{mean:.0},{},{:.1}",
        samples[0],
        samples[runs / 2],
        samples[runs - 1],
        samples[runs / 2] as f64 / n as f64
    );
}

/// Times `op` in `batches` batches of 1,000 calls; reports percentiles of
/// the per-call mean of each batch.
fn probe(phase: &str, size: usize, batches: usize, mut op: impl FnMut()) {
    const CALLS: u32 = 1_000;
    let mut means = Vec::with_capacity(batches);
    for _ in 0..batches {
        let start = Instant::now();
        for _ in 0..CALLS {
            op();
        }
        means.push(start.elapsed().as_nanos() as u64 / u64::from(CALLS));
    }
    means.sort_unstable();
    let at = |q: f64| means[((means.len() as f64 - 1.0) * q).round() as usize];
    println!(
        "probe,{phase},{size},{batches},{},{},{},{},{}",
        at(0.5),
        at(0.95),
        at(0.99),
        at(0.999),
        means[means.len() - 1]
    );
}

/// Oversized evidence (beyond the default budget) for a state in recovery:
/// the lists are allocated outside the timer.
fn oversized(state: &TradingState, n: usize) -> Input {
    let boundary = state.recovery().expect("recovery open");
    let execution = HistoryExecution {
        execution_id: ExecutionId::new(1),
        client_id: mm_domain::ClientOrderId::new(session(), 1),
        side: Side::Buy,
        price: price(1),
        quantity: Quantity::from_atoms(1),
        fee: Fee::ZERO,
        fee_currency: usd(),
    };
    Input::Restate(Box::new(RestatementEvidence {
        boundary,
        session: session(),
        instrument: instrument(),
        currency: usd(),
        provenance: HistoryProvenance::SimulatedVenue,
        position: SignedQuantity::ZERO,
        open_orders: Vec::new(),
        history: RestatementHistory {
            opening_position: SignedQuantity::ZERO,
            declared_executions: n as u64,
            declared_fundings: 0,
            executions: (0..n as u64)
                .map(|i| OrderedExecution {
                    sequence: i + 1,
                    execution,
                })
                .collect(),
            fundings: Vec::new(),
        },
    }))
}

fn probes() {
    let mut state = TradingState::new(simulation_config(0)).expect("valid");
    state.process(&Input::BeginRecovery).expect("open");
    for n in [300_000, 3_000_000] {
        let input = oversized(&state, n);
        probe("oversized_refusal", n, 200, || {
            let result = state.process(black_box(&input));
            assert!(result.is_err());
        });
    }
    let input = oversized(&state, 1_000);
    let Input::Restate(evidence) = &input else {
        unreachable!()
    };
    let budget = state.recovery_budget();
    let (capacity, heap) = (state.orders().capacity(), state.heap_bytes());
    probe("budget_admission", 1_000, 2_000, || {
        let demand = RecoveryDemand::restatement(black_box(evidence), capacity, heap);
        assert!(black_box(budget.admit(&demand)).is_ok());
    });
    probe("authorization", 0, 2_000, || {
        black_box(black_box(&state).authorization()).ok();
    });
    probe("begin_recovery", 0, 2_000, || {
        assert!(state.process(black_box(&Input::BeginRecovery)).is_ok());
    });
}

fn runs_for(n: usize) -> usize {
    match n {
        0..=1_000 => 50,
        1_001..=10_000 => 20,
        10_001..=100_000 => 7,
        _ => 3,
    }
}

fn main() {
    let sizes: Vec<usize> = std::env::args()
        .skip(1)
        .filter_map(|arg| arg.parse().ok())
        .collect();
    let sizes = if sizes.is_empty() {
        vec![1_000, 10_000, 100_000]
    } else {
        sizes
    };
    println!("kind,phase,executions,runs,min_ns,median_ns,mean_ns,max_ns,median_ns_per_execution");
    for &n in &sizes {
        let budget = budget_for(n);
        let kind = if budget == RecoveryBudget::DEFAULT {
            "default"
        } else {
            "explicit"
        };
        println!(
            "budget,{kind},{n},{},{},{}",
            budget.max_history_executions, budget.max_qualification_bytes, budget.max_working_bytes
        );
    }
    for n in sizes {
        let (state, evidence) = diverged(n);
        let runs = runs_for(n);
        // Warm-up.
        assert_eq!(state.qualify_restatement(&evidence), Ok(()));
        let mut samples = Vec::with_capacity(runs);
        for _ in 0..runs {
            let start = Instant::now();
            let result = state.qualify_restatement(black_box(&evidence));
            samples.push(start.elapsed().as_nanos() as u64);
            assert_eq!(result, Ok(()));
        }
        report("qualification", n, &mut samples);
        let input = Input::Restate(Box::new(evidence));
        let mut samples = Vec::with_capacity(runs);
        for _ in 0..runs + 1 {
            let mut copy = state.clone();
            let start = Instant::now();
            let result = copy.process(black_box(&input));
            let elapsed = start.elapsed().as_nanos() as u64;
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
            black_box(&copy);
            samples.push(elapsed);
        }
        // The first restatement is a warm-up.
        samples.remove(0);
        report("restatement", n, &mut samples);
    }
    println!("kind,phase,size,batches,p50_ns,p95_ns,p99_ns,p999_ns,max_ns");
    probes();
}
