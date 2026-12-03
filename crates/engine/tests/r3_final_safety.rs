//! Lot 04-R3 regression tests: execution authorization, evidence authority
//! and obligation resolution, the strict consistency boundary, the recovery
//! memory budget, funding and deduplication, cancellation availability,
//! amendment inference and replay. Tests named `dN_…` reproduce the defects
//! confirmed on the Lot 04-R2 code (see
//! `docs/deliveries/04-r3-final-safety.md`, section 3, and the raw output in
//! `docs/benchmarks/04-r3-final-safety/reproduction/`).

mod support;

use mm_domain::{
    ClientOrderId, Fee, Funding, FundingId, OrderStatus, ReportedStatus, RequestState, Side,
    SignedQuantity,
};
use mm_engine::{
    AccountHistory, AccountingStatus, AuthorizationDenied, BudgetError, EvidenceBoundary,
    ExecutionEvent, ExecutionMode, FundingEvent, HistoryExecution, HistoryProvenance, Input,
    JournalEntry, JournalError, JournaledState, OrderRef, OrderedExecution, Outcome,
    PlacementBlock, ProcessError, ReconcileError, ReconciliationEvidence, ReconciliationReason,
    RecoveryBudget, RecoveryDemand, RefusalClass, ReportedOrder, RequestError, RequestOutcome,
    RestatementError, RestatementEvidence, RestatementHistory, RestatementResult, TradingConfig,
    TradingState, replay,
};
use support::*;

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

const SIMULATED: HistoryProvenance = HistoryProvenance::SimulatedVenue;
const INTERNAL: HistoryProvenance = HistoryProvenance::InternallyValidated;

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

/// A venue-connected state (the default configuration).
fn venue() -> Harness {
    Harness::with(TradingConfig::new(instrument(), session(), usd()))
}

fn begin(h: &mut Harness) -> EvidenceBoundary {
    match h.run(Input::BeginRecovery) {
        Ok(Outcome::RecoveryStarted { boundary }) => boundary,
        other => panic!("recovery refused: {other:?}"),
    }
}

