use super::checks::{Bucket, classification, collateral, prices};
use super::{
    ActionClass, EmergencyPolicy, EventOutcome, ExposureMetrics, JournalLimits, Operation,
    Preflight, Proposal, Rejection, RiskEngine, RiskEvent, RiskReason, RiskSnapshot, RiskState,
};
use crate::pricing::repricing::RepricingPlan;
use crate::trading::PreparedRiskRequest;
use crate::{
    GenerationGate, Input, MonotonicNanos, OrderReservations, ProcessError, RequestError,
    RestatementAudit, TradingConfig,
};
use mm_domain::{ClientOrderId, ExchangeOrderId, OrderParams, OrderStatus, RequestId, RequestKind};
use std::sync::Arc;

/// Opaque, bound to one writer and one journal intent. Ownership is consumed
/// on every handoff attempt.
///
/// ```compile_fail
/// let permit = mm_engine::risk::ExecutionPermit { identity: (), intent: 1 };
/// ```
///
/// ```compile_fail
/// use mm_engine::{MonotonicNanos, risk::{ExecutionPermit, RiskEngine}};
/// fn reuse(engine: &mut RiskEngine, permit: ExecutionPermit, now: MonotonicNanos) {
///     let _ = engine.consume(permit, now);
///     let _ = engine.consume(permit, now);
/// }
/// ```
#[derive(Debug)]
#[must_use]
pub struct ExecutionPermit {
    identity: Arc<()>,
    intent: usize,
}

/// Exact reserved intent for durable recording. This view cannot confer
/// handoff authority and remains associated with the offline permit.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PreparedExecution {
    pub proposal: Proposal,
    pub client_id: ClientOrderId,
    pub exchange_id: Option<ExchangeOrderId>,
    pub request_id: Option<RequestId>,
    pub params: Option<OrderParams>,
    pub class: ActionClass,
    pub intent_sequence: usize,
    pub expires_at: MonotonicNanos,
}

/// Handoff to a simulated consumer. The approved order parameters and
/// correlation identifiers are immutable. There is no venue counterpart.
#[derive(Debug)]
#[must_use]
pub struct SimulatedHandoff(Grant);

