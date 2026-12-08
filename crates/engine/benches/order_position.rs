//! Release-mode measurements of order and position management.
//!
//! ```text
//! cargo bench -p mm-engine --bench order_position -- [OPS]
//! ```
//!
//! Every operation runs on a `TradingState` with the default capacities
//! (4,096 orders) at four occupancies: low (64 retained orders), about 50 %
//! (2,048), about 90 % (3,686) and near saturation (4,032, which a batch of
//! 64 brings to 4,096). Retained orders are acknowledged and spread over the
//! arena. Venue identifiers follow three distributions: `sequential`,
//! `random` (64-bit SplitMix64 values) and `colliding` (every identifier
//! hashes to one of four home buckets, the worst case of the index).
//!
//! Each operation is warmed up 10,000 times, then timed individually `OPS`
//! times (default 100,000) for nearest-rank percentiles, then `OPS` times in
//! batches of 64 under one timer for the mean. Untimed preparation (for
//! example placing the order a fill needs) and cleanup (for example
//! cancelling it, so occupancy stays constant) surround each timed
//! operation. Individually timed samples include the timer cost, reported in
//! the `timer` row. Output is CSV on stdout; `memory` rows give type sizes
//! and store footprints. Standard library only.

use mm_domain::{
    ClientOrderId, ClientOrderIdSequence, CurrencyId, ExchangeOrderId, ExecutionId, Fee,
    OrderParams, Price, Quantity, ReportedStatus, SessionId, Side,
};
use mm_engine::index::mix64;
use mm_engine::position::PositionManager;
use mm_engine::{
    AccountHistory, ExecutionEvent, Fill, Input, OrderRef, Outcome, ReconciliationEvidence,
    ReportedOrder, TradingConfig, TradingState,
};
use std::hint::black_box;
use std::time::Instant;

const WARMUP: usize = 10_000;
const BATCH: usize = 64;
const CAPACITY: usize = 4_096;
const OCCUPANCIES: [(&str, usize); 4] = [
    ("low", 64),
    ("half", 2_048),
    ("ninety", 3_686),
    ("near_full", CAPACITY - BATCH),
];

fn usd() -> CurrencyId {
    CurrencyId::new(1).expect("nonzero")
}

fn instrument() -> mm_domain::InstrumentId {
    mm_domain::InstrumentId::new(1).expect("nonzero")
}

fn price(atoms: u64) -> Price {
    Price::from_atoms(atoms).expect("positive")
}

fn session() -> SessionId {
    SessionId::new(0xBE7C_0004).expect("nonzero")
}

#[derive(Clone, Copy)]
enum Distribution {
    Sequential,
    Random,
    Colliding,
}

impl Distribution {
    fn name(self) -> &'static str {
        match self {
            Self::Sequential => "sequential",
            Self::Random => "random",
            Self::Colliding => "colliding",
        }
    }
}

/// Venue identifiers of a distribution, never repeating.
struct ExchangeIds {
    distribution: Distribution,
    next: u64,
}

impl ExchangeIds {
    fn next(&mut self) -> ExchangeOrderId {
        loop {
            self.next += 1;
            let candidate = match self.distribution {
                Distribution::Sequential => self.next,
                Distribution::Random => mix64(self.next ^ 0x5EED),
                Distribution::Colliding => self.next,
            };
            // Four home buckets of the 8,192-bucket index.
            if matches!(self.distribution, Distribution::Colliding) && mix64(candidate) & 8_191 > 3
            {
                continue;
            }
            return ExchangeOrderId::new(candidate);
        }
    }
}

/// The state under test and the bookkeeping of the harness.
struct Bench {
    state: TradingState,
    ids: ExchangeIds,
    /// Retained orders of the occupancy: (client, venue identifier).
    resident: Vec<(ClientOrderId, ExchangeOrderId)>,
    /// Orders prepared for the timed operation, indexed by batch position.
    scratch: Vec<(ClientOrderId, ExchangeOrderId)>,
    execution: u128,
}

