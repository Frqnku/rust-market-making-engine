//! Lot 08-C-R2 (F2): funding attribution in the authoritative engine
//! (ADR 0020). A venue settlement is applied only when the engine's own
//! traced fills prove the whole venue position at the settlement time;
//! otherwise it is retained with its evidence as a financial obligation.
//! The legacy authoritative `Input::Funding` path keeps its semantics.

mod support;

use mm_domain::{ClientOrderId, Fee, Funding, FundingId, ReportedStatus, Side, SignedQuantity};
use mm_engine::attribution::{FundingSettlement, TimedFill, Unattributed};
use mm_engine::position::FundingOutcome;
use mm_engine::reconciliation::UnresolvedEvent;
use mm_engine::{
    EventFault, EvidenceBoundary, ExecutionEvent, Fill, FundingEvent, HistoryExecution,
    HistoryProvenance, Input, JournaledState, OrderRef, OrderedExecution, Outcome, ProcessError,
    ReconciliationReason, RestatementEvidence, RestatementHistory, replay,
};
use support::*;

fn timed(execution: u128, order: OrderRef, side: Side, q: u64, time_ms: u64, start: i128) -> Input {
    Input::VenueFill(TimedFill {
        fill: Fill {
            execution_id: exec_id(execution),
            order,
            side,
            price: price(100),
            quantity: qty(q),
            fee: Fee::from_atoms(0),
            fee_currency: usd(),
        },
        venue_time_ms: time_ms,
        venue_start_position: SignedQuantity::from_atoms(start),
    })
}

fn settlement(time_ms: u64, amount: i128, position: i128) -> FundingSettlement {
    FundingSettlement {
        funding: FundingEvent {
            id: FundingId::new(time_ms),
            amount: Funding::from_atoms(amount),
            currency: usd(),
        },
        venue_position: SignedQuantity::from_atoms(position),
    }
}

fn settle(
    h: &mut Harness,
    time_ms: u64,
    amount: i128,
    position: i128,
) -> Result<Outcome, ProcessError> {
    h.run(Input::VenueFunding(settlement(time_ms, amount, position)))
}

fn unattributed(result: Result<Outcome, ProcessError>) -> Unattributed {
    match result {
        Err(ProcessError::Event {
            reason: ReconciliationReason::FundingUnattributed,
            fault: EventFault::FundingUnattributed(why),
            retained: true,
        }) => why,
        other => panic!("expected a retained unattributed settlement, got {other:?}"),
    }
}

/// Opens, fully fills (at `time_ms`, from `start`) and closes one order.
fn filled(
    h: &mut Harness,
    xid_: u64,
    side: Side,
    q: u64,
    time_ms: u64,
    start: i128,
) -> ClientOrderId {
    let params = match side {
        Side::Buy => buy(100, q),
        Side::Sell => sell(100, q),
    };
    let client = h.open(params, xid_);
    let outcome = h.run(timed(
        u128::from(xid_),
        OrderRef::client(client),
        side,
        q,
        time_ms,
        start,
    ));
    assert!(matches!(outcome, Ok(Outcome::Filled { .. })), "{outcome:?}");
    h.event(report(Some(client), xid_, ReportedStatus::Filled, q))
        .expect("terminal report");
    client
}

fn funding_of(h: &Harness, time_ms: u64) -> Option<Funding> {
    h.state.position().funding_amount(FundingId::new(time_ms))
}

fn retained_settlements(h: &Harness) -> Vec<FundingSettlement> {
    h.state
        .reconciliation()
        .unresolved()
        .iter()
        .filter_map(|entry| match entry.event {
            UnresolvedEvent::VenueFunding(settlement) => Some(settlement),
            _ => None,
        })
        .collect()
}

fn quiescent(h: &Harness) -> bool {
    h.state.orders().reserved_buy().atoms() == 0 && h.state.orders().reserved_sell().atoms() == 0
}

