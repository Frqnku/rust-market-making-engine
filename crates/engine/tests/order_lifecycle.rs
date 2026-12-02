//! Order lifecycle: the transition table of `mm_domain::Order` and the
//! engine's handling of acknowledgements, rejections, timeouts, fills,
//! cancellations, amendments, delayed, duplicate, contradictory and unknown
//! events. Every engine step checks reservations against a full scan.

mod support;

use mm_domain::{
    ClientOrderId, NoChange, Order, OrderError, OrderParams, OrderStatus, ReportedStatus,
    RequestState, Side, Transition,
};
use mm_engine::{
    EventFault, ExecutionEvent, Input, OrderRef, Outcome, PlacementBlock, ProcessError,
    ReconciliationReason, RequestError,
};
use support::*;

// ---------------------------------------------------------------------------
// Domain transition table
// ---------------------------------------------------------------------------

fn cid(counter: u64) -> ClientOrderId {
    ClientOrderId::new(session(), counter)
}

fn new_order(q: u64) -> Order {
    Order::new(cid(1), buy(100, q)).expect("valid")
}

fn changed(transition: Result<Transition, OrderError>) -> Order {
    match transition {
        Ok(Transition::Changed(order)) => order,
        other => panic!("expected a change, got {other:?}"),
    }
}

fn unchanged(transition: Result<Transition, OrderError>) -> NoChange {
    match transition {
        Ok(Transition::Unchanged(change)) => change,
        other => panic!("expected no change, got {other:?}"),
    }
}

fn opened(q: u64) -> Order {
    changed(new_order(q).on_acknowledged(xid(9)))
}

fn partial(q: u64, f: u64) -> Order {
    opened(q).on_fill(Side::Buy, qty(f)).expect("fits")
}

#[test]
fn every_valid_transition_reaches_its_documented_state() {
    use OrderStatus::*;
    // PendingNew.
    assert_eq!(new_order(10).status(), PendingNew);
    assert_eq!(
        changed(new_order(10).on_acknowledged(xid(9))).status(),
        Open
    );
    assert_eq!(
        changed(new_order(10).on_placement_rejected()).status(),
        Rejected
    );
    assert_eq!(
        changed(Ok(new_order(10).on_placement_timed_out())).status(),
        Unknown
    );
    assert_eq!(
        new_order(10).on_fill(Side::Buy, qty(4)).map(|o| o.status()),
        Ok(PartiallyFilled)
    );
    assert_eq!(
        new_order(10)
            .on_fill(Side::Buy, qty(10))
            .map(|o| o.status()),
        Ok(Filled)
    );
    for (status, cumulative, expected) in [
        (ReportedStatus::Open, 0, Open),
        (ReportedStatus::Open, 3, PartiallyFilled),
        (ReportedStatus::Filled, 10, Filled),
        (ReportedStatus::Canceled, 2, Canceled),
        (ReportedStatus::Rejected, 0, Rejected),
    ] {
        let next = changed(new_order(10).on_report(status, xid(9), qty(cumulative)));
        assert_eq!(next.status(), expected, "{status:?}");
        assert_eq!(next.reported(), qty(cumulative));
    }
    assert_eq!(
        changed(new_order(10).on_cancel_confirmed(qty(0))).status(),
        Canceled
    );

    // Unknown (placement timed out).
    let unknown = changed(Ok(new_order(10).on_placement_timed_out()));
    assert!(unknown.is_uncertain());
    assert_eq!(changed(unknown.on_acknowledged(xid(9))).status(), Open);
    assert_eq!(changed(unknown.on_placement_rejected()).status(), Rejected);
    assert_eq!(
        unknown.on_fill(Side::Buy, qty(1)).map(|o| o.status()),
        Ok(PartiallyFilled)
    );
    assert_eq!(
        changed(unknown.on_report(ReportedStatus::Canceled, xid(9), qty(0))).status(),
        Canceled
    );

    // Open and PartiallyFilled.
    assert_eq!(
        opened(10).on_fill(Side::Buy, qty(3)).map(|o| o.status()),
        Ok(PartiallyFilled)
    );
    assert_eq!(
        partial(10, 3)
            .on_fill(Side::Buy, qty(7))
            .map(|o| o.status()),
        Ok(Filled)
    );
    assert_eq!(
        changed(partial(10, 3).on_cancel_confirmed(qty(3))).status(),
        Canceled
    );
    assert_eq!(
        changed(opened(10).on_report(ReportedStatus::Filled, xid(9), qty(10))).status(),
        Filled
    );

    // Requests.
    let canceling = opened(10).on_cancel_requested(rid(1)).expect("allowed");
    assert_eq!(
        canceling.pending_cancel().map(|p| p.state),
        Some(RequestState::Sent)
    );
    assert_eq!(canceling.status(), Open, "a request is not a status");
    let uncertain = changed(Ok(canceling.on_cancel_timed_out(rid(1))));
    assert_eq!(
        uncertain.pending_cancel().map(|p| p.state),
        Some(RequestState::Uncertain)
    );
    assert!(uncertain.is_uncertain());
    assert_eq!(
        changed(Ok(canceling.on_cancel_rejected(rid(1)))).pending_cancel(),
        None
    );
    assert_eq!(
        changed(uncertain.on_cancel_confirmed(qty(0))).status(),
        Canceled
    );

    let amending = opened(10)
        .on_amend_requested(rid(2), price(99), qty(12))
        .expect("allowed");
    let pending = amending.pending_amend().expect("pending");
    assert_eq!((pending.price, pending.quantity), (price(99), qty(12)));
    assert_eq!(
        (amending.price(), amending.quantity()),
        (price(100), qty(10))
    );
    let accepted = changed(amending.on_amend_accepted(rid(2)));
    assert_eq!(
        (accepted.price(), accepted.quantity()),
        (price(99), qty(12))
    );
    let rejected = changed(amending.on_amend_rejected(rid(2)));
    assert_eq!(
        (rejected.price(), rejected.quantity()),
        (price(100), qty(10))
    );
    let timed_out = changed(Ok(amending.on_amend_timed_out(rid(2))));
    assert_eq!(
        timed_out.pending_amend().map(|a| a.state),
        Some(RequestState::Uncertain)
    );
    // A cancellation may be requested while an amendment is pending.
    assert!(amending.on_cancel_requested(rid(1)).is_ok());
}

