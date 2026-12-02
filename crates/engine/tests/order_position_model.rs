//! Deterministic model-based tests of the trading state.
//!
//! A seeded simulated venue owns the truth: which orders exist, what executed,
//! at which price and fee. It emits a causally consistent event stream that
//! the driver delivers out of order (within a window), duplicates and
//! interleaves with local timeouts, cancellations, amendments and funding.
//! Independent references check, after every input:
//!
//! - reservations against a full scan of public order fields;
//! - lifecycle validity (terminal statuses stay terminal; applied and
//!   reported executions never decrease);
//! - no financial mutation when an input is refused;
//!
//! and at the end:
//!
//! - every venue execution applied exactly once (position, fees);
//! - WAC accounting against an independent `i128` implementation replaying
//!   the executions in the order the engine applied them, and the exact
//!   conservation identity `R − sign(q)·C = cash flow`;
//! - a successful reconciliation against the venue truth;
//! - replay of the journal giving an identical state and identical results.

#[path = "pricing_support/inventory.rs"]
mod inventory_settings;
mod support;

use mm_domain::{
    ClientOrderId, CurrencyId, ExchangeOrderId, ExecutionId, Fee, Funding, FundingId, Order,
    OrderParams, OrderStatus, Price, Quantity, ReportedStatus, Side,
};
use mm_engine::inventory::{InventoryEngine, InventoryPolicy};
use mm_engine::orders::OrderManagerConfig;
use mm_engine::{
    AccountHistory, AccountingStatus, EvidenceBoundary, ExecutionEvent, Fill, FundingEvent,
    HistoryExecution, HistoryMismatch, HistoryProvenance, Input, JournaledState, OrderRef,
    OrderedExecution, Outcome, ProcessError, ReconcileError, ReconciliationEvidence, ReportedOrder,
    RestatementEvidence, RestatementHistory, TradingConfig, TradingState, replay,
};
use std::collections::HashMap;
use support::{assert_exposure_matches_scan, session, usd};

/// SplitMix64.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn below(&mut self, bound: u64) -> u64 {
        self.next() % bound
    }

    fn chance(&mut self, percent: u64) -> bool {
        self.below(100) < percent
    }
}

struct VenueOrder {
    client: ClientOrderId,
    exchange: ExchangeOrderId,
    side: Side,
    price: u64,
    quantity: u64,
    executed: u64,
    done: bool,
    rejected: bool,
}

#[derive(Clone, Copy)]
struct Execution {
    client: ClientOrderId,
    side: Side,
    price: u64,
    quantity: u64,
    fee: i128,
}

/// Independent weighted average cost in plain `i128`.
#[derive(Default, Debug, PartialEq)]
struct ReferenceBook {
    quantity: i128,
    cost: i128,
    realized: i128,
}

impl ReferenceBook {
    fn apply(&mut self, side: Side, price: i128, size: i128) {
        let direction = if side == Side::Buy { 1 } else { -1 };
        if self.quantity == 0 || self.quantity.signum() == direction {
            self.cost += price * size;
            self.quantity += direction * size;
            return;
        }
        let held = self.quantity.abs();
        let closed = size.min(held);
        let allocated = if closed == held {
            self.cost
        } else {
            self.cost * closed / held
        };
        self.realized += if self.quantity > 0 {
            price * closed - allocated
        } else {
            allocated - price * closed
        };
        self.cost -= allocated;
        self.quantity += direction * closed;
        let opened = size - closed;
        if opened > 0 {
            self.cost = price * opened;
            self.quantity = direction * opened;
        }
    }
}

struct Sim {
    rng: Rng,
    writer: JournaledState,
    venue: Vec<VenueOrder>,
    queue: Vec<ExecutionEvent>,
    delivered: Vec<ExecutionEvent>,
    executions: HashMap<u128, Execution>,
    /// Venue execution identifiers not yet seen applied, in creation order.
    pending: Vec<u128>,
    parked: Vec<u128>,
    applied: Vec<u128>,
    results: Vec<Result<Outcome, ProcessError>>,
    next_exchange: u64,
    next_execution: u128,
    next_funding: u64,
    funding_total: i128,
    window: usize,
    faults: bool,
    refusals: usize,
    reconciliations: usize,
    /// Venue-applied funding settlements, in settlement order.
    fundings: Vec<FundingEvent>,
    /// Request identities issued, with their order and kind.
    requests: Vec<(mm_domain::RequestId, ClientOrderId, mm_domain::RequestKind)>,
    /// An injected fault awaits a verified history (placements must fail).
    fault_outstanding: bool,
    /// Reconciliations that failed because input order differs from venue
    /// order (expected by the independent reference).
    ordering_divergences: usize,
    /// Request answers checked for non-interference.
    answers_checked: usize,
    /// Execution identifiers in the order the engine's accounting
    /// incorporates them: application order, replaced by venue order at each
    /// committed restatement.
    accounting_order: Vec<u128>,
    /// Committed restatements, each checked against the venue-order
    /// reference.
    restatements: usize,
    /// Restatements refused for insufficient or stale evidence (fault runs).
    refused_restatements: usize,
    inventory: InventoryEngine,
}