/// Restates the engine from authoritative simulated evidence holding the
/// one execution of `client` (buy `q` at 100, execution id 1).
fn restate_one_buy(h: &mut Harness, client: ClientOrderId, q: u64) {
    let recovery = match h.run(Input::BeginRecovery) {
        Ok(Outcome::RecoveryStarted { boundary }) => boundary.recovery,
        other => panic!("recovery refused: {other:?}"),
    };
    let evidence = RestatementEvidence {
        boundary: EvidenceBoundary {
            recovery,
            venue_sequence: h.state.venue_sequence(),
        },
        session: session(),
        instrument: instrument(),
        currency: usd(),
        provenance: HistoryProvenance::SimulatedVenue,
        position: h.state.position().quantity(),
        open_orders: vec![],
        history: RestatementHistory {
            opening_position: SignedQuantity::ZERO,
            declared_executions: 1,
            declared_fundings: 0,
            executions: vec![OrderedExecution {
                sequence: 1,
                execution: HistoryExecution {
                    execution_id: exec_id(1),
                    client_id: client,
                    side: Side::Buy,
                    price: price(100),
                    quantity: qty(q),
                    fee: Fee::from_atoms(0),
                    fee_currency: usd(),
                },
            }],
            fundings: vec![],
        },
    };
    let outcome = h.run(Input::Restate(Box::new(evidence)));
    assert!(
        matches!(outcome, Ok(Outcome::Restated { .. })),
        "{outcome:?}"
    );
}

/// A restatement replaces local accounting from external evidence: the
/// engine's earlier trace no longer describes how its position was built,
/// so a settlement it would have attributed now needs a new anchor.
#[test]
fn a_restatement_discards_the_trace_it_replaced() {
    for restated in [false, true] {
        let mut h = Harness::new();
        let client = filled(&mut h, 1, Side::Buy, 10, 1_000, 0);
        if restated {
            restate_one_buy(&mut h, client, 10);
        }
        assert!(quiescent(&h));
        let position = h.state.position().quantity().atoms();
        assert_ne!(position, 0);
        let result = settle(&mut h, 2_000, -5, position);
        if restated {
            assert_eq!(unattributed(result), Unattributed::NoAnchor);
            assert_eq!(funding_of(&h, 2_000), None);
        } else {
            assert!(
                matches!(result, Ok(Outcome::Funding(FundingOutcome::Applied))),
                "{result:?}"
            );
        }
    }
}

#[test]
fn a_settlement_is_applied_only_on_a_traced_historical_position() {
    let mut h = Harness::new();
    // No anchor: nothing proves the position was the engine's.
    filled(&mut h, 1, Side::Buy, 10, 100, 0);
    filled(&mut h, 2, Side::Buy, 5, 300, 10);
    assert!(quiescent(&h));
    assert_eq!(h.position(), 15);
    // Before the first ownership-neutral point nothing proves the position
    // was the engine's.
    assert_eq!(
        unattributed(settle(&mut h, 50, -1, 10)),
        Unattributed::NoAnchor
    );
    // An unattributed settlement is a financial obligation: fail closed.
    assert!(h.run(Input::Place(buy(100, 1))).is_err());
    // A delayed settlement uses the position at its own time (10), not the
    // current one (15): a position change between settlement and receipt.
    assert_eq!(
        unattributed(settle(&mut h, 200, -1, 15)),
        Unattributed::PositionMismatch
    );
    let applied = settle(&mut h, 250, -1, 10);
    assert_eq!(applied, Ok(Outcome::Funding(FundingOutcome::Applied)));
    assert_eq!(funding_of(&h, 250), Some(Funding::from_atoms(-1)));
    assert_eq!(funding_of(&h, 200), None);
    assert_eq!(h.state.attribution().attributed_through_ms, Some(250));
    // Equal timestamp, flat venue position.
    assert_eq!(
        unattributed(settle(&mut h, 300, -1, 10)),
        Unattributed::EqualTimestamp
    );
    assert_eq!(
        unattributed(settle(&mut h, 400, -1, 0)),
        Unattributed::ZeroPosition
    );
    assert_eq!(
        settle(&mut h, 500, -3, 15),
        Ok(Outcome::Funding(FundingOutcome::Applied))
    );
    assert_eq!(h.state.position().funding().atoms(), -4);
    // Every refusal is retained with its evidence, one obligation each.
    let retained = retained_settlements(&h);
    assert_eq!(
        retained,
        vec![
            settlement(50, -1, 10),
            settlement(200, -1, 15),
            settlement(300, -1, 10),
            settlement(400, -1, 0),
        ]
    );
    assert_eq!(
        h.state
            .reconciliation()
            .obligations(ReconciliationReason::FundingUnattributed)
            .0,
        4
    );
    // The identity of a retained settlement is bound to its evidence: a
    // different payload later is a contradiction, never an attribution.
    assert!(matches!(
        settle(&mut h, 200, -1, 10),
        Err(ProcessError::Event {
            reason: ReconciliationReason::ContradictoryEvent,
            ..
        })
    ));
    assert_eq!(funding_of(&h, 200), None);
    assert!(
        h.state
            .reconciliation()
            .required()
            .contains(ReconciliationReason::FundingUnattributed)
    );
}