#[test]
fn idempotent_and_stale_events_change_nothing() {
    let open = opened(10);
    assert_eq!(unchanged(open.on_acknowledged(xid(9))), NoChange::Duplicate);
    assert_eq!(
        unchanged(Ok(open.on_placement_timed_out())),
        NoChange::Stale
    );
    assert_eq!(
        unchanged(Ok(open.on_cancel_rejected(rid(1)))),
        NoChange::Stale
    );
    assert_eq!(
        unchanged(Ok(open.on_cancel_timed_out(rid(1)))),
        NoChange::Stale
    );
    assert_eq!(unchanged(open.on_amend_accepted(rid(2))), NoChange::Stale);
    let unknown = changed(Ok(new_order(10).on_placement_timed_out()));
    assert_eq!(
        unchanged(Ok(unknown.on_placement_timed_out())),
        NoChange::Duplicate
    );
    let rejected = changed(new_order(10).on_placement_rejected());
    assert_eq!(
        unchanged(rejected.on_placement_rejected()),
        NoChange::Duplicate
    );
    let filled = partial(10, 10);
    assert_eq!(
        unchanged(filled.on_report(ReportedStatus::Filled, xid(9), qty(10))),
        NoChange::Duplicate
    );
    assert_eq!(
        unchanged(filled.on_report(ReportedStatus::Open, xid(9), qty(4))),
        NoChange::Stale
    );
    // A delayed report never regresses executions.
    let partially = partial(10, 6);
    let after = changed(partially.on_report(ReportedStatus::Open, xid(9), qty(2)));
    assert_eq!(after.filled(), qty(6));
    assert_eq!(after.status(), OrderStatus::PartiallyFilled);
    assert_eq!(after.missing_executions(), qty(0));
    assert_eq!(
        unchanged(after.on_report(ReportedStatus::Open, xid(9), qty(2))),
        NoChange::Duplicate
    );
}

