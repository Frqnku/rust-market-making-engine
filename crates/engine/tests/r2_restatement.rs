//! Lot 04-R2 regression tests: accounting restatement and recovery, the
//! consistency boundary, journal semantics, the emergency cancellation audit
//! and the amendment inference audit. See
//! `docs/deliveries/04-r2-accounting-recovery.md`.

mod support;

use mm_domain::{
    ClientOrderId, Fee, Funding, FundingId, NoChange, RequestState, Side, SignedQuantity,
};
use mm_engine::orders::OrderManagerConfig;
use mm_engine::{
    AccountHistory, AccountingStatus, EvidenceBoundary, ExecutionEvent, FundingEvent,
    HistoryExecution, HistoryMismatch, HistoryProvenance, Input, JournalEntry, JournalError,
    JournaledState, OrderField, OrderRef, OrderedExecution, Outcome, PlacementBlock, ProcessError,
    ReconcileError, ReconciliationEvidence, ReconciliationReason, RefusalClass, ReplayError,
    ReportedOrder, RequestError, RequestOutcome, RestatementError, RestatementEvidence,
    RestatementHistory, RestatementResult, StoreKind, TradingConfig, TradingState, replay,
};
use support::*;

// ---------------------------------------------------------------------------
// Helpers and an independent reference
// ---------------------------------------------------------------------------

/// Independent weighted average cost in plain `i128`, applied in the order
/// given (the authoritative order in these tests).
#[derive(Debug, Default, PartialEq)]
struct Reference {
    quantity: i128,
    cost: i128,
    realized: i128,
}

impl Reference {
    fn of(executions: &[OrderedExecution]) -> Self {
        let mut book = Self::default();
        for o in executions {
            let e = &o.execution;
            let (price, size) = (i128::from(e.price.atoms()), i128::from(e.quantity.atoms()));
            let direction = if e.side == Side::Buy { 1 } else { -1 };
            if book.quantity == 0 || book.quantity.signum() == direction {
                book.cost += price * size;
                book.quantity += direction * size;
                continue;
            }
            let held = book.quantity.abs();
            let closed = size.min(held);
            let allocated = if closed == held {
                book.cost
            } else {
                book.cost * closed / held
            };
            book.realized += if book.quantity > 0 {
                price * closed - allocated
            } else {
                allocated - price * closed
            };
            book.cost -= allocated;
            book.quantity += direction * closed;
            if size > closed {
                book.cost = price * (size - closed);
                book.quantity = direction * (size - closed);
            }
        }
        book
    }

    fn matches(&self, state: &TradingState) -> bool {
        let position = state.position();
        position.quantity().atoms() == self.quantity
            && position.entry_cost().atoms() == self.cost
            && position.realized().atoms() == self.realized
    }
}

fn exec(
    sequence: u64,
    id: u128,
    client_id: ClientOrderId,
    side: Side,
    p: u64,
    q: u64,
    fee: i128,
) -> OrderedExecution {
    OrderedExecution {
        sequence,
        execution: HistoryExecution {
            execution_id: exec_id(id),
            client_id,
            side,
            price: price(p),
            quantity: qty(q),
            fee: Fee::from_atoms(fee),
            fee_currency: usd(),
        },
    }
}

fn funding(id: u64, amount: i128) -> FundingEvent {
    FundingEvent {
        id: FundingId::new(id),
        amount: Funding::from_atoms(amount),
        currency: usd(),
    }
}

/// Opens a recovery and returns its boundary.
fn begin(h: &mut Harness) -> EvidenceBoundary {
    match h.run(Input::BeginRecovery) {
        Ok(Outcome::RecoveryStarted { boundary }) => boundary,
        other => panic!("recovery refused: {other:?}"),
    }
}

/// Evidence at the open recovery's boundary.
fn evidence(
    h: &Harness,
    position: i128,
    open_orders: Vec<ReportedOrder>,
    executions: Vec<OrderedExecution>,
    fundings: Vec<FundingEvent>,
) -> RestatementEvidence {
    let recovery = h.state.recovery().expect("recovery open").recovery;
    RestatementEvidence {
        boundary: EvidenceBoundary {
            recovery,
            venue_sequence: h.state.venue_sequence(),
        },
        session: session(),
        instrument: instrument(),
        currency: usd(),
        // The simulated venue's evidence: authoritative in the simulation
        // these tests run (Lot 04-R3: internally validated evidence no
        // longer restates).
        provenance: HistoryProvenance::SimulatedVenue,
        position: SignedQuantity::from_atoms(position),
        open_orders,
        history: RestatementHistory {
            opening_position: SignedQuantity::ZERO,
            declared_executions: executions.len() as u64,
            declared_fundings: fundings.len() as u64,
            executions,
            fundings,
        },
    }
}

fn restate(h: &mut Harness, evidence: RestatementEvidence) -> Result<Outcome, ProcessError> {
    h.run(Input::Restate(Box::new(evidence)))
}

fn refused(result: Result<Outcome, ProcessError>) -> RestatementError {
    match result {
        Err(ProcessError::Restatement(error)) => error,
        other => panic!("expected a refused restatement, got {other:?}"),
    }
}

/// Places, acknowledges and fully fills an order (settled), returning it.
fn settled(
    h: &mut Harness,
    side: Side,
    p: u64,
    q: u64,
    exchange: u64,
    execution: u128,
) -> ClientOrderId {
    let params = if side == Side::Buy {
        buy(p, q)
    } else {
        sell(p, q)
    };
    let order = h.open(params, exchange);
    h.fill(execution, order, side, p, q).expect("filled");
    order
}

/// Open-order evidence of a live order with the venue's cumulative.
fn open_at(h: &Harness, client_id: ClientOrderId, cumulative: u64) -> ReportedOrder {
    let reported = h.reported(client_id);
    ReportedOrder {
        cumulative_filled: qty(cumulative),
        remaining: Some(qty(reported.quantity.atoms() - cumulative)),
        ..reported
    }
}

/// Financial state that a refusal must leave untouched.
fn financial(state: &TradingState) -> String {
    format!(
        "{:?}|{:?}|{:?}",
        state.position(),
        state.orders(),
        state.exposure()
    )
}

fn as_history(executions: &[OrderedExecution]) -> Vec<HistoryExecution> {
    executions.iter().map(|o| o.execution).collect()
}

/// The three-execution divergence of Lot 04-R1: venue order 1, 2, 3;
/// engine order 1, 3, 2.
fn diverged() -> (Harness, Vec<OrderedExecution>) {
    let mut h = Harness::new();
    let a = settled(&mut h, Side::Buy, 100, 1, 1, 1);
    let c = settled(&mut h, Side::Sell, 150, 1, 3, 3);
    let b = settled(&mut h, Side::Buy, 200, 1, 2, 2);
    let venue = vec![
        exec(1, 1, a, Side::Buy, 100, 1, 0),
        exec(2, 2, b, Side::Buy, 200, 1, 0),
        exec(3, 3, c, Side::Sell, 150, 1, 0),
    ];
    (h, venue)
}

// ---------------------------------------------------------------------------
// Restatement correctness
// ---------------------------------------------------------------------------

