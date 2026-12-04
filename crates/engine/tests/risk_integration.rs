mod risk_support;

use mm_domain::wide::U256;
use mm_domain::{
    ClientOrderId, ExecutionId, Fee, Funding, FundingId, OrderStatus, ReportedStatus, Side,
    SignedQuantity,
};
use mm_engine::risk::{
    ActionClass, ActivationError, EventOutcome, ExposureMetrics, JournalLimits, PrivateObservation,
    Rejection, RiskEngine, RiskEvent, RiskReason, RiskState,
};
use mm_engine::{
    AccountHistory, ExecutionEvent, ExecutionMode, Fill, FundingEvent, GenerationGate,
    HistoryExecution, HistoryProvenance, Input, OrderRef, Outcome,
};
use risk_support::*;
use std::sync::Arc;

#[test]
fn no_startup_or_venue_bypass() {
    let (mut trading, mut config, journal) = settings();
    let gate = Arc::new(GenerationGate::new());
    let mut sim = RiskEngine::new(trading, config, journal, Arc::clone(&gate)).unwrap();
    let bid = place(Side::Buy, 990, 50);
    assert_eq!(
        sim.authorize(bid, time(0)).unwrap_err(),
        Rejection::Initializing
    );
    let params = match bid.operation {
        mm_engine::risk::Operation::Place { params, .. } => params,
        _ => unreachable!(),
    };
    assert_eq!(
        sim.observe(RiskEvent::Trading(Input::Place(params)), time(0)),
        Err(Rejection::InvalidFact)
    );
    assert_eq!(
        observed(&mut sim, RiskEvent::Activate, 0),
        EventOutcome::RecoveryRefused
    );
    trading.mode = ExecutionMode::Venue;
    let mut venue = RiskEngine::new(trading, config, journal, Arc::clone(&gate)).unwrap();
    assert_eq!(
        venue.authorize(bid, time(0)).unwrap_err(),
        Rejection::VenueUnavailable
    );
    assert_eq!(
        venue
            .authorize(
                cancel(ClientOrderId::new(trading.orders.session, 1)),
                time(0)
            )
            .unwrap_err(),
        Rejection::VenueUnavailable
    );
    config.max_per_side = config.max_retained + 1;
    assert!(matches!(
        RiskEngine::new(trading, config, journal, gate),
        Err(ActivationError::Count)
    ));
}

#[test]
fn exact_limits_and_combined_budget_use_current_reservations() {
    let (mut engine, _) = setup();
    assert_eq!(
        engine.evaluate(place(Side::Buy, 990, 51), time(2)),
        Err(Rejection::OrderQuantity)
    );
    assert_eq!(
        engine.evaluate(place(Side::Sell, 1003, 50), time(2)),
        Err(Rejection::OrderNotional)
    );
    assert_eq!(
        engine.evaluate(place(Side::Buy, 975, 1), time(2)),
        Ok(ActionClass::Placement)
    );
    assert_eq!(
        engine.evaluate(place(Side::Buy, 974, 1), time(2)),
        Err(Rejection::PriceDeviation)
    );
    assert_eq!(
        engine.evaluate(place(Side::Buy, 1_000, 1), time(2)),
        Err(Rejection::Passivity)
    );
    let bid = place(Side::Buy, 990, 50);
    let first = engine.authorize(bid, time(2)).unwrap();
    assert_eq!(engine.reservations().buy.quantity.atoms(), 50);
    assert_eq!(
        engine.authorize(bid, time(2)).unwrap_err(),
        Rejection::PermitPending
    );
    let _ = engine.consume(first, time(2)).unwrap();
    let _ = handoff(&mut engine, bid, 2);
    let _ = handoff(&mut engine, place(Side::Sell, 1002, 50), 2);
    assert_eq!(
        engine.evaluate(place(Side::Buy, 990, 1), time(2)),
        Err(Rejection::Position)
    );
    assert_eq!(
        engine.evaluate(place(Side::Sell, 1002, 11), time(2)),
        Err(Rejection::OutstandingNotional)
    );
    let snapshot = engine.snapshot(time(2));
    assert_eq!(snapshot.metrics.unwrap().worst_long, 100);
    assert_eq!(snapshot.metrics.unwrap().worst_short, -50);
    assert_eq!(snapshot.long_headroom_atoms, Some(0));
    engine.verify_replay().unwrap();
}