fn model_config() -> TradingConfig {
    TradingConfig {
        instrument: support::instrument(),
        orders: OrderManagerConfig {
            order_capacity: 64,
            tombstone_capacity: 4_096,
            execution_capacity: 8_192,
            ..OrderManagerConfig::new(session())
        },
        currency: usd(),
        funding_capacity: 512,
        unresolved_capacity: 512,
        request_capacity: 8_192,
        first_request_id: 1,
        // The model is the simulated venue: its evidence is authoritative.
        mode: mm_engine::ExecutionMode::Simulation,
        recovery: mm_engine::RecoveryBudget::DEFAULT,
    }
}

/// Lifecycle facts that must never regress.
fn lifecycle(state: &TradingState) -> HashMap<ClientOrderId, (OrderStatus, Quantity, Quantity)> {
    state
        .orders()
        .orders()
        .map(|(_, order)| {
            (
                order.client_id(),
                (order.status(), order.filled(), order.reported()),
            )
        })
        .collect()
}

impl Sim {
    fn new(seed: u64, faults: bool) -> Self {
        Self {
            rng: Rng(seed),
            writer: JournaledState::new(model_config(), 100_000).expect("valid"),
            venue: Vec::new(),
            queue: Vec::new(),
            delivered: Vec::new(),
            executions: HashMap::new(),
            pending: Vec::new(),
            parked: Vec::new(),
            applied: Vec::new(),
            results: Vec::new(),
            next_exchange: 1_000,
            next_execution: 1,
            next_funding: 1,
            funding_total: 0,
            window: 1 + (seed % 6) as usize,
            faults,
            refusals: 0,
            reconciliations: 0,
            fundings: Vec::new(),
            requests: Vec::new(),
            fault_outstanding: false,
            ordering_divergences: 0,
            answers_checked: 0,
            accounting_order: Vec::new(),
            restatements: 0,
            refused_restatements: 0,
            inventory: InventoryEngine::new(inventory_settings::config(InventoryPolicy::Nonlinear))
                .unwrap(),
        }
    }

    fn state(&self) -> &TradingState {
        &self.writer.state
    }

    /// Submits one input and checks every per-step property.
    fn submit(&mut self, input: Input) -> Result<Outcome, ProcessError> {
        let before = self.state().clone();
        let lifecycle_before = lifecycle(&before);
        let own_fill = match &input {
            Input::Execution(ExecutionEvent::Fill(fill)) => Some(fill.execution_id.get()),
            _ => None,
        };
        // An answer to a request that is not the order's pending request of
        // that kind must leave the order untouched (a cancel confirmation is
        // an authoritative order fact and is exempt).
        let foreign_answer = match &input {
            Input::Execution(event) if !matches!(event, ExecutionEvent::CancelConfirmed { .. }) => {
                event.request().and_then(|(request, kind, _)| {
                    let client = event.order_ref().client_id?;
                    let order = *before.orders().by_client(client)?;
                    let pending = match kind {
                        mm_domain::RequestKind::Cancel => order.pending_cancel().map(|p| p.request),
                        mm_domain::RequestKind::Amend => order.pending_amend().map(|p| p.request),
                    };
                    (pending != Some(request)).then_some((client, order))
                })
            }
            _ => None,
        };
        let result = self.writer.submit(input).expect("journal has room");
        if let Some((client, order)) = foreign_answer {
            self.answers_checked += 1;
            assert_eq!(
                self.writer.state.orders().by_client(client).copied(),
                Some(order),
                "an answer to another request changed the order"
            );
        }
        self.results.push(result);
        let state = &self.writer.state;
        let (buy, sell) = assert_exposure_matches_scan(state);
        let decision = self.inventory.evaluate(
            state,
            mm_engine::MonotonicNanos::new(self.results.len() as u64),
        );
        let inventory = decision.state.expect("small model quantities");
        let q = state.position().quantity().atoms();
        let upper = q + buy as i128;
        let lower = q - sell as i128;
        assert_eq!(inventory.projected.buy.atoms(), upper);
        assert_eq!(inventory.projected.sell.atoms(), lower);
        assert_eq!(inventory.remaining.buy, (10_000 - upper).max(0) as u128);
        assert_eq!(inventory.remaining.sell, (lower + 10_000).max(0) as u128);
        assert_eq!(decision.policy.is_err(), state.placement_block().is_some());
        if result.is_err() {
            self.refusals += 1;
            assert!(
                state.orders() == before.orders(),
                "refusal mutated orders: {result:?}"
            );
            assert!(
                state.position() == before.position(),
                "refusal mutated position"
            );
        }
        for (client, (status, filled, reported)) in lifecycle(state) {
            if let Some((old_status, old_filled, old_reported)) = lifecycle_before.get(&client) {
                assert!(filled >= *old_filled && reported >= *old_reported);
                if old_status.is_terminal() {
                    assert_eq!(status, *old_status, "terminal status changed");
                }
            }
        }
        if let (Some(id), Ok(Outcome::AwaitingAttribution)) = (own_fill, result)
            && !self.parked.contains(&id)
        {
            self.parked.push(id);
        }
        // Executions applied by this input: its own fill first, then parked
        // ones in parking order.
        let mut newly: Vec<u128> = self
            .pending
            .iter()
            .copied()
            .filter(|id| state.orders().execution(ExecutionId::new(*id)).is_some())
            .collect();
        newly.sort_by_key(|id| {
            if Some(*id) == own_fill {
                0
            } else {
                1 + self
                    .parked
                    .iter()
                    .position(|p| p == id)
                    .unwrap_or(usize::MAX - 1)
            }
        });
        self.pending.retain(|id| !newly.contains(id));
        self.accounting_order.extend(newly.iter().copied());
        self.applied.extend(newly);
        result
    }

