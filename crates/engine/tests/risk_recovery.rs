mod risk_support;

use mm_domain::{ExecutionId, Fee, Funding, FundingId, Side};
use mm_engine::risk::{
    EventOutcome, PrivateObservation, Rejection, RiskEngine, RiskEvent, RiskReason, RiskState,
};
use mm_engine::{
    AccountHistory, ExecutionEvent, Fill, FundingEvent, HistoryProvenance, Input, OrderRef, Outcome,
};
use risk_support::*;

fn reconnect(engine: &mut RiskEngine, session: u64, now: u64) {
    observed(
        engine,
        RiskEvent::Private(PrivateObservation {
            session: id(session),
            observed_at: time(now),
            connected: true,
        }),
        now,
    );
    observed(
        engine,
        RiskEvent::Account(account(session, now, Some(price(1000)))),
        now,
    );
}

fn private(engine: &mut RiskEngine, session: u64, input: Input, now: u64) -> EventOutcome {
    observed(
        engine,
        RiskEvent::PrivateFact {
            session: id(session),
            input,
        },
        now,
    )
}

#[test]
fn an_old_collection_boundary_cannot_qualify_the_next_private_session() {
    let (mut engine, _) = setup();
    let evidence = reconcile(&mut engine, empty_history(), 2);
    reconnect(&mut engine, 2, 3);
    // Present the old collection under the new envelope as well. A trusted
    // envelope does not move its collection boundary forward.
    assert!(matches!(
        private(&mut engine, 2, Input::Reconcile(evidence), 3),
        EventOutcome::Trading(Err(_))
    ));
    assert_eq!(
        engine.evaluate(place(Side::Buy, 990, 10), time(3)),
        Err(Rejection::PrivateReconciliation)
    );
}

#[test]
fn an_identical_old_funding_does_not_invalidate_current_authority() {
    let (mut engine, _) = setup();
    let funding = FundingEvent {
        id: FundingId::new(1),
        amount: Funding::from_atoms(1),
        currency: currency(),
    };
    fact(&mut engine, Input::Funding(funding), 2).unwrap();
    let mut evidence = reconcile(
        &mut engine,
        AccountHistory {
            executions: vec![],
            fundings: vec![funding],
        },
        2,
    );
    reconnect(&mut engine, 2, 3);
    evidence.venue_sequence = engine.state().venue_sequence();
    assert!(matches!(
        private(&mut engine, 2, Input::Reconcile(evidence), 3),
        EventOutcome::Trading(Ok(Outcome::Reconciled {
            history_verified: true,
            ..
        }))
    ));
    private(&mut engine, 1, Input::Funding(funding), 3);
    assert_eq!(engine.state().position().funding(), funding.amount);
    assert_eq!(engine.snapshot(time(3)).state, RiskState::Operational);
}

#[test]
fn a_new_old_session_fill_requires_more_than_matching_local_history() {
    let (mut engine, _) = setup();
    let client = handoff(&mut engine, place(Side::Buy, 990, 30), 2).client_id();
    ack(&mut engine, client, 2);
    let mut evidence = reconcile(&mut engine, empty_history(), 2);
    reconnect(&mut engine, 2, 3);
    let fill = Fill {
        execution_id: ExecutionId::new(1),
        order: OrderRef::client(client),
        side: Side::Buy,
        price: price(990),
        quantity: qty(3),
        fee: Fee::ZERO,
        fee_currency: currency(),
    };
    private(
        &mut engine,
        1,
        Input::Execution(ExecutionEvent::Fill(fill)),
        3,
    );
    assert_eq!(engine.state().position().quantity().atoms(), 0);
    assert_eq!(engine.reservations().buy.quantity.atoms(), 30);
    evidence.venue_sequence = engine.state().venue_sequence();
    evidence.provenance = HistoryProvenance::SimulatedVenue;
    private(&mut engine, 2, Input::Reconcile(evidence), 3);
    assert!(
        engine
            .evaluate(place(Side::Sell, 1010, 10), time(3))
            .is_err()
    );
    assert!(
        engine
            .snapshot(time(3))
            .reasons
            .contains(RiskReason::PrivateReconciliation)
    );
}