#[test]
fn a_qualified_history_corrects_an_ordering_divergence() {
    let (mut h, venue) = diverged();
    assert_eq!(h.state.position().realized().atoms(), 50, "input order");
    // An ordinary reconciliation detects the divergence and never restates.
    let reconcile = h.reconcile(Input::Reconcile(ReconciliationEvidence {
        venue_sequence: 0,
        provenance: HistoryProvenance::SimulatedVenue,
        position: SignedQuantity::from_atoms(1),
        open_orders: vec![],
        history: Some(AccountHistory {
            executions: as_history(&venue),
            fundings: vec![],
        }),
    }));
    assert_eq!(
        reconcile,
        Err(ProcessError::Reconcile(ReconcileError::History(
            HistoryMismatch::Accounting
        )))
    );
    assert_eq!(h.state.position().realized().atoms(), 50, "never replaced");
    assert!(h.state.placement_block().is_some());

    begin(&mut h);
    let ev = evidence(&h, 1, vec![], venue.clone(), vec![]);
    assert_eq!(
        restate(&mut h, ev),
        Ok(Outcome::Restated {
            ordinal: 1,
            accounting_changed: true
        })
    );
    let reference = Reference::of(&venue);
    assert_eq!(
        reference,
        Reference {
            quantity: 1,
            cost: 150,
            realized: 0
        }
    );
    assert!(
        reference.matches(&h.state),
        "exactly the venue-order reference"
    );
    assert_eq!(h.state.accounting_status(), AccountingStatus::Restated);
    assert_eq!(
        h.state.placement_block(),
        None,
        "obligations justified and resolved"
    );
    assert_eq!(h.state.recovery(), None);
    let audit = h.state.last_restatement().expect("audit");
    assert_eq!(audit.before.realized.atoms(), 50);
    assert_eq!(audit.after.realized.atoms(), 0);
    let RestatementResult::Committed(decision) = audit.result else {
        panic!("committed")
    };
    assert_eq!(decision.added_executions, 0);
    assert!(decision.accounting_changed);
    assert!(
        decision
            .resolutions
            .unbacked_reasons
            .contains(ReconciliationReason::AccountingDivergence)
    );
    // A later verification against the same history now passes: the
    // restated accounting is the history's.
    let verified = h.reconcile(Input::Reconcile(ReconciliationEvidence {
        venue_sequence: 0,
        provenance: HistoryProvenance::SimulatedVenue,
        position: SignedQuantity::from_atoms(1),
        open_orders: vec![],
        history: Some(AccountHistory {
            executions: as_history(&venue),
            fundings: vec![],
        }),
    }));
    assert!(matches!(
        verified,
        Ok(Outcome::Reconciled {
            history_verified: true,
            ..
        })
    ));
    assert_eq!(h.state.accounting_status(), AccountingStatus::Reconciled);
}

#[test]
fn the_same_executions_in_any_delivery_order_restate_to_the_venue_order_reference() {
    // Venue order: buy 3 @ 100, buy 1 @ 200, sell 2 @ 150, sell 3 @ 120,
    // buy 2 @ 90 (a flip and a reopening).
    let trades = [
        (Side::Buy, 100, 3),
        (Side::Buy, 200, 1),
        (Side::Sell, 150, 2),
        (Side::Sell, 120, 3),
        (Side::Buy, 90, 2),
    ];
    let deliveries: [[usize; 5]; 4] = [
        [0, 1, 2, 3, 4],
        [2, 0, 4, 1, 3],
        [4, 3, 2, 1, 0],
        [1, 3, 0, 4, 2],
    ];
    let mut snapshots = Vec::new();
    for delivery in deliveries {
        let mut h = Harness::new();
        let mut clients = [ClientOrderId::from_u128(0); 5];
        // Orders are placed in venue order (identities are deterministic),
        // their single executions delivered in `delivery` order.
        for (i, &(side, p, q)) in trades.iter().enumerate() {
            let params = if side == Side::Buy {
                buy(p, q)
            } else {
                sell(p, q)
            };
            clients[i] = h.open(params, 10 + i as u64);
        }
        for &i in &delivery {
            let (side, p, q) = trades[i];
            h.fill(i as u128 + 1, clients[i], side, p, q).expect("fill");
        }
        let venue: Vec<OrderedExecution> = trades
            .iter()
            .enumerate()
            .map(|(i, &(side, p, q))| exec(i as u64 + 1, i as u128 + 1, clients[i], side, p, q, 0))
            .collect();
        let position = Reference::of(&venue).quantity;
        begin(&mut h);
        let ev = evidence(&h, position, vec![], venue.clone(), vec![]);
        assert!(matches!(restate(&mut h, ev), Ok(Outcome::Restated { .. })));
        assert!(Reference::of(&venue).matches(&h.state), "{delivery:?}");
        snapshots.push(h.state.last_restatement().expect("audit").after);
    }
    assert!(snapshots.windows(2).all(|w| w[0] == w[1]), "identical");
}

#[test]
fn missing_opposite_side_executions_with_unchanged_net_position_are_recovered() {
    let mut h = Harness::new();
    let a = h.open(buy(100, 10), 1);
    let b = h.open(sell(110, 10), 2);
    // The venue executed one unit of each; neither fill reached the engine.
    let venue = vec![
        exec(1, 1, a, Side::Buy, 100, 1, 3),
        exec(2, 2, b, Side::Sell, 110, 1, 3),
    ];
    assert_eq!(h.position(), 0);
    let reconcile = h.reconcile(Input::Reconcile(ReconciliationEvidence {
        venue_sequence: 0,
        provenance: HistoryProvenance::SimulatedVenue,
        position: SignedQuantity::ZERO,
        open_orders: vec![open_at(&h, a, 0), open_at(&h, b, 0)],
        history: Some(AccountHistory {
            executions: as_history(&venue),
            fundings: vec![],
        }),
    }));
    assert!(reconcile.is_err(), "matching positions prove nothing");
    begin(&mut h);
    let ev = evidence(
        &h,
        0,
        vec![open_at(&h, a, 1), open_at(&h, b, 1)],
        venue,
        vec![],
    );
    assert!(matches!(restate(&mut h, ev), Ok(Outcome::Restated { .. })));
    assert_eq!(h.position(), 0);
    assert_eq!(h.state.position().realized().atoms(), 10, "110 − 100");
    assert_eq!(h.state.position().fees().atoms(), 6);
    assert_eq!(h.order(a).filled(), qty(1));
    assert_eq!(h.order(b).filled(), qty(1));
    let exposure = h.state.exposure();
    assert_eq!(
        (
            exposure.reserved_buy.atoms(),
            exposure.reserved_sell.atoms()
        ),
        (9, 9)
    );
    // The recovered identities deduplicate the delayed deliveries.
    assert_eq!(
        h.event(fill_event(1, OrderRef::client(a), Side::Buy, 100, 1, 3)),
        Ok(Outcome::DuplicateExecution)
    );
    assert_eq!(h.state.placement_block(), None);
}