/// Evidence at the open recovery's recorded boundary.
fn evidence(
    h: &Harness,
    provenance: HistoryProvenance,
    position: i128,
    open_orders: Vec<ReportedOrder>,
    executions: Vec<OrderedExecution>,
    fundings: Vec<FundingEvent>,
) -> RestatementEvidence {
    RestatementEvidence {
        boundary: h.state.recovery().expect("recovery open"),
        session: session(),
        instrument: instrument(),
        currency: usd(),
        provenance,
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

/// Reconciliation evidence collected now.
fn snapshot(
    h: &Harness,
    provenance: HistoryProvenance,
    position: i128,
    open_orders: Vec<ReportedOrder>,
    history: Option<(Vec<OrderedExecution>, Vec<FundingEvent>)>,
) -> Input {
    Input::Reconcile(ReconciliationEvidence {
        venue_sequence: h.state.venue_sequence(),
        provenance,
        position: SignedQuantity::from_atoms(position),
        open_orders,
        history: history.map(|(executions, fundings)| AccountHistory {
            executions: executions.into_iter().map(|o| o.execution).collect(),
            fundings,
        }),
    })
}

fn open_at(h: &Harness, client_id: ClientOrderId, cumulative: u64) -> ReportedOrder {
    let reported = h.reported(client_id);
    ReportedOrder {
        cumulative_filled: qty(cumulative),
        remaining: Some(qty(reported.quantity.atoms() - cumulative)),
        ..reported
    }
}

/// Financial state that a refusal must leave untouched: position, fees,
/// funding, watermark, orders (lifecycle, executions, reservations,
/// execution identities), request ledger and exposure.
fn financial(state: &TradingState) -> String {
    format!(
        "{:?}|{:?}|{:?}|{:?}",
        state.position(),
        state.orders(),
        state.requests(),
        state.exposure()
    )
}

fn required(h: &Harness, reason: ReconciliationReason) -> bool {
    h.state.reconciliation().required().contains(reason)
}

fn settled(h: &mut Harness, side: Side, p: u64, q: u64, exchange: u64, id: u128) -> ClientOrderId {
    let params = if side == Side::Buy {
        buy(p, q)
    } else {
        sell(p, q)
    };
    let order = h.open(params, exchange);
    h.fill(id, order, side, p, q).expect("filled");
    order
}

/// Venue order 1, 2, 3; engine order 1, 3, 2: an ordering divergence.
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
// Reproductions of the confirmed Lot 04-R2 defects
// ---------------------------------------------------------------------------

/// D1: internally validated evidence reopened placement after a
/// restatement. It no longer restates in any mode, and a venue-connected
/// state never authorizes an exposure-increasing action.
#[test]
fn d1_internally_validated_history_never_authorizes_placement() {
    let mut h = Harness::new();
    let a = h.open(buy(100, 1), 1);
    h.fill(1, a, Side::Buy, 100, 1).expect("fill");
    assert!(
        h.run(Input::PositionObservation(SignedQuantity::from_atoms(2)))
            .is_err()
    );
    begin(&mut h);
    let before = financial(&h.state);
    let ev = evidence(
        &h,
        INTERNAL,
        1,
        vec![],
        vec![exec(1, 1, a, Side::Buy, 100, 1, 0)],
        vec![],
    );
    // The dry run qualifies it: it is consistent, only not authoritative.
    assert_eq!(h.state.qualify_restatement(&ev), Ok(()));
    let error = refused(restate(&mut h, ev));
    assert_eq!(error, RestatementError::ProvenanceInsufficient);
    assert_eq!(error.class(), RefusalClass::Inconclusive);
    assert_eq!(financial(&h.state), before);
    assert!(required(&h, ReconciliationReason::PositionDivergence));
    assert!(matches!(
        h.run(Input::Place(buy(100, 1))),
        Err(ProcessError::PlacementBlocked(_))
    ));
    let audit = h.state.last_restatement().expect("audited");
    assert_eq!(audit.evidence_digest, None, "refused before fingerprinting");
}

/// D2: a retained execution absent from an unauthenticated history was
/// classified invalid and its obligation cleared.
#[test]
fn d2_a_retained_fill_absent_from_unauthenticated_history_stays_unresolved() {
    let mut h = Harness::with(small_config(8, 1, 8));
    let a = settled(&mut h, Side::Buy, 100, 1, 1, 1);
    let b = settled(&mut h, Side::Buy, 100, 1, 2, 2);
    assert!(h.state.orders().tombstone(a).is_none(), "a is forgotten");
    // A genuine late execution of a.
    let late = fill_event(3, OrderRef::client(a), Side::Buy, 100, 1, 0);
    assert!(h.event(late).is_err());
    assert!(required(&h, ReconciliationReason::ForgottenOrder));
    let known = vec![
        exec(1, 1, a, Side::Buy, 100, 1, 0),
        exec(2, 2, b, Side::Buy, 100, 1, 0),
    ];
    // Unauthenticated history without it: proves nothing.
    begin(&mut h);
    let ev = evidence(&h, INTERNAL, 2, vec![], known.clone(), vec![]);
    assert_eq!(
        refused(restate(&mut h, ev)),
        RestatementError::ProvenanceInsufficient
    );
    let verified = h.reconcile(snapshot(
        &h,
        INTERNAL,
        2,
        vec![],
        Some((known.clone(), vec![])),
    ));
    assert!(matches!(
        verified,
        Ok(Outcome::Reconciled {
            resolved: 0,
            history_verified: true,
            ..
        })
    ));
    assert!(
        required(&h, ReconciliationReason::ForgottenOrder),
        "absence from unauthenticated history proves nothing"
    );
    assert_eq!(h.state.reconciliation().unresolved().len(), 1);
    // The simulated venue's complete history includes it: resolved by
    // inclusion and accounted for exactly once.
    let mut complete = known;
    complete.push(exec(3, 3, a, Side::Buy, 100, 1, 0));
    let ev = evidence(&h, SIMULATED, 3, vec![], complete, vec![]);
    assert!(matches!(restate(&mut h, ev), Ok(Outcome::Restated { .. })));
    let RestatementResult::Committed(decision) = h.state.last_restatement().expect("audit").result
    else {
        panic!()
    };
    assert_eq!(
        (decision.resolutions.included, decision.resolutions.invalid),
        (1, 0)
    );
    assert_eq!(h.position(), 3);
    assert_eq!(h.state.placement_block(), None);
    assert_eq!(
        h.event(fill_event(3, OrderRef::client(a), Side::Buy, 100, 1, 0)),
        Ok(Outcome::DuplicateExecution)
    );
}

/// D3: evidence relabeled with the current venue sequence under the older
/// recovery identity was accepted after an intervening fact.
#[test]
fn d3_relabeled_evidence_is_refused_and_the_controller_must_rearm() {
    let mut h = Harness::new();
    let a = h.open(buy(100, 10), 1);
    let boundary = begin(&mut h);
    h.fill(1, a, Side::Buy, 100, 1).expect("intervening fact");
    let mut relabeled = evidence(
        &h,
        SIMULATED,
        1,
        vec![open_at(&h, a, 1)],
        vec![exec(1, 1, a, Side::Buy, 100, 1, 0)],
        vec![],
    );
    relabeled.boundary.venue_sequence = h.state.venue_sequence();
    let before = financial(&h.state);
    let error = refused(restate(&mut h, relabeled.clone()));
    assert_eq!(
        error,
        RestatementError::BoundaryInvalidated {
            boundary: boundary.venue_sequence,
            current: boundary.venue_sequence + 1,
        }
    );
    assert_eq!(error.class(), RefusalClass::Stale);
    assert_eq!(financial(&h.state), before);
    assert!(
        !required(&h, ReconciliationReason::AccountingDivergence),
        "stale concludes nothing"
    );
    // Re-armed: the old recovery's evidence is stale; evidence of the new
    // boundary commits.
    let rearmed = begin(&mut h);
    assert_eq!(rearmed.venue_sequence, h.state.venue_sequence());
    assert!(matches!(
        refused(restate(&mut h, relabeled.clone())),
        RestatementError::StaleRecovery { .. }
    ));
    relabeled.boundary = rearmed;
    assert!(matches!(
        restate(&mut h, relabeled),
        Ok(Outcome::Restated { .. })
    ));
}

/// D4: a 300,000-execution history was fingerprinted, sorted, cloned and
/// committed with no operational limit.
#[test]
fn d4_oversized_evidence_is_refused_before_any_processing() {
    let mut h = Harness::new();
    let n: u64 = 300_000;
    let a = h.open(buy(100, n + 1), 1);
    h.confirm_cancel(a, n).expect("canceled with n missing");
    begin(&mut h);
    let executions = (0..n)
        .map(|i| exec(i + 1, u128::from(i) + 1, a, Side::Buy, 100, 1, 0))
        .collect();
    let ev = evidence(&h, SIMULATED, n as i128, vec![], executions, vec![]);
    let before = financial(&h.state);
    let error = refused(restate(&mut h, ev));
    assert_eq!(
        error,
        RestatementError::Budget(BudgetError::Executions {
            demand: n,
            limit: RecoveryBudget::DEFAULT.max_history_executions,
        })
    );
    assert_eq!(error.class(), RefusalClass::ResourceExhaustion);
    assert_eq!(financial(&h.state), before);
    let audit = h.state.last_restatement().expect("audited");
    assert_eq!(
        (audit.evidence_digest, audit.footprint),
        (None, None),
        "neither fingerprinted nor modeled"
    );
    assert!(h.state.recovery().is_some(), "the recovery stays blocked");
    assert!(
        !required(&h, ReconciliationReason::AccountingDivergence),
        "a resource refusal is not a contradiction"
    );
}

/// D5a: a reconciliation history without provenance or boundary resolved
/// a retained fill as invalid and cleared every unbacked obligation.
#[test]
fn d5a_reconciliation_resolves_only_with_current_authoritative_evidence() {
    let mut h = Harness::new();
    let a = h.open(buy(100, 10), 1);
    h.fill(1, a, Side::Buy, 100, 1).expect("fill");
    let stranger = ClientOrderId::from_u128(77);
    assert!(
        h.event(fill_event(
            9,
            OrderRef::client(stranger),
            Side::Buy,
            100,
            1,
            0
        ))
        .is_err()
    );
    assert!(
        h.run(Input::PositionObservation(SignedQuantity::from_atoms(3)))
            .is_err()
    );
    let history = || Some((vec![exec(1, 1, a, Side::Buy, 100, 1, 0)], vec![]));
    // Unauthenticated: verified, nothing resolved.
    let result = h.run(snapshot(
        &h,
        INTERNAL,
        1,
        vec![open_at(&h, a, 1)],
        history(),
    ));
    assert!(matches!(
        result,
        Ok(Outcome::Reconciled {
            resolved: 0,
            history_verified: true,
            ..
        })
    ));
    assert!(required(&h, ReconciliationReason::UnknownOrder));
    assert!(required(&h, ReconciliationReason::PositionDivergence));
    assert_eq!(h.state.accounting_status(), AccountingStatus::Reconciled);
    assert_eq!(h.state.accounting_provenance(), Some(INTERNAL));
    assert!(h.state.authorization().is_err(), "status grants nothing");
    // Authoritative but collected before a later fact: stale, nothing done.
    let stale = snapshot(&h, SIMULATED, 1, vec![open_at(&h, a, 1)], history());
    assert!(
        h.event(ExecutionEvent::AmendTimedOut {
            client_id: a,
            request_id: rid(1)
        })
        .is_err()
    );
    let current = h.state.venue_sequence();
    assert_eq!(
        h.run(stale),
        Err(ProcessError::Reconcile(ReconcileError::StaleEvidence {
            evidence: current - 1,
            current,
        }))
    );
    assert!(required(&h, ReconciliationReason::UnknownOrder));
    // Current and authoritative: each obligation resolved with its reason.
    let result = h.run(snapshot(
        &h,
        SIMULATED,
        1,
        vec![open_at(&h, a, 1)],
        history(),
    ));
    assert!(
        matches!(result, Ok(Outcome::Reconciled { resolved: 2, history_verified: true, remaining }) if remaining.is_empty()),
        "{result:?}"
    );
    assert_eq!(h.state.placement_block(), None);
    assert_eq!(h.state.accounting_provenance(), Some(SIMULATED));
}

/// D5b: a retained funding in another currency (outside a
/// settlement-currency history) was resolved as invalid.
#[test]
fn d5b_unrelated_obligations_survive_a_successful_reconstruction() {
    let mut h = Harness::new();
    let foreign = FundingEvent {
        id: FundingId::new(1),
        amount: Funding::from_atoms(5),
        currency: other_currency(),
    };
    assert!(h.run(Input::Funding(foreign)).is_err());
    assert!(
        h.run(Input::PositionObservation(SignedQuantity::from_atoms(1)))
            .is_err()
    );
    begin(&mut h);
    let ev = evidence(&h, SIMULATED, 0, vec![], vec![], vec![]);
    assert!(matches!(restate(&mut h, ev), Ok(Outcome::Restated { .. })));
    let RestatementResult::Committed(decision) = h.state.last_restatement().expect("audit").result
    else {
        panic!()
    };
    assert_eq!(decision.resolutions.out_of_scope, 1);
    assert!(
        decision
            .resolutions
            .unbacked_reasons
            .contains(ReconciliationReason::PositionDivergence)
    );
    assert!(
        required(&h, ReconciliationReason::CurrencyMismatch),
        "a funding in another currency is outside the history"
    );
    assert!(!required(&h, ReconciliationReason::PositionDivergence));
    assert_eq!(h.state.accounting_status(), AccountingStatus::Restated);
    assert!(matches!(
        h.state.authorization(),
        Err(AuthorizationDenied::Blocked(
            PlacementBlock::ReconciliationRequired(_)
        ))
    ));
}

/// D5c: order evidence of unknown provenance resolved non-financial
/// retained events (an acknowledgement for an order never issued, possibly
/// a live foreign order).
#[test]
fn d5c_non_financial_events_need_authoritative_order_evidence() {
    let mut h = Harness::new();
    assert!(
        h.event(ExecutionEvent::Acknowledged {
            client_id: ClientOrderId::from_u128(55),
            exchange_id: xid(55),
        })
        .is_err()
    );
    assert!(matches!(
        h.run(snapshot(&h, INTERNAL, 0, vec![], None)),
        Ok(Outcome::Reconciled { resolved: 0, .. })
    ));
    assert!(required(&h, ReconciliationReason::UnknownOrder));
    assert!(matches!(
        h.run(snapshot(&h, SIMULATED, 0, vec![], None)),
        Ok(Outcome::Reconciled { resolved: 1, remaining, .. }) if remaining.is_empty()
    ));
}

/// D6 (not a defect): abandoning a recovery never reopens placement while
/// an obligation or derived block remains.
#[test]
fn d6_abandoning_a_recovery_keeps_every_obligation() {
    let (mut h, venue_order) = diverged();
    begin(&mut h);
    // A contradiction (fee differs) raises AccountingDivergence.
    let mut wrong = venue_order.clone();
    wrong[0].execution.fee = Fee::from_atoms(1);
    let ev = evidence(&h, SIMULATED, 1, vec![], wrong, vec![]);
    assert_eq!(
        refused(restate(&mut h, ev)).class(),
        RefusalClass::Contradiction
    );
    h.run(Input::AbandonRecovery).expect("abandoned");
    assert!(required(&h, ReconciliationReason::AccountingDivergence));
    assert!(h.run(Input::Place(buy(100, 1))).is_err());
    // A derived block (missing executions) also survives.
    let mut h = Harness::new();
    let a = h.open(buy(100, 10), 1);
    h.event(report(Some(a), 1, ReportedStatus::Open, 3))
        .expect("missing executions");
    begin(&mut h);
    h.run(Input::AbandonRecovery).expect("abandoned");
    assert!(matches!(
        h.state.placement_block(),
        Some(PlacementBlock::MissingExecutions(1))
    ));
    // With no obligation, a recovery opened and abandoned (for example after
    // a budget refusal) reopens what it alone blocked.
    let mut h = Harness::new();
    begin(&mut h);
    let ev = RestatementEvidence {
        history: RestatementHistory {
            declared_executions: u64::MAX,
            ..evidence(&h, SIMULATED, 0, vec![], vec![], vec![]).history
        },
        ..evidence(&h, SIMULATED, 0, vec![], vec![], vec![])
    };
    assert!(matches!(
        refused(restate(&mut h, ev)),
        RestatementError::Budget(BudgetError::Executions { .. })
    ));
    h.run(Input::AbandonRecovery).expect("abandoned");
    assert_eq!(h.state.placement_block(), None);
}

// ---------------------------------------------------------------------------
// Authorization
// ---------------------------------------------------------------------------

#[test]
fn simulation_recovery_with_simulated_venue_evidence_authorizes_simulated_placement() {
    let (mut h, venue_order) = diverged();
    assert!(
        h.reconcile(snapshot(
            &h,
            SIMULATED,
            1,
            vec![],
            Some((venue_order.clone(), vec![]))
        ))
        .is_err()
    );
    assert!(required(&h, ReconciliationReason::AccountingDivergence));
    begin(&mut h);
    let ev = evidence(&h, SIMULATED, 1, vec![], venue_order, vec![]);
    assert!(matches!(restate(&mut h, ev), Ok(Outcome::Restated { .. })));
    assert_eq!(h.state.accounting_status(), AccountingStatus::Restated);
    assert_eq!(h.state.accounting_provenance(), Some(SIMULATED));
    assert_eq!(h.state.authorization(), Ok(ExecutionMode::Simulation));
    h.place(buy(100, 1));
}

#[test]
fn venue_connected_execution_is_unavailable_whatever_the_evidence() {
    let mut h = venue();
    assert_eq!(h.state.mode(), ExecutionMode::Venue, "the default");
    assert_eq!(
        h.state.authorization(),
        Err(AuthorizationDenied::VenueExecutionUnavailable)
    );
    assert_eq!(
        h.run(Input::Place(buy(100, 1))),
        Err(ProcessError::VenueExecutionUnavailable)
    );
    // A divergence, then a recovery with internally validated evidence.
    assert!(
        h.run(Input::PositionObservation(SignedQuantity::from_atoms(2)))
            .is_err()
    );
    begin(&mut h);
    let internal = evidence(&h, INTERNAL, 0, vec![], vec![], vec![]);
    assert_eq!(
        refused(restate(&mut h, internal)),
        RestatementError::ProvenanceInsufficient
    );
    let simulated = evidence(&h, SIMULATED, 0, vec![], vec![], vec![]);
    let error = refused(restate(&mut h, simulated));
    assert_eq!(error, RestatementError::ProvenanceInadmissible);
    assert_eq!(error.class(), RefusalClass::InvalidEvidence);
    assert!(required(&h, ReconciliationReason::PositionDivergence));
    h.run(Input::AbandonRecovery).expect("abandoned");
    assert!(matches!(
        h.state.authorization(),
        Err(AuthorizationDenied::Blocked(_))
    ));
}

#[test]
fn ordinary_reconciliation_never_authorizes_venue_execution() {
    let mut h = venue();
    // Simulated-venue evidence is inadmissible in a venue session.
    assert_eq!(
        h.run(snapshot(&h, SIMULATED, 0, vec![], Some((vec![], vec![])))),
        Err(ProcessError::Reconcile(
            ReconcileError::ProvenanceInadmissible
        ))
    );
    // Internally validated evidence verifies: the status changes, the
    // authorization does not.
    assert!(matches!(
        h.run(snapshot(&h, INTERNAL, 0, vec![], Some((vec![], vec![])))),
        Ok(Outcome::Reconciled {
            history_verified: true,
            ..
        })
    ));
    assert_eq!(h.state.accounting_status(), AccountingStatus::Reconciled);
    assert_eq!(h.state.placement_block(), None);
    assert_eq!(
        h.state.authorization(),
        Err(AuthorizationDenied::VenueExecutionUnavailable)
    );
    assert_eq!(
        h.run(Input::Place(buy(100, 1))),
        Err(ProcessError::VenueExecutionUnavailable)
    );
}

#[test]
fn accounting_status_changes_without_authorization_changes() {
    let mut h = Harness::new();
    let a = settled(&mut h, Side::Buy, 100, 1, 1, 1);
    assert!(
        h.event(fill_event(
            9,
            OrderRef::client(ClientOrderId::from_u128(66)),
            Side::Buy,
            1,
            1,
            0
        ))
        .is_err()
    );
    let history = || Some((vec![exec(1, 1, a, Side::Buy, 100, 1, 0)], vec![]));
    assert_eq!(h.state.accounting_status(), AccountingStatus::Provisional);
    let denied = h.state.authorization();
    h.run(snapshot(&h, INTERNAL, 1, vec![], history()))
        .expect("verified");
    assert_eq!(h.state.accounting_status(), AccountingStatus::Reconciled);
    assert_eq!(h.state.authorization(), denied, "unchanged by the status");
    // A new funding makes the accounting provisional again; authorization
    // still follows the obligations, not the status.
    h.run(Input::Funding(funding(1, 1))).expect("applied");
    assert_eq!(h.state.accounting_status(), AccountingStatus::Provisional);
    assert_eq!(h.state.authorization(), denied);
    assert!(h.run(Input::Place(buy(100, 1))).is_err());
}

#[test]
fn the_venue_attestation_cannot_be_constructed_and_the_mode_cannot_change() {
    // Compile-time guarantees, exercised by the `compile_fail` doctests of
    // `mm_engine::trading`: `VenueAttestation` has a private field and no
    // constructor; no `Input` and no public method changes the mode. At run
    // time: every input leaves the mode as configured.
    let mut h = venue();
    for input in [
        Input::BeginRecovery,
        Input::AbandonRecovery,
        Input::PositionObservation(SignedQuantity::ZERO),
        Input::Place(buy(1, 1)),
    ] {
        let _ = h.run(input);
        assert_eq!(h.state.mode(), ExecutionMode::Venue);
    }
}

// ---------------------------------------------------------------------------
// Obligations and evidence
// ---------------------------------------------------------------------------

#[test]
fn a_retained_funding_absent_from_unauthenticated_history_stays_unresolved() {
    let mut h = Harness::with(TradingConfig {
        funding_capacity: 1,
        ..config()
    });
    h.run(Input::Funding(funding(2, -5))).expect("applied");
    h.run(Input::Funding(funding(3, 4)))
        .expect("applied, 2 evicted");
    assert!(
        h.run(Input::Funding(funding(1, 9))).is_err(),
        "below the watermark"
    );
    let applied = vec![funding(2, -5), funding(3, 4)];
    begin(&mut h);
    let ev = evidence(&h, INTERNAL, 0, vec![], vec![], applied.clone());
    assert_eq!(
        refused(restate(&mut h, ev)),
        RestatementError::ProvenanceInsufficient
    );
    assert!(required(&h, ReconciliationReason::DeduplicationUncertain));
    // The authoritative history without it proves it invalid.
    let ev = evidence(&h, SIMULATED, 0, vec![], vec![], applied);
    assert!(matches!(restate(&mut h, ev), Ok(Outcome::Restated { .. })));
    let RestatementResult::Committed(decision) = h.state.last_restatement().expect("audit").result
    else {
        panic!()
    };
    assert_eq!(decision.resolutions.invalid, 1);
    assert_eq!(h.state.position().funding().atoms(), -1, "never applied");
}

#[test]
fn matching_and_conflicting_histories_resolve_retained_events_with_their_justification() {
    let mut h = Harness::new();
    let a = h.open(buy(100, 10), 1);
    h.fill(1, a, Side::Buy, 100, 2).expect("fill");
    // Retained: a genuine fill naming only an unbound venue identifier is
    // parked; a copy of fill 1 with another price; an overfill.
    h.event(fill_event(
        5,
        OrderRef::exchange(xid(42)),
        Side::Buy,
        100,
        1,
        0,
    ))
    .expect("parked");
    assert!(
        h.event(fill_event(1, OrderRef::client(a), Side::Buy, 101, 2, 0))
            .is_err()
    );
    assert!(
        h.event(fill_event(8, OrderRef::client(a), Side::Buy, 100, 50, 0))
            .is_err()
    );
    begin(&mut h);
    // The venue says execution 5 is a's, at the payload delivered; 8 never
    // happened; 1 is as applied.
    let history = vec![
        exec(1, 1, a, Side::Buy, 100, 2, 0),
        exec(2, 5, a, Side::Buy, 100, 1, 0),
    ];
    let ev = evidence(&h, SIMULATED, 3, vec![open_at(&h, a, 3)], history, vec![]);
    assert!(matches!(restate(&mut h, ev), Ok(Outcome::Restated { .. })));
    let RestatementResult::Committed(decision) = h.state.last_restatement().expect("audit").result
    else {
        panic!()
    };
    let r = decision.resolutions;
    assert_eq!(
        (r.included, r.invalid, r.out_of_scope, r.unresolved),
        (1, 2, 0, 0)
    );
    assert_eq!(h.state.reconciliation().awaiting_attribution(), 0);
    assert_eq!(h.order(a).filled(), qty(3));
    assert_eq!(h.state.placement_block(), None);
}

#[test]
fn snapshot_evidence_keeps_financial_events_and_lost_events_need_a_complete_history() {
    let mut h = Harness::with(TradingConfig {
        unresolved_capacity: 2,
        ..config()
    });
    let a = h.open(buy(100, 10), 1);
    // A retained financial event and a non-financial one, then a lost fill.
    assert!(
        h.event(report(Some(a), 1, ReportedStatus::Open, 20))
            .is_err()
    );
    assert!(
        h.event(ExecutionEvent::CancelRejected {
            client_id: a,
            request_id: rid(9)
        })
        .is_err()
    );
    assert!(matches!(
        h.event(fill_event(
            7,
            OrderRef::client(ClientOrderId::from_u128(3)),
            Side::Buy,
            1,
            1,
            0
        )),
        Err(ProcessError::Event {
            retained: false,
            ..
        })
    ));
    // Authoritative snapshot: only the non-financial event is settled.
    let result = h.run(snapshot(&h, SIMULATED, 0, vec![open_at(&h, a, 0)], None));
    assert!(matches!(
        result,
        Ok(Outcome::Reconciled {
            resolved: 1,
            history_verified: false,
            ..
        })
    ));
    assert!(required(&h, ReconciliationReason::ContradictoryEvent));
    assert!(required(&h, ReconciliationReason::StorageSaturation));
    assert!(required(&h, ReconciliationReason::UnknownOrder));
    // Unauthoritative complete evidence: nothing.
    assert!(matches!(
        h.run(snapshot(
            &h,
            INTERNAL,
            0,
            vec![open_at(&h, a, 0)],
            Some((vec![], vec![]))
        )),
        Ok(Outcome::Reconciled { resolved: 0, .. })
    ));
    assert!(required(&h, ReconciliationReason::StorageSaturation));
    // Authoritative complete history: everything it covers.
    assert!(matches!(
        h.run(snapshot(&h, SIMULATED, 0, vec![open_at(&h, a, 0)], Some((vec![], vec![])))),
        Ok(Outcome::Reconciled { resolved: 1, remaining, .. }) if remaining.is_empty()
    ));
}

#[test]
fn a_lost_event_in_another_currency_keeps_its_obligations() {
    let mut h = Harness::with(TradingConfig {
        unresolved_capacity: 1,
        ..config()
    });
    // Fill the store, then lose a funding in another currency and a fill.
    assert!(
        h.event(ExecutionEvent::Acknowledged {
            client_id: ClientOrderId::from_u128(5),
            exchange_id: xid(5),
        })
        .is_err()
    );
    assert!(
        h.run(Input::Funding(FundingEvent {
            currency: other_currency(),
            ..funding(1, 3)
        }))
        .is_err()
    );
    assert!(
        h.event(fill_event(
            7,
            OrderRef::client(ClientOrderId::from_u128(3)),
            Side::Buy,
            1,
            1,
            0
        ))
        .is_err()
    );
    assert_eq!(h.state.reconciliation().counters().lost, 2);
    begin(&mut h);
    let ev = evidence(&h, SIMULATED, 0, vec![], vec![], vec![]);
    assert!(matches!(restate(&mut h, ev), Ok(Outcome::Restated { .. })));
    let reconciliation = h.state.reconciliation();
    assert_eq!(
        reconciliation.obligations(ReconciliationReason::CurrencyMismatch),
        (0, 1)
    );
    assert_eq!(
        reconciliation.obligations(ReconciliationReason::StorageSaturation),
        (0, 1),
        "one loss outside the history's scope stays"
    );
    assert_eq!(
        reconciliation.obligations(ReconciliationReason::UnknownOrder),
        (0, 0)
    );
}

// ---------------------------------------------------------------------------
// Consistency boundary
// ---------------------------------------------------------------------------

#[test]
fn matching_recovery_identity_and_all_three_sequences_commit() {
    let (mut h, venue_order) = diverged();
    let boundary = begin(&mut h);
    let ev = evidence(&h, SIMULATED, 1, vec![], venue_order, vec![]);
    assert_eq!(ev.boundary, boundary);
    assert_eq!(boundary.venue_sequence, h.state.venue_sequence());
    assert!(matches!(restate(&mut h, ev), Ok(Outcome::Restated { .. })));
}

#[test]
fn every_venue_fact_invalidates_the_boundary_and_commands_do_not() {
    let facts: [fn(&mut Harness, ClientOrderId) -> Input; 5] = [
        |_, a| {
            Input::Execution(ExecutionEvent::Acknowledged {
                client_id: a,
                exchange_id: xid(1),
            })
        },
        |_, a| Input::Execution(fill_event(9, OrderRef::client(a), Side::Buy, 100, 1, 0)),
        |_, _| Input::Funding(funding(1, 1)),
        |_, _| Input::PositionObservation(SignedQuantity::ZERO),
        |h, _| {
            // A retry of a retained event.
            assert!(
                h.event(ExecutionEvent::CancelRejected {
                    client_id: ClientOrderId::from_u128(8),
                    request_id: rid(8),
                })
                .is_err()
            );
            let id = h.state.reconciliation().unresolved()[0].id;
            Input::Retry { id }
        },
    ];
    for (n, fact) in facts.iter().enumerate() {
        let mut h = Harness::new();
        let a = h.open(buy(100, 10), 1);
        let pre = fact(&mut h, a);
        begin(&mut h);
        let _ = h.run(pre);
        let ev = evidence(&h, SIMULATED, h.position(), vec![], vec![], vec![]);
        assert!(
            matches!(
                refused(restate(&mut h, ev)),
                RestatementError::BoundaryInvalidated { .. }
            ),
            "fact {n}"
        );
    }
    // Commands, reconciliations and refused restatements do not move it.
    let mut h = Harness::new();
    let a = h.open(buy(100, 10), 1);
    let b = h.open(buy(100, 10), 2);
    begin(&mut h);
    let sequence = h.state.venue_sequence();
    h.cancel(a);
    let _ = h.run(snapshot(&h, SIMULATED, 0, vec![], None));
    let stale = RestatementEvidence {
        boundary: EvidenceBoundary {
            venue_sequence: 0,
            ..h.state.recovery().expect("open")
        },
        ..evidence(&h, SIMULATED, 0, vec![], vec![], vec![])
    };
    assert!(restate(&mut h, stale).is_err());
    assert!(h.run(Input::Place(buy(1, 1))).is_err());
    assert_eq!(h.state.venue_sequence(), sequence);
    let ev = evidence(
        &h,
        SIMULATED,
        0,
        vec![open_at(&h, a, 0), open_at(&h, b, 0)],
        vec![],
        vec![],
    );
    assert!(matches!(restate(&mut h, ev), Ok(Outcome::Restated { .. })));
}

#[test]
fn pending_cancellations_and_request_records_survive_restatement() {
    let mut h = Harness::new();
    let a = h.open(buy(100, 10), 1);
    let b = h.open(buy(100, 10), 2);
    let c = h.open(buy(100, 10), 3);
    let before_recovery = h.cancel(a);
    begin(&mut h);
    let during = h.cancel(b);
    let ledger = format!("{:?}", h.state.requests());
    let ev = evidence(
        &h,
        SIMULATED,
        0,
        vec![open_at(&h, a, 0), open_at(&h, b, 0), open_at(&h, c, 0)],
        vec![],
        vec![],
    );
    assert!(matches!(restate(&mut h, ev), Ok(Outcome::Restated { .. })));
    for (order, request) in [(a, before_recovery), (b, during)] {
        let pending = h.order(order).pending_cancel().expect("preserved");
        assert_eq!(
            (pending.request, pending.state),
            (request, RequestState::Sent)
        );
    }
    assert_eq!(format!("{:?}", h.state.requests()), ledger, "untouched");
    // Their answers still correlate.
    h.event(ExecutionEvent::CancelConfirmed {
        client_id: b,
        request_id: Some(during),
        cumulative_filled: qty(0),
    })
    .expect("confirmed");
    assert_eq!(
        h.state.requests().get(during).map(|r| r.outcome),
        Some(RequestOutcome::Accepted)
    );
}

// ---------------------------------------------------------------------------
// Recovery memory budget
// ---------------------------------------------------------------------------

/// A state whose budget admits exactly 3 executions, 2 fundings and 2 open
/// orders, and byte limits equal to the footprint of the evidence `full`
/// builds.
fn budget_fixture(
    adjust: impl Fn(&mut RecoveryBudget, &mm_engine::RecoveryFootprint),
) -> (Harness, RestatementEvidence) {
    let mut probe = Harness::new();
    let (ev, footprint) = full_evidence(&mut probe);
    let mut budget = RecoveryBudget {
        max_history_executions: 3,
        max_history_fundings: 2,
        max_open_orders: 2,
        max_qualification_bytes: footprint.qualification_bytes,
        max_candidate_bytes: footprint.candidate_bytes,
        max_working_bytes: footprint.working_bytes,
    };
    adjust(&mut budget, &footprint);
    let mut h = Harness::with(TradingConfig {
        recovery: budget,
        ..config()
    });
    let (ev2, _) = full_evidence(&mut h);
    assert_eq!(ev.history, ev2.history);
    (h, ev2)
}

/// Two open orders, three executions, two fundings, at the boundary; the
/// vectors are sized exactly (capacity = length).
fn full_evidence(h: &mut Harness) -> (RestatementEvidence, mm_engine::RecoveryFootprint) {
    let a = h.open(buy(100, 10), 1);
    let b = h.open(sell(110, 10), 2);
    begin(h);
    let mut executions = Vec::with_capacity(3);
    executions.extend([
        exec(1, 1, a, Side::Buy, 100, 1, 0),
        exec(2, 2, a, Side::Buy, 100, 1, 0),
        exec(3, 3, b, Side::Sell, 110, 1, 0),
    ]);
    let mut fundings = Vec::with_capacity(2);
    fundings.extend([funding(1, 1), funding(2, 2)]);
    let mut open = Vec::with_capacity(2);
    open.extend([open_at(h, a, 2), open_at(h, b, 1)]);
    let ev = evidence(h, SIMULATED, 1, open, executions, fundings);
    let demand =
        RecoveryDemand::restatement(&ev, h.state.orders().capacity(), h.state.heap_bytes());
    let footprint = demand.footprint().expect("fits");
    (ev, footprint)
}

#[test]
fn evidence_exactly_at_every_limit_is_admitted() {
    let (mut h, ev) = budget_fixture(|_, _| {});
    let heap = h.state.heap_bytes();
    let result = restate(&mut h, ev);
    assert!(matches!(result, Ok(Outcome::Restated { .. })), "{result:?}");
    let audit = h.state.last_restatement().expect("audit");
    assert!(audit.footprint.is_some() && audit.evidence_digest.is_some());
    assert_eq!(h.state.heap_bytes(), heap, "preallocated capacities kept");
}

#[test]
fn one_entry_or_byte_beyond_each_limit_is_refused_without_effect() {
    type Adjust = fn(&mut RecoveryBudget, &mm_engine::RecoveryFootprint);
    type Expected = fn(&BudgetError) -> bool;
    let cases: [(Adjust, Expected); 6] = [
        (
            |b, _| b.max_history_executions = 2,
            |e| {
                matches!(
                    e,
                    BudgetError::Executions {
                        demand: 3,
                        limit: 2
                    }
                )
            },
        ),
        (
            |b, _| b.max_history_fundings = 1,
            |e| {
                matches!(
                    e,
                    BudgetError::Fundings {
                        demand: 2,
                        limit: 1
                    }
                )
            },
        ),
        (
            |b, _| b.max_open_orders = 1,
            |e| {
                matches!(
                    e,
                    BudgetError::OpenOrders {
                        demand: 2,
                        limit: 1
                    }
                )
            },
        ),
        (
            |b, f| b.max_qualification_bytes = f.qualification_bytes - 1,
            |e| matches!(e, BudgetError::QualificationMemory { .. }),
        ),
        (
            |b, f| b.max_candidate_bytes = f.candidate_bytes - 1,
            |e| matches!(e, BudgetError::CandidateMemory { .. }),
        ),
        // Combined: each part fits, the sum does not.
        (
            |b, f| b.max_working_bytes = f.working_bytes - 1,
            |e| matches!(e, BudgetError::WorkingMemory { .. }),
        ),
    ];
    for (n, (adjust, expected)) in cases.into_iter().enumerate() {
        let (mut h, ev) = budget_fixture(adjust);
        let before = financial(&h.state);
        let error = refused(restate(&mut h, ev));
        let RestatementError::Budget(budget) = error else {
            panic!("case {n}: {error:?}")
        };
        assert!(expected(&budget), "case {n}: {budget:?}");
        assert_eq!(financial(&h.state), before, "case {n}");
        assert!(h.state.recovery().is_some(), "case {n}: still blocked");
    }
}

#[test]
fn budget_arithmetic_overflow_is_a_refusal_never_a_wrap() {
    let demand = RecoveryDemand {
        work: mm_engine::RecoveryWork::Restatement,
        executions: 1,
        fundings: 0,
        open_orders: 0,
        execution_slots: u64::MAX / 2,
        funding_slots: 0,
        open_order_slots: 0,
        order_capacity: 1,
        state_heap_bytes: 0,
    };
    assert_eq!(demand.footprint(), None);
    let unlimited = RecoveryBudget {
        max_history_executions: u64::MAX,
        max_history_fundings: u64::MAX,
        max_open_orders: u64::MAX,
        max_qualification_bytes: u64::MAX,
        max_candidate_bytes: u64::MAX,
        max_working_bytes: u64::MAX,
    };
    assert_eq!(unlimited.admit(&demand), Err(BudgetError::Overflow));
    // Sums overflow too: every part fits u64, the total does not.
    let sum = RecoveryDemand {
        execution_slots: 0,
        state_heap_bytes: u64::MAX - 1_000,
        executions: u64::MAX / 1_000,
        ..demand
    };
    assert_eq!(unlimited.admit(&sum), Err(BudgetError::Overflow));
    // A zero limit is a configuration error.
    assert!(
        TradingState::new(TradingConfig {
            recovery: RecoveryBudget {
                max_working_bytes: 0,
                ..RecoveryBudget::DEFAULT
            },
            ..config()
        })
        .is_err()
    );
}

#[test]
fn a_declared_count_beyond_the_budget_is_refused_before_the_lists_are_read() {
    let mut h = Harness::new();
    begin(&mut h);
    let mut ev = evidence(&h, SIMULATED, 0, vec![], vec![], vec![]);
    ev.history.declared_fundings = RecoveryBudget::DEFAULT.max_history_fundings + 1;
    assert!(matches!(
        refused(restate(&mut h, ev)),
        RestatementError::Budget(BudgetError::Fundings { .. })
    ));
}

#[test]
fn reconciliation_histories_are_bounded_by_the_same_budget() {
    let mut h = Harness::with(TradingConfig {
        recovery: RecoveryBudget {
            max_history_executions: 1,
            ..RecoveryBudget::DEFAULT
        },
        ..config()
    });
    let a = h.open(buy(100, 10), 1);
    let two = vec![
        exec(1, 1, a, Side::Buy, 100, 1, 0),
        exec(2, 2, a, Side::Buy, 100, 1, 0),
    ];
    assert_eq!(
        h.run(snapshot(
            &h,
            SIMULATED,
            0,
            vec![open_at(&h, a, 0)],
            Some((two, vec![]))
        )),
        Err(ProcessError::Reconcile(ReconcileError::Budget(
            BudgetError::Executions {
                demand: 2,
                limit: 1
            }
        )))
    );
    assert!(
        h.state.reconciliation().required().is_empty(),
        "nothing raised"
    );
}

#[test]
fn journal_admission_checks_record_memory_before_appending_or_processing() {
    let config = config();
    // Room for a few small records but not for a large restatement.
    let mut writer = JournaledState::with_memory_limit(config, 64, 4_096).expect("valid");
    let a = match writer.submit(Input::Place(buy(100, 10))).expect("room") {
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
    let h = Harness {
        state: writer.state.clone(),
    };
    let executions = (0..100).map(|i| exec(i + 1, u128::from(i) + 1, a, Side::Buy, 100, 1, 0));
    let ev = evidence(&h, SIMULATED, 100, vec![], executions.collect(), vec![]);
    let needed = Input::Restate(Box::new(ev.clone())).owned_bytes();
    let before = writer.state.clone();
    let records = writer.journal.records().len();
    assert!(matches!(
        writer.submit(Input::Restate(Box::new(ev))),
        Err(JournalError::MemoryBudget { needed: n, .. }) if n > needed
    ));
    assert!(writer.state == before, "not processed");
    assert_eq!(writer.journal.records().len(), records, "nothing appended");
    // A cancellation owns no heap: still admitted.
    assert!(matches!(
        writer.submit(Input::Cancel { client_id: a }).expect("room"),
        Ok(Outcome::CancelRequested { .. })
    ));
    assert!(writer.journal.owned_bytes() <= writer.journal.memory_limit());
}

// ---------------------------------------------------------------------------
// Funding watermark and deduplication
// ---------------------------------------------------------------------------

#[test]
fn the_funding_watermark_is_monotonic_across_recovery_refusal_and_replay() {
    let config = TradingConfig {
        funding_capacity: 2,
        ..config()
    };
    let mut writer = JournaledState::new(config, 256).expect("valid");
    let submit = |writer: &mut JournaledState, input: Input| writer.submit(input).expect("room");
    for id in 1..=5 {
        submit(&mut writer, Input::Funding(funding(id, id as i128))).expect("applied");
    }
    let watermark = |w: &JournaledState| w.state.position().funding_watermark();
    assert_eq!(watermark(&writer), Some(FundingId::new(3)));
    let all: Vec<FundingEvent> = (1..=5).map(|id| funding(id, id as i128)).collect();
    let boundary = |w: &JournaledState| w.state.recovery().expect("open");
    let build = |w: &JournaledState, fundings: Vec<FundingEvent>| RestatementEvidence {
        boundary: boundary(w),
        ..evidence(
            &Harness {
                state: w.state.clone(),
            },
            SIMULATED,
            0,
            vec![],
            vec![],
            fundings,
        )
    };
    submit(&mut writer, Input::BeginRecovery).expect("open");
    // Refused (a remembered funding with another amount): unchanged.
    let mut wrong = all.clone();
    wrong[4].amount = Funding::from_atoms(50);
    assert!(
        {
            let input = Input::Restate(Box::new(build(&writer, wrong)));
            submit(&mut writer, input)
        }
        .is_err()
    );
    assert_eq!(watermark(&writer), Some(FundingId::new(3)));
    // Committed twice: never below.
    for _ in 0..2 {
        assert!(
            {
                let input = Input::Restate(Box::new(build(&writer, all.clone())));
                submit(&mut writer, input)
            }
            .is_ok()
        );
        assert!(watermark(&writer) >= Some(FundingId::new(3)));
        submit(&mut writer, Input::BeginRecovery).expect("open");
    }
    let audit = *writer.state.last_restatement().expect("audit");
    assert!(audit.after.funding_watermark >= audit.before.funding_watermark);
    // An evicted identity below the watermark is never a duplicate.
    assert!(matches!(
        submit(&mut writer, Input::Funding(funding(1, 1))),
        Err(ProcessError::Event {
            reason: ReconciliationReason::DeduplicationUncertain,
            ..
        })
    ));
    assert_eq!(
        writer.state.position().funding().atoms(),
        15,
        "exactly once"
    );
    let (replayed, _) =
        replay(*writer.journal.config(), writer.journal.records()).expect("replays");
    assert_eq!(replayed.position().funding_watermark(), watermark(&writer));
    assert!(replayed == writer.state);
}

#[test]
fn historical_funding_below_the_watermark_is_recovered_exactly_once() {
    let mut h = Harness::with(TradingConfig {
        funding_capacity: 1,
        ..config()
    });
    h.run(Input::Funding(funding(2, 20))).expect("applied");
    h.run(Input::Funding(funding(3, 30)))
        .expect("applied, watermark 2");
    // Funding 1 was never delivered; the venue settled it.
    begin(&mut h);
    let ev = evidence(
        &h,
        SIMULATED,
        0,
        vec![],
        vec![],
        vec![funding(1, 10), funding(2, 20), funding(3, 30)],
    );
    assert!(matches!(restate(&mut h, ev), Ok(Outcome::Restated { .. })));
    assert_eq!(h.state.position().funding().atoms(), 60);
    assert_eq!(h.state.position().fundings_applied(), 3);
    // A late delivery of 1 (evicted again by the rebuild) cannot be proven
    // new or duplicate: refused, never applied a second time.
    assert!(h.run(Input::Funding(funding(1, 10))).is_err());
    assert_eq!(h.state.position().funding().atoms(), 60);
    assert!(required(&h, ReconciliationReason::DeduplicationUncertain));
}

#[test]
fn missing_and_conflicting_funding_identities_are_contradictions() {
    let mut h = Harness::new();
    h.run(Input::Funding(funding(1, 5))).expect("applied");
    begin(&mut h);
    let before = financial(&h.state);
    let missing = evidence(&h, SIMULATED, 0, vec![], vec![], vec![funding(2, 5)]);
    assert_eq!(
        refused(restate(&mut h, missing)),
        RestatementError::LocalFundingMissing(FundingId::new(1))
    );
    let conflicting = evidence(&h, SIMULATED, 0, vec![], vec![], vec![funding(1, 6)]);
    assert_eq!(
        refused(restate(&mut h, conflicting)),
        RestatementError::FundingAmount(FundingId::new(1))
    );
    assert_eq!(financial(&h.state), before);
    assert!(required(&h, ReconciliationReason::AccountingDivergence));
}

// ---------------------------------------------------------------------------
// Cancellation availability
// ---------------------------------------------------------------------------

#[test]
fn cancellation_stays_available_under_recovery_refusals_and_divergence() {
    let (mut h, venue_order) = diverged();
    let a = h.open(buy(100, 10), 9);
    let b = h.open(buy(100, 10), 10);
    let c = h.open(buy(100, 10), 11);
    let d = h.open(buy(100, 10), 12);
    // Accounting divergence.
    assert!(
        h.reconcile(snapshot(
            &h,
            SIMULATED,
            1,
            vec![],
            Some((venue_order.clone(), vec![]))
        ))
        .is_err()
    );
    h.cancel(a);
    // Recovery in progress; a refusal for missing authority.
    begin(&mut h);
    let internal = evidence(&h, INTERNAL, 1, vec![], venue_order.clone(), vec![]);
    assert!(restate(&mut h, internal).is_err());
    h.cancel(b);
    // A budget refusal.
    let mut oversized = evidence(&h, SIMULATED, 1, vec![], venue_order.clone(), vec![]);
    oversized.history.declared_executions = u64::MAX;
    assert!(restate(&mut h, oversized).is_err());
    h.cancel(c);
    // A contradiction (failed restatement).
    let mut wrong = venue_order;
    wrong[0].execution.fee = Fee::from_atoms(3);
    let contradicted = evidence(&h, SIMULATED, 1, vec![], wrong, vec![]);
    assert!(restate(&mut h, contradicted).is_err());
    h.cancel(d);
    assert!(h.state.placement_block().is_some());
    for order in [a, b, c, d] {
        assert!(h.order(order).pending_cancel().is_some());
    }
}

#[test]
fn cancellation_needs_no_authorization_in_a_venue_session() {
    let mut h = venue();
    // No order can exist in a venue session of this build; the request is
    // refused for the order, never for authorization.
    assert_eq!(
        h.run(Input::Cancel {
            client_id: ClientOrderId::from_u128(1)
        }),
        Err(ProcessError::Request(RequestError::UnknownOrder))
    );
}

#[test]
fn journal_saturation_refuses_every_input_including_cancellations() {
    let mut writer = JournaledState::new(config(), 3).expect("valid");
    let a = match writer.submit(Input::Place(buy(100, 10))).expect("room") {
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
        .submit(Input::Funding(funding(1, 1)))
        .expect("room")
        .expect("applied");
    // Write-ahead is never bypassed: the documented Lot 07/08 contract
    // requires a durable journal reserve and an independent emergency path.
    assert_eq!(
        writer.submit(Input::Cancel { client_id: a }),
        Err(JournalError::Full)
    );
    let order = writer.state.orders().by_client(a).expect("retained");
    assert!(order.pending_cancel().is_none(), "not processed");
}

// ---------------------------------------------------------------------------
// Amendment inference audit
// ---------------------------------------------------------------------------

#[test]
fn amendment_inference_never_exceeds_the_evidence() {
    // Partial fill within the old quantity, then a delayed acceptance: only
    // the answer establishes price and quantity.
    let mut h = Harness::new();
    let a = h.open(buy(100, 10), 1);
    let request = h.amend(a, 102, 14);
    h.fill(1, a, Side::Buy, 100, 4)
        .expect("within the old quantity");
    assert_eq!(
        (h.order(a).price(), h.order(a).quantity()),
        (price(100), qty(10))
    );
    assert_eq!(
        h.state.exposure().reserved_buy.atoms(),
        10,
        "max(10, 14) − 4"
    );
    h.event(ExecutionEvent::AmendAccepted {
        client_id: a,
        request_id: request,
    })
    .expect("delayed acceptance");
    assert_eq!(
        (h.order(a).price(), h.order(a).quantity()),
        (price(102), qty(14))
    );

    // A delayed rejection after partial fills within the old quantity.
    let b = h.open(buy(100, 10), 2);
    let request = h.amend(b, 100, 14);
    h.fill(2, b, Side::Buy, 100, 3).expect("fill");
    h.event(ExecutionEvent::AmendRejected {
        client_id: b,
        request_id: request,
    })
    .expect("rejected");
    assert_eq!(h.order(b).quantity(), qty(10));
    assert_eq!(h.state.exposure().reserved_buy.atoms(), 10 + 7);

    // Cancellation during an amendment: the cancel confirmation ends the
    // order; a later amendment answer is stale (Moot).
    let c = h.open(buy(100, 10), 3);
    let amend = h.amend(c, 100, 12);
    let cancel = h.cancel(c);
    h.event(ExecutionEvent::CancelConfirmed {
        client_id: c,
        request_id: Some(cancel),
        cumulative_filled: qty(0),
    })
    .expect("canceled");
    assert_eq!(
        h.state.requests().get(amend).map(|r| r.outcome),
        Some(RequestOutcome::Moot)
    );
    assert_eq!(
        h.event(ExecutionEvent::AmendAccepted {
            client_id: c,
            request_id: amend
        }),
        Ok(Outcome::Unchanged(mm_domain::NoChange::Stale))
    );

    // Restatement of a previously amended order (accepted earlier) and of a
    // terminal order whose amended quantity was evidenced.
    let d = h.open(sell(200, 5), 4);
    let request = h.amend(d, 201, 8);
    h.fill(3, d, Side::Sell, 200, 8)
        .expect("terminal at the amended quantity");
    assert_eq!(
        h.state.requests().get(request).map(|r| r.outcome),
        Some(RequestOutcome::Evidenced)
    );
    let tombstone = *h.state.orders().tombstone(d).expect("settled");
    assert_eq!((tombstone.quantity, tombstone.price), (qty(8), price(200)));
    begin(&mut h);
    let ev = evidence(
        &h,
        SIMULATED,
        4 + 3 - 8,
        vec![open_at(&h, a, 4), open_at(&h, b, 3)],
        vec![
            exec(1, 1, a, Side::Buy, 100, 4, 0),
            exec(2, 2, b, Side::Buy, 100, 3, 0),
            exec(3, 3, d, Side::Sell, 200, 8, 0),
        ],
        vec![],
    );
    assert!(matches!(restate(&mut h, ev), Ok(Outcome::Restated { .. })));
    assert_eq!(
        (h.order(a).price(), h.order(a).quantity()),
        (price(102), qty(14))
    );
    assert_eq!(h.status(a), OrderStatus::PartiallyFilled);
}

#[test]
fn an_amendment_answer_after_ledger_eviction_still_correlates_while_pending() {
    let mut h = Harness::with(TradingConfig {
        request_capacity: 1,
        ..config()
    });
    let a = h.open(buy(100, 10), 1);
    let b = h.open(buy(100, 10), 2);
    let amend = h.amend(a, 100, 12);
    h.cancel(b);
    assert!(h.state.requests().get(amend).is_none(), "evicted");
    h.event(ExecutionEvent::AmendAccepted {
        client_id: a,
        request_id: amend,
    })
    .expect("correlated through the order's pending identity");
    assert_eq!(h.order(a).quantity(), qty(12));
}

// ---------------------------------------------------------------------------
// Deterministic replay across recovery and refusal sequences
// ---------------------------------------------------------------------------

#[test]
fn replay_reproduces_every_recovery_decision_and_refusal() {
    let mut writer = JournaledState::new(config(), 512).expect("valid");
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
    let venue_order = vec![
        exec(1, 1, clients[0].0, Side::Buy, 100, 1, 0),
        exec(2, 3, clients[2].0, Side::Buy, 200, 1, 0),
        exec(3, 2, clients[1].0, Side::Sell, 150, 1, 0),
    ];
    let at = |w: &JournaledState, provenance, executions: Vec<OrderedExecution>| {
        let h = Harness {
            state: w.state.clone(),
        };
        evidence(&h, provenance, 1, vec![], executions, vec![])
    };
    let history = |w: &JournaledState, provenance| {
        let h = Harness {
            state: w.state.clone(),
        };
        snapshot(
            &h,
            provenance,
            1,
            vec![],
            Some((venue_order.clone(), vec![])),
        )
    };
    // Reconciliations: unauthoritative failure, authoritative failure.
    assert!(
        {
            let input = history(&writer, INTERNAL);
            submit(&mut writer, input)
        }
        .is_err()
    );
    assert!(
        {
            let input = history(&writer, SIMULATED);
            submit(&mut writer, input)
        }
        .is_err()
    );
    submit(&mut writer, Input::BeginRecovery).expect("open");
    // Refusals of every admission class, then a contradiction.
    let internal = at(&writer, INTERNAL, venue_order.clone());
    assert!(submit(&mut writer, Input::Restate(Box::new(internal))).is_err());
    let mut oversized = at(&writer, SIMULATED, venue_order.clone());
    oversized.history.declared_executions = u64::MAX;
    assert!(submit(&mut writer, Input::Restate(Box::new(oversized))).is_err());
    let stale = at(&writer, SIMULATED, venue_order.clone());
    submit(
        &mut writer,
        Input::PositionObservation(SignedQuantity::from_atoms(1)),
    )
    .expect("ok");
    let mut relabeled = stale.clone();
    relabeled.boundary.venue_sequence = writer.state.venue_sequence();
    assert!(submit(&mut writer, Input::Restate(Box::new(stale))).is_err());
    assert!(submit(&mut writer, Input::Restate(Box::new(relabeled))).is_err());
    submit(&mut writer, Input::BeginRecovery).expect("re-armed");
    let mut wrong = venue_order.clone();
    wrong[1].execution.fee = Fee::from_atoms(4);
    assert!(
        {
            let input = Input::Restate(Box::new(at(&writer, SIMULATED, wrong)));
            submit(&mut writer, input)
        }
        .is_err()
    );
    // Commit, then an idempotent second recovery.
    assert!(
        {
            let input = Input::Restate(Box::new(at(&writer, SIMULATED, venue_order.clone())));
            submit(&mut writer, input)
        }
        .is_ok()
    );
    submit(&mut writer, Input::BeginRecovery).expect("open");
    assert!(
        {
            let input = Input::Restate(Box::new(at(&writer, SIMULATED, venue_order.clone())));
            submit(&mut writer, input)
        }
        .is_ok()
    );
    assert!(
        {
            let input = history(&writer, SIMULATED);
            submit(&mut writer, input)
        }
        .is_ok()
    );
    let audits = writer
        .journal
        .records()
        .iter()
        .filter(|r| matches!(r.entry, JournalEntry::RestatementAudit(_)))
        .count();
    assert_eq!(audits, 7);
    let counters = writer.state.restatement_counters();
    assert_eq!(
        (
            counters.refused_inconclusive,
            counters.refused_resource,
            counters.refused_stale,
            counters.refused_contradiction,
            counters.committed
        ),
        (1, 1, 2, 1, 2)
    );
    let (state, replayed) =
        replay(*writer.journal.config(), writer.journal.records()).expect("replays");
    assert!(state == writer.state, "identical state");
    assert_eq!(replayed, results, "identical outcomes");
    assert_eq!(state.authorization(), writer.state.authorization());
    assert_eq!(state.accounting_provenance(), Some(SIMULATED));
    assert_eq!(state.last_restatement(), writer.state.last_restatement());
}

#[test]
fn the_budget_counts_allocated_capacity_not_length() {
    let mut h = Harness::with(TradingConfig {
        recovery: RecoveryBudget {
            max_working_bytes: 8 << 20,
            ..RecoveryBudget::DEFAULT
        },
        ..config()
    });
    begin(&mut h);
    let mut ev = evidence(&h, SIMULATED, 0, vec![], vec![], vec![]);
    // An empty list holding room for 100,000 executions (9.6 MB).
    ev.history.executions = Vec::with_capacity(100_000);
    let demand =
        RecoveryDemand::restatement(&ev, h.state.orders().capacity(), h.state.heap_bytes());
    assert_eq!(demand.execution_slots, 100_000);
    assert!(matches!(
        refused(restate(&mut h, ev)),
        RestatementError::Budget(BudgetError::WorkingMemory { .. })
    ));
}

#[test]
fn the_watermark_survives_a_rebuild_that_would_lower_it() {
    // Capacity 1; funding 5 delivered before 3: 3 evicts 5 (watermark 5).
    let mut h = Harness::with(TradingConfig {
        funding_capacity: 1,
        ..config()
    });
    h.run(Input::Funding(funding(5, 50))).expect("applied");
    h.run(Input::Funding(funding(3, 30))).expect("applied");
    assert_eq!(
        h.state.position().funding_watermark(),
        Some(FundingId::new(5))
    );
    // Rebuilt in identifier order the ledger would evict 3 only.
    begin(&mut h);
    let ev = evidence(
        &h,
        SIMULATED,
        0,
        vec![],
        vec![],
        vec![funding(3, 30), funding(5, 50)],
    );
    assert!(matches!(restate(&mut h, ev), Ok(Outcome::Restated { .. })));
    assert_eq!(
        h.state.position().funding_watermark(),
        Some(FundingId::new(5)),
        "never lowered"
    );
    // An identifier below the watermark that was never settled cannot be
    // proven new: refused, not applied.
    assert!(h.run(Input::Funding(funding(4, 40))).is_err());
    assert_eq!(h.state.position().funding().atoms(), 80);
}

#[test]
fn a_retained_fill_differing_only_by_its_fee_is_proven_invalid() {
    let mut h = Harness::with(small_config(8, 1, 8));
    let a = settled(&mut h, Side::Buy, 100, 1, 1, 1);
    let b = settled(&mut h, Side::Buy, 100, 1, 2, 2);
    // A copy of a genuine late execution of the forgotten order a, with a
    // fee the venue never charged.
    assert!(
        h.event(fill_event(3, OrderRef::client(a), Side::Buy, 100, 1, 9))
            .is_err()
    );
    begin(&mut h);
    let history = vec![
        exec(1, 1, a, Side::Buy, 100, 1, 0),
        exec(2, 2, b, Side::Buy, 100, 1, 0),
        exec(3, 3, a, Side::Buy, 100, 1, 4),
    ];
    let ev = evidence(&h, SIMULATED, 3, vec![], history, vec![]);
    assert!(matches!(restate(&mut h, ev), Ok(Outcome::Restated { .. })));
    let RestatementResult::Committed(decision) = h.state.last_restatement().expect("audit").result
    else {
        panic!()
    };
    assert_eq!(
        (decision.resolutions.included, decision.resolutions.invalid),
        (0, 1)
    );
    assert_eq!(
        h.state.position().fees().atoms(),
        4,
        "the venue's fee, once"
    );
}

#[test]
fn evidence_labeled_with_another_sequence_than_the_boundary_is_stale() {
    // Nothing intervened (the boundary is current), but the evidence claims
    // to describe another point: older, or later than any fact processed.
    let (mut h, venue_order) = diverged();
    let boundary = begin(&mut h);
    for label in [boundary.venue_sequence - 1, boundary.venue_sequence + 1] {
        let mut ev = evidence(&h, SIMULATED, 1, vec![], venue_order.clone(), vec![]);
        ev.boundary.venue_sequence = label;
        let before = financial(&h.state);
        assert_eq!(
            refused(restate(&mut h, ev)),
            RestatementError::StaleEvidence {
                boundary: boundary.venue_sequence,
                evidence: label,
            }
        );
        assert_eq!(financial(&h.state), before);
    }
    let ev = evidence(&h, SIMULATED, 1, vec![], venue_order, vec![]);
    assert!(matches!(restate(&mut h, ev), Ok(Outcome::Restated { .. })));
}

#[test]
fn cancellation_stays_available_with_a_saturated_funding_ledger() {
    let mut h = Harness::with(TradingConfig {
        funding_capacity: 1,
        ..config()
    });
    let a = h.open(buy(100, 10), 1);
    // The ring holds one identity: every new settlement evicts the previous
    // one, and an old identity is refused as unverifiable.
    for id in 1..=4 {
        h.run(Input::Funding(funding(id, 1))).expect("applied");
    }
    assert!(h.run(Input::Funding(funding(2, 1))).is_err());
    assert!(required(&h, ReconciliationReason::DeduplicationUncertain));
    let request = h.cancel(a);
    h.event(ExecutionEvent::CancelConfirmed {
        client_id: a,
        request_id: Some(request),
        cumulative_filled: qty(0),
    })
    .expect("confirmed");
    assert!(h.state.orders().tombstone(a).is_some());
}
