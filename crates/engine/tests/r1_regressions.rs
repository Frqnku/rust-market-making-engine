//! Lot 04-R1 regression tests. The first test of each section reproduces a
//! defect of Lot 04 (see `docs/deliveries/04-r1-accounting-integrity.md`,
//! section 2, for the failing output on the Lot 04 code).

mod support;

use mm_domain::{
    ClientOrderId, ExchangeOrderId, Fee, Funding, FundingId, NoChange, OrderStatus,
    PositionAccounting, ReportedStatus, RequestState, Side, SignedQuantity,
};
use mm_engine::orders::OrderManagerConfig;
use mm_engine::{
    AccountHistory, AccountingStatus, EventFault, ExecutionEvent, FundingEvent, HistoryExecution,
    HistoryMismatch, Input, JournaledState, OrderField, OrderRef, Outcome, ProcessError,
    ReconcileError, ReconciliationEvidence, ReconciliationReason, ReportedOrder, RequestError,
    RequestFault, RequestOutcome, Resolution, TradingConfig, replay,
};
use support::*;

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn history_fill(
    id: u128,
    client_id: ClientOrderId,
    side: Side,
    p: u64,
    q: u64,
) -> HistoryExecution {
    HistoryExecution {
        execution_id: exec_id(id),
        client_id,
        side,
        price: price(p),
        quantity: qty(q),
        fee: Fee::ZERO,
        fee_currency: usd(),
    }
}

fn evidence(
    position: i128,
    open_orders: Vec<ReportedOrder>,
    history: Option<(Vec<HistoryExecution>, Vec<FundingEvent>)>,
) -> Input {
    // Simulated-venue evidence (authoritative in the simulation these tests
    // run); stamped with the current boundary when submitted.
    Input::Reconcile(ReconciliationEvidence {
        venue_sequence: 0,
        provenance: mm_engine::HistoryProvenance::SimulatedVenue,
        position: SignedQuantity::from_atoms(position),
        open_orders,
        history: history.map(|(executions, fundings)| AccountHistory {
            executions,
            fundings,
        }),
    })
}

fn foreign(n: u128) -> ClientOrderId {
    ClientOrderId::from_u128(1_000 + n)
}

fn blocked_for(h: &Harness, reason: ReconciliationReason) -> bool {
    h.state.reconciliation().required().contains(reason) && h.state.placement_block().is_some()
}

fn reconciled(result: &Result<Outcome, ProcessError>) -> Option<(usize, bool, bool)> {
    match result {
        Ok(Outcome::Reconciled {
            resolved,
            history_verified,
            remaining,
        }) => Some((*resolved, *history_verified, remaining.is_empty())),
        _ => None,
    }
}

/// Places, acknowledges and fully fills an order, which settles it.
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
    assert!(h.state.orders().tombstone(order).is_some());
    order
}

// ---------------------------------------------------------------------------
// Section 2: reconciliation must establish accounting integrity
// ---------------------------------------------------------------------------

/// Tests 1, 2 and 8: two opposite-side executions the engine could not
/// apply leave both net positions at zero. A snapshot verifies but resolves
/// nothing financial; a history with the two executions does not reproduce
/// local accounting (counts and realized PnL differ).
#[test]
fn offsetting_missing_executions_cannot_be_dismissed_by_matching_positions() {
    let mut h = Harness::new();
    let (buyer, seller) = (foreign(1), foreign(2));
    assert!(
        h.event(fill_event(
            1,
            OrderRef::client(buyer),
            Side::Buy,
            60_000,
            1_000_000,
            0
        ))
        .is_err()
    );
    assert!(
        h.event(fill_event(
            2,
            OrderRef::client(seller),
            Side::Sell,
            60_100,
            1_000_000,
            0
        ))
        .is_err()
    );
    assert_eq!(h.position(), 0);

    // Lot 04 returned Reconciled and reopened trading here.
    let snapshot = h.reconcile(evidence(0, vec![], None));
    assert_eq!(reconciled(&snapshot), Some((0, false, false)));
    assert!(blocked_for(&h, ReconciliationReason::UnknownOrder));

    // The venue did execute both: 100 quote units of realized PnL locally
    // missing. The history cannot reproduce local accounting.
    let history = vec![
        history_fill(1, buyer, Side::Buy, 60_000, 1_000_000),
        history_fill(2, seller, Side::Sell, 60_100, 1_000_000),
    ];
    let mut venue = PositionAccounting::FLAT;
    for e in &history {
        venue = venue
            .after_fill(e.side, e.price, e.quantity)
            .expect("fits")
            .0;
    }
    assert_eq!(
        venue.quantity(),
        SignedQuantity::ZERO,
        "identical net position"
    );
    assert_eq!(
        venue.realized().atoms(),
        100 * 1_000_000,
        "but 100 units realized"
    );
    assert_ne!(venue.realized(), h.state.position().realized());
    let result = h.reconcile(evidence(0, vec![], Some((history, vec![]))));
    assert_eq!(
        result,
        Err(ProcessError::Reconcile(ReconcileError::History(
            HistoryMismatch::ExecutionCount {
                local: 0,
                history: 2
            }
        )))
    );
    assert!(blocked_for(&h, ReconciliationReason::AccountingDivergence));
    assert!(blocked_for(&h, ReconciliationReason::UnknownOrder));
}