    fn random_params(&mut self) -> OrderParams {
        OrderParams {
            side: if self.rng.chance(50) {
                Side::Buy
            } else {
                Side::Sell
            },
            price: Price::from_atoms(100_000_000 + self.rng.below(2_000_000)).expect("positive"),
            quantity: Quantity::from_atoms(1 + self.rng.below(500)),
        }
    }

    fn live_venue_order(&mut self) -> Option<usize> {
        let live: Vec<usize> = (0..self.venue.len())
            .filter(|&i| !self.venue[i].done && !self.venue[i].rejected)
            .collect();
        (!live.is_empty()).then(|| live[self.rng.below(live.len() as u64) as usize])
    }

    fn place(&mut self) {
        let params = self.random_params();
        let result = self.submit(Input::Place(params));
        if self.fault_outstanding {
            assert!(
                matches!(result, Err(ProcessError::PlacementBlocked(_))),
                "placement allowed while a fault awaits reconciliation: {result:?}"
            );
        }
        let Ok(Outcome::Placed { client_id, .. }) = result else {
            return;
        };
        let exchange = ExchangeOrderId::new(self.next_exchange);
        self.next_exchange += 1;
        let timeout = self.rng.chance(15);
        if timeout {
            self.queue
                .push(ExecutionEvent::PlacementTimedOut { client_id });
        }
        let rejected = self.rng.chance(10);
        if rejected {
            self.queue
                .push(ExecutionEvent::PlacementRejected { client_id });
        } else {
            self.queue.push(ExecutionEvent::Acknowledged {
                client_id,
                exchange_id: exchange,
            });
        }
        self.venue.push(VenueOrder {
            client: client_id,
            exchange,
            side: params.side,
            price: params.price.atoms(),
            quantity: params.quantity.atoms(),
            executed: 0,
            done: false,
            rejected,
        });
    }

    fn execute(&mut self) {
        let Some(i) = self.live_venue_order() else {
            return;
        };
        let remaining = self.venue[i].quantity - self.venue[i].executed;
        let size = 1 + self.rng.below(remaining);
        let execution = Execution {
            client: self.venue[i].client,
            side: self.venue[i].side,
            price: 99_000_000 + self.rng.below(4_000_000),
            quantity: size,
            fee: self.rng.below(40) as i128 - 10,
        };
        let id = self.next_execution;
        self.next_execution += 1;
        self.executions.insert(id, execution);
        self.pending.push(id);
        let order = &mut self.venue[i];
        order.executed += size;
        let reference = match self.rng.below(10) {
            0..=6 => OrderRef::client(order.client),
            7 | 8 => OrderRef::both(order.client, order.exchange),
            _ => OrderRef::exchange(order.exchange),
        };
        self.queue.push(ExecutionEvent::Fill(Fill {
            execution_id: ExecutionId::new(id),
            order: reference,
            side: execution.side,
            price: Price::from_atoms(execution.price).expect("positive"),
            quantity: Quantity::from_atoms(size),
            fee: Fee::from_atoms(execution.fee),
            fee_currency: usd(),
        }));
        if order.executed == order.quantity {
            order.done = true;
            if self.rng.chance(70) {
                let report = ExecutionEvent::OrderReport {
                    client_id: Some(order.client),
                    exchange_id: order.exchange,
                    status: ReportedStatus::Filled,
                    cumulative_filled: Quantity::from_atoms(order.quantity),
                };
                self.queue.push(report);
            }
        }
    }