#[test]
fn recommendation_claims_do_not_override_risk_limits() {
    use mm_engine::pricing::quote::{QuoteIntent, QuoteProvenance};
    use mm_engine::pricing::repricing::Recommendation;
    use mm_engine::pricing::strategy::StrategyKind;
    use mm_engine::risk::Proposal;
    let (mut engine, _) = setup();
    let mut intent = QuoteIntent {
        side: Side::Buy,
        price: price(974),
        quantity: qty(50),
        provenance: QuoteProvenance {
            instrument: instrument(),
            generation: id(1),
            sequence: id(1),
            book_received_at: time(1),
            created_at: time(2),
            valid_until: time(100),
            strategy: StrategyKind::AvellanedaStoikov,
            config_digest: u64::MAX,
        },
    };
    let recommendation = |intent| {
        Proposal::from_recommendation(instrument(), Recommendation::Place { intent }).unwrap()
    };
    assert_eq!(
        engine
            .authorize(recommendation(intent), time(2))
            .unwrap_err(),
        Rejection::PriceDeviation
    );
    intent.price = price(990);
    intent.quantity = qty(51);
    assert_eq!(
        engine
            .authorize(recommendation(intent), time(2))
            .unwrap_err(),
        Rejection::OrderQuantity
    );
    intent.quantity = qty(50);
    intent.provenance.valid_until = time(3);
    assert_eq!(
        engine.evaluate(recommendation(intent), time(3)),
        Err(Rejection::StaleRecommendation)
    );
    let permit = engine.authorize(recommendation(intent), time(2)).unwrap();
    assert_eq!(
        engine.consume(permit, time(3)).unwrap_err(),
        Rejection::Expired
    );
    assert_eq!(engine.state().orders().retained(), 0);
}

#[test]
fn collateral_is_a_shared_exact_budget_and_is_revalidated_after_observation() {
    let (mut engine, _) = setup();
    let mut collateral = account(1, 2, Some(price(1000)));
    collateral.available_collateral = money(25_010);
    observed(&mut engine, RiskEvent::Account(collateral), 2);
    let permit = engine
        .authorize(place(Side::Buy, 1_000 - 10, 50), time(2))
        .unwrap();
    collateral.observed_at = time(3);
    collateral.available_collateral = money(24_509);
    observed(&mut engine, RiskEvent::Account(collateral), 3);
    assert_eq!(
        engine.consume(permit, time(3)).unwrap_err(),
        Rejection::StateChanged
    );
    assert_eq!(
        engine.evaluate(place(Side::Buy, 990, 50), time(3)),
        Err(Rejection::Collateral)
    );
    collateral.available_collateral = money(25_010);
    observed(&mut engine, RiskEvent::Account(collateral), 3);
    let _ = handoff(&mut engine, place(Side::Buy, 990, 50), 3);
    assert_eq!(
        engine.evaluate(place(Side::Sell, 1_001, 1), time(3)),
        Err(Rejection::Collateral)
    );
    engine.verify_replay().unwrap();
}

#[test]
fn favorable_authoritative_reconciliation_does_not_clear_halt_without_recovery() {
    let (mut engine, _) = setup();
    let pay = FundingEvent {
        id: FundingId::new(1),
        amount: Funding::from_atoms(-12_000),
        currency: currency(),
    };
    let receive = FundingEvent {
        id: FundingId::new(2),
        amount: Funding::from_atoms(13_000),
        currency: currency(),
    };
    fact(&mut engine, Input::Funding(pay), 2).unwrap();
    reconcile(
        &mut engine,
        AccountHistory {
            executions: vec![],
            fundings: vec![pay],
        },
        2,
    );
    assert_eq!(
        engine.evaluate(place(Side::Buy, 990, 10), time(2)),
        Err(Rejection::Halted)
    );
    fact(&mut engine, Input::Funding(receive), 3).unwrap();
    reconcile(
        &mut engine,
        AccountHistory {
            executions: vec![],
            fundings: vec![pay, receive],
        },
        3,
    );
    assert_eq!(engine.snapshot(time(3)).loss.unwrap().marked_session, 1000);
    assert!(
        engine
            .snapshot(time(3))
            .reasons
            .contains(RiskReason::MarkedLoss)
    );
    assert_eq!(
        engine.evaluate(place(Side::Buy, 990, 10), time(3)),
        Err(Rejection::Halted)
    );
}