#[test]
fn every_invalid_transition_category_is_refused() {
    // Requests on terminal orders, without acknowledgement, while pending.
    let filled = partial(10, 10);
    assert_eq!(
        filled.on_cancel_requested(rid(1)),
        Err(OrderError::Terminal)
    );
    assert_eq!(
        filled.on_amend_requested(rid(2), price(1), qty(20)),
        Err(OrderError::Terminal)
    );
    assert_eq!(
        new_order(10).on_amend_requested(rid(2), price(1), qty(20)),
        Err(OrderError::NotAcknowledged)
    );
    let canceling = opened(10).on_cancel_requested(rid(1)).expect("allowed");
    assert_eq!(
        canceling.on_cancel_requested(rid(1)),
        Err(OrderError::RequestPending)
    );
    assert_eq!(
        canceling.on_amend_requested(rid(2), price(1), qty(20)),
        Err(OrderError::RequestPending)
    );
    // Amendments that change nothing or reduce below executions.
    assert_eq!(
        opened(10).on_amend_requested(rid(2), price(100), qty(10)),
        Err(OrderError::InvalidAmendment)
    );
    assert_eq!(
        partial(10, 4).on_amend_requested(rid(2), price(100), qty(4)),
        Err(OrderError::InvalidAmendment)
    );
    // Quantities.
    assert_eq!(
        Order::new(cid(1), buy(100, 0)),
        Err(OrderError::ZeroQuantity)
    );
    assert_eq!(
        opened(10).on_fill(Side::Buy, qty(0)),
        Err(OrderError::ZeroQuantity)
    );
    assert_eq!(
        opened(10).on_fill(Side::Buy, qty(11)),
        Err(OrderError::Overfill)
    );
    assert_eq!(
        opened(10).on_fill(Side::Sell, qty(1)),
        Err(OrderError::SideMismatch)
    );
    assert_eq!(
        partial(10, 10).on_fill(Side::Buy, qty(1)),
        Err(OrderError::Overfill)
    );
    // Identity.
    assert_eq!(
        opened(10).on_acknowledged(xid(8)),
        Err(OrderError::ExchangeIdConflict {
            bound: xid(9),
            found: xid(8)
        })
    );
    // Contradictions.
    let rejected = changed(new_order(10).on_placement_rejected());
    assert_eq!(
        rejected.on_fill(Side::Buy, qty(1)),
        Err(OrderError::Contradiction)
    );
    assert_eq!(
        rejected.on_acknowledged(xid(9)),
        Err(OrderError::Contradiction)
    );
    assert_eq!(
        opened(10).on_placement_rejected(),
        Err(OrderError::Contradiction)
    );
    assert_eq!(
        new_order(10)
            .on_fill(Side::Buy, qty(1))
            .expect("fits")
            .on_placement_rejected(),
        Err(OrderError::Contradiction)
    );
    let canceled = changed(opened(10).on_cancel_confirmed(qty(3)));
    assert_eq!(
        canceled.on_report(ReportedStatus::Filled, xid(9), qty(10)),
        Err(OrderError::Contradiction)
    );
    // Cumulative quantities.
    assert_eq!(
        canceled.on_cancel_confirmed(qty(4)),
        Err(OrderError::UnexpectedCumulative)
    );
    assert_eq!(
        canceled.on_report(ReportedStatus::Open, xid(9), qty(4)),
        Err(OrderError::UnexpectedCumulative)
    );
    assert_eq!(
        partial(10, 5).on_cancel_confirmed(qty(4)),
        Err(OrderError::UnexpectedCumulative)
    );
    assert_eq!(
        opened(10).on_report(ReportedStatus::Filled, xid(9), qty(9)),
        Err(OrderError::UnexpectedCumulative)
    );
    assert_eq!(
        opened(10).on_report(ReportedStatus::Rejected, xid(9), qty(1)),
        Err(OrderError::UnexpectedCumulative)
    );
    assert_eq!(
        opened(10).on_report(ReportedStatus::Open, xid(9), qty(11)),
        Err(OrderError::Overfill)
    );
    // Executions beyond the confirmed quantity prove the amended quantity
    // was in force, not the amendment's answer or price (Lot 04-R2 audit;
    // Lot 04-R1 adopted the whole amendment here): the amendment stays
    // pending, the reservation stays at the larger quantity, and a
    // rejection then contradicts the executions.
    let amending = opened(10)
        .on_amend_requested(rid(2), price(101), qty(20))
        .expect("allowed");
    let beyond = amending.on_fill(Side::Buy, qty(15)).expect("fits");
    assert_eq!(beyond.quantity(), qty(10), "confirmed quantity unchanged");
    assert_eq!(beyond.price(), price(100), "amended price not inferred");
    assert_eq!(beyond.pending_amend().map(|p| p.request), Some(rid(2)));
    assert!(beyond.amendment_evidenced());
    assert_eq!(beyond.reserved(), qty(5), "max(10, 20) − 15");
    assert_eq!(
        beyond.on_amend_rejected(rid(2)),
        Err(OrderError::Contradiction)
    );
}

#[test]
fn terminal_orders_with_missing_executions_keep_their_exposure() {
    // The venue reports a final cumulative of 6 while 2 are applied.
    let order = partial(10, 2);
    let canceled = changed(order.on_cancel_confirmed(qty(6)));
    assert_eq!(canceled.status(), OrderStatus::Canceled);
    assert_eq!(canceled.missing_executions(), qty(4));
    assert_eq!(canceled.reserved(), qty(4));
    assert!(!canceled.is_settled());
    let caught_up = canceled
        .on_fill(Side::Buy, qty(4))
        .expect("within final cumulative");
    assert!(caught_up.is_settled());
    assert_eq!(caught_up.reserved(), qty(0));
    assert_eq!(
        caught_up.on_fill(Side::Buy, qty(1)),
        Err(OrderError::Overfill)
    );
}