fn evidence(
    engine: &RiskEngine,
    boundary: mm_engine::EvidenceBoundary,
    history: AccountHistory,
) -> mm_engine::RestatementEvidence {
    use mm_domain::{ReportedStatus, SignedQuantity};
    use mm_engine::{OrderedExecution, ReportedOrder, RestatementEvidence, RestatementHistory};
    let mut open_orders: Vec<_> = engine
        .state()
        .orders()
        .orders()
        .map(|(_, order)| ReportedOrder {
            client_id: order.client_id(),
            exchange_id: order.exchange_id().unwrap(),
            side: order.side(),
            price: order.price(),
            quantity: order.quantity(),
            cumulative_filled: order.filled(),
            remaining: None,
            status: ReportedStatus::Open,
        })
        .collect();
    open_orders.sort_unstable_by_key(|order| order.client_id);
    RestatementEvidence {
        boundary,
        session: engine.state().orders().id_sequence().session(),
        instrument: instrument(),
        currency: currency(),
        provenance: HistoryProvenance::SimulatedVenue,
        position: engine.state().position().quantity(),
        open_orders,
        history: RestatementHistory {
            opening_position: SignedQuantity::ZERO,
            declared_executions: history.executions.len() as u64,
            declared_fundings: history.fundings.len() as u64,
            executions: history
                .executions
                .into_iter()
                .enumerate()
                .map(|(index, execution)| OrderedExecution {
                    sequence: index as u64 + 1,
                    execution,
                })
                .collect(),
            fundings: history.fundings,
        },
    }
}

fn begin(engine: &mut RiskEngine, now: u64) -> mm_engine::EvidenceBoundary {
    let EventOutcome::Trading(Ok(Outcome::RecoveryStarted { boundary })) =
        observed(engine, RiskEvent::Trading(Input::BeginRecovery), now)
    else {
        panic!("recovery not started")
    };
    boundary
}

fn full_restatement(engine: &mut RiskEngine, session: u64, history: AccountHistory, now: u64) {
    let boundary = begin(engine, now);
    let evidence = evidence(engine, boundary, history);
    assert!(matches!(
        private(engine, session, Input::Restate(Box::new(evidence)), now),
        EventOutcome::Trading(Ok(Outcome::Restated { .. }))
    ));
}