#[test]
fn operator_halt_and_emergency_remain_available_after_fact_saturation() {
    let (trading, mut risk, _) = settings();
    risk.emergency = mm_engine::risk::EmergencyPolicy::OperatorHalt;
    let journal = JournalLimits::new(5, 1, 1, trading.orders.order_capacity);
    let gate = Arc::new(GenerationGate::new());
    let mut engine = RiskEngine::new(trading, risk, journal, Arc::clone(&gate)).unwrap();
    activate(&mut engine, &gate);
    let order = handoff(&mut engine, place(Side::Buy, 990, 50), 2);
    observed(&mut engine, RiskEvent::Halt, 2);
    observed(&mut engine, RiskEvent::QueueFault, 2);
    let reasons = engine.snapshot(time(2)).reasons;
    assert!(reasons.contains(RiskReason::ManualHalt));
    assert!(reasons.contains(RiskReason::QueueFault));
    assert!(reasons.contains(RiskReason::FactJournalFault));
    let proposal = engine.plan_emergency(0, 1, time(2)).proposal.unwrap();
    assert_eq!(
        handoff(&mut engine, proposal, 2).client_id(),
        order.client_id()
    );
    engine.verify_replay().unwrap();
}

#[test]
fn affected_permit_is_rejected_after_fill_and_failure_limit_is_sticky() {
    let (trading, mut risk, journal) = settings();
    risk.max_execution_failures = std::num::NonZeroU32::MIN;
    let gate = Arc::new(GenerationGate::new());
    let mut engine = RiskEngine::new(trading, risk, journal, Arc::clone(&gate)).unwrap();
    activate(&mut engine, &gate);
    let first = handoff(&mut engine, place(Side::Buy, 990, 30), 2).client_id();
    ack(&mut engine, first, 2);
    let pending = engine
        .authorize(place(Side::Sell, 1010, 30), time(2))
        .unwrap();
    let fill = Fill {
        execution_id: ExecutionId::new(1),
        order: OrderRef::client(first),
        side: Side::Buy,
        price: price(990),
        quantity: qty(3),
        fee: Fee::from_atoms(1),
        fee_currency: currency(),
    };
    fact(&mut engine, Input::Execution(ExecutionEvent::Fill(fill)), 3).unwrap();
    assert_eq!(
        engine.consume(pending, time(3)).unwrap_err(),
        Rejection::StateChanged
    );
    let cancelled = handoff(&mut engine, cancel(first), 3);
    fact(
        &mut engine,
        Input::Execution(ExecutionEvent::CancelTimedOut {
            client_id: first,
            request_id: cancelled.request_id().unwrap(),
        }),
        4,
    )
    .unwrap();
    assert!(
        engine
            .snapshot(time(4))
            .reasons
            .contains(RiskReason::ExecutionFailures)
    );
    assert_eq!(
        observed(&mut engine, RiskEvent::ResetExecutionFailures, 4),
        EventOutcome::RecoveryRefused
    );
    assert_eq!(engine.reservations().buy.quantity.atoms(), 27);
    engine.verify_replay().unwrap();
}