#[test]
fn duplicates_and_conflicts_are_recognized_before_attribution() {
    let mut h = Harness::new();
    filled(&mut h, 1, Side::Sell, 10, 100, 0);
    assert_eq!(
        settle(&mut h, 200, 7, -10),
        Ok(Outcome::Funding(FundingOutcome::Applied))
    );
    // The applied settlement again: a duplicate, whatever the timeline says.
    h.run(Input::ForeignActivity { venue_time_ms: 300 })
        .expect("recorded");
    assert_eq!(
        settle(&mut h, 200, 7, -10),
        Ok(Outcome::Funding(FundingOutcome::Duplicate))
    );
    // Same identity, other amount: a conflict, retained.
    assert!(matches!(
        settle(&mut h, 200, 8, -10),
        Err(ProcessError::Event {
            reason: ReconciliationReason::ContradictoryEvent,
            retained: true,
            ..
        })
    ));
    assert_eq!(
        h.state.position().funding().atoms(),
        7,
        "applied exactly once"
    );
    // A retained settlement delivered again is a duplicate of the retained
    // evidence; a different payload for its identity is a contradiction.
    assert_eq!(
        unattributed(settle(&mut h, 400, 1, -10)),
        Unattributed::Broken
    );
    let before = h.state.reconciliation().unresolved().len();
    assert_eq!(
        settle(&mut h, 400, 1, -10),
        Ok(Outcome::Funding(FundingOutcome::Duplicate))
    );
    assert_eq!(h.state.reconciliation().unresolved().len(), before);
    assert!(matches!(
        settle(&mut h, 400, 2, -10),
        Err(ProcessError::Event {
            reason: ReconciliationReason::ContradictoryEvent,
            ..
        })
    ));
    assert_eq!(funding_of(&h, 400), None);
}