/// The offline simulation configuration (venue-connected mode refuses every
/// placement in this build).
fn simulation_config() -> TradingConfig {
    TradingConfig {
        mode: mm_engine::ExecutionMode::Simulation,
        ..TradingConfig::new(instrument(), session(), usd())
    }
}

fn ok(state: &mut TradingState, input: &Input) -> Outcome {
    match state.process(input) {
        Ok(outcome) => outcome,
        Err(error) => panic!("{input:?}: {error}"),
    }
}

impl Bench {
    fn new(occupancy: usize, distribution: Distribution) -> Self {
        let mut bench = Self {
            state: TradingState::new(simulation_config()).expect("valid"),
            ids: ExchangeIds {
                distribution,
                next: 0,
            },
            resident: Vec::with_capacity(occupancy),
            scratch: vec![(ClientOrderId::from_u128(0), ExchangeOrderId::new(0)); BATCH],
            execution: 0,
        };
        // Spread residents over the arena: fill every slot, then release all
        // but `occupancy` evenly spaced orders, so free slots are scattered.
        let mut placed = Vec::with_capacity(CAPACITY);
        for n in 0..CAPACITY {
            let side = if n % 2 == 0 { Side::Buy } else { Side::Sell };
            placed.push(bench.open(side, 1_000));
        }
        for (n, order) in placed.into_iter().enumerate() {
            if (n + 1) * occupancy / CAPACITY > n * occupancy / CAPACITY {
                bench.resident.push(order);
            } else {
                bench.cancel(order.0);
            }
        }
        assert_eq!(bench.state.orders().retained(), occupancy);
        bench
    }

    fn place(&mut self, side: Side, size: u64) -> ClientOrderId {
        let params = OrderParams {
            side,
            price: price(60_000_000_000),
            quantity: Quantity::from_atoms(size),
        };
        match ok(&mut self.state, &Input::Place(params)) {
            Outcome::Placed { client_id, .. } => client_id,
            other => panic!("{other:?}"),
        }
    }

    fn open(&mut self, side: Side, size: u64) -> (ClientOrderId, ExchangeOrderId) {
        let client_id = self.place(side, size);
        let exchange_id = self.ids.next();
        self.ack(client_id, exchange_id);
        (client_id, exchange_id)
    }

    fn ack(&mut self, client_id: ClientOrderId, exchange_id: ExchangeOrderId) {
        ok(
            &mut self.state,
            &Input::Execution(ExecutionEvent::Acknowledged {
                client_id,
                exchange_id,
            }),
        );
    }

    fn cancel(&mut self, client_id: ClientOrderId) {
        let Outcome::CancelRequested { request_id } =
            ok(&mut self.state, &Input::Cancel { client_id })
        else {
            unreachable!()
        };
        let filled = self
            .state
            .orders()
            .by_client(client_id)
            .map_or(Quantity::from_atoms(0), |order| order.filled());
        ok(
            &mut self.state,
            &Input::Execution(ExecutionEvent::CancelConfirmed {
                client_id,
                request_id: Some(request_id),
                cumulative_filled: filled,
            }),
        );
    }

    /// Amends to 12 atoms and accepts; returns the acceptance input.
    fn amend_and_accept(&mut self, client_id: ClientOrderId) -> Input {
        let Outcome::AmendRequested { request_id } = ok(
            &mut self.state,
            &Input::Amend {
                client_id,
                price: price(60_000_000_001),
                quantity: Quantity::from_atoms(12),
            },
        ) else {
            unreachable!()
        };
        let accepted = Input::Execution(ExecutionEvent::AmendAccepted {
            client_id,
            request_id,
        });
        ok(&mut self.state, &accepted);
        accepted
    }