#[test]
fn a_lost_execution_with_its_fee_and_missing_funding_are_recovered() {
    let mut h = Harness::with(TradingConfig {
        unresolved_capacity: 2,
        funding_capacity: 1,
        ..config()
    });
    let a = h.place(buy(100, 10));
    // Funding: 2 and 3 applied (2 evicted, watermark 2); 1 arrives late and
    // cannot be proven new (retained); 4 never arrives.
    h.run(Input::Funding(funding(2, -5))).expect("applied");
    h.run(Input::Funding(funding(3, 4))).expect("applied");
    assert!(
        h.run(Input::Funding(funding(1, 9))).is_err(),
        "below watermark"
    );
    // A non-financial event fills the unresolved store.
    assert!(
        h.event(ExecutionEvent::Acknowledged {
            client_id: ClientOrderId::from_u128(99),
            exchange_id: xid(99),
        })
        .is_err()
    );
    // A fill naming only the venue identifier cannot be parked: lost.
    let lost = h.event(fill_event(
        1,
        OrderRef::exchange(xid(7)),
        Side::Buy,
        100,
        4,
        7,
    ));
    assert!(matches!(
        lost,
        Err(ProcessError::Event {
            retained: false,
            ..
        })
    ));
    h.event(ExecutionEvent::Acknowledged {
        client_id: a,
        exchange_id: xid(7),
    })
    .expect("ack");
    assert_eq!(h.state.position().fees().atoms(), 0);
    begin(&mut h);
    let ev = evidence(
        &h,
        4,
        vec![open_at(&h, a, 4)],
        vec![exec(1, 1, a, Side::Buy, 100, 4, 7)],
        vec![funding(1, 9), funding(2, -5), funding(3, 4), funding(4, -1)],
    );
    assert!(matches!(restate(&mut h, ev), Ok(Outcome::Restated { .. })));
    let position = h.state.position();
    assert_eq!(position.fees().atoms(), 7, "fee of the lost execution");
    assert_eq!(position.funding().atoms(), 9 - 5 + 4 - 1);
    assert_eq!(position.fundings_applied(), 4);
    assert_eq!(position.quantity().atoms(), 4);
    let audit = h.state.last_restatement().expect("audit");
    let RestatementResult::Committed(decision) = audit.result else {
        panic!()
    };
    assert_eq!((decision.added_executions, decision.added_fundings), (1, 2));
    // The late funding retained before is part of the history: included.
    assert_eq!(decision.resolutions.included, 1);
    assert_eq!(decision.resolutions.non_financial, 1);
    assert!(
        decision
            .resolutions
            .unbacked_reasons
            .contains(ReconciliationReason::StorageSaturation)
    );
    // The watermark never decreases; duplicates are recognized.
    assert!(position.funding_watermark() >= Some(FundingId::new(2)));
    assert!(matches!(
        h.run(Input::Funding(funding(4, -1))),
        Ok(Outcome::Funding(
            mm_engine::position::FundingOutcome::Duplicate
        ))
    ));
    assert_eq!(h.state.placement_block(), None);
}

#[test]
fn a_locally_applied_fee_that_differs_is_never_overwritten() {
    let mut h = Harness::new();
    let a = h.open(buy(100, 10), 1);
    h.fill(1, a, Side::Buy, 100, 4).expect("fill with fee 0");
    begin(&mut h);
    let before = financial(&h.state);
    let ev = evidence(
        &h,
        4,
        vec![open_at(&h, a, 4)],
        vec![exec(1, 1, a, Side::Buy, 100, 4, 7)],
        vec![],
    );
    let error = refused(restate(&mut h, ev));
    assert_eq!(error, RestatementError::ExecutionPayload(exec_id(1)));
    assert_eq!(error.class(), RefusalClass::Contradiction);
    assert_eq!(financial(&h.state), before, "fail closed, nothing replaced");
    assert!(
        h.state
            .reconciliation()
            .required()
            .contains(ReconciliationReason::AccountingDivergence)
    );
    assert!(h.state.recovery().is_some(), "recovery stays open");
}

// ---------------------------------------------------------------------------
// History qualification
// ---------------------------------------------------------------------------

#[test]
fn duplicate_conflicting_and_unordered_identities_are_refused() {
    let (mut h, venue) = diverged();
    begin(&mut h);
    let before = financial(&h.state);
    let mut duplicate = venue.clone();
    duplicate.push(OrderedExecution {
        sequence: 4,
        ..venue[0]
    });
    let mut conflicting = duplicate.clone();
    conflicting[3].execution.fee = Fee::from_atoms(1);
    let mut unordered = venue.clone();
    unordered[2].sequence = 2;
    let mut zero = venue.clone();
    zero[1].execution.quantity = qty(0);
    let cases = [
        (
            duplicate,
            vec![],
            RestatementError::DuplicateExecution(exec_id(1)),
        ),
        (
            conflicting,
            vec![],
            RestatementError::ConflictingExecution(exec_id(1)),
        ),
        (unordered, vec![], RestatementError::OrderingKey(2)),
        (zero, vec![], RestatementError::ZeroQuantity(exec_id(2))),
        (
            venue.clone(),
            vec![funding(5, 1), funding(5, 1)],
            RestatementError::FundingOrder(FundingId::new(5)),
        ),
        (
            venue.clone(),
            vec![funding(6, 1), funding(5, 1)],
            RestatementError::FundingOrder(FundingId::new(5)),
        ),
    ];
    for (executions, fundings, expected) in cases {
        let ev = evidence(&h, 1, vec![], executions, fundings);
        let error = refused(restate(&mut h, ev));
        assert_eq!(error, expected);
        assert_eq!(error.class(), RefusalClass::InvalidEvidence);
        assert_eq!(financial(&h.state), before);
    }
}

#[test]
fn identity_currency_opening_and_completeness_header_are_qualified() {
    let (mut h, venue) = diverged();
    begin(&mut h);
    let base = evidence(&h, 1, vec![], venue.clone(), vec![]);
    let mut session_mismatch = base.clone();
    session_mismatch.session = mm_domain::SessionId::new(SESSION + 1).expect("nonzero");
    let mut instrument_mismatch = base.clone();
    instrument_mismatch.instrument = mm_domain::InstrumentId::new(2).expect("nonzero");
    let mut currency_mismatch = base.clone();
    currency_mismatch.currency = other_currency();
    let mut fee_currency = base.clone();
    fee_currency.history.executions[0].execution.fee_currency = other_currency();
    let mut not_flat = base.clone();
    not_flat.history.opening_position = SignedQuantity::from_atoms(1);
    let mut truncated = base.clone();
    truncated.history.declared_executions = 4;
    let mut position = base.clone();
    position.position = SignedQuantity::from_atoms(2);
    let cases = [
        (session_mismatch, RestatementError::SessionMismatch),
        (instrument_mismatch, RestatementError::InstrumentMismatch),
        (currency_mismatch, RestatementError::CurrencyMismatch),
        (fee_currency, RestatementError::CurrencyMismatch),
        (not_flat, RestatementError::OpeningNotFlat),
        (
            truncated,
            RestatementError::DeclaredCount {
                executions: 4,
                fundings: 0,
            },
        ),
        (
            position,
            RestatementError::PositionMismatch {
                history: SignedQuantity::from_atoms(1),
                reported: SignedQuantity::from_atoms(2),
            },
        ),
    ];
    let before = financial(&h.state);
    for (ev, expected) in cases {
        assert_eq!(refused(restate(&mut h, ev)), expected);
        assert_eq!(financial(&h.state), before);
    }
    // The provenance is recorded, never trusted: the valid evidence still
    // commits, and its audit names its provenance.
    assert!(matches!(
        restate(&mut h, base),
        Ok(Outcome::Restated { .. })
    ));
    assert_eq!(
        h.state.last_restatement().map(|a| a.provenance),
        Some(HistoryProvenance::SimulatedVenue)
    );
}