#[test]
fn reconstruction_preserves_position_request_identity_and_independent_halts() {
    use mm_engine::{HistoryExecution, RequestOutcome};
    let (mut engine, gate) = setup();
    let buy = handoff(&mut engine, place(Side::Buy, 990, 30), 2).client_id();
    let sell = handoff(&mut engine, place(Side::Sell, 1010, 10), 2).client_id();
    ack(&mut engine, buy, 2);
    ack(&mut engine, sell, 2);
    let fill = Fill {
        execution_id: ExecutionId::new(1),
        order: OrderRef::client(buy),
        side: Side::Buy,
        price: price(990),
        quantity: qty(3),
        fee: Fee::from_atoms(1),
        fee_currency: currency(),
    };
    fact(&mut engine, Input::Execution(ExecutionEvent::Fill(fill)), 2).unwrap();
    let funding = FundingEvent {
        id: FundingId::new(1),
        amount: Funding::from_atoms(-20_000),
        currency: currency(),
    };
    fact(&mut engine, Input::Funding(funding), 2).unwrap();
    let history = AccountHistory {
        executions: vec![HistoryExecution {
            execution_id: fill.execution_id,
            client_id: buy,
            side: fill.side,
            price: fill.price,
            quantity: fill.quantity,
            fee: fill.fee,
            fee_currency: fill.fee_currency,
        }],
        fundings: vec![funding],
    };
    reconcile(&mut engine, history.clone(), 2);
    let handed_off = handoff(&mut engine, cancel(buy), 2).request_id().unwrap();
    fact(
        &mut engine,
        Input::Execution(ExecutionEvent::CancelTimedOut {
            request_id: handed_off,
            client_id: buy,
        }),
        2,
    )
    .unwrap();
    let unused = engine.authorize(cancel(sell), time(2)).unwrap();
    let unused_id = engine
        .state()
        .orders()
        .by_client(sell)
        .unwrap()
        .pending_cancel()
        .unwrap()
        .request;
    let reservations = engine.reservations();
    let initial_config = *engine.config();
    let initial_session = engine.state().orders().id_sequence().session();
    let dedup = *engine
        .state()
        .orders()
        .execution(fill.execution_id)
        .unwrap();
    observed(&mut engine, RiskEvent::QueueFault, 3);
    observed(&mut engine, RiskEvent::Halt, 3);
    gate.open(id(2)).unwrap();
    observed(&mut engine, RiskEvent::Market(market(2, 1, 3)), 3);
    reconnect(&mut engine, 2, 3);
    assert_eq!(
        observed(&mut engine, RiskEvent::RestartLossSession, 3),
        EventOutcome::RecoveryRefused
    );
    assert!(
        engine
            .snapshot(time(3))
            .reasons
            .contains(RiskReason::QueueFault)
    );
    engine.reconstruct(time(3)).unwrap();
    assert_eq!(engine.snapshot(time(3)).writer_epoch, 1);
    assert!(
        engine
            .snapshot(time(3))
            .reasons
            .contains(RiskReason::ManualHalt)
    );
    assert!(
        engine
            .snapshot(time(3))
            .reasons
            .contains(RiskReason::MarkedLoss)
    );
    assert_eq!(*engine.config(), initial_config);
    assert_eq!(
        engine.state().orders().id_sequence().session(),
        initial_session
    );
    assert_eq!(engine.state().position().quantity().atoms(), 3);
    assert_eq!(engine.state().position().funding(), funding.amount);
    assert_eq!(
        engine.state().orders().execution(fill.execution_id),
        Some(&dedup)
    );
    assert_eq!(engine.reservations(), reservations);
    assert_eq!(
        engine.state().request(unused_id).unwrap().outcome,
        RequestOutcome::Moot
    );
    assert!(
        engine
            .state()
            .orders()
            .by_client(buy)
            .unwrap()
            .is_uncertain()
    );
    assert_eq!(
        engine.state().request(handed_off).unwrap().outcome,
        RequestOutcome::Pending
    );
    reconnect(&mut engine, 2, 3);
    assert!(!engine.snapshot(time(3)).private.unwrap().connected);
    reconnect(&mut engine, 3, 3);
    let active_cancel = engine.authorize(cancel(sell), time(3)).unwrap();
    assert_eq!(
        engine.consume(unused, time(3)).unwrap_err(),
        Rejection::WrongPermit
    );
    engine.abandon(active_cancel, time(3)).unwrap();
    let boundary = begin(&mut engine, 3);
    let unresolved = evidence(&engine, boundary, history.clone());
    assert!(matches!(
        private(&mut engine, 3, Input::Restate(Box::new(unresolved)), 3),
        EventOutcome::Trading(Err(_))
    ));
    assert_eq!(engine.reservations(), reservations);
    assert!(
        engine
            .snapshot(time(3))
            .reasons
            .contains(RiskReason::QueueFault)
    );
    assert!(matches!(
        private(
            &mut engine,
            3,
            Input::Execution(ExecutionEvent::CancelRejected {
                client_id: buy,
                request_id: handed_off
            }),
            4
        ),
        EventOutcome::Trading(Ok(_))
    ));
    full_restatement(&mut engine, 3, history, 4);
    let reasons = engine.snapshot(time(4)).reasons;
    assert!(!reasons.contains(RiskReason::QueueFault));
    assert!(reasons.contains(RiskReason::MarkedLoss) && reasons.contains(RiskReason::ManualHalt));
    assert_eq!(engine.reservations(), reservations);
    observed(&mut engine, RiskEvent::ResetManualHalt, 4);
    assert!(
        engine
            .snapshot(time(4))
            .reasons
            .contains(RiskReason::RealizedLoss)
    );
    assert_eq!(
        observed(&mut engine, RiskEvent::RestartLossSession, 4),
        EventOutcome::Observed
    );
    assert_eq!(engine.snapshot(time(4)).state, RiskState::Initializing);
    assert_eq!(
        observed(&mut engine, RiskEvent::Activate, 4),
        EventOutcome::Observed
    );
    let mut next = place(Side::Buy, 990, 10);
    let mm_engine::risk::Operation::Place { generation, .. } = &mut next.operation else {
        unreachable!()
    };
    *generation = id(2);
    let received = handoff(&mut engine, next, 4).client_id();
    assert!(received.counter() > sell.counter());
    observed(&mut engine, RiskEvent::QueueFault, 5);
    assert_eq!(
        engine.reconstruct(time(5)),
        Err(Rejection::ReconstructionCapacity)
    );
    assert!(
        engine
            .snapshot(time(5))
            .reasons
            .contains(RiskReason::QueueFault)
    );
    engine.verify_replay().unwrap();
}