#[test]
fn restatement_keeps_observed_loss_halt_until_explicit_session_recovery() {
    use mm_engine::{RestatementEvidence, RestatementHistory};
    let (mut engine, _) = setup();
    let loss = FundingEvent {
        id: FundingId::new(1),
        amount: Funding::from_atoms(-12_000),
        currency: currency(),
    };
    fact(&mut engine, Input::Funding(loss), 2).unwrap();
    reconcile(
        &mut engine,
        AccountHistory {
            executions: vec![],
            fundings: vec![loss],
        },
        2,
    );
    assert_eq!(engine.snapshot(time(2)).state, RiskState::Halted);
    let EventOutcome::Trading(Ok(Outcome::RecoveryStarted { boundary })) =
        observed(&mut engine, RiskEvent::Trading(Input::BeginRecovery), 3)
    else {
        panic!("recovery not started")
    };
    let evidence = RestatementEvidence {
        boundary,
        session: mm_domain::SessionId::new(7).unwrap(),
        instrument: instrument(),
        currency: currency(),
        position: SignedQuantity::ZERO,
        provenance: HistoryProvenance::SimulatedVenue,
        open_orders: Vec::new(),
        history: RestatementHistory {
            opening_position: SignedQuantity::ZERO,
            declared_executions: 0,
            declared_fundings: 1,
            executions: Vec::new(),
            fundings: vec![loss],
        },
    };
    assert!(matches!(
        fact(&mut engine, Input::Restate(Box::new(evidence)), 3),
        Ok(Outcome::Restated { .. })
    ));
    assert!(
        engine
            .snapshot(time(3))
            .reasons
            .contains(RiskReason::RealizedLoss)
    );
    assert_eq!(
        observed(&mut engine, RiskEvent::RestartLossSession, 3),
        EventOutcome::Observed
    );
    assert_eq!(engine.snapshot(time(3)).state, RiskState::Operational);
    engine.verify_replay().unwrap();
}

#[test]
fn amendment_price_and_quantity_are_independently_reserved() {
    let (mut engine, _) = setup();
    let bid = handoff(&mut engine, place(Side::Buy, 980, 30), 2);
    let client = bid.client_id();
    ack(&mut engine, client, 2);
    assert_eq!(
        engine.evaluate(amend(client, 981, 30), time(2)),
        Ok(ActionClass::AmendIncreasing)
    );
    assert_eq!(
        engine.evaluate(amend(client, 979, 29), time(2)),
        Ok(ActionClass::AmendReducing)
    );
    let amendment = handoff(&mut engine, amend(client, 990, 40), 2);
    assert_eq!(amendment.exchange_id().unwrap().get(), client.counter());
    let request_id = amendment.request_id().unwrap();
    assert_eq!(engine.reservations().buy.quantity.atoms(), 40);
    assert_eq!(
        engine.reservations().buy.notional_atoms,
        U256::from_u128(39_600)
    );
    assert!(matches!(
        engine.evaluate(amend(client, 994, 50), time(2)),
        Err(Rejection::Order(_))
    ));
    fact(
        &mut engine,
        Input::Execution(ExecutionEvent::AmendTimedOut {
            client_id: client,
            request_id,
        }),
        3,
    )
    .unwrap();
    assert_eq!(engine.snapshot(time(3)).state, RiskState::RecoveryRequired);
    let cancel = handoff(&mut engine, cancel(client), 3);
    assert_eq!(
        engine.reservations().buy.notional_atoms,
        U256::from_u128(39_600)
    );
    fact(
        &mut engine,
        Input::Execution(ExecutionEvent::OrderReport {
            client_id: Some(client),
            exchange_id: cancel.exchange_id().unwrap(),
            status: ReportedStatus::Canceled,
            cumulative_filled: qty(31),
        }),
        4,
    )
    .unwrap();
    let order = engine.state().orders().by_client(client).unwrap();
    assert_eq!(order.status(), OrderStatus::Canceled);
    assert_eq!(order.reserved().atoms(), 31);
    assert_eq!(
        engine.reservations().buy.notional_atoms,
        U256::from_u128(30_690)
    );
    engine.verify_replay().unwrap();
}

#[test]
fn cancellation_handoff_waits_for_terminal_evidence_before_replacement() {
    use mm_engine::risk::{Operation, Proposal};
    let (mut engine, gate) = setup();
    let client_id = handoff(&mut engine, place(Side::Buy, 990, 40), 2).client_id();
    ack(&mut engine, client_id, 2);
    let proposal = Proposal::new(instrument(), Operation::CancelForReplacement { client_id });
    let handoff = handoff(&mut engine, proposal, 2);
    assert_eq!(handoff.class(), ActionClass::SequentialCancellation);
    let risk_place = place(Side::Buy, 991, 30);
    let Operation::Place { params, generation } = risk_place.operation else {
        unreachable!()
    };
    let replacement = Proposal::new(
        instrument(),
        Operation::PlaceAfterCancellation {
            generation,
            prior: client_id,
            params,
        },
    );
    assert_eq!(
        engine.evaluate(replacement, time(2)),
        Err(Rejection::ReplacementUnsettled)
    );
    assert_eq!(engine.reservations().buy.quantity.atoms(), 40);
    gate.revoke();
    fact(
        &mut engine,
        Input::Execution(ExecutionEvent::CancelConfirmed {
            client_id,
            request_id: handoff.request_id(),
            cumulative_filled: qty(0),
        }),
        3,
    )
    .unwrap();
    assert_eq!(engine.reservations().buy.quantity.atoms(), 0);
    assert_eq!(
        engine.evaluate(replacement, time(3)),
        Err(Rejection::Generation)
    );
    engine.verify_replay().unwrap();
}