#[test]
fn foreign_and_unattributable_activity_break_continuity_from_their_time() {
    let mut h = Harness::new();
    filled(&mut h, 1, Side::Buy, 10, 100, 0);
    h.run(Input::ForeignActivity { venue_time_ms: 500 })
        .expect("recorded");
    assert_eq!(
        unattributed(settle(&mut h, 500, -1, 10)),
        Unattributed::Broken
    );
    assert_eq!(
        unattributed(settle(&mut h, 900, -1, 10)),
        Unattributed::Broken
    );
    // Before the foreign activity the trace still holds.
    assert_eq!(
        settle(&mut h, 499, -1, 10),
        Ok(Outcome::Funding(FundingOutcome::Applied))
    );

    // A fill of an unknown order is parked, never applied: it changed the
    // venue position without an engine fill.
    let mut h = Harness::new();
    filled(&mut h, 1, Side::Buy, 10, 100, 0);
    let parked = h.run(timed(9, OrderRef::exchange(xid(99)), Side::Buy, 3, 200, 10));
    assert_eq!(parked, Ok(Outcome::AwaitingAttribution));
    assert_eq!(
        unattributed(settle(&mut h, 150, -1, 10)),
        Unattributed::InFlux
    );
    assert_eq!(
        unattributed(settle(&mut h, 250, -1, 13)),
        Unattributed::Broken
    );

    // The venue start position disagrees with the engine before a fill:
    // unknown activity at an unknown time after the last traced point.
    let mut h = Harness::new();
    filled(&mut h, 1, Side::Buy, 10, 100, 0);
    assert_eq!(
        settle(&mut h, 150, -1, 10),
        Ok(Outcome::Funding(FundingOutcome::Applied))
    );
    filled(&mut h, 2, Side::Buy, 10, 300, 12);
    // The engine flat while the account is not: no ownership-neutral point.
    filled(&mut h, 3, Side::Sell, 20, 500, 22);
    assert_eq!(h.position(), 0);
    filled(&mut h, 4, Side::Sell, 4, 600, 2);
    assert_eq!(h.state.attribution().anchor_ms, Some(100));
    assert_eq!(h.state.attribution().valid_through_ms, Some(100));
    assert_eq!(
        unattributed(settle(&mut h, 200, -1, 10)),
        Unattributed::Broken
    );
    assert_eq!(
        unattributed(settle(&mut h, 400, -1, 22)),
        Unattributed::Broken
    );
    // A size matching the engine after the break is never ownership.
    assert_eq!(
        unattributed(settle(&mut h, 401, -1, 20)),
        Unattributed::Broken
    );
    for (time, szi) in [(650, -2), (651, -4)] {
        assert_eq!(
            unattributed(settle(&mut h, time, -1, szi)),
            Unattributed::Broken
        );
    }
}

#[test]
fn a_new_anchor_requires_both_the_account_and_the_engine_flat() {
    let mut h = Harness::new();
    filled(&mut h, 1, Side::Buy, 10, 100, 0);
    h.run(Input::ForeignActivity { venue_time_ms: 200 })
        .expect("recorded");
    filled(&mut h, 2, Side::Sell, 10, 300, 10);
    // Engine flat, account flat at 400: anchor.
    filled(&mut h, 3, Side::Sell, 4, 400, 0);
    assert_eq!(h.state.attribution().anchor_ms, Some(400));
    assert_eq!(
        settle(&mut h, 450, 2, -4),
        Ok(Outcome::Funding(FundingOutcome::Applied))
    );
}

#[test]
fn an_order_that_can_still_fill_defers_attribution_until_retry() {
    let mut h = Harness::new();
    filled(&mut h, 1, Side::Buy, 10, 100, 0);
    let live = h.open(sell(100, 5), 2);
    assert!(!quiescent(&h));
    // A fill of the live order before the settlement may be in flight.
    assert_eq!(
        unattributed(settle(&mut h, 200, -1, 10)),
        Unattributed::InFlux
    );
    let id = h.state.reconciliation().unresolved()[0].id;
    // Still in flux: a retry fails and keeps the evidence.
    assert!(h.run(Input::Retry { id }).is_err());
    let retained = retained_settlements(&h);
    assert_eq!(retained, vec![settlement(200, -1, 10)]);
    // The order fills after the settlement, then closes: quiescent.
    let outcome = h.run(timed(2, OrderRef::client(live), Side::Sell, 5, 300, 10));
    assert!(matches!(outcome, Ok(Outcome::Filled { .. })));
    h.event(report(Some(live), 2, ReportedStatus::Filled, 5))
        .expect("closed");
    assert!(quiescent(&h));
    let id = h.state.reconciliation().unresolved()[0].id;
    assert!(matches!(
        h.run(Input::Retry { id }),
        Ok(Outcome::Retried(Some(_)))
    ));
    assert_eq!(funding_of(&h, 200), Some(Funding::from_atoms(-1)));
    assert!(retained_settlements(&h).is_empty());
    assert_eq!(
        h.state
            .reconciliation()
            .obligations(ReconciliationReason::FundingUnattributed),
        (0, 0)
    );
}