/// Test 2 (variant): same execution count and net position, different
/// prices (identities not remembered locally): realized PnL differs.
#[test]
fn identical_positions_with_different_realized_pnl_fail_history_verification() {
    let mut h = Harness::with(small_config(8, 8, 2));
    let a = settled(&mut h, Side::Buy, 100, 5, 1, 1);
    let b = settled(&mut h, Side::Sell, 110, 5, 2, 2);
    // Evict both identities: two more settled orders with fresh executions.
    let c = settled(&mut h, Side::Buy, 100, 1, 3, 3);
    let d = settled(&mut h, Side::Sell, 100, 1, 4, 4);
    assert!(h.state.orders().execution(exec_id(1)).is_none());
    assert_eq!(h.state.position().realized().atoms(), 50);
    let history = vec![
        history_fill(1, a, Side::Buy, 100, 5),
        history_fill(2, b, Side::Sell, 120, 5),
        history_fill(3, c, Side::Buy, 100, 1),
        history_fill(4, d, Side::Sell, 100, 1),
    ];
    assert_eq!(
        h.reconcile(evidence(0, vec![], Some((history, vec![])))),
        Err(ProcessError::Reconcile(ReconcileError::History(
            HistoryMismatch::Accounting
        )))
    );
    assert!(blocked_for(&h, ReconciliationReason::AccountingDivergence));
}

/// Test 3: identical positions, fees missing locally.
#[test]
fn identical_positions_with_missing_fees_fail_history_verification() {
    let mut h = Harness::new();
    let a = settled(&mut h, Side::Buy, 100, 5, 1, 1);
    let mut history = vec![history_fill(1, a, Side::Buy, 100, 5)];
    history[0].fee = Fee::from_atoms(7);
    assert_eq!(
        h.reconcile(evidence(5, vec![], Some((history, vec![])))),
        Err(ProcessError::Reconcile(ReconcileError::History(
            HistoryMismatch::ExecutionPayload(exec_id(1))
        )))
    );
    assert!(h.state.placement_block().is_some(), "fail closed");
}

/// Test 4: a funding settlement missing locally is detected; applying it
/// as an ordinary event, then a complete history, restores integrity.
#[test]
fn missing_funding_settlement_blocks_until_applied_and_verified() {
    let mut h = Harness::new();
    let funding = FundingEvent {
        id: FundingId::new(10),
        amount: Funding::from_atoms(-25),
        currency: usd(),
    };
    let history = || Some((vec![], vec![funding]));
    assert_eq!(
        h.reconcile(evidence(0, vec![], history())),
        Err(ProcessError::Reconcile(ReconcileError::History(
            HistoryMismatch::FundingCount {
                local: 0,
                history: 1
            }
        )))
    );
    assert!(blocked_for(&h, ReconciliationReason::AccountingDivergence));
    h.run(Input::Funding(funding)).expect("applied");
    assert_eq!(
        reconciled(&h.reconcile(evidence(0, vec![], history()))),
        Some((0, true, true))
    );
    assert_eq!(h.state.placement_block(), None);
    assert_eq!(h.state.accounting_status(), AccountingStatus::Reconciled);
}

/// Test 5: a conflicting payload for an applied execution identity is
/// retained; a retry fails again; a history proves the original.
#[test]
fn conflicting_execution_identity_is_resolved_only_by_history() {
    let mut h = Harness::new();
    let a = h.open(buy(100, 10), 1);
    h.fill(1, a, Side::Buy, 100, 4).expect("fill");
    let conflict = h.event(fill_event(1, OrderRef::client(a), Side::Buy, 101, 4, 0));
    assert!(matches!(
        conflict,
        Err(ProcessError::Event {
            fault: EventFault::ExecutionConflict,
            retained: true,
            ..
        })
    ));
    let id = h.state.reconciliation().unresolved()[0].id;
    assert!(h.run(Input::Retry { id }).is_err(), "still conflicting");
    let open = vec![h.reported(a)];
    let snapshot = h.reconcile(evidence(4, open.clone(), None));
    assert_eq!(reconciled(&snapshot), Some((0, false, false)));
    let done = h.reconcile(evidence(
        4,
        open,
        Some((vec![history_fill(1, a, Side::Buy, 100, 4)], vec![])),
    ));
    assert_eq!(reconciled(&done), Some((1, true, true)));
    assert_eq!(h.position(), 4, "the conflicting copy was never applied");
}