#[test]
fn a_new_loss_of_continuity_fences_recovery_in_progress() {
    use mm_engine::GenerationGate;
    use mm_engine::risk::JournalLimits;
    use std::sync::Arc;
    let (trading, risk, _) = settings();
    let mut limits = JournalLimits::new(32, 4, 4, trading.orders.order_capacity);
    limits.recovery_segments = 2;
    let gate = Arc::new(GenerationGate::new());
    let mut engine = RiskEngine::new(trading, risk, limits, Arc::clone(&gate)).unwrap();
    activate(&mut engine, &gate);
    assert_eq!(
        engine.reconstruct(time(2)),
        Err(Rejection::ReconstructionNotRequired)
    );
    observed(&mut engine, RiskEvent::QueueFault, 2);
    engine.reconstruct(time(2)).unwrap();
    reconnect(&mut engine, 2, 2);
    let boundary = begin(&mut engine, 2);
    let previously_collected = evidence(&engine, boundary, empty_history());
    observed(&mut engine, RiskEvent::QueueFault, 3);
    assert_eq!(
        private(
            &mut engine,
            2,
            Input::Restate(Box::new(previously_collected.clone())),
            3
        ),
        EventOutcome::RecoveryRefused
    );
    engine.reconstruct(time(3)).unwrap();
    reconnect(&mut engine, 3, 3);
    assert!(matches!(
        private(
            &mut engine,
            3,
            Input::Restate(Box::new(previously_collected)),
            3
        ),
        EventOutcome::Trading(Err(_))
    ));
    assert!(
        engine
            .snapshot(time(3))
            .reasons
            .contains(RiskReason::QueueFault)
    );
    full_restatement(&mut engine, 3, empty_history(), 3);
    assert_eq!(
        observed(&mut engine, RiskEvent::Activate, 3),
        EventOutcome::Observed
    );
    let state = engine.snapshot(time(3));
    assert_eq!(state.writer_epoch, 2);
    assert_eq!(state.recovery_segments_remaining, 0);
    assert_eq!(state.state, RiskState::Operational);
    engine.verify_replay().unwrap();
}

#[test]
fn two_writers_with_the_same_intent_ordinal_cannot_exchange_permits() {
    let (mut original, _) = setup();
    let (mut separate, _) = setup();
    let proposal = place(Side::Buy, 990, 10);
    let foreign = original.authorize(proposal, time(2)).unwrap();
    let local = separate.authorize(proposal, time(2)).unwrap();
    assert_eq!(
        separate.consume(foreign, time(2)).unwrap_err(),
        Rejection::WrongPermit
    );
    assert!(separate.consume(local, time(2)).is_ok());
    assert_eq!(original.reap(time(12)).unwrap(), Some(Rejection::Expired));
    assert_eq!(original.reservations().buy.quantity.atoms(), 0);
    assert_eq!(separate.reservations().buy.quantity.atoms(), 10);
    original.verify_replay().unwrap();
    separate.verify_replay().unwrap();
}