#[test]
fn stale_and_abandoned_permits_release_only_unsent_reservations() {
    let (mut engine, gate) = setup();
    let bid = place(Side::Buy, 990, 40);
    let permit = engine.authorize(bid, time(2)).unwrap();
    assert_eq!(
        engine.consume(permit, time(12)).unwrap_err(),
        Rejection::Expired
    );
    assert_eq!(engine.reservations().buy.quantity.atoms(), 0);
    let permit = engine.authorize(bid, time(12)).unwrap();
    assert_eq!(
        engine
            .consume_for(permit, place(Side::Buy, 990, 41), time(12))
            .unwrap_err(),
        Rejection::ActionMismatch
    );
    let permit = engine.authorize(bid, time(12)).unwrap();
    drop(permit);
    assert_eq!(engine.reap(time(21)), Ok(None));
    assert_eq!(engine.reap(time(22)), Ok(Some(Rejection::Expired)));
    let permit = engine.authorize(bid, time(22)).unwrap();
    gate.revoke();
    assert!(gate.open(id(1)).is_err());
    assert_eq!(
        engine.consume(permit, time(22)).unwrap_err(),
        Rejection::Generation
    );
    gate.open(id(2)).unwrap();
    observed(&mut engine, RiskEvent::Market(market(2, 1, 23)), 23);
    let mut bid = bid;
    let mm_engine::risk::Operation::Place { generation, .. } = &mut bid.operation else {
        unreachable!()
    };
    *generation = id(2);
    let id = handoff(&mut engine, bid, 23).client_id();
    fact(
        &mut engine,
        Input::Execution(ExecutionEvent::PlacementTimedOut { client_id: id }),
        24,
    )
    .unwrap();
    assert_eq!(engine.reap(time(34)), Ok(None));
    assert_eq!(engine.reservations().buy.quantity.atoms(), 40);
    engine.verify_replay().unwrap();
}

#[test]
fn real_state_changes_invalidate_live_permits_and_market_revocation_spares_cancels() {
    let (mut engine, gate) = setup();
    let buy = place(Side::Buy, 990, 40);
    let first = handoff(&mut engine, buy, 2).client_id();
    ack(&mut engine, first, 2);
    let next = engine.authorize(buy, time(2)).unwrap();
    observed(
        &mut engine,
        RiskEvent::Account(account(1, 3, Some(price(1001)))),
        3,
    );
    assert_eq!(
        engine.consume(next, time(3)).unwrap_err(),
        Rejection::StateChanged
    );
    let next = engine.authorize(buy, time(3)).unwrap();
    fact(
        &mut engine,
        Input::PositionObservation(SignedQuantity::from_atoms(1)),
        4,
    )
    .unwrap_err();
    assert_eq!(
        engine.consume(next, time(4)).unwrap_err(),
        Rejection::StateChanged
    );
    let cancel = engine.authorize(cancel(first), time(4)).unwrap();
    observed(&mut engine, RiskEvent::Halt, 5);
    gate.revoke();
    assert!(engine.consume(cancel, time(5)).is_ok());
    engine.verify_replay().unwrap();
}