    fn cancel(&mut self) {
        if self.venue.is_empty() {
            return;
        }
        let i = self.rng.below(self.venue.len() as u64) as usize;
        let client_id = self.venue[i].client;
        let Ok(Outcome::CancelRequested { request_id }) = self.submit(Input::Cancel { client_id })
        else {
            return;
        };
        self.requests
            .push((request_id, client_id, mm_domain::RequestKind::Cancel));
        if self.rng.chance(20) {
            self.queue.push(ExecutionEvent::CancelTimedOut {
                client_id,
                request_id,
            });
        }
        let order = &mut self.venue[i];
        if order.done || order.rejected {
            self.queue.push(ExecutionEvent::CancelRejected {
                client_id,
                request_id,
            });
            return;
        }
        order.done = true;
        let cumulative = Quantity::from_atoms(order.executed);
        if self.rng.chance(70) {
            self.queue.push(ExecutionEvent::CancelConfirmed {
                client_id,
                request_id: Some(request_id),
                cumulative_filled: cumulative,
            });
        } else {
            self.queue.push(ExecutionEvent::OrderReport {
                client_id: None,
                exchange_id: order.exchange,
                status: ReportedStatus::Canceled,
                cumulative_filled: cumulative,
            });
        }
    }

    fn amend(&mut self) {
        let Some(i) = self.live_venue_order() else {
            return;
        };
        let client_id = self.venue[i].client;
        let quantity = 1 + self.rng.below(600);
        let price_atoms = 100_000_000 + self.rng.below(2_000_000);
        let request = Input::Amend {
            client_id,
            price: Price::from_atoms(price_atoms).expect("positive"),
            quantity: Quantity::from_atoms(quantity),
        };
        let Ok(Outcome::AmendRequested { request_id }) = self.submit(request) else {
            return;
        };
        self.requests
            .push((request_id, client_id, mm_domain::RequestKind::Amend));
        if self.rng.chance(15) {
            self.queue.push(ExecutionEvent::AmendTimedOut {
                client_id,
                request_id,
            });
        }
        let order = &mut self.venue[i];
        if !order.done && quantity > order.executed && self.rng.chance(70) {
            order.quantity = quantity;
            order.price = price_atoms;
            self.queue.push(ExecutionEvent::AmendAccepted {
                client_id,
                request_id,
            });
        } else {
            self.queue.push(ExecutionEvent::AmendRejected {
                client_id,
                request_id,
            });
        }
    }

    fn report_open(&mut self) {
        let Some(i) = self.live_venue_order() else {
            return;
        };
        let order = &self.venue[i];
        self.queue.push(ExecutionEvent::OrderReport {
            client_id: if self.rng.chance(50) {
                Some(order.client)
            } else {
                None
            },
            exchange_id: order.exchange,
            status: ReportedStatus::Open,
            cumulative_filled: Quantity::from_atoms(order.executed),
        });
    }

    fn deliver(&mut self) {
        if self.queue.is_empty() {
            return;
        }
        let window = self.window.min(self.queue.len()) as u64;
        let event = self.queue.remove(self.rng.below(window) as usize);
        self.delivered.push(event);
        let result = self.submit(Input::Execution(event));
        if !self.faults {
            assert!(
                self.state().reconciliation().required().is_empty(),
                "a consistent stream raised {result:?} for {event:?}"
            );
        }
    }

    fn duplicate(&mut self) {
        if self.delivered.is_empty() {
            return;
        }
        let event = self.delivered[self.rng.below(self.delivered.len() as u64) as usize];
        let result = self.submit(Input::Execution(event));
        if !self.faults {
            assert!(result.is_ok(), "duplicate {event:?} refused: {result:?}");
        }
    }