#[test]
fn authoritative_restatement_imports_a_late_fill_once_and_preserves_its_deduplication() {
    use mm_domain::{SignedQuantity, wide::U256};
    use mm_engine::HistoryExecution;
    let (mut engine, _) = setup();
    let client = handoff(&mut engine, place(Side::Buy, 990, 30), 2).client_id();
    ack(&mut engine, client, 2);
    let stale = reconcile(&mut engine, empty_history(), 2);
    reconnect(&mut engine, 2, 3);
    let late = Fill {
        execution_id: ExecutionId::new(1),
        order: OrderRef::client(client),
        side: Side::Buy,
        price: price(990),
        quantity: qty(3),
        fee: Fee::from_atoms(7),
        fee_currency: currency(),
    };
    let input = Input::Execution(ExecutionEvent::Fill(late));
    let before_hint = begin(&mut engine, 3);
    assert_eq!(
        private(&mut engine, 1, input.clone(), 3),
        EventOutcome::PrivateSessionMismatch
    );
    let empty = evidence(&engine, before_hint, empty_history());
    assert!(matches!(
        private(&mut engine, 2, Input::Restate(Box::new(empty)), 3),
        EventOutcome::Trading(Err(_))
    ));
    assert_eq!(engine.state().position().quantity(), SignedQuantity::ZERO);
    let boundary = begin(&mut engine, 4);
    let mut verified = evidence(
        &engine,
        boundary,
        AccountHistory {
            executions: vec![HistoryExecution {
                execution_id: late.execution_id,
                client_id: client,
                side: late.side,
                price: late.price,
                quantity: late.quantity,
                fee: late.fee,
                fee_currency: late.fee_currency,
            }],
            fundings: vec![],
        },
    );
    verified.position = SignedQuantity::from_atoms(3);
    verified.open_orders[0].cumulative_filled = qty(3);
    let mut unauthenticated = verified.clone();
    unauthenticated.provenance = HistoryProvenance::InternallyValidated;
    assert!(matches!(
        private(&mut engine, 2, Input::Restate(Box::new(unauthenticated)), 4),
        EventOutcome::Trading(Err(_))
    ));
    assert!(
        engine
            .snapshot(time(4))
            .reasons
            .contains(RiskReason::PrivateHistoryGap)
    );
    assert!(matches!(
        private(&mut engine, 2, Input::Restate(Box::new(verified)), 4),
        EventOutcome::Trading(Ok(Outcome::Restated { .. }))
    ));
    assert_eq!(engine.state().position().quantity().atoms(), 3);
    assert_eq!(
        engine.reservations().buy.notional_atoms,
        U256::from_u128(27 * 990)
    );
    let proposal = place(Side::Sell, 1010, 10);
    let permit = engine.authorize(proposal, time(4)).unwrap();
    assert_eq!(
        private(&mut engine, 1, input, 4),
        EventOutcome::PrivateDuplicate
    );
    assert_eq!(
        private(&mut engine, 1, Input::Reconcile(stale), 4),
        EventOutcome::PrivateSessionMismatch
    );
    assert!(engine.consume(permit, time(4)).is_ok());
    assert_eq!(engine.state().position().fees(), late.fee);
    engine.verify_replay().unwrap();
}