// ---------------------------------------------------------------------------
// Engine scenarios
// ---------------------------------------------------------------------------

#[test]
fn duplicate_acknowledgements_do_not_duplicate_changes() {
    let mut h = Harness::new();
    let order = h.open(buy(100, 10), 7);
    let before = h.state.clone();
    let again = h.event(ExecutionEvent::Acknowledged {
        client_id: order,
        exchange_id: xid(7),
    });
    assert_eq!(again, Ok(Outcome::Unchanged(NoChange::Duplicate)));
    assert!(h.state.orders() == before.orders());
    assert_eq!(h.state.exposure().reserved_buy.atoms(), 10);
}

#[test]
fn a_fill_before_the_acknowledgement_is_applied_and_the_ack_does_not_regress_it() {
    let mut h = Harness::new();
    let order = h.place(buy(100, 10));
    let filled = h.event(fill_event(
        1,
        OrderRef::both(order, xid(7)),
        Side::Buy,
        100,
        4,
        0,
    ));
    assert!(matches!(
        filled,
        Ok(Outcome::Filled {
            status: OrderStatus::PartiallyFilled,
            ..
        })
    ));
    assert_eq!(h.position(), 4);
    assert_eq!(h.order(order).exchange_id(), Some(xid(7)));
    assert!(!h.order(order).is_acknowledged());
    let ack = h.event(ExecutionEvent::Acknowledged {
        client_id: order,
        exchange_id: xid(7),
    });
    assert!(matches!(ack, Ok(Outcome::OrderUpdated { .. })));
    assert_eq!(h.status(order), OrderStatus::PartiallyFilled);
    assert!(h.order(order).is_acknowledged());
    assert_eq!(h.state.exposure().reserved_buy.atoms(), 6);
}

#[test]
fn fills_during_a_pending_cancellation_are_applied_and_exposure_is_kept() {
    let mut h = Harness::new();
    let order = h.open(sell(200, 10), 3);
    h.cancel(order);
    assert_eq!(
        h.state.exposure().reserved_sell.atoms(),
        10,
        "a request is not a cancellation"
    );
    h.fill(1, order, Side::Sell, 200, 3).expect("applied");
    assert_eq!(h.position(), -3);
    assert_eq!(h.state.exposure().reserved_sell.atoms(), 7);
    assert_eq!(
        h.order(order).pending_cancel().map(|p| p.state),
        Some(RequestState::Sent)
    );
    let confirmed = h.event(ExecutionEvent::CancelConfirmed {
        client_id: order,
        request_id: None,
        cumulative_filled: qty(3),
    });
    assert_eq!(
        confirmed,
        Ok(Outcome::OrderUpdated {
            status: OrderStatus::Canceled,
            released: true
        })
    );
    assert_eq!(h.state.exposure().reserved_sell.atoms(), 0);
    assert!(h.state.orders().tombstone(order).is_some());
    assert_eq!(h.state.placement_block(), None);
}

#[test]
fn fills_during_a_pending_amendment_use_the_larger_quantity() {
    let mut h = Harness::new();
    let order = h.open(buy(100, 10), 3);
    let up = h.amend(order, 101, 15);
    // max(10, 15) − 0.
    assert_eq!(h.state.exposure().reserved_buy.atoms(), 15);
    h.fill(1, order, Side::Buy, 100, 10).expect("applied");
    assert_eq!(
        h.status(order),
        OrderStatus::PartiallyFilled,
        "15 may be in force"
    );
    assert_eq!(h.state.exposure().reserved_buy.atoms(), 5);
    let rejected = h.event(ExecutionEvent::AmendRejected {
        client_id: order,
        request_id: up,
    });
    assert_eq!(
        rejected,
        Ok(Outcome::OrderUpdated {
            status: OrderStatus::Filled,
            released: true
        })
    );
    assert_eq!(h.state.exposure().reserved_buy.atoms(), 0);
    assert_eq!(h.position(), 10);

    // Amendment downwards, accepted after a fill.
    let order = h.open(buy(100, 10), 4);
    let down = h.amend(order, 100, 6);
    assert_eq!(h.state.exposure().reserved_buy.atoms(), 10, "max(10, 6)");
    h.fill(2, order, Side::Buy, 100, 4).expect("applied");
    h.event(ExecutionEvent::AmendTimedOut {
        client_id: order,
        request_id: down,
    })
    .expect("recorded");
    assert_eq!(
        h.state.placement_block(),
        Some(PlacementBlock::UncertainOutcomes(1))
    );
    assert_eq!(
        h.state.exposure().reserved_buy.atoms(),
        6,
        "still max(10, 6) − 4"
    );
    h.event(ExecutionEvent::AmendAccepted {
        client_id: order,
        request_id: down,
    })
    .expect("accepted");
    assert_eq!(h.order(order).quantity(), qty(6));
    assert_eq!(h.state.exposure().reserved_buy.atoms(), 2);
    assert_eq!(h.state.placement_block(), None);
}