#[test]
fn incomplete_history_cannot_authorize_recovery() {
    // A history without a locally applied execution.
    let (mut h, venue) = diverged();
    begin(&mut h);
    let before = financial(&h.state);
    let ev = evidence(&h, 0, vec![], venue[..2].to_vec(), vec![]);
    let error = refused(restate(&mut h, ev));
    assert!(
        matches!(
            error,
            RestatementError::HistoryShorter { .. } | RestatementError::PositionMismatch { .. }
        ),
        "{error:?}"
    );
    assert_eq!(financial(&h.state), before);

    // Same count, but a local execution replaced by another one.
    let mut swapped = venue.clone();
    swapped[2].execution.execution_id = exec_id(30);
    let ev = evidence(&h, 1, vec![], swapped, vec![]);
    assert_eq!(
        refused(restate(&mut h, ev)),
        RestatementError::LocalExecutionMissing(exec_id(3))
    );

    // A terminal order whose final cumulative the history does not reach.
    let mut h = Harness::new();
    let a = h.open(buy(100, 10), 1);
    h.fill(1, a, Side::Buy, 100, 2).expect("fill");
    h.confirm_cancel(a, 5).expect("canceled with 3 missing");
    begin(&mut h);
    let partial = vec![
        exec(1, 1, a, Side::Buy, 100, 2, 0),
        exec(2, 2, a, Side::Buy, 100, 2, 0),
    ];
    let ev = evidence(&h, 4, vec![], partial, vec![]);
    assert_eq!(
        refused(restate(&mut h, ev)),
        RestatementError::OrderExecutions(a)
    );
    assert!(h.state.placement_block().is_some(), "still blocked");
    // The complete history settles the order and releases its exposure.
    let complete = vec![
        exec(1, 1, a, Side::Buy, 100, 2, 0),
        exec(2, 2, a, Side::Buy, 100, 2, 0),
        exec(3, 3, a, Side::Buy, 100, 1, 0),
    ];
    let ev = evidence(&h, 5, vec![], complete, vec![]);
    let committed = restate(&mut h, ev);
    assert!(
        matches!(committed, Ok(Outcome::Restated { .. })),
        "{committed:?}"
    );
    assert!(h.state.orders().tombstone(a).is_some(), "settled");
    assert_eq!(h.state.exposure().reserved_buy.atoms(), 0);
    assert_eq!(h.state.placement_block(), None);
}

#[test]
fn incorrect_order_evidence_is_refused() {
    let mut h = Harness::new();
    let a = h.open(buy(100, 10), 1);
    let b = h.open(sell(110, 10), 2);
    begin(&mut h);
    let (ra, rb) = (open_at(&h, a, 0), open_at(&h, b, 0));
    let before = financial(&h.state);
    let cases = [
        (
            vec![ra],
            RestatementError::OrderLifecycle {
                client_id: b,
                field: OrderField::Missing,
            },
        ),
        (
            vec![
                ReportedOrder {
                    price: price(99),
                    ..ra
                },
                rb,
            ],
            RestatementError::OrderLifecycle {
                client_id: a,
                field: OrderField::Price,
            },
        ),
        (
            vec![
                ra,
                rb,
                ReportedOrder {
                    client_id: ClientOrderId::new(session(), 77),
                    ..rb
                },
            ],
            RestatementError::UnknownOpenOrder(ClientOrderId::new(session(), 77)),
        ),
        (vec![rb, ra], RestatementError::OpenOrderEvidence(a)),
        // The open orders say 2 executed; the history has none.
        (
            vec![open_at(&h, a, 2), rb],
            RestatementError::OpenOrderCumulative(a),
        ),
    ];
    for (open, expected) in cases {
        let ev = evidence(&h, 0, open, vec![], vec![]);
        assert_eq!(refused(restate(&mut h, ev)), expected);
        assert_eq!(financial(&h.state), before);
    }
}

#[test]
fn executions_of_orders_this_session_never_issued_are_contradictions() {
    let mut h = Harness::new();
    let foreign = ClientOrderId::from_u128(1_000);
    begin(&mut h);
    let ev = evidence(
        &h,
        1,
        vec![],
        vec![exec(1, 1, foreign, Side::Buy, 100, 1, 0)],
        vec![],
    );
    let error = refused(restate(&mut h, ev));
    assert_eq!(error, RestatementError::ForeignExecution(foreign));
    assert!(blocked(&h, ReconciliationReason::AccountingDivergence));
}

#[test]
fn arithmetic_overflow_during_reconstruction_is_refused() {
    let mut h = Harness::new();
    let a = h.open(buy(u64::MAX, u64::MAX), 1);
    let b = h.open(buy(u64::MAX, u64::MAX), 2);
    begin(&mut h);
    let huge = vec![
        exec(1, 1, a, Side::Buy, u64::MAX, u64::MAX - 1, 0),
        exec(2, 2, b, Side::Buy, u64::MAX, u64::MAX - 1, 0),
    ];
    let before = financial(&h.state);
    let ev = evidence(&h, 0, vec![], huge, vec![]);
    assert_eq!(refused(restate(&mut h, ev)), RestatementError::Arithmetic);
    assert_eq!(financial(&h.state), before);
}

fn blocked(h: &Harness, reason: ReconciliationReason) -> bool {
    h.state.reconciliation().required().contains(reason) && h.state.placement_block().is_some()
}

// ---------------------------------------------------------------------------
// Consistency boundary, concurrent and delayed inputs
// ---------------------------------------------------------------------------

#[test]
fn stale_candidates_are_rejected() {
    let (mut h, venue) = diverged();
    assert_eq!(
        refused(h.run(Input::Restate(Box::new(RestatementEvidence {
            boundary: EvidenceBoundary {
                recovery: mm_engine::RecoveryId::new(1),
                venue_sequence: h.state.venue_sequence(),
            },
            ..evidence_without_recovery(&h, venue.clone())
        })))),
        RestatementError::NoRecovery
    );
    begin(&mut h);
    let first = evidence(&h, 1, vec![], venue.clone(), vec![]);
    // Re-armed: the evidence of the first recovery is stale.
    begin(&mut h);
    let error = refused(restate(&mut h, first));
    assert!(matches!(error, RestatementError::StaleRecovery { .. }));
    assert_eq!(error.class(), RefusalClass::Stale);
    let current = evidence(&h, 1, vec![], venue, vec![]);
    assert!(matches!(
        restate(&mut h, current),
        Ok(Outcome::Restated { .. })
    ));
}

fn evidence_without_recovery(
    h: &Harness,
    executions: Vec<OrderedExecution>,
) -> RestatementEvidence {
    RestatementEvidence {
        boundary: EvidenceBoundary {
            recovery: mm_engine::RecoveryId::new(0),
            venue_sequence: h.state.venue_sequence(),
        },
        session: session(),
        instrument: instrument(),
        currency: usd(),
        provenance: HistoryProvenance::SimulatedVenue,
        position: SignedQuantity::from_atoms(1),
        open_orders: vec![],
        history: RestatementHistory {
            opening_position: SignedQuantity::ZERO,
            declared_executions: executions.len() as u64,
            declared_fundings: 0,
            executions,
            fundings: vec![],
        },
    }
}

#[test]
fn events_after_the_boundary_are_processed_and_make_the_candidate_stale() {
    let mut h = Harness::new();
    let a = h.open(buy(100, 10), 1);
    h.fill(1, a, Side::Buy, 100, 2).expect("fill");
    begin(&mut h);
    // Evidence collected at the boundary: 2 executed.
    let at_boundary = evidence(
        &h,
        2,
        vec![open_at(&h, a, 2)],
        vec![exec(1, 1, a, Side::Buy, 100, 2, 0)],
        vec![],
    );
    // A newer execution arrives before the restatement: applied normally,
    // never discarded, never overwritten.
    h.fill(2, a, Side::Buy, 100, 3).expect("newer fill applied");
    assert_eq!(h.position(), 5);
    let before = financial(&h.state);
    let error = refused(restate(&mut h, at_boundary));
    assert!(
        matches!(error, RestatementError::BoundaryInvalidated { .. }),
        "{error:?}"
    );
    assert_eq!(financial(&h.state), before, "the newer fill survives");
    assert!(h.state.recovery().is_some(), "placement stays blocked");
    assert!(matches!(
        h.state.placement_block(),
        Some(PlacementBlock::RecoveryInProgress(1))
    ));
    // Evidence collected after the newer fact restates and keeps it.
    begin(&mut h);
    let current = evidence(
        &h,
        5,
        vec![open_at(&h, a, 5)],
        vec![
            exec(1, 1, a, Side::Buy, 100, 2, 0),
            exec(2, 2, a, Side::Buy, 100, 3, 0),
        ],
        vec![],
    );
    assert_eq!(
        restate(&mut h, current),
        Ok(Outcome::Restated {
            ordinal: 2,
            accounting_changed: false
        })
    );
    assert_eq!(h.position(), 5);
    // A delayed delivery after the restatement is a duplicate; a genuinely
    // newer one applies on top of the restated state (provisional again).
    assert_eq!(
        h.fill(2, a, Side::Buy, 100, 3),
        Ok(Outcome::DuplicateExecution)
    );
    h.fill(3, a, Side::Buy, 100, 1).expect("newer");
    assert_eq!(h.state.accounting_status(), AccountingStatus::Provisional);
}