#[test]
fn only_targeted_recovery_and_fresh_private_evidence_can_resume() {
    let (mut engine, gate) = setup();
    let now = 2;
    let loss = FundingEvent {
        id: FundingId::new(1),
        amount: Funding::from_atoms(-10_001),
        currency: currency(),
    };
    fact(&mut engine, Input::Funding(loss), now).unwrap();
    assert_eq!(
        engine.snapshot(time(now)).state,
        RiskState::RecoveryRequired
    );
    let history = AccountHistory {
        executions: vec![],
        fundings: vec![loss],
    };
    reconcile(&mut engine, history.clone(), now);
    let snapshot = engine.snapshot(time(now));
    assert_eq!(snapshot.state, RiskState::Halted);
    assert_eq!(snapshot.loss.unwrap().drawdown, 10_001);
    observed(&mut engine, RiskEvent::Halt, now);
    reconcile(&mut engine, history.clone(), now);
    observed(&mut engine, RiskEvent::ResetManualHalt, now);
    assert!(
        engine
            .snapshot(time(now))
            .reasons
            .contains(RiskReason::RealizedLoss)
    );
    assert_eq!(
        observed(&mut engine, RiskEvent::RestartLossSession, now),
        EventOutcome::Observed
    );
    observed(
        &mut engine,
        RiskEvent::Private(PrivateObservation {
            session: id(1),
            observed_at: time(3),
            connected: false,
        }),
        3,
    );
    assert_eq!(
        engine.evaluate(place(Side::Buy, 990, 30), time(3)),
        Err(Rejection::PrivateHealth)
    );
    gate.revoke();
    gate.open(id(2)).unwrap();
    observed(&mut engine, RiskEvent::Market(market(2, 1, 4)), 4);
    observed(
        &mut engine,
        RiskEvent::Private(PrivateObservation {
            session: id(2),
            observed_at: time(4),
            connected: true,
        }),
        4,
    );
    observed(
        &mut engine,
        RiskEvent::Account(account(2, 4, Some(price(1000)))),
        4,
    );
    assert!(
        engine
            .snapshot(time(4))
            .reasons
            .contains(RiskReason::PrivateReconciliation)
    );
    assert_eq!(
        observed(
            &mut engine,
            RiskEvent::PrivateFact {
                session: id(1),
                input: Input::Funding(loss)
            },
            4
        ),
        EventOutcome::PrivateDuplicate
    );
    engine.verify_replay().unwrap();
}

#[test]
fn emergency_has_isolated_request_ids_ledger_and_journal() {
    let (mut trading, config, _) = settings();
    let journal = JournalLimits::new(6, 2, 1, trading.orders.order_capacity);
    trading.first_request_id = u64::MAX - journal.emergency_attempts as u64;
    trading.request_capacity = 1;
    let gate = Arc::new(GenerationGate::new());
    let mut engine = RiskEngine::new(trading, config, journal, Arc::clone(&gate)).unwrap();
    activate(&mut engine, &gate);
    let first = handoff(&mut engine, place(Side::Buy, 990, 40), 2).client_id();
    let second = handoff(&mut engine, place(Side::Sell, 1010, 40), 2).client_id();
    assert_eq!(
        engine.evaluate(place(Side::Buy, 990, 1), time(2)),
        Err(Rejection::JournalFull)
    );
    let ordinary = handoff(&mut engine, cancel(first), 2).request_id().unwrap();
    assert_eq!(
        engine.evaluate(cancel(second), time(2)),
        Err(Rejection::RequestIdentity)
    );
    observed(&mut engine, RiskEvent::Timer, 2);
    assert_eq!(
        engine.observe(RiskEvent::Timer, time(2)),
        Err(Rejection::JournalFull)
    );
    let plan = engine.plan_emergency(0, 2, time(2));
    assert_eq!(plan.scanned, 2);
    let emergency = handoff(&mut engine, plan.proposal.unwrap(), 2);
    assert_eq!(emergency.client_id(), second);
    let emergency_id = emergency.request_id().unwrap();
    assert!(emergency_id > ordinary);
    assert_eq!(
        engine.state().request(emergency_id).unwrap().client_id,
        second
    );
    assert_eq!(engine.reservations().sell.quantity.atoms(), 40);
    assert!(engine.plan_emergency(0, 2, time(2)).proposal.is_none());
    engine.verify_replay().unwrap();
}