#[test]
fn partial_fill_then_cancellation_releases_only_the_remainder() {
    let mut h = Harness::new();
    let order = h.open(buy(100, 10), 3);
    h.fill(1, order, Side::Buy, 100, 4).expect("applied");
    h.cancel(order);
    let done = h.event(ExecutionEvent::CancelConfirmed {
        client_id: order,
        request_id: None,
        cumulative_filled: qty(4),
    });
    assert!(matches!(
        done,
        Ok(Outcome::OrderUpdated { released: true, .. })
    ));
    let tombstone = *h.state.orders().tombstone(order).expect("retained");
    assert_eq!(tombstone.status, OrderStatus::Canceled);
    assert_eq!(tombstone.cumulative_filled, qty(4));
    assert_eq!(h.position(), 4);
}

#[test]
fn a_delayed_acknowledgement_after_a_complete_fill_is_stale() {
    let mut h = Harness::new();
    let order = h.place(buy(100, 5));
    let done = h.fill(1, order, Side::Buy, 100, 5);
    assert!(matches!(
        done,
        Ok(Outcome::Filled {
            status: OrderStatus::Filled,
            released: true,
            ..
        })
    ));
    let before = h.state.clone();
    let late = h.event(ExecutionEvent::Acknowledged {
        client_id: order,
        exchange_id: xid(1),
    });
    assert_eq!(late, Ok(Outcome::Unchanged(NoChange::Stale)));
    assert!(h.state.orders() == before.orders() && h.state.position() == before.position());
    let report = h.event(report(Some(order), 1, ReportedStatus::Filled, 5));
    assert_eq!(report, Ok(Outcome::Unchanged(NoChange::Duplicate)));
}

#[test]
fn a_timeout_is_not_a_rejection_and_the_eventual_acknowledgement_resolves_it() {
    let mut h = Harness::new();
    let order = h.place(buy(100, 10));
    h.event(ExecutionEvent::PlacementTimedOut { client_id: order })
        .expect("recorded");
    assert_eq!(h.status(order), OrderStatus::Unknown);
    assert_eq!(
        h.state.exposure().reserved_buy.atoms(),
        10,
        "reservation kept"
    );
    assert_eq!(
        h.run(Input::Place(buy(100, 1))),
        Err(ProcessError::PlacementBlocked(
            PlacementBlock::UncertainOutcomes(1)
        ))
    );
    h.event(ExecutionEvent::Acknowledged {
        client_id: order,
        exchange_id: xid(5),
    })
    .expect("acknowledged");
    assert_eq!(h.status(order), OrderStatus::Open);
    assert_eq!(h.state.placement_block(), None);
    // A second, late timeout is stale.
    assert_eq!(
        h.event(ExecutionEvent::PlacementTimedOut { client_id: order }),
        Ok(Outcome::Unchanged(NoChange::Stale))
    );
}

#[test]
fn a_cancellation_timeout_keeps_exposure_until_a_status_resolves_it() {
    let mut h = Harness::new();
    let order = h.open(buy(100, 10), 5);
    let request_id = h.cancel(order);
    h.event(ExecutionEvent::CancelTimedOut {
        client_id: order,
        request_id,
    })
    .expect("recorded");
    assert_eq!(h.state.exposure().reserved_buy.atoms(), 10);
    assert_eq!(
        h.state.placement_block(),
        Some(PlacementBlock::UncertainOutcomes(1))
    );
    // The venue's report decides: the order was filled, not canceled.
    h.event(report(Some(order), 5, ReportedStatus::Filled, 10))
        .expect("applied");
    assert_eq!(h.status(order), OrderStatus::Filled);
    assert_eq!(
        h.state.placement_block(),
        Some(PlacementBlock::MissingExecutions(1)),
        "the executions behind the report are still missing"
    );
    assert_eq!(h.state.exposure().reserved_buy.atoms(), 10);
    h.fill(1, order, Side::Buy, 100, 10).expect("applied");
    assert_eq!(h.state.placement_block(), None);
    assert!(h.state.orders().by_client(order).is_none(), "released");
}