    fn funding(&mut self) {
        let repeat = self.next_funding > 1 && self.rng.chance(30);
        let id = if repeat {
            self.next_funding - 1 - self.rng.below(self.next_funding.min(8) - 1)
        } else {
            self.next_funding
        };
        // Amounts derive from the identifier, so a repeat is an exact
        // duplicate.
        let amount = (id as i128 % 17) - 8;
        let event = FundingEvent {
            id: FundingId::new(id),
            amount: Funding::from_atoms(amount),
            currency: usd(),
        };
        let result = self.submit(Input::Funding(event));
        assert!(result.is_ok(), "funding {id}: {result:?}");
        if !repeat {
            self.next_funding += 1;
            self.funding_total += amount;
            self.fundings.push(event);
        }
    }

    /// Faults that must be refused whatever the delivery order.
    fn inject_fault(&mut self) {
        let fault = match self.rng.below(7) {
            // A request identity never issued.
            5 => {
                let Some(&(_, client_id, _)) = self.requests.last() else {
                    return;
                };
                ExecutionEvent::AmendAccepted {
                    client_id,
                    request_id: mm_domain::RequestId::new(u64::MAX - 1).expect("nonzero"),
                }
            }
            // A request answered as the wrong kind.
            6 => {
                let Some(&(request_id, client_id, kind)) = self.requests.last() else {
                    return;
                };
                match kind {
                    mm_domain::RequestKind::Amend => ExecutionEvent::CancelRejected {
                        client_id,
                        request_id,
                    },
                    mm_domain::RequestKind::Cancel => ExecutionEvent::AmendRejected {
                        client_id,
                        request_id,
                    },
                }
            }
            0 => ExecutionEvent::Fill(Fill {
                execution_id: ExecutionId::new(1 << 100 | self.rng.next() as u128),
                order: OrderRef::client(ClientOrderId::from_u128(7)),
                side: Side::Buy,
                price: Price::from_atoms(1).expect("positive"),
                quantity: Quantity::from_atoms(1),
                fee: Fee::ZERO,
                fee_currency: usd(),
            }),
            1 => {
                let Some(ExecutionEvent::Fill(fill)) =
                    self.delivered.iter().rev().copied().find(|e| {
                        matches!(e, ExecutionEvent::Fill(f)
                            if self.writer.state.orders().execution(f.execution_id).is_some())
                    })
                else {
                    return;
                };
                ExecutionEvent::Fill(Fill {
                    fee: Fee::from_atoms(fill.fee.atoms() + 1),
                    ..fill
                })
            }
            2 | 3 => {
                let retained: Vec<Order> =
                    self.state().orders().orders().map(|(_, o)| *o).collect();
                if retained.is_empty() {
                    return;
                }
                let order = retained[self.rng.below(retained.len() as u64) as usize];
                let overfill = order.ceiling().atoms() - order.filled().atoms() + 1;
                if order.status().is_terminal() || overfill > u64::from(u32::MAX) {
                    return;
                }
                ExecutionEvent::Fill(Fill {
                    execution_id: ExecutionId::new(1 << 101 | self.rng.next() as u128),
                    order: OrderRef::client(order.client_id()),
                    side: order.side(),
                    price: order.price(),
                    quantity: Quantity::from_atoms(overfill),
                    fee: Fee::ZERO,
                    fee_currency: if self.rng.chance(50) {
                        usd()
                    } else {
                        CurrencyId::new(9).expect("nonzero")
                    },
                })
            }
            _ => ExecutionEvent::Fill(Fill {
                execution_id: ExecutionId::new(1 << 102 | self.rng.next() as u128),
                order: OrderRef::client(ClientOrderId::new(session(), 1)),
                side: Side::Sell,
                price: Price::from_atoms(5).expect("positive"),
                quantity: Quantity::from_atoms(0),
                fee: Fee::ZERO,
                fee_currency: usd(),
            }),
        };
        let result = self.submit(Input::Execution(fault));
        assert!(result.is_err(), "fault accepted: {fault:?} → {result:?}");
        self.fault_outstanding = true;
    }

    fn truth_position(&self) -> i128 {
        self.executions
            .values()
            .map(|e| match e.side {
                Side::Buy => e.quantity as i128,
                Side::Sell => -(e.quantity as i128),
            })
            .sum()
    }