/// Test 6: an execution for a forgotten order. A history in which it exists
/// cannot be reproduced (blocked: Lot 08 recovery); one without it proves
/// the event invalid.
#[test]
fn forgotten_order_with_unverifiable_execution() {
    let mut h = Harness::with(small_config(8, 1, 64));
    let a = settled(&mut h, Side::Buy, 100, 2, 1, 1);
    let b = settled(&mut h, Side::Sell, 100, 2, 2, 2);
    assert!(h.state.orders().tombstone(a).is_none(), "forgotten");
    let late = h.fill(3, a, Side::Buy, 100, 1);
    assert!(matches!(
        late,
        Err(ProcessError::Event {
            reason: ReconciliationReason::ForgottenOrder,
            ..
        })
    ));
    let base = vec![
        history_fill(1, a, Side::Buy, 100, 2),
        history_fill(2, b, Side::Sell, 100, 2),
    ];
    let mut genuine = base.clone();
    genuine.push(history_fill(3, a, Side::Buy, 100, 1));
    assert!(
        h.reconcile(evidence(0, vec![], Some((genuine, vec![]))))
            .is_err()
    );
    assert!(blocked_for(&h, ReconciliationReason::ForgottenOrder));
    let done = h.reconcile(evidence(0, vec![], Some((base, vec![]))));
    assert_eq!(reconciled(&done), Some((1, true, true)));
    assert_eq!(h.state.placement_block(), None);
}

/// Test 7: an event lost to storage saturation is an unbacked obligation:
/// neither a snapshot nor the retry of other events clears it.
#[test]
fn storage_overflow_creates_an_obligation_only_history_clears() {
    let mut h = Harness::with(TradingConfig {
        unresolved_capacity: 1,
        ..config()
    });
    assert!(
        h.event(fill_event(
            1,
            OrderRef::client(foreign(1)),
            Side::Buy,
            100,
            1,
            0
        ))
        .is_err()
    );
    let lost = h.event(fill_event(
        2,
        OrderRef::client(foreign(2)),
        Side::Buy,
        100,
        1,
        0,
    ));
    assert!(matches!(
        lost,
        Err(ProcessError::Event {
            retained: false,
            ..
        })
    ));
    assert_eq!(h.state.reconciliation().counters().lost, 1);
    assert_eq!(
        h.state
            .reconciliation()
            .obligations(ReconciliationReason::StorageSaturation),
        (0, 1)
    );
    let snapshot = h.reconcile(evidence(0, vec![], None));
    assert_eq!(reconciled(&snapshot), Some((0, false, false)));
    assert!(blocked_for(&h, ReconciliationReason::StorageSaturation));
    let done = h.reconcile(evidence(0, vec![], Some((vec![], vec![]))));
    assert_eq!(reconciled(&done), Some((1, true, true)));
}

/// Test 9: a snapshot resolves only the non-financial discrepancies; a
/// retry resolves one financial event; unrelated requirements stay.
#[test]
fn partial_reconciliation_resolves_only_justified_obligations() {
    use mm_engine::reconciliation::UnresolvedEvent;
    let mut h = Harness::with(small_config(8, 8, 1));
    let a = h.open(buy(100, 10), 1);
    let b = h.open(buy(100, 5), 2);
    // Non-financial: acknowledgement for a never-issued order.
    assert!(
        h.event(ExecutionEvent::Acknowledged {
            client_id: foreign(1),
            exchange_id: xid(99)
        })
        .is_err()
    );
    // Financial: a foreign execution.
    assert!(
        h.event(fill_event(
            5,
            OrderRef::client(foreign(2)),
            Side::Sell,
            100,
            1,
            0
        ))
        .is_err()
    );
    // Financial, retryable: the only execution record is pinned by A.
    h.fill(1, a, Side::Buy, 100, 1).expect("fill");
    let saturated = h.fill(2, b, Side::Buy, 100, 1);
    assert!(matches!(
        saturated,
        Err(ProcessError::Event {
            reason: ReconciliationReason::DeduplicationUncertain,
            ..
        })
    ));

    let snapshot = h.reconcile(evidence(1, vec![h.reported(a), h.reported(b)], None));
    assert_eq!(reconciled(&snapshot), Some((1, false, false)));
    let required = h.state.reconciliation().required();
    assert!(
        required.contains(ReconciliationReason::UnknownOrder),
        "foreign execution remains"
    );
    assert!(required.contains(ReconciliationReason::DeduplicationUncertain));
    assert_eq!(
        h.state
            .reconciliation()
            .obligations(ReconciliationReason::UnknownOrder),
        (1, 0)
    );

    let retained_fill_2 = |h: &Harness| {
        h.state.reconciliation().unresolved().iter().find(|u| {
            matches!(u.event, UnresolvedEvent::Execution(ExecutionEvent::Fill(f)) if f.execution_id == exec_id(2))
        }).map(|u| u.id).expect("retained")
    };
    // Retrying while the record is still pinned fails again.
    let id = retained_fill_2(&h);
    assert!(h.run(Input::Retry { id }).is_err());
    assert_eq!(h.state.reconciliation().counters().retry_failures, 1);
    // A settles; its record becomes evictable; the retry is applied.
    h.cancel(a);
    h.confirm_cancel(a, 1).expect("canceled");
    let id = retained_fill_2(&h);
    assert_eq!(
        h.run(Input::Retry { id }),
        Ok(Outcome::Retried(Some(Resolution::Applied)))
    );
    assert!(
        !h.state
            .reconciliation()
            .required()
            .contains(ReconciliationReason::DeduplicationUncertain)
    );
    assert!(
        blocked_for(&h, ReconciliationReason::UnknownOrder),
        "unrelated requirement kept"
    );
    assert_eq!(h.position(), 2);
}