#[test]
fn recovery_blocks_placements_and_amendments_but_never_cancellations() {
    let mut h = Harness::new();
    let a = h.open(buy(100, 10), 1);
    let b = h.open(buy(100, 10), 2);
    begin(&mut h);
    assert!(matches!(
        h.run(Input::Place(buy(100, 1))),
        Err(ProcessError::PlacementBlocked(
            PlacementBlock::RecoveryInProgress(_)
        ))
    ));
    assert!(matches!(
        h.run(Input::Amend {
            client_id: a,
            price: price(101),
            quantity: qty(10)
        }),
        Err(ProcessError::PlacementBlocked(_))
    ));
    // Cancellation stays available and does not invalidate the boundary.
    let request = h.cancel(a);
    let ev = evidence(
        &h,
        0,
        vec![open_at(&h, a, 0), open_at(&h, b, 0)],
        vec![],
        vec![],
    );
    assert!(matches!(restate(&mut h, ev), Ok(Outcome::Restated { .. })));
    let pending = h.order(a).pending_cancel().expect("request preserved");
    assert_eq!(
        (pending.request, pending.state),
        (request, RequestState::Sent)
    );
    h.event(ExecutionEvent::CancelConfirmed {
        client_id: a,
        request_id: Some(request),
        cumulative_filled: qty(0),
    })
    .expect("confirmed");
    assert_eq!(h.state.exposure().reserved_buy.atoms(), 10);
    // Abandoning a recovery without restating keeps every obligation.
    begin(&mut h);
    assert_eq!(
        h.run(Input::AbandonRecovery),
        Ok(Outcome::RecoveryAbandoned)
    );
    assert_eq!(h.state.placement_block(), None);
    assert_eq!(
        refused(h.run(Input::AbandonRecovery)),
        RestatementError::NoRecovery
    );
}

#[test]
fn uncertain_outcomes_and_pending_amendments_keep_recovery_inconclusive() {
    let mut h = Harness::new();
    let a = h.open(buy(100, 10), 1);
    let request = h.amend(a, 100, 12);
    begin(&mut h);
    let ev = evidence(&h, 0, vec![open_at(&h, a, 0)], vec![], vec![]);
    assert_eq!(
        refused(restate(&mut h, ev)),
        RestatementError::PendingAmendment(a)
    );
    h.event(ExecutionEvent::AmendTimedOut {
        client_id: a,
        request_id: request,
    })
    .expect("uncertain");
    begin(&mut h);
    let ev = evidence(&h, 0, vec![open_at(&h, a, 0)], vec![], vec![]);
    assert_eq!(
        refused(restate(&mut h, ev)),
        RestatementError::UncertainOutcomes(1)
    );
    assert!(
        !h.state
            .reconciliation()
            .required()
            .contains(ReconciliationReason::AccountingDivergence),
        "inconclusive refusals conclude nothing"
    );
}

// ---------------------------------------------------------------------------
// Atomicity, idempotence, journal and replay
// ---------------------------------------------------------------------------

#[test]
fn failed_restatements_leave_financial_state_unchanged() {
    let (mut h, venue) = diverged();
    let mut bad = venue.clone();
    bad[1].execution.price = price(201);
    begin(&mut h);
    let before = h.state.clone();
    let ev = evidence(&h, 1, vec![], bad, vec![]);
    assert_eq!(
        refused(restate(&mut h, ev)),
        RestatementError::ExecutionPayload(exec_id(2))
    );
    assert!(h.state.position() == before.position());
    assert!(h.state.orders() == before.orders());
    assert!(h.state.requests() == before.requests());
    assert_eq!(h.state.exposure(), before.exposure());
    assert_eq!(h.state.accounting_status(), before.accounting_status());
    let audit = h.state.last_restatement().expect("refusals are audited");
    assert_eq!(audit.before, audit.after);
    assert!(matches!(audit.result, RestatementResult::Refused(_)));
    assert_eq!(h.state.restatement_counters().refused_contradiction, 1);
}

#[test]
fn repeated_restatement_is_financially_idempotent() {
    let (mut h, venue) = diverged();
    begin(&mut h);
    let ev = evidence(&h, 1, vec![], venue.clone(), vec![]);
    assert!(matches!(
        restate(&mut h, ev),
        Ok(Outcome::Restated {
            accounting_changed: true,
            ..
        })
    ));
    let first = (
        h.state.position().clone(),
        h.state.orders().clone(),
        h.state.exposure(),
    );
    for ordinal in 2..=4 {
        begin(&mut h);
        let ev = evidence(&h, 1, vec![], venue.clone(), vec![]);
        assert_eq!(
            restate(&mut h, ev),
            Ok(Outcome::Restated {
                ordinal,
                accounting_changed: false
            })
        );
        assert!(*h.state.position() == first.0);
        assert!(*h.state.orders() == first.1);
        assert_eq!(h.state.exposure(), first.2);
    }
    assert_eq!(h.state.restatement_counters().committed, 4);
}

#[test]
fn journal_saturation_is_detected_before_a_restatement_is_processed() {
    let config = config();
    let mut writer = JournaledState::new(config, 4).expect("valid");
    let a = match writer.submit(Input::Place(buy(100, 1))).expect("room") {
        Ok(Outcome::Placed { client_id, .. }) => client_id,
        other => panic!("{other:?}"),
    };
    writer
        .submit(Input::Execution(ExecutionEvent::Acknowledged {
            client_id: a,
            exchange_id: xid(1),
        }))
        .expect("room")
        .expect("ack");
    writer
        .submit(Input::BeginRecovery)
        .expect("room")
        .expect("open");
    // One record left: a restatement needs two (input and audit).
    let harness = Harness {
        state: writer.state.clone(),
    };
    let ev = evidence(&harness, 0, vec![harness.reported(a)], vec![], vec![]);
    let before = writer.state.clone();
    assert_eq!(
        writer.submit(Input::Restate(Box::new(ev))),
        Err(JournalError::Full)
    );
    assert!(writer.state == before, "not processed");
    assert_eq!(writer.journal.records().len(), 3, "nothing appended");
}