    /// Complete evidence of the resident orders, with an empty history (valid
    /// only while no execution was applied).
    fn evidence(&self) -> Input {
        Input::Reconcile(ReconciliationEvidence {
            venue_sequence: self.state.venue_sequence(),
            provenance: mm_engine::HistoryProvenance::SimulatedVenue,
            position: self.state.position().quantity(),
            open_orders: self
                .resident
                .iter()
                .map(|&(client_id, exchange_id)| {
                    let order = self.state.orders().by_client(client_id).expect("resident");
                    ReportedOrder {
                        client_id,
                        exchange_id,
                        side: order.side(),
                        price: order.price(),
                        quantity: order.quantity(),
                        cumulative_filled: order.filled(),
                        remaining: None,
                        status: ReportedStatus::Open,
                    }
                })
                .collect(),
            history: Some(AccountHistory {
                executions: Vec::new(),
                fundings: Vec::new(),
            }),
        })
    }

    fn fill(&mut self, client_id: ClientOrderId, side: Side, size: u64) -> Input {
        self.execution += 1;
        Input::Execution(ExecutionEvent::Fill(Fill {
            execution_id: ExecutionId::new(self.execution),
            order: OrderRef::client(client_id),
            side,
            price: price(60_000_000_000 + (self.execution % 100) as u64),
            quantity: Quantity::from_atoms(size),
            fee: Fee::from_atoms(12_000),
            fee_currency: usd(),
        }))
    }

    fn resident(&self, i: usize) -> (ClientOrderId, ExchangeOrderId) {
        // A stride visits residents in a cache-unfriendly order.
        self.resident[(i * 7_919) % self.resident.len()]
    }
}

/// Nearest-rank percentile of sorted samples.
fn percentile(sorted: &[u64], fraction: f64) -> u64 {
    let rank = ((fraction * sorted.len() as f64).ceil() as usize).clamp(1, sorted.len());
    sorted[rank - 1]
}

fn report(name: &str, occupancy: &str, distribution: &str, samples: &mut [u64], mean: f64) {
    samples.sort_unstable();
    println!(
        "orders,{name},{occupancy},{distribution},{},{},{},{},{},{mean:.2},{:.3}",
        samples.len(),
        percentile(samples, 0.50),
        percentile(samples, 0.95),
        percentile(samples, 0.99),
        percentile(samples, 0.999),
        1_000.0 / mean
    );
}

/// Measures `op` with untimed `prepare` before and `finish` after it.
#[allow(clippy::too_many_arguments)]
fn measure<S>(
    name: &str,
    occupancy: &str,
    distribution: &str,
    ops: usize,
    state: &mut S,
    mut prepare: impl FnMut(&mut S, usize),
    mut op: impl FnMut(&mut S, usize),
    mut finish: impl FnMut(&mut S, usize),
) {
    for i in 0..WARMUP {
        prepare(state, i % BATCH);
        op(state, i % BATCH);
        finish(state, i % BATCH);
    }
    let mut samples = Vec::with_capacity(ops);
    for i in 0..ops {
        prepare(state, i % BATCH);
        let started = Instant::now();
        op(state, i % BATCH);
        samples.push(started.elapsed().as_nanos() as u64);
        finish(state, i % BATCH);
    }
    let mut total = 0_u128;
    let mut done = 0;
    while done < ops {
        for slot in 0..BATCH {
            prepare(state, slot);
        }
        let started = Instant::now();
        for slot in 0..BATCH {
            op(state, slot);
        }
        total += started.elapsed().as_nanos();
        for slot in 0..BATCH {
            finish(state, slot);
        }
        done += BATCH;
    }
    report(
        name,
        occupancy,
        distribution,
        &mut samples,
        total as f64 / done as f64,
    );
}

fn noop(_: &mut Bench, _: usize) {}