    /// The venue's complete evidence: open orders with every confirmed
    /// field, and the history in venue execution order (identifier order),
    /// collected now from the simulated venue (authoritative in a
    /// simulation).
    fn evidence(&self) -> ReconciliationEvidence {
        let mut ids: Vec<u128> = self.executions.keys().copied().collect();
        ids.sort_unstable();
        ReconciliationEvidence {
            venue_sequence: self.state().venue_sequence(),
            provenance: HistoryProvenance::SimulatedVenue,
            position: mm_domain::SignedQuantity::from_atoms(self.truth_position()),
            open_orders: self
                .venue
                .iter()
                .filter(|o| !o.done && !o.rejected)
                .map(|o| ReportedOrder {
                    client_id: o.client,
                    exchange_id: o.exchange,
                    side: o.side,
                    price: Price::from_atoms(o.price).expect("positive"),
                    quantity: Quantity::from_atoms(o.quantity),
                    cumulative_filled: Quantity::from_atoms(o.executed),
                    remaining: Some(Quantity::from_atoms(o.quantity - o.executed)),
                    status: ReportedStatus::Open,
                })
                .collect(),
            history: Some(AccountHistory {
                executions: ids
                    .iter()
                    .map(|id| {
                        let e = self.executions[id];
                        HistoryExecution {
                            execution_id: ExecutionId::new(*id),
                            client_id: e.client,
                            side: e.side,
                            price: Price::from_atoms(e.price).expect("positive"),
                            quantity: Quantity::from_atoms(e.quantity),
                            fee: Fee::from_atoms(e.fee),
                            fee_currency: usd(),
                        }
                    })
                    .collect(),
                fundings: self.fundings.clone(),
            }),
        }
    }

    /// Independent WAC over `ids` in the given order.
    fn reference(&self, ids: &[u128]) -> ReferenceBook {
        let mut book = ReferenceBook::default();
        for id in ids {
            let e = self.executions[id];
            book.apply(e.side, e.price as i128, e.quantity as i128);
        }
        book
    }

    /// Whether accounting in the engine's application order equals
    /// accounting in venue order: the condition under which a complete
    /// history must verify.
    fn venue_order_matches(&self) -> bool {
        self.reference(&self.accounting_order) == self.reference(&self.venue_order())
    }

    /// Every venue execution in venue execution order (identifier order).
    fn venue_order(&self) -> Vec<u128> {
        let mut venue: Vec<u128> = self.executions.keys().copied().collect();
        venue.sort_unstable();
        venue
    }

    /// Restatement evidence from the venue truth at the open recovery's
    /// boundary; the venue's execution sequence is the identifier.
    fn restatement_evidence(&self) -> RestatementEvidence {
        let truth = self.evidence();
        let history = truth.history.expect("complete history");
        let boundary = self.state().recovery().expect("recovery open");
        RestatementEvidence {
            boundary: EvidenceBoundary {
                recovery: boundary.recovery,
                venue_sequence: self.state().venue_sequence(),
            },
            session: session(),
            instrument: support::instrument(),
            currency: usd(),
            provenance: HistoryProvenance::SimulatedVenue,
            position: truth.position,
            open_orders: truth.open_orders,
            history: RestatementHistory {
                opening_position: mm_domain::SignedQuantity::ZERO,
                declared_executions: history.executions.len() as u64,
                declared_fundings: history.fundings.len() as u64,
                executions: history
                    .executions
                    .into_iter()
                    .map(|execution| OrderedExecution {
                        sequence: u64::try_from(execution.execution_id.get()).expect("small"),
                        execution,
                    })
                    .collect(),
                fundings: history.fundings,
            },
        }
    }

    /// Submits a restatement that must be refused, and checks that it
    /// changed no financial state and kept placement blocked.
    fn expect_refused(&mut self, evidence: RestatementEvidence, what: &str) {
        let before = self.state().clone();
        let result = self.submit(Input::Restate(Box::new(evidence)));
        assert!(
            matches!(result, Err(ProcessError::Restatement(_))),
            "{what} restatement accepted: {result:?}"
        );
        let state = self.state();
        assert!(state.orders() == before.orders(), "{what}: orders changed");
        assert!(
            state.position() == before.position(),
            "{what}: position changed"
        );
        assert!(state.placement_block().is_some(), "{what}: unblocked");
        self.refused_restatements += 1;
    }