#[test]
fn replay_reproduces_multiple_restatements_and_verifies_their_audits() {
    let mut writer = JournaledState::new(config(), 256).expect("valid");
    let mut results = Vec::new();
    let mut submit = |writer: &mut JournaledState, input: Input| {
        let result = writer.submit(input).expect("room");
        results.push(result);
        result
    };
    let mut clients = Vec::new();
    for (i, (side, p)) in [(Side::Buy, 100), (Side::Sell, 150), (Side::Buy, 200)]
        .into_iter()
        .enumerate()
    {
        let params = if side == Side::Buy {
            buy(p, 1)
        } else {
            sell(p, 1)
        };
        let Ok(Outcome::Placed { client_id, .. }) = submit(&mut writer, Input::Place(params))
        else {
            panic!()
        };
        submit(
            &mut writer,
            Input::Execution(ExecutionEvent::Acknowledged {
                client_id,
                exchange_id: xid(i as u64 + 1),
            }),
        )
        .expect("ack");
        clients.push((client_id, side, p));
    }
    // Delivered 1, 2, 3 (engine order); the venue executed 1, 3, 2.
    for (i, &(client, side, p)) in clients.iter().enumerate() {
        submit(
            &mut writer,
            Input::Execution(fill_event(
                i as u128 + 1,
                OrderRef::client(client),
                side,
                p,
                1,
                0,
            )),
        )
        .expect("fill");
    }
    let venue = vec![
        exec(1, 1, clients[0].0, Side::Buy, 100, 1, 0),
        exec(2, 3, clients[2].0, Side::Buy, 200, 1, 0),
        exec(3, 2, clients[1].0, Side::Sell, 150, 1, 0),
    ];
    let evidence_now = |writer: &JournaledState, executions: Vec<OrderedExecution>| {
        evidence(
            &Harness {
                state: writer.state.clone(),
            },
            1,
            vec![],
            executions,
            vec![],
        )
    };
    let Ok(Outcome::RecoveryStarted { .. }) = submit(&mut writer, Input::BeginRecovery) else {
        panic!()
    };
    // A refused attempt (wrong history), then a committed one, then a
    // second recovery that restates idempotently.
    let mut wrong = venue.clone();
    wrong[0].execution.fee = Fee::from_atoms(9);
    assert!(
        {
            let ev = evidence_now(&writer, wrong);
            submit(&mut writer, Input::Restate(Box::new(ev)))
        }
        .is_err()
    );
    assert!(
        {
            let ev = evidence_now(&writer, venue.clone());
            submit(&mut writer, Input::Restate(Box::new(ev)))
        }
        .is_ok()
    );
    submit(&mut writer, Input::BeginRecovery).expect("open");
    assert!(
        {
            let ev = evidence_now(&writer, venue.clone());
            submit(&mut writer, Input::Restate(Box::new(ev)))
        }
        .is_ok()
    );
    assert!(Reference::of(&venue).matches(&writer.state));
    let audits = writer
        .journal
        .records()
        .iter()
        .filter(|r| matches!(r.entry, JournalEntry::RestatementAudit(_)))
        .count();
    assert_eq!(audits, 3, "one audit per attempt, original records intact");
    let (state, replayed) =
        replay(*writer.journal.config(), writer.journal.records()).expect("replays");
    assert!(state == writer.state, "identical final state");
    assert_eq!(replayed, results, "identical outcomes");
    // The original execution inputs are still there, in their order.
    let fills = writer
        .journal
        .records()
        .iter()
        .filter(|r| matches!(r.input(), Some(Input::Execution(ExecutionEvent::Fill(_)))))
        .count();
    assert_eq!(fills, 3);
    // A tampered audit, or one out of place, makes the journal ineligible.
    let mut tampered = writer.journal.records().to_vec();
    let at = tampered
        .iter()
        .rposition(|r| matches!(r.entry, JournalEntry::RestatementAudit(_)))
        .expect("audit");
    if let JournalEntry::RestatementAudit(audit) = &mut tampered[at].entry {
        audit.after.realized = mm_domain::Pnl::from_atoms(1);
    }
    assert_eq!(
        replay(*writer.journal.config(), &tampered).map(|_| ()),
        Err(ReplayError::AuditMismatch {
            sequence: tampered[at].sequence
        })
    );
    let mut misplaced = writer.journal.records().to_vec();
    misplaced.swap(at - 1, at);
    for (sequence, record) in (1_u64..).zip(misplaced.iter_mut()) {
        record.sequence = sequence;
    }
    assert!(replay(*writer.journal.config(), &misplaced).is_err());
}

// ---------------------------------------------------------------------------
// Recovery scenarios: settled, forgotten, evicted identities
// ---------------------------------------------------------------------------

#[test]
fn recovery_involving_settled_forgotten_and_evicted_orders() {
    // Execution identities: capacity 1. Tombstones: capacity 2.
    let mut h = Harness::with(small_config(8, 2, 1));
    let a = settled(&mut h, Side::Buy, 100, 2, 1, 1);
    let b = settled(&mut h, Side::Sell, 120, 2, 2, 2);
    assert!(
        h.state.orders().execution(exec_id(1)).is_none(),
        "identity evicted"
    );
    // A re-delivery of b's execution after its identity is evicted by c.
    let c = settled(&mut h, Side::Buy, 100, 1, 3, 3);
    assert!(h.state.orders().tombstone(a).is_none(), "a is forgotten");
    assert!(h.state.orders().tombstone(b).is_some(), "b is settled");
    assert!(h.state.orders().execution(exec_id(2)).is_none());
    assert!(matches!(
        h.fill(2, b, Side::Sell, 120, 2),
        Err(ProcessError::Event {
            reason: ReconciliationReason::UnverifiableExecution,
            ..
        })
    ));
    // A genuine execution of the forgotten order a that never arrived
    // (the venue reports it in its complete history).
    let late = fill_event(4, OrderRef::client(a), Side::Buy, 100, 1, 0);
    assert!(matches!(
        h.event(late),
        Err(ProcessError::Event {
            reason: ReconciliationReason::ForgottenOrder,
            ..
        })
    ));
    let venue = vec![
        exec(1, 1, a, Side::Buy, 100, 2, 0),
        exec(2, 2, b, Side::Sell, 120, 2, 0),
        exec(3, 3, c, Side::Buy, 100, 1, 0),
        exec(4, 4, a, Side::Buy, 100, 1, 0),
    ];
    begin(&mut h);
    let ev = evidence(&h, 2, vec![], venue.clone(), vec![]);
    let result = restate(&mut h, ev);
    assert!(matches!(result, Ok(Outcome::Restated { .. })), "{result:?}");
    assert!(Reference::of(&venue).matches(&h.state));
    let RestatementResult::Committed(decision) = h.state.last_restatement().expect("audit").result
    else {
        panic!()
    };
    assert_eq!(
        decision.resolutions.included, 2,
        "re-delivery counted once, late genuine fill once"
    );
    assert_eq!(decision.added_executions, 1);
    assert!(
        h.state.orders().tombstone(a).is_none(),
        "no lifecycle fabricated"
    );
    assert_eq!(h.state.placement_block(), None);
}

#[test]
fn a_late_execution_beyond_a_settled_orders_final_cumulative_stays_blocked() {
    let mut h = Harness::new();
    let a = settled(&mut h, Side::Buy, 100, 2, 1, 1);
    begin(&mut h);
    let ev = evidence(
        &h,
        3,
        vec![],
        vec![
            exec(1, 1, a, Side::Buy, 100, 2, 0),
            exec(2, 2, a, Side::Buy, 100, 1, 0),
        ],
        vec![],
    );
    assert_eq!(
        refused(restate(&mut h, ev)),
        RestatementError::OrderExecutions(a)
    );
    assert!(blocked(&h, ReconciliationReason::AccountingDivergence));
}