fn stateful_operations(label: &str, occupancy: usize, ops: usize) {
    let dist = "sequential";
    let mut b = Bench::new(occupancy, Distribution::Sequential);

    measure(
        "registration",
        label,
        dist,
        ops,
        &mut b,
        noop,
        |b, slot| {
            let client_id = b.place(Side::Buy, 10);
            b.scratch[slot].0 = client_id;
        },
        |b, slot| {
            let client_id = b.scratch[slot].0;
            ok(
                &mut b.state,
                &Input::Execution(ExecutionEvent::PlacementRejected { client_id }),
            );
        },
    );

    measure(
        "slot_reuse_cycle",
        label,
        dist,
        ops,
        &mut b,
        noop,
        |b, _| {
            let client_id = b.place(Side::Buy, 10);
            ok(
                &mut b.state,
                &Input::Execution(ExecutionEvent::PlacementRejected { client_id }),
            );
        },
        noop,
    );

    measure(
        "acknowledgement",
        label,
        dist,
        ops,
        &mut b,
        |b, slot| {
            let client_id = b.place(Side::Buy, 10);
            let exchange_id = b.ids.next();
            b.scratch[slot] = (client_id, exchange_id);
        },
        |b, slot| {
            let (client_id, exchange_id) = b.scratch[slot];
            b.ack(client_id, exchange_id);
        },
        |b, slot| b.cancel(b.scratch[slot].0),
    );

    let mut pending = vec![
        Input::Place(OrderParams {
            side: Side::Buy,
            price: price(1),
            quantity: Quantity::from_atoms(1),
        });
        BATCH
    ];
    measure(
        "partial_fill",
        label,
        dist,
        ops,
        &mut (&mut b, &mut pending),
        |(b, pending), slot| {
            let order = b.open(Side::Buy, 1_000);
            b.scratch[slot] = order;
            pending[slot] = b.fill(order.0, Side::Buy, 400);
        },
        |(b, pending), slot| {
            black_box(ok(&mut b.state, &pending[slot]));
        },
        |(b, _), slot| b.cancel(b.scratch[slot].0),
    );

    measure(
        "complete_fill",
        label,
        dist,
        ops,
        &mut (&mut b, &mut pending),
        |(b, pending), slot| {
            let order = b.open(Side::Sell, 1_000);
            pending[slot] = b.fill(order.0, Side::Sell, 1_000);
        },
        |(b, pending), slot| {
            black_box(ok(&mut b.state, &pending[slot]));
        },
        |_, _| {},
    );

    // A duplicate of an applied fill on a live order.
    let live = b.open(Side::Buy, 1_000_000);
    let applied = b.fill(live.0, Side::Buy, 1);
    ok(&mut b.state, &applied);
    measure(
        "duplicate_fill",
        label,
        dist,
        ops,
        &mut b,
        noop,
        |b, _| {
            black_box(ok(&mut b.state, &applied));
        },
        noop,
    );
    b.cancel(live.0);

    measure(
        "cancellation",
        label,
        dist,
        ops,
        &mut b,
        |b, slot| b.scratch[slot] = b.open(Side::Buy, 10),
        |b, slot| b.cancel(b.scratch[slot].0),
        noop,
    );

    measure(
        "amendment",
        label,
        dist,
        ops,
        &mut b,
        |b, slot| b.scratch[slot] = b.open(Side::Buy, 10),
        |b, slot| {
            let client_id = b.scratch[slot].0;
            b.amend_and_accept(client_id);
        },
        |b, slot| b.cancel(b.scratch[slot].0),
    );

    // A duplicated answer to an accepted amendment: request correlation
    // against the ledger, no state change.
    let mut answers = vec![
        Input::Place(OrderParams {
            side: Side::Buy,
            price: price(1),
            quantity: Quantity::from_atoms(1),
        });
        BATCH
    ];
    measure(
        "duplicate_request_answer",
        label,
        dist,
        ops,
        &mut (&mut b, &mut answers),
        |(b, answers), slot| {
            b.scratch[slot] = b.open(Side::Buy, 10);
            answers[slot] = b.amend_and_accept(b.scratch[slot].0);
        },
        |(b, answers), slot| {
            black_box(ok(&mut b.state, &answers[slot]));
        },
        |(b, _), slot| b.cancel(b.scratch[slot].0),
    );

    measure(
        "exposure_query",
        label,
        dist,
        ops,
        &mut b,
        noop,
        |b, _| {
            let exposure = b.state.exposure();
            black_box(exposure.maximum_position());
            black_box(exposure.minimum_position());
        },
        noop,
    );

    // Unknown order: raise and retain; reconcile (untimed) every batch.
    let unknown = Input::Execution(ExecutionEvent::Fill(Fill {
        execution_id: ExecutionId::new(u128::MAX),
        order: OrderRef::client(ClientOrderId::from_u128(1)),
        side: Side::Buy,
        price: price(1),
        quantity: Quantity::from_atoms(1),
        fee: Fee::ZERO,
        fee_currency: usd(),
    }));
    // Lot 04-R1: a position and order snapshot no longer clears a financial
    // fault, so the untimed cleanup verifies a complete history on a fresh
    // instance with the same occupancy and no executions (empty history).
    let mut b = Bench::new(occupancy, Distribution::Sequential);
    let mut reconcile = b.evidence();
    measure(
        "reconciliation_fault",
        label,
        dist,
        ops,
        &mut b,
        noop,
        |b, _| {
            black_box(b.state.process(&unknown).is_err());
        },
        |b, slot| {
            if slot == BATCH - 1 {
                // Collected now (Lot 04-R3): stamped with the current venue
                // sequence, in place, outside the timed operation.
                if let Input::Reconcile(evidence) = &mut reconcile {
                    evidence.venue_sequence = b.state.venue_sequence();
                }
                let result = b.state.process(&reconcile);
                assert!(
                    matches!(result, Ok(Outcome::Reconciled { remaining, .. }) if remaining.is_empty()),
                    "{result:?}"
                );
            }
        },
    );
    assert!(b.state.placement_block().is_none());
}