/// Tests 10, 11 and 12: complete reconciliation after every discrepancy is
/// genuinely resolved, idempotent repetition, identical replay.
#[test]
fn complete_reconciliation_is_idempotent_and_replays_identically() {
    let mut writer = JournaledState::new(config(), 64).expect("valid");
    let mut submit = |input: Input| writer.submit(input).expect("room");
    let Ok(Outcome::Placed { client_id: a, .. }) = submit(Input::Place(buy(100, 10))) else {
        panic!()
    };
    submit(Input::Execution(ExecutionEvent::Acknowledged {
        client_id: a,
        exchange_id: xid(1),
    }))
    .expect("ack");
    submit(Input::Execution(fill_event(
        1,
        OrderRef::client(a),
        Side::Buy,
        100,
        4,
        3,
    )))
    .expect("fill");
    assert!(
        submit(Input::Execution(fill_event(
            9,
            OrderRef::client(foreign(1)),
            Side::Sell,
            1,
            1,
            0
        )))
        .is_err()
    );
    assert!(submit(Input::PositionObservation(SignedQuantity::from_atoms(7))).is_err());
    let open = vec![ReportedOrder {
        client_id: a,
        exchange_id: xid(1),
        side: Side::Buy,
        price: price(100),
        quantity: qty(10),
        cumulative_filled: qty(4),
        remaining: Some(qty(6)),
        status: ReportedStatus::Open,
    }];
    let mut fill_one = history_fill(1, a, Side::Buy, 100, 4);
    fill_one.fee = Fee::from_atoms(3);
    let complete = stamp(
        evidence(4, open, Some((vec![fill_one], vec![]))),
        4, // four venue facts so far: acknowledgement, two fills, observation
    );
    let first = submit(complete.clone());
    assert_eq!(reconciled(&first), Some((1, true, true)));
    let obligations = writer.state.reconciliation().required();
    let second = writer.submit(complete).expect("room");
    assert_eq!(reconciled(&second), Some((0, true, true)), "idempotent");
    assert_eq!(writer.state.reconciliation().required(), obligations);
    assert_eq!(writer.state.placement_block(), None);
    let (replayed, _) =
        replay(*writer.journal.config(), writer.journal.records()).expect("replays");
    assert!(replayed == writer.state);
}

// ---------------------------------------------------------------------------
// Section 3: request identity and response correlation
// ---------------------------------------------------------------------------

fn amend_answer(
    client_id: ClientOrderId,
    request_id: mm_domain::RequestId,
    accepted: bool,
) -> ExecutionEvent {
    if accepted {
        ExecutionEvent::AmendAccepted {
            client_id,
            request_id,
        }
    } else {
        ExecutionEvent::AmendRejected {
            client_id,
            request_id,
        }
    }
}

#[test]
fn a_duplicated_acceptance_of_amendment_a_never_resolves_amendment_b() {
    let mut h = Harness::new();
    let order = h.open(buy(100, 10), 1);
    let a = h.amend(order, 100, 12);
    h.event(amend_answer(order, a, true)).expect("A accepted");
    let b = h.amend(order, 100, 20);
    assert_eq!(
        h.event(amend_answer(order, a, true)),
        Ok(Outcome::Unchanged(NoChange::Duplicate))
    );
    let pending = h.order(order).pending_amend().expect("B pending");
    assert_eq!((pending.request, pending.state), (b, RequestState::Sent));
    assert_eq!(h.order(order).quantity(), qty(12));
    assert_eq!(
        h.state.exposure().reserved_buy.atoms(),
        20,
        "max(12, 20) still reserved"
    );
}

#[test]
fn a_duplicated_rejection_of_amendment_a_never_resolves_amendment_b() {
    let mut h = Harness::new();
    let order = h.open(buy(100, 10), 1);
    let a = h.amend(order, 100, 12);
    h.event(amend_answer(order, a, false)).expect("A rejected");
    let b = h.amend(order, 100, 20);
    assert_eq!(
        h.event(amend_answer(order, a, false)),
        Ok(Outcome::Unchanged(NoChange::Duplicate))
    );
    assert_eq!(h.order(order).pending_amend().map(|p| p.request), Some(b));
    // The opposite answer for A contradicts its recorded outcome.
    let contradiction = h.event(amend_answer(order, a, true));
    assert!(matches!(
        contradiction,
        Err(ProcessError::Event {
            reason: ReconciliationReason::RequestMismatch,
            fault: EventFault::Request(RequestFault::ContradictsOutcome),
            ..
        })
    ));
    assert_eq!(
        h.order(order).pending_amend().map(|p| p.request),
        Some(b),
        "B untouched"
    );
}