#[test]
fn conflicting_identifiers_require_reconciliation_and_change_nothing() {
    let mut h = Harness::new();
    let first = h.open(buy(100, 10), 1);
    let second = h.open(buy(100, 10), 2);
    let before = h.state.clone();
    // The fill names the first order and the second order's venue id.
    let conflict = h.event(fill_event(
        1,
        OrderRef::both(first, xid(2)),
        Side::Buy,
        100,
        1,
        0,
    ));
    assert_eq!(
        conflict,
        Err(ProcessError::Event {
            reason: ReconciliationReason::ConflictingIdentifiers,
            fault: EventFault::Identity(mm_engine::orders::IdentityError::Conflict),
            retained: true,
        })
    );
    assert!(h.state.orders() == before.orders());
    assert!(h.state.position() == before.position());
    // A different venue id in an acknowledgement.
    let reack = h.event(ExecutionEvent::Acknowledged {
        client_id: second,
        exchange_id: xid(3),
    });
    assert!(matches!(
        reack,
        Err(ProcessError::Event {
            reason: ReconciliationReason::ConflictingIdentifiers,
            ..
        })
    ));
    assert!(matches!(
        h.state.placement_block(),
        Some(PlacementBlock::ReconciliationRequired(reasons))
            if reasons.contains(ReconciliationReason::ConflictingIdentifiers)
    ));
}

#[test]
fn missing_executions_stay_visible_and_block_placement() {
    let mut h = Harness::new();
    let order = h.open(sell(100, 10), 1);
    h.event(report(Some(order), 1, ReportedStatus::Open, 6))
        .expect("applied");
    assert_eq!(h.order(order).missing_executions(), qty(6));
    assert_eq!(h.position(), 0, "a report never moves the position");
    assert_eq!(h.state.exposure().reserved_sell.atoms(), 10);
    assert_eq!(
        h.state.placement_block(),
        Some(PlacementBlock::MissingExecutions(1))
    );
    h.fill(1, order, Side::Sell, 100, 6).expect("applied");
    assert_eq!(h.order(order).missing_executions(), qty(0));
    assert_eq!(h.state.placement_block(), None);
}

#[test]
fn late_events_on_settled_orders_are_checked_against_the_tombstone() {
    let mut h = Harness::new();
    let order = h.open(buy(100, 4), 9);
    h.fill(1, order, Side::Buy, 100, 4).expect("filled");
    assert!(h.state.orders().tombstone(order).is_some());
    // A duplicate of the applied fill: recognized by identity.
    assert_eq!(
        h.fill(1, order, Side::Buy, 100, 4),
        Ok(Outcome::DuplicateExecution)
    );
    // Stale answers carry no execution.
    assert_eq!(
        h.event(ExecutionEvent::PlacementTimedOut { client_id: order }),
        Ok(Outcome::Unchanged(NoChange::Stale))
    );
    assert_eq!(h.state.placement_block(), None);
    let before = h.state.clone();
    // A new execution identity for a settled order is never assumed to be a
    // duplicate: it requires reconciliation and is not applied.
    let late = h.fill(2, order, Side::Buy, 100, 1);
    assert!(matches!(
        late,
        Err(ProcessError::Event {
            reason: ReconciliationReason::UnverifiableExecution,
            retained: true,
            ..
        })
    ));
    assert!(h.state.position() == before.position());
    assert!(h.state.orders() == before.orders());
    // A terminal report with another cumulative contradicts the tombstone.
    let wrong = h.event(report(Some(order), 9, ReportedStatus::Filled, 3));
    assert!(matches!(
        wrong,
        Err(ProcessError::Event {
            reason: ReconciliationReason::UnexpectedCumulative,
            ..
        })
    ));
}

#[test]
fn unknown_and_forgotten_orders_are_retained_for_reconciliation() {
    let mut h = Harness::with(small_config(8, 1, 64));
    let foreign = ClientOrderId::from_u128(42);
    let unknown = h.event(fill_event(
        1,
        OrderRef::client(foreign),
        Side::Buy,
        100,
        1,
        0,
    ));
    assert!(matches!(
        unknown,
        Err(ProcessError::Event {
            reason: ReconciliationReason::UnknownOrder,
            fault: EventFault::NotRetained,
            retained: true
        })
    ));
    // Two settled orders with one tombstone: the first is forgotten.
    let mut h = Harness::with(small_config(8, 1, 64));
    let first = h.place(buy(100, 1));
    h.event(ExecutionEvent::PlacementRejected { client_id: first })
        .expect("rejected");
    let second = h.place(buy(100, 1));
    h.event(ExecutionEvent::PlacementRejected { client_id: second })
        .expect("rejected");
    assert!(h.state.orders().tombstone(first).is_none());
    assert_eq!(h.state.orders().counters().tombstones_evicted, 1);
    let forgotten = h.event(ExecutionEvent::Acknowledged {
        client_id: first,
        exchange_id: xid(1),
    });
    assert!(matches!(
        forgotten,
        Err(ProcessError::Event {
            reason: ReconciliationReason::ForgottenOrder,
            ..
        })
    ));
    assert_eq!(h.state.reconciliation().unresolved().len(), 1);
}