#[test]
fn external_position_notional_breach_allows_only_non_worsening_passive_reduction() {
    let (mut engine, _) = setup();
    let client_id = handoff(&mut engine, place(Side::Buy, 990, 50), 2).client_id();
    ack(&mut engine, client_id, 2);
    let fill = Fill {
        execution_id: ExecutionId::new(1),
        order: OrderRef::client(client_id),
        side: Side::Buy,
        price: price(990),
        quantity: qty(50),
        fee: Fee::ZERO,
        fee_currency: currency(),
    };
    fact(&mut engine, Input::Execution(ExecutionEvent::Fill(fill)), 2).unwrap();
    assert!(matches!(
        fact(&mut engine, Input::Execution(ExecutionEvent::Fill(fill)), 2),
        Ok(Outcome::DuplicateExecution)
    ));
    reconcile(
        &mut engine,
        AccountHistory {
            executions: vec![HistoryExecution {
                execution_id: fill.execution_id,
                client_id,
                side: fill.side,
                price: fill.price,
                quantity: fill.quantity,
                fee: fill.fee,
                fee_currency: fill.fee_currency,
            }],
            fundings: vec![],
        },
        2,
    );
    observed(
        &mut engine,
        RiskEvent::Account(account(1, 3, Some(price(2201)))),
        3,
    );
    assert_eq!(engine.snapshot(time(3)).state, RiskState::ReduceOnly);
    assert_eq!(
        engine.evaluate(place(Side::Buy, 990, 1), time(3)),
        Err(Rejection::PositionNotional)
    );
    assert_eq!(
        engine.evaluate(place(Side::Sell, 1002, 50), time(3)),
        Ok(ActionClass::PassiveReduction)
    );
    let sell = handoff(&mut engine, place(Side::Sell, 1002, 50), 3);
    assert_eq!(sell.class(), ActionClass::PassiveReduction);
    assert_eq!(
        engine.evaluate(place(Side::Sell, 1002, 1), time(3)),
        Err(Rejection::PositionNotional)
    );
    let extreme = ExposureMetrics::from_reservations(
        SignedQuantity::from_atoms(i128::MIN),
        engine.reservations(),
        price(u64::MAX),
    );
    assert_eq!(extreme, Err(Rejection::Arithmetic));
    engine.verify_replay().unwrap();
}

#[test]
fn independent_rate_budgets_recover_at_exact_boundary_and_reject_old_time() {
    let (trading, mut risk, journal) = settings();
    risk.requests.exposure = rate(1, 10);
    risk.requests.placement = rate(2, 1);
    let gate = Arc::new(GenerationGate::new());
    let mut engine = RiskEngine::new(trading, risk, journal, Arc::clone(&gate)).unwrap();
    activate(&mut engine, &gate);
    let bid = handoff(&mut engine, place(Side::Buy, 990, 40), 2);
    assert_eq!(
        engine.evaluate(place(Side::Sell, 1010, 40), time(11)),
        Err(Rejection::RateLimited)
    );
    assert_eq!(
        engine.evaluate(place(Side::Sell, 1010, 40), time(12)),
        Ok(ActionClass::Placement)
    );
    assert!(engine.evaluate(cancel(bid.client_id()), time(2)).is_ok());
    assert_eq!(
        engine.evaluate(cancel(bid.client_id()), time(1)),
        Err(Rejection::Clock)
    );
    assert_eq!(engine.snapshot(time(u64::MAX)).available_tokens[0], 1);
}

#[test]
fn health_gate_staleness_and_loss_are_validated_without_quote_requests() {
    let (mut engine, _) = setup();
    let permit = engine
        .authorize(place(Side::Buy, 990, 40), time(998))
        .unwrap();
    assert_eq!(
        engine.consume(permit, time(1001)).unwrap_err(),
        Rejection::MarketAge
    );
    assert_eq!(engine.snapshot(time(1001)).state, RiskState::Degraded);
    observed(&mut engine, RiskEvent::Market(market(1, 2, 1002)), 1002);
    observed(
        &mut engine,
        RiskEvent::Private(PrivateObservation {
            session: id(1),
            observed_at: time(1002),
            connected: true,
        }),
        1002,
    );
    let mut bad_mark = account(1, 1002, None);
    bad_mark.provenance = HistoryProvenance::InternallyValidated;
    observed(&mut engine, RiskEvent::Account(bad_mark), 1002);
    assert_eq!(
        engine.evaluate(place(Side::Buy, 990, 40), time(1002)),
        Err(Rejection::Valuation)
    );
    engine.verify_replay().unwrap();
}