#[test]
fn a_delayed_timeout_of_amendment_a_is_stale_while_b_is_pending() {
    let mut h = Harness::new();
    let order = h.open(buy(100, 10), 1);
    let a = h.amend(order, 100, 12);
    h.event(amend_answer(order, a, true)).expect("A accepted");
    let b = h.amend(order, 100, 20);
    assert_eq!(
        h.event(ExecutionEvent::AmendTimedOut {
            client_id: order,
            request_id: a
        }),
        Ok(Outcome::Unchanged(NoChange::Stale))
    );
    assert_eq!(
        h.order(order).pending_amend().map(|p| (p.request, p.state)),
        Some((b, RequestState::Sent))
    );
    assert_eq!(h.state.placement_block(), None, "B not made uncertain");
}

#[test]
fn answers_after_settlement_are_stale_or_duplicate() {
    let mut h = Harness::new();
    let order = h.open(buy(100, 10), 1);
    let a = h.amend(order, 100, 12);
    let c = h.cancel(order);
    h.fill(1, order, Side::Buy, 100, 10)
        .expect("fill to the confirmed quantity");
    // Still live: 12 may be in force. The venue confirms the cancellation.
    h.event(ExecutionEvent::CancelConfirmed {
        client_id: order,
        request_id: Some(c),
        cumulative_filled: qty(10),
    })
    .expect("canceled");
    assert!(h.state.orders().tombstone(order).is_some());
    assert_eq!(
        h.state.requests().get(c).map(|r| r.outcome),
        Some(RequestOutcome::Accepted)
    );
    assert_eq!(
        h.state.requests().get(a).map(|r| r.outcome),
        Some(RequestOutcome::Moot)
    );
    assert_eq!(
        h.event(amend_answer(order, a, true)),
        Ok(Outcome::Unchanged(NoChange::Stale))
    );
    assert!(
        matches!(
            h.event(ExecutionEvent::CancelRejected {
                client_id: order,
                request_id: c
            }),
            Err(ProcessError::Event {
                reason: ReconciliationReason::RequestMismatch,
                fault: EventFault::Request(RequestFault::ContradictsOutcome),
                ..
            })
        ),
        "rejecting an accepted cancellation contradicts it"
    );
}

#[test]
fn unknown_wrong_kind_and_wrong_order_request_identities_are_refused() {
    let mut h = Harness::new();
    let x = h.open(buy(100, 10), 1);
    let y = h.open(buy(100, 10), 2);
    let cancel_x = h.cancel(x);
    let before = h.state.clone();
    let cases = [
        (
            ExecutionEvent::AmendAccepted {
                client_id: x,
                request_id: rid(999),
            },
            RequestFault::Unknown,
        ),
        (
            ExecutionEvent::AmendAccepted {
                client_id: x,
                request_id: cancel_x,
            },
            RequestFault::WrongKind,
        ),
        (
            ExecutionEvent::CancelRejected {
                client_id: y,
                request_id: cancel_x,
            },
            RequestFault::WrongOrder,
        ),
    ];
    for (event, fault) in cases {
        assert_eq!(
            h.event(event),
            Err(ProcessError::Event {
                reason: ReconciliationReason::RequestMismatch,
                fault: EventFault::Request(fault),
                retained: true
            })
        );
        assert!(h.state.orders() == before.orders() && h.state.position() == before.position());
    }
    assert_eq!(
        h.order(x).pending_cancel().map(|p| p.request),
        Some(cancel_x)
    );
    // Non-financial discrepancies: verified order evidence settles them.
    let open = vec![h.reported(x), h.reported(y)];
    assert_eq!(
        reconciled(&h.reconcile(evidence(0, open, None))),
        Some((3, false, true))
    );
}

#[test]
fn duplicate_cancellation_answers_and_timeout_then_confirmation() {
    let mut h = Harness::new();
    let order = h.open(sell(100, 10), 1);
    let a = h.cancel(order);
    let rejected = ExecutionEvent::CancelRejected {
        client_id: order,
        request_id: a,
    };
    h.event(rejected).expect("rejected");
    assert_eq!(
        h.event(rejected),
        Ok(Outcome::Unchanged(NoChange::Duplicate))
    );
    let b = h.cancel(order);
    // Lot 04 cleared B here.
    assert_eq!(
        h.event(rejected),
        Ok(Outcome::Unchanged(NoChange::Duplicate))
    );
    assert_eq!(h.order(order).pending_cancel().map(|p| p.request), Some(b));
    h.event(ExecutionEvent::CancelTimedOut {
        client_id: order,
        request_id: b,
    })
    .expect("uncertain");
    assert!(h.order(order).is_uncertain());
    assert_eq!(h.state.exposure().reserved_sell.atoms(), 10);
    h.event(ExecutionEvent::CancelConfirmed {
        client_id: order,
        request_id: Some(b),
        cumulative_filled: qty(0),
    })
    .expect("confirmed");
    assert_eq!(
        h.state.requests().get(b).map(|r| r.outcome),
        Some(RequestOutcome::Accepted)
    );
    assert_eq!(h.state.placement_block(), None);
    // A confirmation naming the rejected request A contradicts its outcome.
    let wrong = h.event(ExecutionEvent::CancelConfirmed {
        client_id: order,
        request_id: Some(a),
        cumulative_filled: qty(0),
    });
    assert!(matches!(
        wrong,
        Err(ProcessError::Event {
            reason: ReconciliationReason::RequestMismatch,
            ..
        })
    ));
}