fn lookups(label: &str, occupancy: usize, ops: usize) {
    for distribution in [
        Distribution::Sequential,
        Distribution::Random,
        Distribution::Colliding,
    ] {
        let mut b = Bench::new(occupancy, distribution);
        let name = distribution.name();
        measure(
            "lookup_client_id",
            label,
            name,
            ops,
            &mut b,
            noop,
            |b, i| {
                black_box(b.state.orders().by_client(b.resident(i).0));
            },
            noop,
        );
        measure(
            "lookup_exchange_id",
            label,
            name,
            ops,
            &mut b,
            noop,
            |b, i| {
                black_box(b.state.orders().by_exchange(b.resident(i).1));
            },
            noop,
        );
        let probes: Vec<usize> = b
            .resident
            .iter()
            .map(|(_, exchange_id)| b.state.orders().exchange_index_probes(*exchange_id))
            .collect();
        let max = probes.iter().copied().max().unwrap_or(0);
        let mean = probes.iter().sum::<usize>() as f64 / probes.len().max(1) as f64;
        println!(
            "probe,exchange_index,{label},{name},{},{max},{mean:.2}",
            probes.len()
        );
    }
}

fn identifier_generation(ops: usize) {
    let mut ids = ClientOrderIdSequence::new(session(), 1);
    measure(
        "client_id_generation",
        "-",
        "sequential",
        ops,
        &mut ids,
        |_, _| {},
        |ids, _| {
            black_box(ids.advance().ok());
        },
        |_, _| {},
    );
}