#[test]
fn an_event_naming_only_an_unbound_venue_id_waits_for_attribution() {
    let mut h = Harness::new();
    let order = h.place(buy(100, 10));
    // Execution and report arrive before the acknowledgement, by venue id.
    let parked = h.event(fill_event(
        1,
        OrderRef::exchange(xid(77)),
        Side::Buy,
        100,
        3,
        5,
    ));
    assert_eq!(parked, Ok(Outcome::AwaitingAttribution));
    assert_eq!(h.position(), 0, "never applied on a guessed identity");
    assert_eq!(
        h.state.placement_block(),
        Some(PlacementBlock::UnattributedEvents(1))
    );
    h.event(ExecutionEvent::Acknowledged {
        client_id: order,
        exchange_id: xid(77),
    })
    .expect("acknowledged");
    assert_eq!(h.position(), 3, "attributed by the binding and applied");
    assert_eq!(h.state.position().fees().atoms(), 5);
    assert_eq!(h.state.reconciliation().awaiting_attribution(), 0);
    assert_eq!(h.state.reconciliation().counters().attributed_applied, 1);
    assert_eq!(h.state.placement_block(), None);
}

#[test]
fn requests_on_unknown_or_terminal_orders_are_refused_without_reconciliation() {
    let mut h = Harness::new();
    let order = h.place(buy(100, 1));
    h.event(ExecutionEvent::PlacementRejected { client_id: order })
        .expect("rejected");
    assert_eq!(
        h.run(Input::Cancel { client_id: order }),
        Err(ProcessError::Request(RequestError::Order(
            OrderError::Terminal
        )))
    );
    assert_eq!(
        h.run(Input::Cancel {
            client_id: ClientOrderId::from_u128(5)
        }),
        Err(ProcessError::Request(RequestError::UnknownOrder))
    );
    assert_eq!(h.state.placement_block(), None);
}

#[test]
fn cancel_and_replace_reserves_both_orders_until_confirmation() {
    let mut h = Harness::new();
    let original = h.open(buy(100, 10), 1);
    let replaced = h.run(Input::CancelReplace {
        client_id: original,
        replacement: OrderParams {
            side: Side::Buy,
            price: price(101),
            quantity: qty(8),
        },
    });
    let Ok(Outcome::Replaced {
        client_id: replacement,
        ..
    }) = replaced
    else {
        panic!("replaced: {replaced:?}");
    };
    // Sum, not max: both may rest at once until the cancellation is confirmed.
    assert_eq!(h.state.exposure().reserved_buy.atoms(), 18);
    h.fill(1, original, Side::Buy, 100, 2).expect("applied");
    h.event(ExecutionEvent::CancelConfirmed {
        client_id: original,
        request_id: None,
        cumulative_filled: qty(2),
    })
    .expect("confirmed");
    assert_eq!(h.state.exposure().reserved_buy.atoms(), 8);
    assert_eq!(h.status(replacement), OrderStatus::PendingNew);
}