#[test]
fn executions_during_pending_requests_are_applied_and_requests_survive() {
    let mut h = Harness::new();
    let order = h.open(buy(100, 10), 1);
    let a = h.amend(order, 100, 15);
    h.fill(1, order, Side::Buy, 100, 3)
        .expect("fill during amendment");
    assert_eq!(h.order(order).pending_amend().map(|p| p.request), Some(a));
    h.event(amend_answer(order, a, true)).expect("accepted");
    let c = h.cancel(order);
    h.fill(2, order, Side::Buy, 100, 2)
        .expect("fill during cancellation");
    assert_eq!(h.order(order).pending_cancel().map(|p| p.request), Some(c));
    assert_eq!(h.position(), 5);
    assert_eq!(h.state.exposure().reserved_buy.atoms(), 10);
}

#[test]
fn request_identity_exhaustion_is_explicit() {
    let mut h = Harness::with(TradingConfig {
        first_request_id: u64::MAX,
        ..config()
    });
    let order = h.open(buy(100, 10), 1);
    let last = h.cancel(order);
    assert_eq!(last.get(), u64::MAX);
    h.event(ExecutionEvent::CancelRejected {
        client_id: order,
        request_id: last,
    })
    .expect("rejected");
    assert_eq!(
        h.run(Input::Cancel { client_id: order }),
        Err(ProcessError::Request(RequestError::IdsExhausted))
    );
    assert!(
        h.order(order).pending_cancel().is_none(),
        "nothing recorded"
    );
}

#[test]
fn replay_with_reordered_and_duplicated_answers_is_identical() {
    let mut writer = JournaledState::new(config(), 64).expect("valid");
    let mut results = Vec::new();
    let mut submit = |writer: &mut JournaledState, input: Input| {
        let result = writer.submit(input).expect("room");
        results.push(result);
        result
    };
    let Ok(Outcome::Placed { client_id: o, .. }) = submit(&mut writer, Input::Place(buy(100, 10)))
    else {
        panic!()
    };
    submit(
        &mut writer,
        Input::Execution(ExecutionEvent::Acknowledged {
            client_id: o,
            exchange_id: xid(1),
        }),
    )
    .expect("ack");
    let Ok(Outcome::AmendRequested { request_id: a }) = submit(
        &mut writer,
        Input::Amend {
            client_id: o,
            price: price(100),
            quantity: qty(12),
        },
    ) else {
        panic!()
    };
    // Timeout arrives after the acceptance, then a duplicate acceptance.
    let accepted = Input::Execution(amend_answer(o, a, true));
    submit(&mut writer, accepted.clone()).expect("accepted");
    submit(
        &mut writer,
        Input::Execution(ExecutionEvent::AmendTimedOut {
            client_id: o,
            request_id: a,
        }),
    )
    .expect("stale");
    submit(&mut writer, accepted).expect("duplicate");
    let Ok(Outcome::AmendRequested { request_id: b }) = submit(
        &mut writer,
        Input::Amend {
            client_id: o,
            price: price(100),
            quantity: qty(20),
        },
    ) else {
        panic!()
    };
    submit(&mut writer, Input::Execution(amend_answer(o, a, true))).expect("duplicate of A");
    submit(&mut writer, Input::Execution(amend_answer(o, b, false))).expect("B rejected");
    let (state, replayed) =
        replay(*writer.journal.config(), writer.journal.records()).expect("replays");
    assert!(state == writer.state);
    assert_eq!(replayed, results);
    assert_eq!(
        writer.state.orders().by_client(o).map(|x| x.quantity()),
        Some(qty(12))
    );
}

// ---------------------------------------------------------------------------
// Section 4: unresolved event saturation
// ---------------------------------------------------------------------------

#[test]
fn a_lost_unattributed_event_is_never_reported_as_parked() {
    let mut h = Harness::with(TradingConfig {
        unresolved_capacity: 1,
        ..config()
    });
    assert_eq!(
        h.event(fill_event(
            1,
            OrderRef::exchange(xid(7)),
            Side::Buy,
            100,
            1,
            0
        )),
        Ok(Outcome::AwaitingAttribution)
    );
    // Lot 04 answered Ok(AwaitingAttribution) here.
    assert_eq!(
        h.event(fill_event(
            2,
            OrderRef::exchange(xid(8)),
            Side::Buy,
            100,
            1,
            0
        )),
        Err(ProcessError::Event {
            reason: ReconciliationReason::StorageSaturation,
            fault: EventFault::EventLost,
            retained: false
        })
    );
    assert_eq!(h.state.reconciliation().awaiting_attribution(), 1);
    assert!(blocked_for(&h, ReconciliationReason::StorageSaturation));
    // Cancellation remains available; placements and amendments do not.
    let open = Harness::new().state;
    let _ = open;
    assert!(h.run(Input::Place(buy(100, 1))).is_err());
}