#[test]
fn retained_events_are_resolved_with_their_justification() {
    let mut h = Harness::new();
    let a = h.open(buy(100, 10), 1);
    h.fill(1, a, Side::Buy, 100, 2).expect("fill");
    // Invalid: an overfill with a fresh identity; a conflicting copy.
    assert!(
        h.event(fill_event(8, OrderRef::client(a), Side::Buy, 100, 50, 0))
            .is_err()
    );
    assert!(
        h.event(fill_event(1, OrderRef::client(a), Side::Buy, 101, 2, 0))
            .is_err()
    );
    // Superseded: an open report beyond the quantity.
    assert!(
        h.event(report(Some(a), 1, mm_domain::ReportedStatus::Open, 11))
            .is_err()
    );
    // Non-financial: an answer to a request never issued.
    assert!(
        h.event(ExecutionEvent::CancelRejected {
            client_id: a,
            request_id: rid(77)
        })
        .is_err()
    );
    assert_eq!(h.state.reconciliation().unresolved().len(), 4);
    begin(&mut h);
    let ev = evidence(
        &h,
        2,
        vec![open_at(&h, a, 2)],
        vec![exec(1, 1, a, Side::Buy, 100, 2, 0)],
        vec![],
    );
    assert!(matches!(restate(&mut h, ev), Ok(Outcome::Restated { .. })));
    let RestatementResult::Committed(decision) = h.state.last_restatement().expect("audit").result
    else {
        panic!()
    };
    let r = decision.resolutions;
    assert_eq!(
        (r.included, r.invalid, r.superseded, r.non_financial),
        (0, 2, 1, 1)
    );
    assert!(
        r.required_before
            .contains(ReconciliationReason::ContradictoryEvent)
    );
    assert_eq!(
        h.state.reconciliation().required(),
        mm_engine::ReasonSet::default()
    );
    assert_eq!(
        h.state.reconciliation().counters().resolved[4],
        4,
        "counted, not reset"
    );
    assert_eq!(h.position(), 2, "nothing invalid applied");
}

#[test]
fn exposure_is_consistent_after_recovery() {
    let mut h = Harness::new();
    let a = h.open(buy(100, 10), 1);
    let b = h.open(sell(105, 6), 2);
    let c = h.open(buy(99, 4), 3);
    h.fill(1, a, Side::Buy, 100, 1).expect("fill");
    // The venue reports b canceled after 2 executions; none delivered.
    h.confirm_cancel(b, 2).expect("canceled, missing 2");
    assert_eq!(
        h.state.exposure().reserved_sell.atoms(),
        2,
        "missing executions reserved"
    );
    begin(&mut h);
    let venue = vec![
        exec(1, 1, a, Side::Buy, 100, 1, 0),
        exec(2, 2, b, Side::Sell, 105, 2, 0),
        exec(3, 3, a, Side::Buy, 100, 3, 0),
        exec(4, 4, c, Side::Buy, 99, 1, 0),
    ];
    let ev = evidence(
        &h,
        3,
        vec![open_at(&h, a, 4), open_at(&h, c, 1)],
        venue.clone(),
        vec![],
    );
    assert!(matches!(restate(&mut h, ev), Ok(Outcome::Restated { .. })));
    let exposure = h.state.exposure();
    assert_eq!(exposure.position.atoms(), 3);
    assert_eq!(exposure.reserved_buy.atoms(), 6 + 3);
    assert_eq!(exposure.reserved_sell.atoms(), 0, "b settled");
    assert_eq!(exposure.maximum_position(), Some(12));
    assert_eq!(exposure.minimum_position(), Some(3));
    assert!(Reference::of(&venue).matches(&h.state));
    // `Harness::run` checked the reservations against a full scan.
}

#[test]
fn pinned_identities_beyond_capacity_refuse_the_restatement() {
    let mut h = Harness::with(small_config(8, 8, 2));
    let a = h.open(buy(100, 10), 1);
    begin(&mut h);
    let venue = vec![
        exec(1, 1, a, Side::Buy, 100, 1, 0),
        exec(2, 2, a, Side::Buy, 100, 1, 0),
        exec(3, 3, a, Side::Buy, 100, 1, 0),
    ];
    let ev = evidence(&h, 3, vec![open_at(&h, a, 3)], venue, vec![]);
    assert_eq!(
        refused(restate(&mut h, ev)),
        RestatementError::Capacity(StoreKind::ExecutionIdentities)
    );
    assert_eq!(h.position(), 0);
}

// ---------------------------------------------------------------------------
// Emergency cancellation audit
// ---------------------------------------------------------------------------

#[test]
fn an_evicted_ledger_record_never_prevents_answering_a_pending_cancellation() {
    let mut h = Harness::with(TradingConfig {
        request_capacity: 2,
        ..config()
    });
    let a = h.open(buy(100, 10), 1);
    let b = h.open(buy(100, 10), 2);
    let cancel_a = h.cancel(a);
    // Two more requests evict a's record while a's cancellation is pending.
    let amend_b = h.amend(b, 100, 12);
    h.event(ExecutionEvent::AmendRejected {
        client_id: b,
        request_id: amend_b,
    })
    .expect("rejected");
    h.amend(b, 100, 13);
    assert!(h.state.requests().get(cancel_a).is_none(), "evicted");
    // Lot 04-R1 refused this answer (RequestMismatch, Evicted).
    assert_eq!(
        h.event(ExecutionEvent::CancelConfirmed {
            client_id: a,
            request_id: Some(cancel_a),
            cumulative_filled: qty(0),
        }),
        Ok(Outcome::OrderUpdated {
            status: mm_domain::OrderStatus::Canceled,
            released: true
        })
    );
    assert_eq!(
        h.state.reconciliation().required(),
        mm_engine::ReasonSet::default()
    );
    // A rejection of an evicted pending cancellation is matched too, so the
    // order can be canceled again.
    let c = h.open(buy(100, 10), 3);
    let cancel_c = h.cancel(c);
    for quantity in [14, 15] {
        let pending = h.order(b).pending_amend().expect("pending").request;
        h.event(ExecutionEvent::AmendRejected {
            client_id: b,
            request_id: pending,
        })
        .expect("rejected");
        h.amend(b, 100, quantity);
    }
    assert!(h.state.requests().get(cancel_c).is_none(), "evicted");
    h.event(ExecutionEvent::CancelRejected {
        client_id: c,
        request_id: cancel_c,
    })
    .expect("matched");
    assert!(h.order(c).pending_cancel().is_none());
    h.cancel(c);
}

#[test]
fn request_identities_near_exhaustion_are_kept_for_cancellations() {
    let config = TradingConfig {
        first_request_id: u64::MAX - 2,
        orders: OrderManagerConfig {
            order_capacity: 2,
            ..OrderManagerConfig::new(session())
        },
        ..config()
    };
    let mut h = Harness::with(config);
    let a = h.open(buy(100, 10), 1);
    let b = h.open(buy(100, 10), 2);
    // Three identities remain, two are reserved (one per slot).
    let amend = h.amend(a, 100, 12);
    h.event(ExecutionEvent::AmendAccepted {
        client_id: a,
        request_id: amend,
    })
    .expect("accepted");
    assert_eq!(
        h.run(Input::Amend {
            client_id: b,
            price: price(100),
            quantity: qty(12)
        }),
        Err(ProcessError::Request(RequestError::ReservedForCancellation))
    );
    assert!(matches!(
        h.run(Input::CancelReplace {
            client_id: b,
            replacement: buy(100, 1)
        }),
        Err(ProcessError::Request(RequestError::ReservedForCancellation))
    ));
    // Both orders can still be canceled.
    h.cancel(a);
    h.cancel(b);
    assert_eq!(h.state.requests().sequence().remaining(), 0);
    // Beyond the reserve (the documented limitation): no request can be
    // represented, yet an authoritative confirmation without a request
    // identity (a venue-side cancellation, Lot 07/08 emergency contract)
    // still ends an order.
    let rejected = h.order(b).pending_cancel().expect("pending").request;
    h.event(ExecutionEvent::CancelRejected {
        client_id: b,
        request_id: rejected,
    })
    .expect("rejected");
    assert_eq!(
        h.run(Input::Cancel { client_id: b }),
        Err(ProcessError::Request(RequestError::IdsExhausted))
    );
    h.confirm_cancel(b, 0).expect("authoritative fact");
    assert!(h.state.orders().tombstone(b).is_some());
}