#[test]
fn reconciliation_verifies_evidence_and_never_overwrites_local_accounting() {
    use mm_domain::{CurrencyId, Fee, SignedQuantity};
    use mm_engine::{
        AccountHistory, HistoryExecution, OrderField, ReconcileError, ReconciliationEvidence,
        ReportedOrder,
    };
    let mut h = Harness::new();
    let first = h.open(buy(100, 10), 1);
    let second = h.open(sell(105, 10), 2);
    h.fill(1, first, Side::Buy, 100, 3).expect("fill");
    // A foreign execution raises a financial requirement.
    let foreign = h.event(fill_event(
        9,
        OrderRef::client(ClientOrderId::from_u128(1)),
        Side::Buy,
        1,
        1,
        0,
    ));
    assert!(foreign.is_err());
    let (a, b) = (h.reported(first), h.reported(second));
    let evidence = |position, orders: Vec<ReportedOrder>| {
        Input::Reconcile(ReconciliationEvidence {
            venue_sequence: 0,
            provenance: mm_engine::HistoryProvenance::SimulatedVenue,
            position: SignedQuantity::from_atoms(position),
            open_orders: orders,
            history: None,
        })
    };
    let cases = [
        (evidence(3, vec![b, a]), ReconcileError::UnsortedEvidence),
        (
            evidence(
                3,
                vec![
                    ReportedOrder {
                        cumulative_filled: qty(2),
                        remaining: Some(qty(8)),
                        ..a
                    },
                    b,
                ],
            ),
            ReconcileError::OrderMismatch {
                client_id: first,
                field: OrderField::Cumulative,
            },
        ),
        (
            evidence(3, vec![a]),
            ReconcileError::OrderMismatch {
                client_id: second,
                field: OrderField::Missing,
            },
        ),
        (
            evidence(
                3,
                vec![
                    a,
                    b,
                    ReportedOrder {
                        client_id: cid(99),
                        exchange_id: xid(3),
                        ..b
                    },
                ],
            ),
            ReconcileError::UnknownOpenOrder(cid(99)),
        ),
    ];
    for (input, expected) in cases {
        let before = h.state.clone();
        assert_eq!(h.reconcile(input), Err(ProcessError::Reconcile(expected)));
        assert!(h.state.orders() == before.orders() && h.state.position() == before.position());
        assert!(h.state.placement_block().is_some(), "still blocked");
    }
    // A position mismatch also raises an unbacked divergence.
    assert_eq!(
        h.reconcile(evidence(4, vec![a, b])),
        Err(ProcessError::Reconcile(ReconcileError::PositionMismatch {
            local: SignedQuantity::from_atoms(3),
            reported: SignedQuantity::from_atoms(4),
        }))
    );
    // Matching position and orders verify, but cannot settle the foreign
    // execution or the divergence: the placement block stays.
    let snapshot = h.reconcile(evidence(3, vec![a, b]));
    let Ok(Outcome::Reconciled {
        resolved: 0,
        history_verified: false,
        remaining,
    }) = snapshot
    else {
        panic!("{snapshot:?}");
    };
    assert!(remaining.contains(ReconciliationReason::UnknownOrder));
    assert!(remaining.contains(ReconciliationReason::PositionDivergence));
    assert!(h.state.placement_block().is_some());
    // A complete history reproducing local accounting resolves both: the
    // foreign execution is absent from it (invalid).
    let history = AccountHistory {
        executions: vec![HistoryExecution {
            execution_id: exec_id(1),
            client_id: first,
            side: Side::Buy,
            price: price(100),
            quantity: qty(3),
            fee: Fee::ZERO,
            fee_currency: CurrencyId::new(1).expect("nonzero"),
        }],
        fundings: Vec::new(),
    };
    let done = h.reconcile(Input::Reconcile(ReconciliationEvidence {
        venue_sequence: 0,
        provenance: mm_engine::HistoryProvenance::SimulatedVenue,
        position: SignedQuantity::from_atoms(3),
        open_orders: vec![a, b],
        history: Some(history),
    }));
    assert!(matches!(
        done,
        Ok(Outcome::Reconciled { resolved: 1, history_verified: true, remaining }) if remaining.is_empty()
    ));
    assert_eq!(h.state.placement_block(), None);
    assert_eq!(h.state.reconciliation().counters().history_verifications, 1);
    assert_eq!(
        h.state.accounting_status(),
        mm_engine::AccountingStatus::Reconciled
    );
    // Uncertain outcomes must be resolved by events first.
    let request_id = h.cancel(first);
    h.event(ExecutionEvent::CancelTimedOut {
        client_id: first,
        request_id,
    })
    .expect("uncertain");
    assert_eq!(
        h.reconcile(evidence(3, vec![a, b])),
        Err(ProcessError::Reconcile(ReconcileError::UncertainOutcomes(
            1
        )))
    );
}

#[test]
fn domain_answers_naming_another_request_change_nothing() {
    let order = opened(10);
    let amending = order
        .on_amend_requested(rid(2), price(99), qty(12))
        .expect("allowed");
    for transition in [
        amending.on_amend_accepted(rid(3)),
        amending.on_amend_rejected(rid(3)),
        Ok(amending.on_amend_timed_out(rid(3))),
    ] {
        assert_eq!(transition, Ok(Transition::Unchanged(NoChange::Stale)));
    }
    let canceling = order.on_cancel_requested(rid(4)).expect("allowed");
    assert_eq!(
        canceling.on_cancel_rejected(rid(5)),
        Transition::Unchanged(NoChange::Stale)
    );
    assert_eq!(
        canceling.on_cancel_timed_out(rid(5)),
        Transition::Unchanged(NoChange::Stale)
    );
    assert_eq!(canceling.pending_cancel().map(|p| p.request), Some(rid(4)));
    assert_eq!(amending.pending_amend().map(|p| p.request), Some(rid(2)));
}