#[test]
fn an_attributed_event_that_fails_is_quarantined_and_counted() {
    let mut h = Harness::new();
    let order = h.place(buy(100, 2));
    // Parked by venue identifier: an overfill once attributed.
    assert_eq!(
        h.event(fill_event(
            1,
            OrderRef::exchange(xid(5)),
            Side::Buy,
            100,
            3,
            0
        )),
        Ok(Outcome::AwaitingAttribution)
    );
    assert_eq!(
        h.event(fill_event(
            2,
            OrderRef::exchange(xid(5)),
            Side::Buy,
            100,
            1,
            0
        )),
        Ok(Outcome::AwaitingAttribution)
    );
    h.event(ExecutionEvent::Acknowledged {
        client_id: order,
        exchange_id: xid(5),
    })
    .expect("ack");
    let counters = h.state.reconciliation().counters();
    assert_eq!(
        (counters.attributed_applied, counters.attributed_refused),
        (1, 1)
    );
    assert_eq!(h.position(), 1);
    assert!(blocked_for(&h, ReconciliationReason::ContradictoryEvent));
    assert_eq!(
        h.state.reconciliation().unresolved().len(),
        1,
        "re-retained, not lost"
    );
}

// ---------------------------------------------------------------------------
// Section 5: complete open-order reconciliation
// ---------------------------------------------------------------------------

#[test]
fn open_order_evidence_checks_every_confirmed_field() {
    let mut h = Harness::new();
    let a = h.open(buy(100, 10), 1);
    let b = h.open(sell(105, 10), 2);
    h.fill(1, a, Side::Buy, 100, 3).expect("fill");
    let (ra, rb) = (h.reported(a), h.reported(b));
    let mismatch = |client_id, field| ReconcileError::OrderMismatch { client_id, field };
    let cases = [
        (
            vec![
                ReportedOrder {
                    side: Side::Sell,
                    ..ra
                },
                rb,
            ],
            mismatch(a, OrderField::Side),
        ),
        (
            vec![
                ReportedOrder {
                    price: price(99),
                    ..ra
                },
                rb,
            ],
            mismatch(a, OrderField::Price),
        ),
        (
            vec![
                ReportedOrder {
                    quantity: qty(11),
                    remaining: Some(qty(8)),
                    ..ra
                },
                rb,
            ],
            mismatch(a, OrderField::Quantity),
        ),
        (
            vec![
                ReportedOrder {
                    exchange_id: ExchangeOrderId::new(2),
                    ..ra
                },
                rb,
            ],
            mismatch(a, OrderField::ExchangeId),
        ),
        (
            vec![
                ReportedOrder {
                    remaining: Some(qty(6)),
                    ..ra
                },
                rb,
            ],
            ReconcileError::InconsistentEvidence(a),
        ),
        (
            vec![
                ReportedOrder {
                    cumulative_filled: qty(10),
                    remaining: None,
                    ..ra
                },
                rb,
            ],
            ReconcileError::InconsistentEvidence(a),
        ),
        (
            vec![
                ReportedOrder {
                    status: ReportedStatus::Filled,
                    ..ra
                },
                rb,
            ],
            ReconcileError::InconsistentEvidence(a),
        ),
        (vec![ra, ra, rb], ReconcileError::UnsortedEvidence),
        (vec![ra], mismatch(b, OrderField::Missing)),
        (
            vec![
                ra,
                rb,
                ReportedOrder {
                    client_id: ClientOrderId::new(session(), 999),
                    ..rb
                },
            ],
            ReconcileError::UnknownOpenOrder(ClientOrderId::new(session(), 999)),
        ),
    ];
    for (orders, expected) in cases {
        let before = h.state.clone();
        assert_eq!(
            h.reconcile(evidence(3, orders, None)),
            Err(ProcessError::Reconcile(expected))
        );
        assert!(h.state.orders() == before.orders() && h.state.position() == before.position());
    }
    // A pending amendment leaves the parameters in force undetermined.
    h.amend(b, 105, 12);
    assert_eq!(
        h.reconcile(evidence(3, vec![ra, rb], None)),
        Err(ProcessError::Reconcile(ReconcileError::PendingAmendment(b)))
    );
}

// ---------------------------------------------------------------------------
// Section 6: accounting order
// ---------------------------------------------------------------------------