#[test]
fn saturated_fact_lane_still_records_expiry_abandon_and_emergency_handoff() {
    use mm_engine::risk::{JournalLimits, Operation, Proposal};
    use mm_engine::{GenerationGate, RequestOutcome};
    use std::sync::Arc;
    let (mut trading, mut limits, _) = settings();
    trading.orders.order_capacity = 2;
    trading.request_capacity = 1;
    trading.first_request_id = u64::MAX - 2;
    limits.max_retained = 2;
    limits.max_per_side = 2;
    limits.requests.emergency = rate(1, 10);
    let gate = Arc::new(GenerationGate::new());
    let mut engine = RiskEngine::new(
        trading,
        limits,
        JournalLimits::new(7, 2, 1, 2),
        Arc::clone(&gate),
    )
    .unwrap();
    activate(&mut engine, &gate);
    let buy = handoff(&mut engine, place(Side::Buy, 990, 30), 2).client_id();
    let sell = handoff(&mut engine, place(Side::Sell, 1010, 20), 2).client_id();
    ack(&mut engine, buy, 2);
    ack(&mut engine, sell, 2);
    let reserved = engine.reservations();
    let expiring = engine.authorize(cancel(buy), time(2)).unwrap();
    assert_eq!(
        engine.observe(RiskEvent::Timer, time(3)),
        Err(Rejection::JournalFull)
    );
    assert_eq!(
        engine.consume(expiring, time(12)).unwrap_err(),
        Rejection::Expired
    );
    assert_eq!(
        engine
            .state()
            .request(mm_domain::RequestId::new(u64::MAX - 2).unwrap())
            .unwrap()
            .outcome,
        RequestOutcome::Moot
    );
    assert_eq!(engine.reservations(), reserved);
    observed(&mut engine, RiskEvent::QueueFault, 12);
    assert_eq!(engine.snapshot(time(12)).emergency_request_ids_remaining, 2);
    let emergency =
        |client_id| Proposal::new(instrument(), Operation::EmergencyCancel { client_id });
    let abandoned = engine.authorize(emergency(buy), time(12)).unwrap();
    engine.abandon(abandoned, time(12)).unwrap();
    assert_eq!(
        engine.evaluate(emergency(sell), time(21)),
        Err(Rejection::RateLimited)
    );
    let handed_off = handoff(&mut engine, emergency(sell), 22)
        .request_id()
        .unwrap();
    assert!(engine.plan_emergency(1, 1, time(22)).proposal.is_none());
    assert_eq!(engine.reservations(), reserved);
    let rooms = engine.snapshot(time(22)).journal_remaining;
    let tokens = engine.snapshot(time(22)).available_tokens;
    assert_eq!(
        engine.evaluate(emergency(buy), time(32)),
        Err(Rejection::RequestIdentity)
    );
    engine.reconstruct(time(22)).unwrap();
    let snapshot = engine.snapshot(time(22));
    assert_eq!(&snapshot.journal_remaining[1..], &rooms[1..]);
    assert_eq!(snapshot.available_tokens, tokens);
    assert_eq!(snapshot.emergency_request_ids_remaining, 0);
    assert!(snapshot.reasons.contains(RiskReason::EmergencyResources));
    assert!(snapshot.reasons.contains(RiskReason::FactJournalFault));
    assert!(snapshot.reasons.contains(RiskReason::QueueFault));
    assert_eq!(
        engine.state().request(handed_off).unwrap().outcome,
        RequestOutcome::Pending
    );
    assert_eq!(
        engine.evaluate(emergency(buy), time(32)),
        Err(Rejection::RequestIdentity)
    );
    reconnect(&mut engine, 2, 22);
    let boundary = begin(&mut engine, 22);
    let mut incomplete = evidence(&engine, boundary, empty_history());
    incomplete.history.declared_executions = 1;
    assert!(matches!(
        private(&mut engine, 2, Input::Restate(Box::new(incomplete)), 22),
        EventOutcome::Trading(Err(_))
    ));
    assert!(
        engine
            .snapshot(time(22))
            .reasons
            .contains(RiskReason::FactJournalFault)
    );
    assert_eq!(
        private(
            &mut engine,
            2,
            Input::Execution(ExecutionEvent::CancelRejected {
                client_id: sell,
                request_id: handed_off,
            }),
            22
        ),
        EventOutcome::Trading(Ok(Outcome::OrderUpdated {
            status: mm_domain::OrderStatus::Open,
            released: false,
        }))
    );
    full_restatement(&mut engine, 2, empty_history(), 22);
    let snapshot = engine.snapshot(time(22));
    assert!(!snapshot.reasons.contains(RiskReason::FactJournalFault));
    assert!(!snapshot.reasons.contains(RiskReason::QueueFault));
    assert_eq!(engine.reservations(), reserved);
    engine.verify_replay().unwrap();
}

#[test]
fn obsolete_lifecycle_messages_cannot_retire_a_pending_permit() {
    let (mut engine, _) = setup();
    let permit = engine
        .authorize(place(Side::Buy, 990, 30), time(2))
        .unwrap();
    let client = engine
        .state()
        .orders()
        .orders()
        .next()
        .unwrap()
        .1
        .client_id();
    assert_eq!(
        private(
            &mut engine,
            9,
            Input::Execution(ExecutionEvent::PlacementRejected { client_id: client }),
            2
        ),
        EventOutcome::PrivateSessionMismatch
    );
    assert_eq!(engine.snapshot(time(2)).outstanding_permits, 1);
    assert_eq!(engine.reservations().buy.quantity.atoms(), 30);
    assert_eq!(
        engine.consume(permit, time(2)).unwrap_err(),
        Rejection::PrivateReconciliation
    );
    assert_eq!(engine.reservations().buy.quantity.atoms(), 0);
    assert_eq!(engine.reap(time(12)).unwrap(), None);
    assert_eq!(engine.snapshot(time(12)).counters.abandoned, 1);
    engine.verify_replay().unwrap();
}

#[test]
fn cancelling_permit_is_bound_to_the_private_transport_epoch() {
    let (mut engine, _) = setup();
    let old = handoff(&mut engine, place(Side::Buy, 990, 30), 2).client_id();
    ack(&mut engine, old, 2);
    let permit = engine.authorize(cancel(old), time(2)).unwrap();
    reconnect(&mut engine, 2, 3);
    assert_eq!(
        engine.consume(permit, time(3)).unwrap_err(),
        Rejection::StateChanged
    );
    assert_eq!(engine.reservations().buy.quantity.atoms(), 30);
    assert!(
        engine
            .state()
            .orders()
            .by_client(old)
            .unwrap()
            .pending_cancel()
            .is_none()
    );
    engine.verify_replay().unwrap();
}