#[test]
fn a_late_fill_or_foreign_activity_contradicts_an_attribution() {
    for late in [
        Input::ForeignActivity { venue_time_ms: 150 },
        timed(9, OrderRef::exchange(xid(99)), Side::Buy, 3, 150, 10),
    ] {
        let mut h = Harness::new();
        filled(&mut h, 1, Side::Buy, 10, 100, 0);
        assert_eq!(
            settle(&mut h, 200, -1, 10),
            Ok(Outcome::Funding(FundingOutcome::Applied))
        );
        let _ = h.run(late);
        assert!(
            h.state
                .reconciliation()
                .required()
                .contains(ReconciliationReason::AccountingDivergence),
            "an applied settlement made without the late activity is suspect"
        );
    }
    // Activity after the last attributed settlement contradicts nothing.
    let mut h = Harness::new();
    filled(&mut h, 1, Side::Buy, 10, 100, 0);
    settle(&mut h, 200, -1, 10).expect("applied");
    h.run(Input::ForeignActivity { venue_time_ms: 201 })
        .expect("recorded");
    assert!(
        !h.state
            .reconciliation()
            .required()
            .contains(ReconciliationReason::AccountingDivergence)
    );
}

#[test]
fn the_legacy_authoritative_funding_path_keeps_its_semantics() {
    // `Input::Funding` is the simulated or authoritative path: applied as
    // written, without attribution, exactly as before this lot.
    let mut h = Harness::new();
    let event = FundingEvent {
        id: FundingId::new(7),
        amount: Funding::from_atoms(-5),
        currency: usd(),
    };
    assert_eq!(
        h.run(Input::Funding(event)),
        Ok(Outcome::Funding(FundingOutcome::Applied))
    );
    assert_eq!(h.state.position().funding().atoms(), -5);
    // The venue path recognizes it as already applied.
    assert_eq!(
        h.run(Input::VenueFunding(FundingSettlement {
            funding: event,
            venue_position: SignedQuantity::from_atoms(0),
        })),
        Ok(Outcome::Funding(FundingOutcome::Duplicate))
    );
}

#[test]
fn venue_facts_replay_to_the_same_state_including_the_timeline() {
    let mut writer = JournaledState::new(config(), 256).expect("valid");
    let mut submit = |input: Input| writer.submit(input).expect("room");
    let place = submit(Input::Place(buy(100, 10)));
    let Ok(Outcome::Placed { client_id, .. }) = place else {
        panic!("{place:?}")
    };
    submit(Input::Execution(ExecutionEvent::Acknowledged {
        client_id,
        exchange_id: xid(1),
    }))
    .expect("ack");
    submit(timed(1, OrderRef::client(client_id), Side::Buy, 10, 100, 0)).expect("filled");
    submit(Input::Execution(report(
        Some(client_id),
        1,
        ReportedStatus::Filled,
        10,
    )))
    .expect("closed");
    submit(Input::VenueFunding(settlement(200, -1, 10))).expect("applied");
    submit(Input::ForeignActivity { venue_time_ms: 300 }).expect("recorded");
    assert!(submit(Input::VenueFunding(settlement(400, -1, 10))).is_err());
    submit(Input::ForeignActivity { venue_time_ms: 150 }).expect("recorded");
    let (replayed, results) =
        replay(*writer.journal.config(), writer.journal.records()).expect("replays");
    assert!(replayed == writer.state);
    assert_eq!(replayed.attribution(), writer.state.attribution());
    assert_eq!(results.len(), writer.journal.records().len());
    assert!(
        replayed
            .reconciliation()
            .required()
            .contains(ReconciliationReason::AccountingDivergence)
    );
    assert_eq!(replayed.position().funding().atoms(), -1);
}