/// The same execution set in two orders gives two accounting states.
#[test]
fn the_same_executions_in_another_order_give_other_accounting() {
    let set = [
        (Side::Buy, 100, 1),
        (Side::Buy, 200, 1),
        (Side::Sell, 150, 1),
    ];
    let apply = |order: &[usize]| {
        order.iter().fold(PositionAccounting::FLAT, |state, &i| {
            let (side, p, q) = set[i];
            state.after_fill(side, price(p), qty(q)).expect("fits").0
        })
    };
    // Average 150 then sell at 150: nothing realized, cost 150 left.
    let forward = apply(&[0, 1, 2]);
    // Sell before the second buy: 50 realized, cost 200 left.
    let reordered = apply(&[0, 2, 1]);
    assert_eq!(
        (forward.realized().atoms(), forward.entry_cost().atoms()),
        (0, 150)
    );
    assert_eq!(
        (reordered.realized().atoms(), reordered.entry_cost().atoms()),
        (50, 200)
    );
    assert_eq!(
        forward.quantity(),
        reordered.quantity(),
        "same net position"
    );
    assert_ne!(forward.realized(), reordered.realized());
    assert_ne!(forward.entry_cost(), reordered.entry_cost());
}

/// Executions applied in an order other than the venue's leave accounting
/// provisional and blocked: no reordering or restatement is attempted.
#[test]
fn applying_executions_out_of_venue_order_is_detected_and_fail_closed() {
    let mut h = Harness::new();
    // The venue executed 1 (buy ), 2 (buy ), 3 (sell ); the
    // engine received and applied 1, 3, 2.
    let a = settled(&mut h, Side::Buy, 100, 1, 1, 1);
    let c = settled(&mut h, Side::Sell, 150, 1, 3, 3);
    let b = settled(&mut h, Side::Buy, 200, 1, 2, 2);
    assert_eq!(h.state.accounting_status(), AccountingStatus::Provisional);
    assert_eq!(h.state.position().realized().atoms(), 50);
    let venue_order = vec![
        history_fill(1, a, Side::Buy, 100, 1),
        history_fill(2, b, Side::Buy, 200, 1),
        history_fill(3, c, Side::Sell, 150, 1),
    ];
    assert_eq!(
        h.reconcile(evidence(1, vec![], Some((venue_order, vec![])))),
        Err(ProcessError::Reconcile(ReconcileError::History(
            HistoryMismatch::Accounting
        )))
    );
    assert!(blocked_for(&h, ReconciliationReason::AccountingDivergence));
    assert_eq!(h.state.accounting_status(), AccountingStatus::Provisional);
    // The local order of application does verify.
    // A history in the order the engine applied the executions verifies:
    // the same set, the engine's order. Lot 08 must establish which one is
    // the venue's; Lot 04 never chooses by reordering.
    let local_order = vec![
        history_fill(1, a, Side::Buy, 100, 1),
        history_fill(3, c, Side::Sell, 150, 1),
        history_fill(2, b, Side::Buy, 200, 1),
    ];
    assert_eq!(
        reconciled(&h.reconcile(evidence(1, vec![], Some((local_order, vec![]))))),
        Some((0, true, true))
    );
    assert_eq!(h.state.accounting_status(), AccountingStatus::Reconciled);
    // Any later execution makes it provisional again.
    let d = h.open(buy(100, 1), 4);
    h.fill(4, d, Side::Buy, 100, 1).expect("fill");
    assert_eq!(h.state.accounting_status(), AccountingStatus::Provisional);
    let _ = OrderStatus::Filled;
}

// ---------------------------------------------------------------------------
// Section 8: identifiers equal to index placeholders are ordinary values
// ---------------------------------------------------------------------------

#[test]
fn identifiers_equal_to_index_placeholders_are_ordinary_values() {
    let config = TradingConfig {
        orders: OrderManagerConfig {
            ..OrderManagerConfig::new(session())
        },
        ..config()
    };
    let mut h = Harness::with(config);
    // Venue identifier 0, execution identifier 0 and funding identifier 0
    // equal the placeholders of vacant buckets; vacancy is marked by the
    // position, so they index normally.
    let order = h.open(buy(100, 5), 0);
    assert_eq!(
        h.state.orders().by_exchange(xid(0)).map(|o| o.client_id()),
        Some(order)
    );
    h.event(fill_event(
        0,
        OrderRef::both(order, xid(0)),
        Side::Buy,
        100,
        2,
        0,
    ))
    .expect("fill 0");
    assert_eq!(
        h.fill(0, order, Side::Buy, 100, 2),
        Ok(Outcome::DuplicateExecution)
    );
    let funding = Input::Funding(FundingEvent {
        id: FundingId::new(0),
        amount: Funding::from_atoms(1),
        currency: usd(),
    });
    h.run(funding.clone()).expect("funding 0");
    assert_eq!(
        h.run(funding),
        Ok(Outcome::Funding(
            mm_engine::position::FundingOutcome::Duplicate
        ))
    );
    // Client identifier 0 was never issued (sessions are nonzero).
    assert!(
        h.event(fill_event(
            7,
            OrderRef::client(ClientOrderId::from_u128(0)),
            Side::Buy,
            100,
            1,
            0
        ))
        .is_err()
    );
}