/// Accounting alone: `PositionManager::prepare_fill` and `commit_fill`.
fn accounting(ops: usize) {
    let fill = |manager: &mut PositionManager, side: Side, size: u64| {
        let update = manager
            .prepare_fill(
                side,
                price(60_000_000_000),
                Quantity::from_atoms(size),
                Fee::ZERO,
            )
            .expect("representable");
        manager.commit_fill(update);
    };
    let mut manager = PositionManager::new(usd(), 16).expect("valid");
    measure(
        "position_increase",
        "-",
        "-",
        ops,
        &mut manager,
        |_, _| {},
        |m, _| fill(m, Side::Buy, 1),
        |_, _| {},
    );
    // A long position large enough to absorb every reduction.
    let mut manager = PositionManager::new(usd(), 16).expect("valid");
    fill(&mut manager, Side::Buy, 1_000_000_000_000);
    measure(
        "position_reduction",
        "-",
        "-",
        ops,
        &mut manager,
        |_, _| {},
        |m, _| fill(m, Side::Sell, 3),
        |_, _| {},
    );
    // Entry cost near 2^126: cost × closed exceeds u128 (256-bit path).
    let mut manager = PositionManager::new(usd(), 16).expect("valid");
    let big = u64::MAX / 4;
    for _ in 0..3 {
        let update = manager
            .prepare_fill(Side::Buy, price(big), Quantity::from_atoms(big), Fee::ZERO)
            .expect("representable");
        manager.commit_fill(update);
    }
    measure(
        "position_reduction_wide",
        "-",
        "-",
        ops,
        &mut manager,
        |_, _| {},
        |m, _| {
            let update = m
                .prepare_fill(
                    Side::Sell,
                    price(big),
                    Quantity::from_atoms(1 << 40),
                    Fee::ZERO,
                )
                .expect("representable");
            black_box(update);
        },
        |_, _| {},
    );
    let mut manager = PositionManager::new(usd(), 16).expect("valid");
    fill(&mut manager, Side::Buy, 5);
    let mut toggle = false;
    measure(
        "position_flip",
        "-",
        "-",
        ops,
        &mut (&mut manager, &mut toggle),
        |_, _| {},
        |(m, toggle), _| {
            **toggle = !**toggle;
            fill(m, if **toggle { Side::Sell } else { Side::Buy }, 10);
        },
        |_, _| {},
    );
}

fn timer(ops: usize) {
    let mut unit = ();
    measure(
        "timer",
        "-",
        "-",
        ops,
        &mut unit,
        |_, _| {},
        |_, _| {},
        |_, _| {},
    );
}

fn memory() {
    let state = TradingState::new(simulation_config()).expect("valid");
    for (name, size, align) in [
        (
            "TradingState",
            size_of::<TradingState>(),
            align_of::<TradingState>(),
        ),
        (
            "Order",
            size_of::<mm_domain::Order>(),
            align_of::<mm_domain::Order>(),
        ),
        (
            "Tombstone",
            size_of::<mm_engine::orders::Tombstone>(),
            align_of::<mm_engine::orders::Tombstone>(),
        ),
        (
            "ExecutionRecord",
            size_of::<mm_engine::orders::ExecutionRecord>(),
            align_of::<mm_engine::orders::ExecutionRecord>(),
        ),
        ("Input", size_of::<Input>(), align_of::<Input>()),
        ("Fill", size_of::<Fill>(), align_of::<Fill>()),
        ("Outcome", size_of::<Outcome>(), align_of::<Outcome>()),
    ] {
        println!("memory,type,{name},{size},{align}");
    }
    println!(
        "memory,heap,order_manager,{},0",
        state.orders().heap_bytes()
    );
    println!(
        "memory,heap,position_manager,{},0",
        state.position().heap_bytes()
    );
    println!(
        "memory,heap,request_ledger,{},0",
        state.requests().heap_bytes()
    );
    println!(
        "memory,heap,reconciliation,{},0",
        state.reconciliation().heap_bytes()
    );
    println!("memory,heap,total,{},0", state.heap_bytes());
}

fn main() {
    let ops = std::env::args()
        .skip(1)
        .find_map(|argument| argument.parse::<usize>().ok())
        .unwrap_or(100_000);
    let ops = ops.div_ceil(BATCH) * BATCH;
    println!(
        "kind,operation,occupancy,distribution,ops,p50_ns,p95_ns,p99_ns,p99_9_ns,mean_ns,m_ops_per_s"
    );
    timer(ops);
    identifier_generation(ops);
    accounting(ops);
    for (label, occupancy) in OCCUPANCIES {
        lookups(label, occupancy, ops);
        stateful_operations(label, occupancy, ops);
    }
    memory();
}