    /// Recovers from an ordering divergence with complete evidence. In fault
    /// runs, first probes insufficient and stale evidence, which must be
    /// refused without effect. The committed restatement must reproduce the
    /// independent venue-order reference exactly.
    fn recover(&mut self) {
        assert!(matches!(
            self.submit(Input::BeginRecovery),
            Ok(Outcome::RecoveryStarted { .. })
        ));
        if self.faults {
            // Unauthoritative: the same complete truth, internally
            // validated only, never replaces state (Lot 04-R3).
            let mut internal = self.restatement_evidence();
            internal.provenance = HistoryProvenance::InternallyValidated;
            self.expect_refused(internal, "unauthoritative");
            // Insufficient: the last venue execution is missing.
            let mut partial = self.restatement_evidence();
            if partial.history.executions.pop().is_some() {
                partial.history.declared_executions -= 1;
                self.expect_refused(partial, "incomplete");
            }
            // Stale: a venue fact (a duplicate funding) after the boundary.
            if let Some(&settled) = self.fundings.last() {
                let stale = self.restatement_evidence();
                assert!(self.submit(Input::Funding(settled)).is_ok());
                self.expect_refused(stale, "stale");
                // Relabeled with the current count under the same recovery:
                // the intervening fact invalidated the boundary (Lot 04-R3).
                let relabeled = self.restatement_evidence();
                self.expect_refused(relabeled, "relabeled");
                assert!(matches!(
                    self.submit(Input::BeginRecovery),
                    Ok(Outcome::RecoveryStarted { .. })
                ));
            }
        }
        let evidence = self.restatement_evidence();
        let result = self.submit(Input::Restate(Box::new(evidence)));
        assert!(
            matches!(result, Ok(Outcome::Restated { .. })),
            "complete evidence must restate: {result:?}"
        );
        let venue = self.venue_order();
        let reference = self.reference(&venue);
        let position = self.state().position();
        assert_eq!(position.quantity().atoms(), reference.quantity);
        assert_eq!(
            position.entry_cost().atoms(),
            reference.cost,
            "venue-order cost"
        );
        assert_eq!(
            position.realized().atoms(),
            reference.realized,
            "venue-order PnL"
        );
        let truth_fees: i128 = self.executions.values().map(|e| e.fee).sum();
        assert_eq!(position.fees().atoms(), truth_fees);
        assert_eq!(position.funding().atoms(), self.funding_total);
        assert!(self.state().placement_block().is_none());
        assert_eq!(self.state().accounting_status(), AccountingStatus::Restated);
        // Executions the history supplied before their delivery are now
        // accounted for (exactly once: later deliveries are duplicates).
        let supplied: Vec<u128> = std::mem::take(&mut self.pending);
        self.applied.extend(supplied);
        self.accounting_order = venue;
        self.restatements += 1;
        self.fault_outstanding = false;
    }

    fn drain(&mut self) {
        while !self.queue.is_empty() {
            self.deliver();
        }
    }

    fn observe(&mut self) {
        if !self.queue.is_empty() {
            return;
        }
        let truth = mm_domain::SignedQuantity::from_atoms(self.truth_position());
        let result = self.submit(Input::PositionObservation(truth));
        assert_eq!(result, Ok(Outcome::PositionConsistent));
    }

    /// Reconciles against the complete venue truth (queue drained). It must
    /// succeed exactly when the independent reference says local accounting
    /// equals venue-order accounting; otherwise it must stay blocked.
    fn reconcile(&mut self) {
        let expected = self.venue_order_matches();
        // Adversarial (Lot 04-R3): the same truth, internally validated only,
        // may verify or fail closed but never lowers any obligation.
        let before = self.state().reconciliation().clone();
        let internal = ReconciliationEvidence {
            provenance: HistoryProvenance::InternallyValidated,
            ..self.evidence()
        };
        let _ = self.submit(Input::Reconcile(internal));
        for reason in mm_engine::ReconciliationReason::ALL {
            let (open, unbacked) = before.obligations(reason);
            let (open_now, unbacked_now) = self.state().reconciliation().obligations(reason);
            assert!(
                open_now >= open && unbacked_now >= unbacked,
                "unauthoritative evidence resolved {reason:?}"
            );
        }
        let result = self.submit(Input::Reconcile(self.evidence()));
        if expected {
            assert!(
                matches!(result, Ok(Outcome::Reconciled { history_verified: true, remaining, .. }) if remaining.is_empty()),
                "reconciliation against the truth failed: {result:?}"
            );
            assert!(self.state().placement_block().is_none());
            assert_eq!(
                self.state().accounting_status(),
                AccountingStatus::Reconciled
            );
            self.fault_outstanding = false;
            self.reconciliations += 1;
        } else {
            assert_eq!(
                result,
                Err(ProcessError::Reconcile(ReconcileError::History(
                    HistoryMismatch::Accounting
                ))),
                "input order differs from venue order: must fail closed"
            );
            assert!(self.state().placement_block().is_some());
            self.ordering_divergences += 1;
            // Never restated implicitly: blocked until an explicit recovery.
            self.fault_outstanding = true;
            self.recover();
        }
    }