impl SimulatedHandoff {
    pub const fn proposal(&self) -> Proposal {
        self.0.proposal
    }
    pub const fn class(&self) -> ActionClass {
        self.0.class
    }
    pub const fn client_id(&self) -> ClientOrderId {
        self.0.client_id
    }
    pub const fn exchange_id(&self) -> Option<ExchangeOrderId> {
        self.0.exchange_id
    }
    /// Placements use the client order identifier as their request identity.
    pub const fn request_id(&self) -> Option<RequestId> {
        self.0.request_id
    }
    pub const fn params(&self) -> Option<OrderParams> {
        self.0.params
    }
    pub const fn intent_sequence(&self) -> usize {
        self.0.intent
    }
    pub const fn issued_at(&self) -> MonotonicNanos {
        self.0.issued_at
    }
    pub const fn expires_at(&self) -> MonotonicNanos {
        self.0.expires
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct Grant {
    proposal: Proposal,
    class: ActionClass,
    client_id: ClientOrderId,
    exchange_id: Option<ExchangeOrderId>,
    request_id: Option<RequestId>,
    params: Option<OrderParams>,
    intent: usize,
    gate: u64,
    revision: u64,
    private_epoch: u64,
    issued_at: MonotonicNanos,
    expires: MonotonicNanos,
}

impl Grant {
    fn request_kind(self) -> Option<RequestKind> {
        match self.proposal.operation {
            Operation::Amend { .. } => Some(RequestKind::Amend),
            operation if operation.is_cancel() => Some(RequestKind::Cancel),
            _ => None,
        }
    }

    fn was_addressed_by(self, event: &RiskEvent, runtime: &super::monitor::Runtime) -> bool {
        if let RiskEvent::PrivateFact { session, .. } = event
            && !runtime.accepts_private(*session)
        {
            return false;
        }
        let timed;
        let event = match event {
            RiskEvent::PrivateFact {
                input: Input::VenueFill(fill),
                session,
            } => {
                timed = RiskEvent::PrivateFact {
                    session: *session,
                    input: Input::Execution(crate::ExecutionEvent::Fill(fill.fill)),
                };
                &timed
            }
            event => event,
        };
        match event {
            RiskEvent::PrivateFact {
                input: Input::Execution(event),
                ..
            } => {
                if self.proposal.operation.is_cancel()
                    && matches!(event, crate::ExecutionEvent::Fill(_))
                {
                    return false;
                }
                let target = event.order_ref();
                target.client_id == Some(self.client_id)
                    || self
                        .exchange_id
                        .is_some_and(|id| target.exchange_id == Some(id))
                    || (target.client_id.is_none() && self.exchange_id.is_none())
            }
            RiskEvent::Trading(Input::Retry { .. })
            | RiskEvent::PrivateFact {
                input: Input::Restate(_),
                ..
            } => true,
            _ => false,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Disposition {
    Handoff,
    PossibleHandoff,
    Rejected(Rejection),
    ExplicitAbort,
    BeforeTargetFact,
    EmergencyPreemption,
    WriterReplacement,
}

/// Record class charged by an observed event.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Reserve {
    /// Ordinary fact segment record and heap budget.
    Fact,
    /// Outcome record reserved by a possible handoff.
    Outcome,
    /// Session restart reserve.
    Restart,
}

#[derive(Clone, Debug, Eq, PartialEq)]
enum Entry {
    Event {
        event: RiskEvent,
        outcome: EventOutcome,
        owned_bytes: u64,
        audit: Option<Box<RestatementAudit>>,
        reserve: Reserve,
    },
    Intent(Grant),
    Finish {
        intent: usize,
        disposition: Disposition,
    },
    FactJournalFault,
    CriticalControl(RiskReason),
    WriterReplaced,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct Record {
    now: MonotonicNanos,
    gate: u64,
    entry: Entry,
}

pub(super) struct RiskJournal {
    trading: TradingConfig,
    limits: JournalLimits,
    records: Vec<Record>,
    remaining: [usize; 4],
    /// Unused restart reserve. Never renewed.
    restarts: usize,
    /// Possible handoffs whose outcome record is still reserved.
    outcomes: usize,
    owned: u64,
    segment_owned: u64,
    fact_fault: bool,
    writer_epoch: usize,
    record_limit: usize,
}

impl RiskJournal {
    pub(super) fn new(trading: TradingConfig, limits: JournalLimits, capacity: usize) -> Self {
        Self {
            trading,
            limits,
            records: Vec::with_capacity(capacity),
            remaining: [
                limits.facts,
                limits.exposure_attempts,
                limits.cancellation_attempts,
                limits.emergency_attempts,
            ],
            restarts: limits.restarts,
            outcomes: 0,
            owned: 0,
            segment_owned: 0,
            fact_fault: false,
            writer_epoch: 0,
            record_limit: capacity,
        }
    }

    fn push(&mut self, now: MonotonicNanos, gate: u64, entry: Entry) {
        // Activation preallocates every lane, including each intent's
        // unconditional terminal record and the critical control records.
        assert!(
            self.records.len() < self.record_limit,
            "risk journal admission"
        );
        self.records.push(Record { now, gate, entry });
    }

    fn event_bytes(&self, event: &RiskEvent) -> Option<u64> {
        let bytes = match event {
            RiskEvent::Market(update) => update.snapshot.heap_bytes().saturating_add(
                size_of::<crate::MarketDataUpdate>() as u64 + 2 * size_of::<usize>() as u64,
            ),
            RiskEvent::PrivateFact {
                input: input @ Input::Restate(_),
                ..
            } => input
                .owned_bytes()
                .saturating_add(size_of::<RestatementAudit>() as u64),
            RiskEvent::Trading(input) | RiskEvent::PrivateFact { input, .. } => input.owned_bytes(),
            _ => 0,
        };
        (self.remaining[0] > 0 && bytes <= self.limits.fact_heap_bytes - self.segment_owned)
            .then_some(bytes)
    }

    fn reserve_replacement(&mut self) -> Result<(), Rejection> {
        if self.writer_epoch >= self.limits.recovery_segments {
            return Err(Rejection::ReconstructionCapacity);
        }
        let next_limit = self.record_limit + self.limits.facts + 4;
        self.records
            .try_reserve_exact(next_limit - self.records.len())
            .map_err(|_| Rejection::ReconstructionCapacity)?;
        self.record_limit = next_limit;
        Ok(())
    }

    fn charge(&mut self, reserve: Reserve, bytes: u64) {
        match reserve {
            Reserve::Fact => {
                self.remaining[0] -= 1;
                self.owned += bytes;
                self.segment_owned += bytes;
            }
            Reserve::Outcome => self.outcomes -= 1,
            Reserve::Restart => self.restarts -= 1,
        }
    }

    fn append_replacement(&mut self, now: MonotonicNanos, gate: u64) {
        self.push(now, gate, Entry::WriterReplaced);
        self.writer_epoch += 1;
        self.remaining[0] = self.limits.facts;
        self.segment_owned = 0;
        self.fact_fault = false;
    }
}

struct Prepared {
    prepared: PreparedRiskRequest,
    class: ActionClass,
    params: Option<OrderParams>,
    lane: usize,
    rates: [Bucket; 5],
    expiry: MonotonicNanos,
}

/// Result of inspecting a finite number of historical arena slots. Feed
/// availability is irrelevant. An outstanding cancellation is skipped.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CancellationPlan {
    pub proposal: Option<Proposal>,
    pub next_slot: u32,
    pub scanned: u32,
    pub complete: bool,
}

impl RiskEngine {
    pub fn snapshot(&self, now: MonotonicNanos) -> RiskSnapshot {
        let (state, mut reasons) = self.runtime.status(&self.gate, now);
        let trade = self.state();
        let metrics = self.runtime.metrics(now).ok();
        reasons.set(RiskReason::ExposureJournal, self.journal.remaining[1] == 0);
        reasons.set(
            RiskReason::RequestIdentity,
            !trade.risk_request_available(false),
        );
        reasons.set(RiskReason::OrderArena, trade.orders().available() == 0);
        reasons.set(
            RiskReason::EmergencyResources,
            self.journal.remaining[3] == 0 || !trade.risk_request_available(true),
        );
        let exposure = trade.exposure();
        let long = i128::try_from(self.config().max_long.atoms()).expect("validated");
        let short = 0i128
            .checked_sub_unsigned(self.config().max_short.atoms())
            .expect("validated");
        RiskSnapshot {
            state,
            reasons,
            book: self.book().state(&self.gate, now),
            private: self.runtime.private,
            account: self.runtime.account,
            placement_block: trade.placement_block(),
            position: trade.position().quantity(),
            reservations: trade.orders().reservations(),
            metrics,
            long_headroom_atoms: exposure
                .maximum_position()
                .map(|position| long.abs_diff(position.min(long))),
            short_headroom_atoms: exposure
                .minimum_position()
                .map(|position| short.abs_diff(position.max(short))),
            loss: self.runtime.loss(now).ok(),
            available_tokens: self.runtime.rates.map(|bucket| bucket.tokens(now)),
            journal_remaining: self.journal.remaining,
            consecutive_failures: self.runtime.consecutive_failures,
            outstanding_permits: usize::from(self.pending.is_some()),
            counters: self.counters,
            writer_epoch: self.journal.writer_epoch,
            recovery_segments_remaining: self.journal.limits.recovery_segments
                - self.journal.writer_epoch,
            reconstruction_required: self.runtime.reconstruction_required,
            emergency_request_ids_remaining: trade.emergency_request_ids_remaining(),
            restarts_remaining: self.journal.restarts,
            outcomes_outstanding: self.journal.outcomes,
        }
    }

    /// The order alternates with the book sequence. Submit each proposal against
    /// the reservations left by the previously consumed permit.
    pub fn repricing_proposals(&self, plan: RepricingPlan) -> [Option<Proposal>; 2] {
        let instrument = self.state().instrument();
        let mut proposals = [plan.bid, plan.ask]
            .map(|recommendation| Proposal::from_recommendation(instrument, recommendation));
        if self
            .book()
            .diagnostic_view()
            .is_some_and(|view| view.sequence().get() % 2 == 0)
        {
            proposals.swap(0, 1);
        }
        proposals
    }

    pub fn observe(
        &mut self,
        event: RiskEvent,
        now: MonotonicNanos,
    ) -> Result<EventOutcome, Rejection> {
        self.observe_at(event, now, self.gate.observation())
    }

    fn observe_at(
        &mut self,
        event: RiskEvent,
        now: MonotonicNanos,
        observed_gate: u64,
    ) -> Result<EventOutcome, Rejection> {
        self.runtime.check_time(now)?;
        let reserve = self.reserve_for(&event)?;
        // A correlated answer is applied as the private fact it carries.
        let event = match event {
            RiskEvent::TransportAnswer { session, event } => RiskEvent::PrivateFact {
                session,
                input: Input::Execution(event),
            },
            event => event,
        };
        let bytes = match reserve {
            Reserve::Fact => {
                let Some(bytes) = self.journal.event_bytes(&event) else {
                    self.fact_journal_fault(now, observed_gate);
                    let reason = match event {
                        RiskEvent::Halt => RiskReason::ManualHalt,
                        RiskEvent::QueueFault => RiskReason::QueueFault,
                        _ => return Err(Rejection::JournalFull),
                    };
                    self.critical_control(reason, now, observed_gate);
                    return Ok(EventOutcome::Observed);
                };
                bytes
            }
            // Reserved records carry no evidence heap. `reserve_for` checked it.
            Reserve::Outcome | Reserve::Restart => 0,
        };
        if let Some(grant) = self
            .pending
            .filter(|grant| grant.was_addressed_by(&event, &self.runtime))
        {
            self.finish(grant, Disposition::BeforeTargetFact, now, observed_gate);
        }
        let was_halted = !self.runtime.sticky.is_empty();
        self.journal.charge(reserve, bytes);
        self.journal.push(
            now,
            observed_gate,
            Entry::Event {
                event,
                outcome: EventOutcome::Observed,
                owned_bytes: bytes,
                audit: None,
                reserve,
            },
        );
        let Some(Record {
            entry:
                Entry::Event {
                    event,
                    outcome,
                    audit,
                    ..
                },
            ..
        }) = self.journal.records.last_mut()
        else {
            unreachable!("the owned event was just appended")
        };
        *outcome = self
            .runtime
            .apply(event, &GenerationGate::recorded(observed_gate), now);
        *audit = restatement_audit(event, *outcome, &self.runtime.trade)
            .copied()
            .map(Box::new);
        if !was_halted && !self.runtime.sticky.is_empty() {
            self.counters.halt_activations = self.counters.halt_activations.saturating_add(1);
        }
        Ok(*outcome)
    }

    /// Validates an event and selects the record class it charges. Pure.
    fn reserve_for(&self, event: &RiskEvent) -> Result<Reserve, Rejection> {
        let answer = |event: &crate::ExecutionEvent| {
            matches!(
                event,
                crate::ExecutionEvent::Acknowledged { .. }
                    | crate::ExecutionEvent::PlacementRejected { .. }
                    | crate::ExecutionEvent::CancelConfirmed { .. }
                    | crate::ExecutionEvent::CancelRejected { .. }
                    | crate::ExecutionEvent::AmendAccepted { .. }
                    | crate::ExecutionEvent::AmendRejected { .. }
            )
        };
        let (valid, reserve) = match event {
            RiskEvent::ExecutionRestart(_) => {
                if self.pending.is_some() {
                    return Err(Rejection::InvalidFact);
                }
                if self.journal.restarts == 0 {
                    return Err(Rejection::RecoveryCapacity);
                }
                (true, Reserve::Restart)
            }
            RiskEvent::TransportUnknown(event) => (
                matches!(
                    event,
                    crate::ExecutionEvent::PlacementTimedOut { .. }
                        | crate::ExecutionEvent::CancelTimedOut { .. }
                        | crate::ExecutionEvent::AmendTimedOut { .. }
                ),
                Reserve::Outcome,
            ),
            RiskEvent::TransportAnswer { event, .. } => (
                answer(event) && Input::Execution(*event).owned_bytes() == 0,
                Reserve::Outcome,
            ),
            RiskEvent::Trading(input) => (
                matches!(
                    input,
                    Input::BeginRecovery | Input::AbandonRecovery | Input::Retry { .. }
                ),
                Reserve::Fact,
            ),
            RiskEvent::PrivateFact { input, .. } => (
                matches!(
                    input,
                    Input::Execution(_)
                        | Input::Funding(_)
                        | Input::VenueFill(_)
                        | Input::VenueFunding(_)
                        | Input::ForeignActivity { .. }
                        | Input::PositionObservation(_)
                        | Input::Reconcile(_)
                        | Input::Restate(_)
                ),
                Reserve::Fact,
            ),
            _ => (true, Reserve::Fact),
        };
        // An outcome without a possible handoff has no reserved record.
        if !valid || (reserve == Reserve::Outcome && self.journal.outcomes == 0) {
            return Err(Rejection::InvalidFact);
        }
        Ok(reserve)
    }

    /// Admission of `observe` without any state change. A refused event leaves
    /// the writer unchanged and must not be journaled.
    pub fn preflight(&self, event: &RiskEvent, now: MonotonicNanos) -> Preflight {
        if let Err(rejection) = self.runtime.check_time(now) {
            return Preflight::Refuse(rejection);
        }
        match self.reserve_for(event) {
            Err(rejection) => Preflight::Refuse(rejection),
            Ok(Reserve::Outcome | Reserve::Restart) => Preflight::Accept,
            Ok(Reserve::Fact) if self.journal.event_bytes(event).is_some() => Preflight::Accept,
            // Critical controls always record their first occurrence.
            Ok(Reserve::Fact) if matches!(event, RiskEvent::Halt | RiskEvent::QueueFault) => {
                Preflight::Accept
            }
            Ok(Reserve::Fact) if self.journal.fact_fault => {
                Preflight::Refuse(Rejection::JournalFull)
            }
            Ok(Reserve::Fact) => Preflight::Fault,
        }
    }

    /// Unused session restart records and reserved outcome records.
    pub const fn recovery_reserves(&self) -> (usize, usize) {
        (self.journal.restarts, self.journal.outcomes)
    }

    /// Admission of `reconstruct` without any state change.
    pub fn reconstruction_preflight(&self, now: MonotonicNanos) -> Result<(), Rejection> {
        self.simulation_only()?;
        self.runtime.check_time(now)?;
        if !self.runtime.reconstruction_required {
            return Err(Rejection::ReconstructionNotRequired);
        }
        if self.journal.writer_epoch >= self.journal.limits.recovery_segments {
            return Err(Rejection::ReconstructionCapacity);
        }
        Ok(())
    }

    fn fact_journal_fault(&mut self, now: MonotonicNanos, observed_gate: u64) {
        if !self.journal.fact_fault {
            self.journal.fact_fault = true;
            self.journal
                .push(now, observed_gate, Entry::FactJournalFault);
            self.runtime.at = now;
            self.runtime.revision += 1;
            if self.runtime.sticky.is_empty() {
                self.counters.halt_activations = self.counters.halt_activations.saturating_add(1);
            }
            self.runtime
                .require_reconstruction(RiskReason::FactJournalFault);
        }
    }

    fn critical_control(&mut self, reason: RiskReason, now: MonotonicNanos, gate: u64) {
        // Only reached when event slots are gone. These reasons cannot be
        // reset after that point, so one slot per reason suffices.
        if !self.runtime.sticky.contains(reason) {
            self.journal.push(now, gate, Entry::CriticalControl(reason));
            self.runtime.at = now;
            self.runtime.revision += 1;
            if reason == RiskReason::QueueFault {
                self.runtime.require_reconstruction(reason);
            } else {
                self.runtime.sticky.set(reason, true);
            }
        }
    }

    /// Replaces the offline writer's authority while moving its live state
    /// and full journal forward. A fresh private session, authoritative
    /// restatement and activation are required before exposure can resume.
    pub fn reconstruct(&mut self, now: MonotonicNanos) -> Result<(), Rejection> {
        self.reconstruct_at(now, self.gate.observation())
    }

    fn reconstruct_at(&mut self, now: MonotonicNanos, gate: u64) -> Result<(), Rejection> {
        self.simulation_only()?;
        self.runtime.check_time(now)?;
        if !self.runtime.reconstruction_required {
            return Err(Rejection::ReconstructionNotRequired);
        }
        self.journal.reserve_replacement()?;
        if let Some(grant) = self.pending {
            self.finish(grant, Disposition::WriterReplacement, now, gate);
        }
        self.journal.append_replacement(now, gate);
        self.identity = Arc::new(());
        self.runtime.replace_writer_authority(now);
        Ok(())
    }

    fn emergency_allowed(&self, gate: &GenerationGate, now: MonotonicNanos) -> bool {
        match self.config().emergency {
            EmergencyPolicy::OperatorHalt => self.runtime.sticky.contains(RiskReason::ManualHalt),
            EmergencyPolicy::AnyHaltOrRecovery => {
                matches!(
                    self.runtime.status(gate, now).0,
                    RiskState::Halted | RiskState::RecoveryRequired
                )
            }
        }
    }

    pub fn plan_emergency(
        &self,
        from_slot: u32,
        slot_budget: u32,
        now: MonotonicNanos,
    ) -> CancellationPlan {
        let orders = self.state().orders();
        let end = orders.occupied_slots();
        let start = from_slot.min(end);
        let mut next_slot = start;
        let mut proposal = None;
        if self.simulation_only().is_ok()
            && self.runtime.check_time(now).is_ok()
            && self.emergency_allowed(&self.gate, now)
        {
            for index in start..end.min(start.saturating_add(slot_budget)) {
                next_slot = index + 1;
                if let Some(order) = orders.at_occupied_slot(index).filter(|order| {
                    !order.status().is_terminal()
                        && order.pending_cancel().is_none()
                        && self.pending.is_none_or(|grant| {
                            grant.client_id != order.client_id() || grant.request_id.is_some()
                        })
                }) {
                    proposal = Some(Proposal::new(
                        self.state().instrument(),
                        Operation::EmergencyCancel {
                            client_id: order.client_id(),
                        },
                    ));
                    break;
                }
            }
        }
        CancellationPlan {
            proposal,
            next_slot,
            scanned: next_slot - start,
            complete: next_slot == end,
        }
    }

    fn qualify_quote(
        &self,
        proposal: Proposal,
        gate: &GenerationGate,
        now: MonotonicNanos,
    ) -> Result<(Input, ActionClass, OrderParams, PreparedRiskRequest), Rejection> {
        let runtime = &self.runtime;
        if !runtime.sticky.is_empty() {
            return Err(Rejection::Halted);
        }
        if !runtime.active {
            return Err(Rejection::Initializing);
        }
        runtime.trade.authorization().map_err(Rejection::Trading)?;
        if runtime.trade.sequence_exhausted() {
            return Err(Rejection::Arithmetic);
        }
        let (generation, input, params, old) = match proposal.operation {
            Operation::Place { generation, params } => {
                (generation, Input::Place(params), params, None)
            }
            Operation::PlaceAfterCancellation {
                generation,
                prior,
                params,
            } => {
                if !runtime
                    .trade
                    .orders()
                    .tombstone(prior)
                    .is_some_and(|order| {
                        order.status == OrderStatus::Canceled && order.side == params.side
                    })
                {
                    return Err(Rejection::ReplacementUnsettled);
                }
                (generation, Input::Place(params), params, None)
            }
            Operation::Amend {
                generation,
                client_id,
                price,
                quantity,
            } => {
                let order = runtime
                    .trade
                    .risk_order(client_id)
                    .map_err(Rejection::Order)?;
                let params = OrderParams {
                    side: order.side(),
                    price,
                    quantity,
                };
                (
                    generation,
                    Input::Amend {
                        client_id,
                        price,
                        quantity,
                    },
                    params,
                    Some(order),
                )
            }
            _ => unreachable!("cancellations have their own admission path"),
        };
        if gate.current() != Some(generation) {
            return Err(Rejection::Generation);
        }
        let market = runtime.market(gate, now)?;
        if proposal.origin.is_some_and(|origin| {
            origin.sequence != market.book().sequence()
                || origin.received_at != market.book().received_at()
                || origin.created_at < origin.received_at
                || now < origin.created_at
                || now >= origin.valid_until
        }) {
            return Err(Rejection::StaleRecommendation);
        }
        runtime.private_health(now)?;
        if !runtime.qualified_accounting() {
            return Err(Rejection::Accounting);
        }
        let (account, mark) = runtime.account(now)?;
        runtime.loss(now)?;
        prices(&runtime.config, params, &market)?;
        let prepared = runtime
            .trade
            .prepare_risk_request(&input, false)
            .map_err(map_request_error)?;
        if let Some(old) = old {
            let leaves = mm_domain::Quantity::from_atoms(
                params.quantity.atoms() - old.filled().atoms().max(old.reported().atoms()),
            );
            if !runtime.config.constraints.quantity.is_valid(leaves) {
                return Err(Rejection::QuantityGrid);
            }
            if !runtime
                .config
                .constraints
                .meets_min_notional(params.price, leaves)
            {
                return Err(Rejection::MinimumNotional);
            }
        }
        let before_orders = runtime.trade.orders().reservations();
        let orders = prepared.reservations();
        let position = runtime.trade.position().quantity();
        let class = classification(params, old, position, orders)?;
        let before = ExposureMetrics::from_reservations(position, before_orders, mark)?;
        let after = ExposureMetrics::from_reservations(position, orders, mark)?;
        after.check(
            before,
            orders,
            before_orders,
            &runtime.config,
            class.corrective(),
        )?;
        if let Some(limits) = runtime.config.collateral {
            collateral(after, account, limits)?;
        }
        Ok((input, class, params, prepared))
    }

    fn prepare(
        &self,
        proposal: Proposal,
        now: MonotonicNanos,
        observed_gate: u64,
    ) -> Result<Prepared, Rejection> {
        self.runtime.check_time(now)?;
        self.simulation_only()?;
        if proposal.instrument != self.state().instrument() {
            return Err(Rejection::Instrument);
        }
        if self.pending.is_some() {
            return Err(Rejection::PermitPending);
        }
        let gate = GenerationGate::recorded(observed_gate);
        let expiry = now
            .checked_add(self.config().permit_lifetime)
            .ok_or(Rejection::Arithmetic)?;
        let expiry = proposal
            .origin
            .map_or(expiry, |origin| expiry.min(origin.valid_until));
        let mut rates = self.runtime.rates;
        let (prepared, class, params, lane) = match proposal.operation {
            Operation::Cancel { client_id }
            | Operation::CancelForReplacement { client_id }
            | Operation::EmergencyCancel { client_id } => {
                let (class, lane, bucket) = match proposal.operation {
                    Operation::EmergencyCancel { .. } => (ActionClass::EmergencyCancellation, 3, 4),
                    Operation::CancelForReplacement { .. } => {
                        (ActionClass::SequentialCancellation, 2, 3)
                    }
                    _ => (ActionClass::Cancellation, 2, 3),
                };
                let emergency = lane == 3;
                if emergency && !self.emergency_allowed(&gate, now) {
                    return Err(Rejection::EmergencyPolicy);
                }
                rates[bucket] = rates[bucket].spend(now)?;
                let prepared = self
                    .state()
                    .prepare_risk_request(&Input::Cancel { client_id }, emergency)
                    .map_err(map_request_error)?;
                (prepared, class, None, lane)
            }
            _ => {
                let (input, class, params, prepared) = self.qualify_quote(proposal, &gate, now)?;
                let bucket = if matches!(input, Input::Place(_)) {
                    1
                } else {
                    2
                };
                rates[0] = rates[0].spend(now)?;
                rates[bucket] = rates[bucket].spend(now)?;
                (prepared, class, Some(params), 1)
            }
        };
        if self.journal.remaining[lane] == 0 {
            return Err(Rejection::JournalFull);
        }
        Ok(Prepared {
            prepared,
            class,
            params,
            lane,
            rates,
            expiry,
        })
    }

    /// Pure preflight. It neither reserves resources nor produces a permit.
    pub fn evaluate(
        &self,
        proposal: Proposal,
        now: MonotonicNanos,
    ) -> Result<ActionClass, Rejection> {
        self.prepare(proposal, now, self.gate.observation())
            .map(|plan| plan.class)
    }

    pub fn authorize(
        &mut self,
        proposal: Proposal,
        now: MonotonicNanos,
    ) -> Result<ExecutionPermit, Rejection> {
        let observed_gate = self.gate.observation();
        let result = self.authorize_at(proposal, now, observed_gate);
        if result.is_err() {
            self.counters.rejected_actions = self.counters.rejected_actions.saturating_add(1);
        }
        result.map(|grant| ExecutionPermit {
            identity: Arc::clone(&self.identity),
            intent: grant.intent,
        })
    }

    fn authorize_at(
        &mut self,
        proposal: Proposal,
        now: MonotonicNanos,
        gate: u64,
    ) -> Result<Grant, Rejection> {
        self.runtime.check_time(now)?;
        if let Some(grant) = self.pending {
            if let Err(reason) = self.revalidate(grant, now, gate) {
                self.finish(grant, Disposition::Rejected(reason), now, gate);
            } else if matches!(proposal.operation, Operation::EmergencyCancel { .. })
                && proposal.instrument == self.state().instrument()
                && !grant.proposal.operation.is_cancel()
                && self.emergency_allowed(&GenerationGate::recorded(gate), now)
            {
                self.finish(grant, Disposition::EmergencyPreemption, now, gate);
            }
        }
        let Prepared {
            prepared,
            class,
            params,
            lane,
            rates,
            expiry,
        } = self.prepare(proposal, now, gate)?;
        let (client_id, exchange_id, request_id) = prepared.identity();
        let grant = Grant {
            proposal,
            class,
            params,
            client_id,
            exchange_id,
            request_id,
            intent: self.journal.records.len() + 1,
            gate,
            revision: self.runtime.revision,
            private_epoch: self.runtime.private_epoch,
            issued_at: now,
            expires: expiry,
        };
        self.journal.remaining[lane] -= 1;
        self.journal.push(now, gate, Entry::Intent(grant));
        self.runtime.trade.commit_risk_request(prepared);
        self.runtime.rates = rates;
        self.runtime.at = now;
        self.pending = Some(grant);
        Ok(grant)
    }

    fn revalidate(&self, grant: Grant, now: MonotonicNanos, gate: u64) -> Result<(), Rejection> {
        self.simulation_only()?;
        self.runtime.check_time(now)?;
        if now >= grant.expires {
            return Err(Rejection::Expired);
        }
        let order = self
            .state()
            .risk_order(grant.client_id)
            .map_err(|_| Rejection::StateChanged)?;
        if grant.proposal.operation.is_cancel() {
            return if order.exchange_id() == grant.exchange_id
                && grant.private_epoch == self.runtime.private_epoch
                && order
                    .pending_cancel()
                    .is_some_and(|pending| Some(pending.request) == grant.request_id)
                && !order.status().is_terminal()
            {
                Ok(())
            } else {
                Err(Rejection::StateChanged)
            };
        }
        if !self.runtime.sticky.is_empty() {
            return Err(Rejection::Halted);
        }
        if gate != grant.gate {
            return Err(Rejection::Generation);
        }
        self.runtime.market(&GenerationGate::recorded(gate), now)?;
        self.runtime.private_health(now)?;
        self.runtime.account(now)?;
        if self.runtime.revision != grant.revision
            || order.exchange_id() != grant.exchange_id
            || !self.runtime.qualified_accounting()
            || self.state().authorization().is_err()
        {
            return Err(Rejection::StateChanged);
        }
        Ok(())
    }

    fn find_grant(&self, permit: &ExecutionPermit) -> Result<Grant, Rejection> {
        self.pending
            .filter(|grant| {
                Arc::ptr_eq(&self.identity, &permit.identity) && permit.intent == grant.intent
            })
            .ok_or(Rejection::WrongPermit)
    }

    /// Reads the current validity of an outstanding permit without handing it off.
    pub fn permit_status(
        &self,
        permit: &ExecutionPermit,
        now: MonotonicNanos,
    ) -> Result<(), Rejection> {
        self.revalidate(self.find_grant(permit)?, now, self.gate.observation())
    }

    pub fn prepared_execution(
        &self,
        permit: &ExecutionPermit,
    ) -> Result<PreparedExecution, Rejection> {
        let grant = self.find_grant(permit)?;
        Ok(PreparedExecution {
            proposal: grant.proposal,
            client_id: grant.client_id,
            exchange_id: grant.exchange_id,
            request_id: grant.request_id,
            params: grant.params,
            class: grant.class,
            intent_sequence: grant.intent,
            expires_at: grant.expires,
        })
    }

    pub fn consume(
        &mut self,
        permit: ExecutionPermit,
        now: MonotonicNanos,
    ) -> Result<SimulatedHandoff, Rejection> {
        self.consume_inner(permit, None, now)
    }

    pub fn consume_for(
        &mut self,
        permit: ExecutionPermit,
        proposal: Proposal,
        now: MonotonicNanos,
    ) -> Result<SimulatedHandoff, Rejection> {
        self.consume_inner(permit, Some(proposal), now)
    }

    fn consume_inner(
        &mut self,
        permit: ExecutionPermit,
        expected: Option<Proposal>,
        now: MonotonicNanos,
    ) -> Result<SimulatedHandoff, Rejection> {
        let result = self.consume_checked(&permit, expected, now);
        if result.is_err() {
            self.counters.rejected_handoffs = self.counters.rejected_handoffs.saturating_add(1);
        }
        result
    }

    fn consume_checked(
        &mut self,
        permit: &ExecutionPermit,
        expected: Option<Proposal>,
        now: MonotonicNanos,
    ) -> Result<SimulatedHandoff, Rejection> {
        let grant = self.find_grant(permit)?;
        self.runtime.check_time(now)?;
        let (result, gate) = self.check_handoff(grant, expected, now);
        let disposition = result.map_or_else(Disposition::Rejected, |()| Disposition::Handoff);
        self.finish(grant, disposition, now, gate);
        result.map(|()| SimulatedHandoff(grant))
    }

    fn check_handoff(
        &self,
        grant: Grant,
        expected: Option<Proposal>,
        now: MonotonicNanos,
    ) -> (Result<(), Rejection>, u64) {
        let mut gate = self.gate.observation();
        let result = if expected.is_some_and(|expected| expected != grant.proposal) {
            Err(Rejection::ActionMismatch)
        } else {
            self.revalidate(grant, now, gate)
        };
        let result = result.and_then(|()| {
            // Sample the side-band gate again immediately before offline handoff.
            gate = self.gate.observation();
            if !grant.proposal.operation.is_cancel() && gate != grant.gate {
                return Err(Rejection::Generation);
            }
            Ok(())
        });
        (result, gate)
    }

    /// Final simulation authorization after the edge has made a possible
    /// handoff durable. Refusal leaves the reservation available for
    /// reconciliation because a restart will see the same durable marker.
    pub fn consume_after_durable_marker(
        &mut self,
        permit: ExecutionPermit,
        expected: Proposal,
        now: MonotonicNanos,
    ) -> Result<SimulatedHandoff, Rejection> {
        let grant = self.find_grant(&permit)?;
        self.runtime.check_time(now)?;
        let (result, gate) = self.check_handoff(grant, Some(expected), now);
        self.finish(grant, Disposition::PossibleHandoff, now, gate);
        if result.is_err() {
            self.counters.rejected_handoffs = self.counters.rejected_handoffs.saturating_add(1);
        }
        result.map(|()| SimulatedHandoff(grant))
    }

    /// Reconstructs potential external exposure. This never grants a handoff
    /// token. The live authorization result is unavailable at this cut.
    pub fn restore_possible_handoff(
        &mut self,
        permit: ExecutionPermit,
        now: MonotonicNanos,
    ) -> Result<(), Rejection> {
        let grant = self.find_grant(&permit)?;
        self.runtime.check_time(now)?;
        self.finish(
            grant,
            Disposition::PossibleHandoff,
            now,
            self.gate.observation(),
        );
        Ok(())
    }

    /// Reclaims a dropped or invalidated permit using its reserved journal slot.
    pub fn reap(&mut self, now: MonotonicNanos) -> Result<Option<Rejection>, Rejection> {
        self.runtime.check_time(now)?;
        let gate = self.gate.observation();
        let Some(grant) = self.pending else {
            return Ok(None);
        };
        let reason = self.revalidate(grant, now, gate).err();
        if let Some(reason) = reason {
            self.finish(grant, Disposition::Rejected(reason), now, gate);
        }
        Ok(reason)
    }

    pub fn abandon(
        &mut self,
        permit: ExecutionPermit,
        now: MonotonicNanos,
    ) -> Result<(), Rejection> {
        self.runtime.check_time(now)?;
        let grant = self.find_grant(&permit)?;
        self.finish(
            grant,
            Disposition::ExplicitAbort,
            now,
            self.gate.observation(),
        );
        Ok(())
    }

    fn finish(&mut self, grant: Grant, disposition: Disposition, now: MonotonicNanos, gate: u64) {
        debug_assert_eq!(self.pending, Some(grant));
        self.journal.push(
            now,
            gate,
            Entry::Finish {
                intent: grant.intent,
                disposition,
            },
        );
        self.runtime.at = now;
        self.pending = None;
        if matches!(
            disposition,
            Disposition::Handoff | Disposition::PossibleHandoff
        ) {
            self.counters.consumed = self.counters.consumed.saturating_add(1);
            // Its correlated outcome record was preallocated with the attempt.
            self.journal.outcomes += 1;
        } else {
            self.runtime.trade.abandon_risk_request(
                grant.client_id,
                grant.request_id,
                grant.request_kind(),
            );
            self.counters.abandoned = self.counters.abandoned.saturating_add(1);
        }
    }

    /// Rebuilds the offline writer from its immutable ordered inputs and
    /// checks decisions, accounting, reservations, rates and risk state.
    /// This cold-path verification never restores execution authority.
    pub fn verify_replay(&self) -> Result<(), usize> {
        let mut replay = Self::new(
            self.journal.trading,
            self.runtime.config,
            self.journal.limits,
            Arc::new(GenerationGate::new()),
        )
        .map_err(|_| 0usize)?;
        for (index, record) in self.journal.records.iter().enumerate() {
            let mismatch = index + 1;
            replay
                .runtime
                .check_time(record.now)
                .map_err(|_| mismatch)?;
            match &record.entry {
                Entry::Event {
                    event,
                    outcome,
                    owned_bytes,
                    audit,
                    reserve,
                } => {
                    let admitted = match reserve {
                        Reserve::Fact => replay.journal.event_bytes(event) == Some(*owned_bytes),
                        Reserve::Outcome => replay.journal.outcomes > 0 && *owned_bytes == 0,
                        Reserve::Restart => {
                            replay.journal.restarts > 0
                                && replay.pending.is_none()
                                && *owned_bytes == 0
                        }
                    };
                    // Replay original references, including the original spare
                    // evidence capacity used by memory admission and auditing.
                    if !admitted
                        || replay
                            .pending
                            .is_some_and(|grant| grant.was_addressed_by(event, &replay.runtime))
                        || replay.runtime.apply(
                            event,
                            &GenerationGate::recorded(record.gate),
                            record.now,
                        ) != *outcome
                        || restatement_audit(event, *outcome, &replay.runtime.trade)
                            != audit.as_deref()
                    {
                        return Err(mismatch);
                    }
                    replay.journal.charge(*reserve, *owned_bytes);
                    replay.journal.records.push(record.clone());
                }
                Entry::Intent(grant) => {
                    if replay.authorize_at(grant.proposal, record.now, record.gate) != Ok(*grant) {
                        return Err(mismatch);
                    }
                }
                Entry::Finish {
                    intent,
                    disposition,
                } => {
                    let grant = replay
                        .pending
                        .filter(|grant| grant.intent == *intent)
                        .ok_or(mismatch)?;
                    if *disposition == Disposition::Handoff {
                        replay
                            .revalidate(grant, record.now, record.gate)
                            .map_err(|_| mismatch)?;
                    }
                    replay.finish(grant, *disposition, record.now, record.gate);
                }
                Entry::FactJournalFault => replay.fact_journal_fault(record.now, record.gate),
                Entry::CriticalControl(reason) => {
                    replay.critical_control(*reason, record.now, record.gate)
                }
                Entry::WriterReplaced => replay
                    .reconstruct_at(record.now, record.gate)
                    .map_err(|_| mismatch)?,
            }
            if replay.journal.records.get(index) != Some(record)
                || replay.journal.records.len() != mismatch
            {
                return Err(mismatch);
            }
        }
        if replay.runtime != self.runtime
            || replay.pending != self.pending
            || replay.journal.remaining != self.journal.remaining
            || replay.journal.restarts != self.journal.restarts
            || replay.journal.outcomes != self.journal.outcomes
            || replay.journal.owned != self.journal.owned
            || replay.journal.segment_owned != self.journal.segment_owned
            || replay.journal.writer_epoch != self.journal.writer_epoch
            || replay.journal.fact_fault != self.journal.fact_fault
            || replay.journal.record_limit != self.journal.record_limit
        {
            return Err(self.journal.records.len() + 1);
        }
        Ok(())
    }

    /// Preallocated memory plus currently retained event payloads.
    pub fn heap_bytes(&self) -> u64 {
        self.state().heap_bytes() as u64
            + (self.journal.records.capacity() * size_of::<Record>()) as u64
            + self.journal.owned
    }

    pub fn reservations(&self) -> OrderReservations {
        self.state().orders().reservations()
    }
}

fn restatement_audit<'a>(
    event: &RiskEvent,
    outcome: EventOutcome,
    trade: &'a crate::TradingState,
) -> Option<&'a RestatementAudit> {
    if matches!(
        event,
        RiskEvent::PrivateFact {
            input: Input::Restate(_),
            ..
        }
    ) && matches!(outcome, EventOutcome::Trading(_))
    {
        trade.last_restatement()
    } else {
        None
    }
}

fn map_request_error(error: ProcessError) -> Rejection {
    match error {
        ProcessError::Request(
            RequestError::IdsExhausted | RequestError::ReservedForCancellation,
        ) => Rejection::RequestIdentity,
        ProcessError::Place(crate::orders::PlaceError::IdsExhausted) => Rejection::RequestIdentity,
        _ => Rejection::Order(error),
    }
}