#[test]
fn cancellation_stays_available_under_every_saturation() {
    // One slot, one tombstone, one execution identity, one unresolved
    // event, two request records.
    let mut h = Harness::with(TradingConfig {
        unresolved_capacity: 1,
        request_capacity: 2,
        ..small_config(1, 1, 1)
    });
    let a = h.open(buy(100, 10), 1);
    h.fill(1, a, Side::Buy, 100, 1)
        .expect("fill pins the only identity");
    // Arena full.
    assert!(h.run(Input::Place(buy(100, 1))).is_err());
    // Identity store saturated by a pinned record.
    assert!(h.fill(2, a, Side::Buy, 100, 1).is_err());
    // Unresolved store full, then an event lost.
    assert!(
        h.event(fill_event(
            3,
            OrderRef::client(ClientOrderId::from_u128(5)),
            Side::Buy,
            1,
            1,
            0
        ))
        .is_err()
    );
    assert_eq!(h.state.reconciliation().counters().lost, 1);
    // Reconciliation required, recovery open.
    begin(&mut h);
    assert!(h.state.placement_block().is_some());
    // Cancellation is still accepted and its confirmation applied.
    let request = h.cancel(a);
    assert_eq!(
        h.order(a).pending_cancel().map(|p| p.request),
        Some(request)
    );
    h.event(ExecutionEvent::CancelConfirmed {
        client_id: a,
        request_id: Some(request),
        cumulative_filled: qty(2),
    })
    .expect("canceled; one execution still missing");
    assert_eq!(h.status(a), mm_domain::OrderStatus::Canceled);
    assert_eq!(
        h.state.exposure().reserved_buy.atoms(),
        1,
        "missing execution reserved"
    );
}

// ---------------------------------------------------------------------------
// Amendment inference audit
// ---------------------------------------------------------------------------

#[test]
fn executions_beyond_the_confirmed_quantity_do_not_confirm_an_uncertain_amendment() {
    let mut h = Harness::new();
    let a = h.open(buy(100, 10), 1);
    let request = h.amend(a, 105, 20);
    h.event(ExecutionEvent::AmendTimedOut {
        client_id: a,
        request_id: request,
    })
    .expect("uncertain");
    h.fill(1, a, Side::Buy, 100, 15)
        .expect("within the ceiling");
    let order = h.order(a);
    assert!(order.amendment_evidenced());
    assert_eq!(
        (order.price(), order.quantity()),
        (price(100), qty(10)),
        "nothing adopted"
    );
    assert_eq!(
        order.pending_amend().map(|p| p.state),
        Some(RequestState::Uncertain)
    );
    assert!(
        matches!(
            h.state.placement_block(),
            Some(PlacementBlock::UncertainOutcomes(1))
        ),
        "uncertainty preserved"
    );
    assert_eq!(
        h.state.exposure().reserved_buy.atoms(),
        5,
        "max(10, 20) − 15"
    );
    assert_eq!(
        h.state.requests().get(request).map(|r| r.outcome),
        Some(RequestOutcome::Pending)
    );
    // Only the answer establishes the price.
    h.event(ExecutionEvent::AmendAccepted {
        client_id: a,
        request_id: request,
    })
    .expect("accepted");
    let order = h.order(a);
    assert_eq!((order.price(), order.quantity()), (price(105), qty(20)));
    assert_eq!(h.state.placement_block(), None);
}

#[test]
fn a_rejection_contradicting_executions_beyond_the_confirmed_quantity_is_quarantined() {
    let mut h = Harness::new();
    let a = h.open(buy(100, 10), 1);
    let request = h.amend(a, 100, 20);
    h.fill(1, a, Side::Buy, 100, 12).expect("fill");
    let before = h.order(a);
    assert!(matches!(
        h.event(ExecutionEvent::AmendRejected {
            client_id: a,
            request_id: request
        }),
        Err(ProcessError::Event {
            reason: ReconciliationReason::ContradictoryEvent,
            ..
        })
    ));
    assert_eq!(h.order(a), before);
    assert_eq!(h.state.exposure().reserved_buy.atoms(), 8, "conservative");
}

#[test]
fn a_terminal_fill_at_the_amended_quantity_records_evidence_not_acceptance() {
    let mut h = Harness::new();
    let a = h.open(buy(100, 10), 1);
    let request = h.amend(a, 103, 20);
    h.fill(1, a, Side::Buy, 100, 20)
        .expect("filled at the amended quantity");
    let tombstone = *h.state.orders().tombstone(a).expect("settled");
    assert_eq!(tombstone.quantity, qty(20), "the quantity is established");
    assert_eq!(tombstone.price, price(100), "the price is not");
    assert_eq!(
        h.state.requests().get(request).map(|r| r.outcome),
        Some(RequestOutcome::Evidenced)
    );
    // A later acceptance is consistent; a later rejection contradicts.
    assert_eq!(
        h.event(ExecutionEvent::AmendAccepted {
            client_id: a,
            request_id: request
        }),
        Ok(Outcome::Unchanged(NoChange::Duplicate))
    );
    assert!(matches!(
        h.event(ExecutionEvent::AmendRejected {
            client_id: a,
            request_id: request
        }),
        Err(ProcessError::Event {
            reason: ReconciliationReason::RequestMismatch,
            ..
        })
    ));
}

#[test]
fn a_cancel_confirmation_beyond_the_confirmed_quantity_is_ambiguous_about_price() {
    let mut h = Harness::new();
    let a = h.open(sell(100, 10), 1);
    let amend = h.amend(a, 98, 16);
    let cancel = h.cancel(a);
    h.fill(1, a, Side::Sell, 98, 13).expect("fill");
    h.event(ExecutionEvent::CancelConfirmed {
        client_id: a,
        request_id: Some(cancel),
        cumulative_filled: qty(13),
    })
    .expect("canceled");
    let tombstone = *h.state.orders().tombstone(a).expect("settled");
    assert_eq!((tombstone.quantity, tombstone.price), (qty(16), price(100)));
    assert_eq!(
        h.state.requests().get(amend).map(|r| r.outcome),
        Some(RequestOutcome::Evidenced)
    );
    assert_eq!(
        h.state.requests().get(cancel).map(|r| r.outcome),
        Some(RequestOutcome::Accepted)
    );
}

#[test]
fn a_report_beyond_the_confirmed_quantity_keeps_the_amendment_pending() {
    let mut h = Harness::new();
    let a = h.open(buy(100, 10), 1);
    let request = h.amend(a, 100, 20);
    h.event(report(Some(a), 1, mm_domain::ReportedStatus::Open, 14))
        .expect("report");
    let order = h.order(a);
    assert_eq!(order.pending_amend().map(|p| p.request), Some(request));
    assert_eq!(order.quantity(), qty(10));
    assert!(matches!(
        h.state.placement_block(),
        Some(PlacementBlock::MissingExecutions(1))
    ));
    assert_eq!(
        h.state.exposure().reserved_buy.atoms(),
        20,
        "max(20, 14) − 0"
    );
    // A decrease contradicted by executions beyond it.
    let mut h = Harness::new();
    let b = h.open(buy(100, 10), 2);
    let decrease = h.amend(b, 100, 6);
    h.fill(1, b, Side::Buy, 100, 8)
        .expect("within the old quantity");
    assert!(
        h.event(ExecutionEvent::AmendAccepted {
            client_id: b,
            request_id: decrease
        })
        .is_err()
    );
    assert!(blocked(&h, ReconciliationReason::ContradictoryEvent));
}