    fn run(&mut self, steps: usize) {
        for _ in 0..steps {
            match self.rng.below(100) {
                0..=17 => self.place(),
                18..=44 => self.execute(),
                45..=51 => self.cancel(),
                52..=56 => self.amend(),
                57..=60 => self.report_open(),
                61..=63 => self.duplicate(),
                64..=66 => self.funding(),
                67 => self.observe(),
                68..=70 if self.faults => self.inject_fault(),
                71 if self.faults => {
                    self.drain();
                    self.reconcile();
                }
                _ => self.deliver(),
            }
        }
        self.drain();
    }

    fn check_final(&mut self) {
        let state = self.state();
        let truth_fees: i128 = self.executions.values().map(|e| e.fee).sum();
        assert!(
            self.pending.is_empty(),
            "executions never applied: {:?}",
            self.pending
        );
        assert_eq!(self.applied.len(), self.executions.len(), "exactly once");
        let position = state.position();
        assert_eq!(position.quantity().atoms(), self.truth_position());
        assert_eq!(position.fees().atoms(), truth_fees);
        assert_eq!(position.funding().atoms(), self.funding_total);
        let mut reference = ReferenceBook::default();
        let mut flow = 0_i128;
        for id in &self.accounting_order {
            let e = self.executions[id];
            reference.apply(e.side, e.price as i128, e.quantity as i128);
            let notional = e.price as i128 * e.quantity as i128;
            flow += if e.side == Side::Sell {
                notional
            } else {
                -notional
            };
        }
        assert_eq!(position.quantity().atoms(), reference.quantity);
        assert_eq!(position.entry_cost().atoms(), reference.cost);
        assert_eq!(position.realized().atoms(), reference.realized);
        let sign = position.quantity().atoms().signum();
        assert_eq!(
            position.realized().atoms() - sign * position.entry_cost().atoms(),
            flow,
            "conservation"
        );
        assert!(
            self.applied
                .iter()
                .all(|id| state.orders().execution(ExecutionId::new(*id)).is_some())
        );
        self.observe();
        self.reconcile();

        // Replay determinism.
        let journal = &self.writer.journal;
        let (replayed, results) = replay(*journal.config(), journal.records()).expect("replays");
        assert!(replayed == self.writer.state, "replayed state differs");
        assert_eq!(results, self.results);
    }
}

#[test]
fn consistent_venue_streams_are_applied_exactly_once_in_any_delivery_order() {
    let (mut inputs, mut verified, mut diverged, mut answers, mut restated) = (0, 0, 0, 0, 0);
    for seed in 0..24_u64 {
        let mut sim = Sim::new(0x0400_0000 + seed, false);
        sim.run(1_500);
        sim.check_final();
        inputs += sim.writer.journal.records().len();
        answers += sim.answers_checked;
        restated += sim.restatements;
        // Every seed ends verified or restated, never blocked.
        assert!(sim.state().reconciliation().required().is_empty());
        if sim.ordering_divergences == 0 {
            verified += 1;
        } else {
            diverged += 1;
            assert_eq!(sim.restatements, sim.ordering_divergences);
        }
    }
    println!(
        "{inputs} records; {verified} seeds verified against venue order, \
         {diverged} fail-closed on input order then restated ({restated} restatements \
         equal to the venue-order reference); {answers} foreign answers checked"
    );
    assert!(restated > 0, "restatement exercised");
    assert!(inputs > 25_000, "{inputs} inputs");
    // Both outcomes of the ordering check are exercised.
    assert!(
        verified > 0 && diverged > 0,
        "{verified} verified, {diverged} diverged"
    );
    assert!(answers > 0);
}

#[test]
fn injected_faults_are_refused_without_mutation_and_reconciliation_recovers() {
    let (mut refused, mut reconciled, mut diverged, mut restated, mut insufficient) =
        (0, 0, 0, 0, 0);
    for seed in 0..16_u64 {
        let mut sim = Sim::new(0x0400_F000 + seed, true);
        sim.run(1_500);
        sim.check_final();
        refused += sim.refusals;
        reconciled += sim.reconciliations;
        diverged += sim.ordering_divergences;
        restated += sim.restatements;
        insufficient += sim.refused_restatements;
    }
    println!(
        "{refused} refusals, {reconciled} verified reconciliations, {diverged} fail-closed, \
         {restated} restatements equal to the venue-order reference, \
         {insufficient} insufficient or stale restatements refused without effect"
    );
    assert!(restated > 0 && insufficient > 0);
    assert!(refused > 100, "{refused} refusals");
    assert!(reconciled > 16, "{reconciled} reconciliations");
}
