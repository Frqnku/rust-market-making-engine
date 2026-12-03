//! Accounting restatement and recovery (Lot 04-R2, owner decision 20,
//! option C; [ADR 0008](../../../../docs/adr/0008-accounting-restatement.md);
//! hardened by Lot 04-R3, [ADR 0009](../../../../docs/adr/0009-execution-authorization-and-evidence-authority.md)).
//!
//! Accounting is applied in engine input order and stays provisional until a
//! complete history reproduces it. When it diverges, the engine fails closed
//! (Lot 04-R1). This module adds the controlled way out: reconstruct the
//! accounting from a complete, qualified, authoritatively ordered history
//! and replace the affected business state atomically.
//!
//! Protocol (one writer, every step an ordinary journaled input):
//!
//! 1. [`Input::BeginRecovery`] opens a recovery and fixes a consistency
//!    boundary: the recovery identity and the number of venue facts
//!    processed so far. Placements and amendments are blocked while it is
//!    open; cancellations stay available. Venue facts keep being processed
//!    normally (never discarded), and any one of them invalidates the
//!    boundary: the controller must open a new recovery (Lot 04-R3).
//! 2. The adapter (Lot 08) collects the evidence at that boundary: complete
//!    open orders, position and complete history, with no venue fact
//!    delivered to the engine in between (it buffers them).
//! 3. [`Input::Restate`] submits the evidence. *Admission* (O(1), no
//!    allocation) requires the open recovery, the three equal sequences
//!    (boundary, evidence, current), the recovery budget and evidence
//!    authoritative for the execution mode. *Prepare* qualifies it and
//!    builds a separate candidate state (a clone, cold path); live state is
//!    not touched. *Commit* is one move assignment of the verified candidate.
//!    A refusal leaves financial state unchanged and the recovery open.
//!
//! A failed history verification ([`Input::Reconcile`]) never triggers a
//! restatement; only this explicit input does. Evidence without authority
//! for the mode (`InternallyValidated`) never replaces state: it can be
//! qualified as a dry run ([`TradingState::qualify_restatement`]) only.

use super::authorization::EvidenceAuthority;
use super::budget::{BudgetError, RecoveryDemand, RecoveryFootprint};
use super::{
    HistoryExecution, Input, OrderField, Outcome, ProcessError, ReportedOrder, TradingState,
};
use crate::attribution::FundingSettlement;
use crate::execution::{ExecutionEvent, FundingEvent};
use crate::index::mix64;
use crate::orders::Exposure;
use crate::position::PositionManager;
use crate::reconciliation::{
    EventResolution, ReasonSet, ReconciliationReason, Resolution, RestatementResolutions,
    UnresolvedEvent,
};
use mm_domain::{
    ClientOrderId, CurrencyId, ExecutionId, Fee, Funding, FundingId, InstrumentId, Notional, Order,
    Pnl, PositionAccounting, Quantity, ReportedStatus, SessionId, Side, SignedQuantity,
};

/// Identity of one recovery, monotonic within a session from 1. Never
/// wraps: `BeginRecovery` is refused once the identities are exhausted.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct RecoveryId(u64);

impl RecoveryId {
    pub const fn new(id: u64) -> Self {
        Self(id)
    }

    pub const fn get(self) -> u64 {
        self.0
    }
}

/// The explicit consistency boundary between the evidence and live state:
/// the evidence covers every venue fact the engine had processed when the
/// recovery was opened (`venue_sequence`, see
/// [`TradingState::venue_sequence`]), within recovery `recovery`. A
/// restatement is refused unless the boundary the recovery recorded, the
/// evidence's and the engine's current count are all equal: older evidence
/// can never overwrite newer financial events, and evidence cannot be
/// relabeled past an intervening fact. The count is local; it proves
/// nothing about the external history's authenticity.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct EvidenceBoundary {
    pub recovery: RecoveryId,
    pub venue_sequence: u64,
}

/// Proof that a history was retrieved and authenticated from the venue.
/// Sealed: nothing outside this crate can construct one, and nothing in Lot
/// 04 does. Lot 08 (history retrieval, provenance, durable checkpoints)
/// defines how it is obtained.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct VenueAttestation {
    _sealed: (),
}

/// Where the evidence comes from. Recorded in the audit; it never bypasses
/// a check. Its authority depends on the execution mode
/// ([`ExecutionMode::authority`](super::ExecutionMode::authority)).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HistoryProvenance {
    /// Assembled and checked locally (tooling, tests, diagnostics):
    /// internally consistent at best, vouched for by nobody. Never
    /// authoritative: it can verify local state and fail closed, never
    /// resolve an obligation, prove an absence or replace state.
    InternallyValidated,
    /// Produced by the simulated venue of an offline or paper session from
    /// its own ledger. The simulated venue is the only venue of a simulation,
    /// so it is authoritative there and inadmissible in a venue-connected
    /// session. It is a scope, not an authentication.
    SimulatedVenue,
    /// Acquired from the configured venue over a server-authenticated
    /// channel, scope-checked, normalized and assessed for completeness by
    /// the venue adapter (Lot 08-C, ADR 0019). It carries no proof of
    /// history continuity or of an execution ordering, so it is never
    /// authoritative: like internally validated evidence it can verify local
    /// state and fail closed, never resolve, prove an absence or restate.
    /// Any caller may construct it because it grants nothing.
    VenueObserved,
    /// Retrieved from the venue with a verified attestation (Lot 08).
    ExternallyAuthenticated(VenueAttestation),
}

impl HistoryProvenance {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::InternallyValidated => "internally_validated",
            Self::SimulatedVenue => "simulated_venue",
            Self::VenueObserved => "venue_observed",
            Self::ExternallyAuthenticated(_) => "externally_authenticated",
        }
    }

    const fn code(self) -> u128 {
        match self {
            Self::InternallyValidated => 0,
            Self::SimulatedVenue => 1,
            Self::ExternallyAuthenticated(_) => 2,
            Self::VenueObserved => 3,
        }
    }
}

/// One execution with its authoritative ordering key: the venue's execution
/// sequence (Lot 08 defines which venue field), strictly increasing in
/// history order. The order is never inferred from timestamps.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct OrderedExecution {
    pub sequence: u64,
    pub execution: HistoryExecution,
}

/// The complete account history of the instrument for the session.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RestatementHistory {
    /// Position at session start. Must be flat: the session starts flat
    /// (no carried-over position is supported).
    pub opening_position: SignedQuantity,
    /// Counts the source declares, checked against the lists (truncation)
    /// and against the recovery budget before anything else.
    pub declared_executions: u64,
    pub declared_fundings: u64,
    /// Every execution since session start, in authoritative order.
    pub executions: Vec<OrderedExecution>,
    /// Every funding settlement since session start, identifiers strictly
    /// increasing.
    pub fundings: Vec<FundingEvent>,
}

/// Everything a restatement needs, collected at one boundary.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RestatementEvidence {
    pub boundary: EvidenceBoundary,
    pub session: SessionId,
    pub instrument: InstrumentId,
    /// Accounting (settlement) currency of every amount.
    pub currency: CurrencyId,
    pub provenance: HistoryProvenance,
    /// Authoritative position at the boundary.
    pub position: SignedQuantity,
    /// Every open order, sorted by client identifier, every field.
    pub open_orders: Vec<ReportedOrder>,
    pub history: RestatementHistory,
}

/// Store whose capacity cannot hold the restated state.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StoreKind {
    /// Execution identities pinned by live orders.
    ExecutionIdentities,
}

/// Why a restatement (or a recovery input) was refused. Live financial
/// state is unchanged in every case.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RestatementError {
    // Inconclusive: nothing is concluded about local state.
    /// No recovery is open.
    NoRecovery,
    /// Orders with an uncertain placement, cancellation or amendment.
    UncertainOutcomes(usize),
    /// A pending amendment leaves the parameters in force undetermined.
    PendingAmendment(ClientOrderId),
    /// The evidence has no authority in this execution mode
    /// (`InternallyValidated`): it may be qualified as a dry run, never
    /// restated.
    ProvenanceInsufficient,

    // Stale: the evidence does not describe the current state.
    /// The evidence names another recovery than the open one.
    StaleRecovery {
        open: RecoveryId,
        evidence: RecoveryId,
    },
    /// A venue fact was processed after the open recovery's boundary: the
    /// boundary is invalid and a new recovery must be opened.
    BoundaryInvalidated {
        boundary: u64,
        current: u64,
    },
    /// The evidence states another venue sequence than the boundary (older
    /// evidence, or evidence relabeled with a later count).
    StaleEvidence {
        boundary: u64,
        evidence: u64,
    },

    // Invalid evidence: the evidence cannot be used as it is.
    /// Evidence inadmissible in this mode (simulated-venue evidence in a
    /// venue-connected session).
    ProvenanceInadmissible,
    SessionMismatch,
    InstrumentMismatch,
    CurrencyMismatch,
    /// The history does not start from a flat position.
    OpeningNotFlat,
    /// Declared counts differ from the lists (truncated evidence).
    DeclaredCount {
        executions: u64,
        fundings: u64,
    },
    /// Ordering keys not strictly increasing at this history position.
    OrderingKey(usize),
    ZeroQuantity(ExecutionId),
    /// The same execution identity twice with the same payload.
    DuplicateExecution(ExecutionId),
    /// The same execution identity twice with different payloads.
    ConflictingExecution(ExecutionId),
    /// Funding identifiers not strictly increasing (repeated or unordered).
    FundingOrder(FundingId),
    /// The history's position differs from the evidence position.
    PositionMismatch {
        history: SignedQuantity,
        reported: SignedQuantity,
    },
    /// The open-order evidence is malformed for this order (unsorted,
    /// repeated, remaining or status inconsistent, cumulative not below
    /// quantity).
    OpenOrderEvidence(ClientOrderId),
    /// An order's executions in the history differ from its open-order
    /// cumulative quantity.
    OpenOrderCumulative(ClientOrderId),
    /// One order's executions on both sides.
    MixedSides(ClientOrderId),

    // Resource exhaustion: the evidence or the result cannot be processed
    // or held within the configured resources; nothing about local facts.
    /// The evidence exceeds the recovery budget (checked before any
    /// fingerprint, sort, clone or replay).
    Budget(BudgetError),
    /// More history entries than a store position can address.
    HistoryTooLarge,
    /// Execution identities pinned by live orders beyond the store capacity.
    Capacity(StoreKind),
    /// Recovery identities or the venue sequence are exhausted: no boundary
    /// can be represented any more (a new session is required).
    SequenceExhausted,

    // Contradiction: valid, current, authoritative evidence that local facts
    // contradict or whose truth cannot be represented. Raises
    // `AccountingDivergence`.
    /// An execution for an order this session never issued.
    ForeignExecution(ClientOrderId),
    /// A locally applied execution is absent from the history.
    LocalExecutionMissing(ExecutionId),
    /// A locally applied execution differs from the history's.
    ExecutionPayload(ExecutionId),
    /// The history has fewer executions than were applied locally.
    HistoryShorter {
        local: u64,
        history: u64,
    },
    LocalFundingMissing(FundingId),
    FundingAmount(FundingId),
    FundingShorter {
        local: u64,
        history: u64,
    },
    /// The history's executions of this order are on the other side.
    ExecutionSide(ClientOrderId),
    /// The history's executed quantity of this order contradicts local
    /// facts (a final or reported cumulative, a settled order's total).
    OrderExecutions(ClientOrderId),
    /// The order lifecycle is not established by the evidence: a live order
    /// missing from the open orders, a terminal or unacknowledged order
    /// reported open, or a confirmed field that differs.
    OrderLifecycle {
        client_id: ClientOrderId,
        field: OrderField,
    },
    /// An open order the engine does not retain live.
    UnknownOpenOrder(ClientOrderId),
    /// The authoritative history implies accounting outside the
    /// representable range: the truth cannot be held locally.
    Arithmetic,

    // Internal invariant: the engine cannot vouch for its own result.
    /// The candidate failed its own verification (derived conditions,
    /// reservations or preallocated footprint). Never expected; refused
    /// rather than committed, and raises `AccountingDivergence`.
    CandidateInconsistent,
}

/// Classes of refusal, by what they say about local state.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RefusalClass {
    /// Nothing concluded (no recovery, undetermined lifecycle, evidence
    /// without authority).
    Inconclusive,
    /// The evidence does not describe the current state.
    Stale,
    /// The evidence itself is unusable.
    InvalidEvidence,
    /// Configured resources are insufficient; nothing about local facts.
    ResourceExhaustion,
    /// Valid current authoritative evidence contradicts local facts or
    /// cannot be represented: raises an `AccountingDivergence` obligation
    /// (fail closed).
    Contradiction,
    /// The engine's own verification failed: raises an
    /// `AccountingDivergence` obligation (fail closed).
    InternalInvariant,
}

impl RefusalClass {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Inconclusive => "inconclusive",
            Self::Stale => "stale",
            Self::InvalidEvidence => "invalid_evidence",
            Self::ResourceExhaustion => "resource_exhaustion",
            Self::Contradiction => "contradiction",
            Self::InternalInvariant => "internal_invariant",
        }
    }

    /// Whether a refusal of this class raises `AccountingDivergence`.
    pub const fn fails_closed(self) -> bool {
        matches!(self, Self::Contradiction | Self::InternalInvariant)
    }
}

impl RestatementError {
    pub const fn class(&self) -> RefusalClass {
        match self {
            Self::NoRecovery
            | Self::UncertainOutcomes(_)
            | Self::PendingAmendment(_)
            | Self::ProvenanceInsufficient => RefusalClass::Inconclusive,
            Self::StaleRecovery { .. }
            | Self::BoundaryInvalidated { .. }
            | Self::StaleEvidence { .. } => RefusalClass::Stale,
            Self::ProvenanceInadmissible
            | Self::SessionMismatch
            | Self::InstrumentMismatch
            | Self::CurrencyMismatch
            | Self::OpeningNotFlat
            | Self::DeclaredCount { .. }
            | Self::OrderingKey(_)
            | Self::ZeroQuantity(_)
            | Self::DuplicateExecution(_)
            | Self::ConflictingExecution(_)
            | Self::FundingOrder(_)
            | Self::PositionMismatch { .. }
            | Self::OpenOrderEvidence(_)
            | Self::OpenOrderCumulative(_)
            | Self::MixedSides(_) => RefusalClass::InvalidEvidence,
            Self::Budget(_)
            | Self::HistoryTooLarge
            | Self::Capacity(_)
            | Self::SequenceExhausted => RefusalClass::ResourceExhaustion,
            Self::ForeignExecution(_)
            | Self::LocalExecutionMissing(_)
            | Self::ExecutionPayload(_)
            | Self::HistoryShorter { .. }
            | Self::LocalFundingMissing(_)
            | Self::FundingAmount(_)
            | Self::FundingShorter { .. }
            | Self::ExecutionSide(_)
            | Self::OrderExecutions(_)
            | Self::OrderLifecycle { .. }
            | Self::UnknownOpenOrder(_)
            | Self::Arithmetic => RefusalClass::Contradiction,
            Self::CandidateInconsistent => RefusalClass::InternalInvariant,
        }
    }
}

/// Accounting figures at one point, for the audit.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct AccountingSnapshot {
    pub position: SignedQuantity,
    pub entry_cost: Notional,
    pub realized: Pnl,
    pub fees: Fee,
    pub funding: Funding,
    pub fills: u64,
    pub fundings: u64,
    /// Highest funding identifier ever evicted from the deduplication
    /// ledger (never decreases, Lot 04-R3 decision 27).
    pub funding_watermark: Option<FundingId>,
}

impl AccountingSnapshot {
    pub fn of(position: &PositionManager) -> Self {
        Self {
            position: position.quantity(),
            entry_cost: position.entry_cost(),
            realized: position.realized(),
            fees: position.fees(),
            funding: position.funding(),
            fills: position.fills_applied(),
            fundings: position.fundings_applied(),
            funding_watermark: position.funding_watermark(),
        }
    }
}

/// What a committed restatement changed.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RestatementDecision {
    /// History executions and fundings that were not applied locally.
    pub added_executions: u64,
    pub added_fundings: u64,
    /// Retained orders whose executions changed, and those that settled.
    pub orders_updated: u32,
    pub orders_settled: u32,
    /// Execution identities remembered after the rebuild.
    pub identities_retained: u32,
    pub accounting_changed: bool,
    pub resolutions: RestatementResolutions,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RestatementResult {
    Committed(RestatementDecision),
    Refused(RestatementError),
}

/// Audit record of one restatement attempt. With the journaled evidence
/// (the `Restate` input) it lets an auditor reproduce the original
/// accounting, the evidence, the decision, the corrected accounting, the
/// resolved and remaining obligations and the resulting exposure. The
/// journal records it after the input; replay must regenerate it equal.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RestatementAudit {
    /// Attempt number, from 1.
    pub ordinal: u64,
    /// Venue facts processed when the attempt ran.
    pub venue_sequence: u64,
    pub boundary: EvidenceBoundary,
    pub provenance: HistoryProvenance,
    /// Deterministic 64-bit fingerprint of the evidence (not a MAC); `None`
    /// when admission refused it before fingerprinting (stale boundary,
    /// budget, provenance), so a refusal costs O(1).
    pub evidence_digest: Option<u64>,
    /// The budget decision: the modeled footprint when admitted.
    pub footprint: Option<RecoveryFootprint>,
    pub history_executions: u64,
    pub history_fundings: u64,
    pub before: AccountingSnapshot,
    /// Equal to `before` when refused.
    pub after: AccountingSnapshot,
    pub exposure_before: Exposure,
    pub exposure_after: Exposure,
    /// Obligations remaining after the attempt.
    pub remaining: ReasonSet,
    pub result: RestatementResult,
}

/// Counters of recovery activity. Never reset; they saturate.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct RestatementCounters {
    pub recoveries_started: u64,
    pub recoveries_abandoned: u64,
    pub attempts: u64,
    pub committed: u64,
    pub refused_inconclusive: u64,
    pub refused_stale: u64,
    pub refused_invalid: u64,
    pub refused_resource: u64,
    pub refused_contradiction: u64,
    pub refused_internal: u64,
}

/// One order's executions in the history.
#[derive(Clone, Copy, Debug)]
pub(super) struct OrderTotal {
    client_id: ClientOrderId,
    side: Side,
    quantity: u128,
    count: u64,
}

/// Result of qualification: the reconstructed values and the plan of the
/// order changes, computed without mutation.
struct Qualified {
    accounting: PositionAccounting,
    fees: Fee,
    funding: Funding,
    /// Restated order per retained slot.
    orders: Vec<(u32, Order)>,
    /// Orders that stay live (their execution identities are pinned),
    /// sorted.
    pinned: Vec<ClientOrderId>,
    /// History execution identities with their positions, sorted.
    ids: Vec<(ExecutionId, u32)>,
}

struct Prepared {
    state: Box<TradingState>,
    decision: RestatementDecision,
}

fn bump(counter: &mut u64) {
    *counter = counter.saturating_add(1);
}

fn fold(hash: u64, value: u128) -> u64 {
    mix64(mix64(hash ^ value as u64) ^ (value >> 64) as u64)
}

/// Deterministic fingerprint of the evidence: every field, in order.
fn digest(evidence: &RestatementEvidence) -> u64 {
    let mut h = 0x0420_2000_0000_0001;
    let side = |side: Side| u128::from(side == Side::Buy);
    h = fold(h, u128::from(evidence.boundary.recovery.get()));
    h = fold(h, u128::from(evidence.boundary.venue_sequence));
    h = fold(h, u128::from(evidence.session.get()));
    h = fold(h, u128::from(evidence.instrument.get()));
    h = fold(h, u128::from(evidence.currency.get()));
    h = fold(h, evidence.provenance.code());
    h = fold(h, evidence.position.atoms() as u128);
    for order in &evidence.open_orders {
        for value in [
            order.client_id.as_u128(),
            u128::from(order.exchange_id.get()),
            side(order.side),
            u128::from(order.price.atoms()),
            u128::from(order.quantity.atoms()),
            u128::from(order.cumulative_filled.atoms()),
            order.remaining.map_or(u128::MAX, |q| u128::from(q.atoms())),
            order.status as u128,
        ] {
            h = fold(h, value);
        }
    }
    let history = &evidence.history;
    h = fold(h, history.opening_position.atoms() as u128);
    h = fold(h, u128::from(history.declared_executions));
    h = fold(h, u128::from(history.declared_fundings));
    for ordered in &history.executions {
        let e = &ordered.execution;
        for value in [
            u128::from(ordered.sequence),
            e.execution_id.get(),
            e.client_id.as_u128(),
            side(e.side),
            u128::from(e.price.atoms()),
            u128::from(e.quantity.atoms()),
            e.fee.atoms() as u128,
            u128::from(e.fee_currency.get()),
        ] {
            h = fold(h, value);
        }
    }
    for funding in &history.fundings {
        h = fold(h, u128::from(funding.id.get()));
        h = fold(h, funding.amount.atoms() as u128);
        h = fold(h, u128::from(funding.currency.get()));
    }
    h
}

/// Checks the open-order evidence on its own (no local state).
fn check_open_orders(open_orders: &[ReportedOrder]) -> Result<(), RestatementError> {
    let mut previous: Option<ClientOrderId> = None;
    for reported in open_orders {
        let client_id = reported.client_id;
        let remaining_ok = reported
            .quantity
            .atoms()
            .checked_sub(reported.cumulative_filled.atoms())
            .is_some_and(|remaining| reported.remaining.is_none_or(|r| r.atoms() == remaining));
        if previous.is_some_and(|previous| previous >= client_id)
            || !remaining_ok
            || reported.cumulative_filled >= reported.quantity
            || reported.status != ReportedStatus::Open
        {
            return Err(RestatementError::OpenOrderEvidence(client_id));
        }
        previous = Some(client_id);
    }
    Ok(())
}

/// How authoritative, complete evidence accounts for one retained or
/// parked event (shared by restatement and history verification).
///
/// - A fill: `Included` when the history holds its execution identity with
///   an identical payload, `Invalid` otherwise (absent, or another payload):
///   the history is complete at the current boundary for the account and
///   instrument (single-session contract), so it covers every execution
///   identity received before the boundary.
/// - A funding in the settlement currency: likewise by funding identity.
///   In another currency: `OutOfScope`, kept (the history lists
///   settlement-currency fundings only).
/// - An order report or cancel confirmation: `Superseded` by the complete
///   open-order evidence and the per-order executions.
/// - Any other event: `NonFinancial`, settled by the complete open-order
///   evidence.
pub(super) fn classify_authoritative(
    event: &UnresolvedEvent,
    settlement: CurrencyId,
    execution: impl Fn(ExecutionId) -> Option<HistoryExecution>,
    funding: impl Fn(FundingId) -> Option<FundingEvent>,
) -> EventResolution {
    match event {
        UnresolvedEvent::Execution(ExecutionEvent::Fill(fill)) => {
            let included = execution(fill.execution_id).is_some_and(|e| {
                fill.order.client_id.is_none_or(|id| id == e.client_id)
                    && fill.side == e.side
                    && fill.price == e.price
                    && fill.quantity == e.quantity
                    && fill.fee == e.fee
                    && fill.fee_currency == e.fee_currency
            });
            if included {
                EventResolution::Included
            } else {
                EventResolution::Invalid
            }
        }
        UnresolvedEvent::Execution(event) if event.is_financial() => EventResolution::Superseded,
        UnresolvedEvent::Execution(_) => EventResolution::NonFinancial,
        UnresolvedEvent::Funding(event)
        | UnresolvedEvent::VenueFunding(FundingSettlement { funding: event, .. })
            if event.currency != settlement =>
        {
            EventResolution::OutOfScope
        }
        // A settlement awaiting attribution is covered like any funding:
        // the authoritative history decides whether it belongs to the
        // account's engine history.
        UnresolvedEvent::Funding(event)
        | UnresolvedEvent::VenueFunding(FundingSettlement { funding: event, .. }) => {
            if funding(event.id).is_some_and(|f| f == *event) {
                EventResolution::Included
            } else {
                EventResolution::Invalid
            }
        }
    }
}

impl TradingState {
    pub(super) fn begin_recovery(&mut self) -> Result<Outcome, ProcessError> {
        let next = match self.recoveries.checked_add(1) {
            Some(next) if !self.sequence_exhausted => next,
            _ => {
                return Err(ProcessError::Restatement(
                    RestatementError::SequenceExhausted,
                ));
            }
        };
        self.recoveries = next;
        let boundary = EvidenceBoundary {
            recovery: RecoveryId(next),
            venue_sequence: self.venue_sequence,
        };
        self.recovery = Some(boundary);
        bump(&mut self.restatements.recoveries_started);
        Ok(Outcome::RecoveryStarted { boundary })
    }

    pub(super) fn abandon_recovery(&mut self) -> Result<Outcome, ProcessError> {
        if self.recovery.take().is_none() {
            return Err(ProcessError::Restatement(RestatementError::NoRecovery));
        }
        bump(&mut self.restatements.recoveries_abandoned);
        Ok(Outcome::RecoveryAbandoned)
    }

    /// Dry run: whether `evidence` would qualify for a restatement now,
    /// whatever its authority (an `InternallyValidated` history can be
    /// checked this way; [`Input::Restate`] would refuse it). Pure (cold
    /// path: it allocates sorted copies of the identifiers within the
    /// recovery budget); it builds no candidate. A successful dry run does
    /// not guarantee the commit (the candidate is verified again).
    pub fn qualify_restatement(
        &self,
        evidence: &RestatementEvidence,
    ) -> Result<(), RestatementError> {
        self.admit_boundary(evidence)?;
        self.admit_budget(evidence)?;
        self.qualify(evidence).map(|_| ())
    }

    /// The open recovery's boundary, the evidence's and the current one must
    /// be equal (O(1)).
    fn admit_boundary(&self, evidence: &RestatementEvidence) -> Result<(), RestatementError> {
        use RestatementError as E;
        let open = self.recovery.ok_or(E::NoRecovery)?;
        if self.sequence_exhausted {
            return Err(E::SequenceExhausted);
        }
        if evidence.boundary.recovery != open.recovery {
            return Err(E::StaleRecovery {
                open: open.recovery,
                evidence: evidence.boundary.recovery,
            });
        }
        if open.venue_sequence != self.venue_sequence {
            return Err(E::BoundaryInvalidated {
                boundary: open.venue_sequence,
                current: self.venue_sequence,
            });
        }
        if evidence.boundary.venue_sequence != open.venue_sequence {
            return Err(E::StaleEvidence {
                boundary: open.venue_sequence,
                evidence: evidence.boundary.venue_sequence,
            });
        }
        Ok(())
    }

    /// The recovery budget (O(1): lengths, declared counts, capacities).
    fn admit_budget(
        &self,
        evidence: &RestatementEvidence,
    ) -> Result<RecoveryFootprint, RestatementError> {
        let demand =
            RecoveryDemand::restatement(evidence, self.orders.capacity(), self.heap_bytes());
        self.budget.admit(&demand).map_err(RestatementError::Budget)
    }

    /// Prepare and commit; see the module documentation.
    pub(super) fn restate(
        &mut self,
        evidence: &RestatementEvidence,
    ) -> Result<Outcome, ProcessError> {
        let ordinal = self.restatements.attempts.saturating_add(1);
        let before = AccountingSnapshot::of(&self.position);
        let exposure_before = self.exposure();
        let venue_sequence = self.venue_sequence;
        // Admission: O(1), no allocation, before any fingerprint or sort.
        let admitted = self.admit_boundary(evidence).and_then(|()| {
            let footprint = self.admit_budget(evidence)?;
            match self.mode.authority(evidence.provenance) {
                EvidenceAuthority::Authoritative => Ok(footprint),
                EvidenceAuthority::Unauthoritative => Err(RestatementError::ProvenanceInsufficient),
                EvidenceAuthority::Inadmissible => Err(RestatementError::ProvenanceInadmissible),
            }
        });
        let footprint = admitted.ok();
        let evidence_digest = footprint.map(|_| digest(evidence));
        let audit = |result, after, exposure_after, remaining| RestatementAudit {
            ordinal,
            venue_sequence,
            boundary: evidence.boundary,
            provenance: evidence.provenance,
            evidence_digest,
            footprint,
            history_executions: evidence.history.executions.len() as u64,
            history_fundings: evidence.history.fundings.len() as u64,
            before,
            after,
            exposure_before,
            exposure_after,
            remaining,
            result,
        };
        match admitted.and_then(|_| self.prepare(evidence)) {
            Ok(Prepared {
                mut state,
                decision,
            }) => {
                state.restatements.attempts = ordinal;
                bump(&mut state.restatements.committed);
                let record = audit(
                    RestatementResult::Committed(decision),
                    AccountingSnapshot::of(&state.position),
                    state.exposure(),
                    state.reconciliation.required(),
                );
                state.last_restatement = Some(record);
                // Commit: one move of the verified candidate. Nothing here
                // can fail; the previous state is dropped.
                *self = *state;
                Ok(Outcome::Restated {
                    ordinal,
                    accounting_changed: decision.accounting_changed,
                })
            }
            Err(error) => {
                let class = error.class();
                if class.fails_closed() {
                    self.reconciliation
                        .raise_unbacked(ReconciliationReason::AccountingDivergence);
                }
                let record = audit(
                    RestatementResult::Refused(error),
                    before,
                    self.exposure(),
                    self.reconciliation.required(),
                );
                self.restatements.attempts = ordinal;
                let counters = &mut self.restatements;
                bump(match class {
                    RefusalClass::Inconclusive => &mut counters.refused_inconclusive,
                    RefusalClass::Stale => &mut counters.refused_stale,
                    RefusalClass::InvalidEvidence => &mut counters.refused_invalid,
                    RefusalClass::ResourceExhaustion => &mut counters.refused_resource,
                    RefusalClass::Contradiction => &mut counters.refused_contradiction,
                    RefusalClass::InternalInvariant => &mut counters.refused_internal,
                });
                self.last_restatement = Some(record);
                Err(ProcessError::Restatement(error))
            }
        }
    }

    /// Every check that needs no candidate, after admission. Pure.
    fn qualify(&self, evidence: &RestatementEvidence) -> Result<Qualified, RestatementError> {
        use RestatementError as E;
        // Lifecycle determinable (no allocation before it).
        let uncertain = self.orders.uncertain_orders();
        if uncertain > 0 {
            return Err(E::UncertainOutcomes(uncertain));
        }
        if let Some((_, order)) = self
            .orders
            .orders()
            .find(|(_, order)| order.pending_amend().is_some())
        {
            return Err(E::PendingAmendment(order.client_id()));
        }

        // Identity, currency, starting state, completeness header.
        let history = &evidence.history;
        let currency = self.position.currency();
        if evidence.session != self.orders.id_sequence().session() {
            return Err(E::SessionMismatch);
        }
        if evidence.instrument != self.instrument {
            return Err(E::InstrumentMismatch);
        }
        if evidence.currency != currency {
            return Err(E::CurrencyMismatch);
        }
        if !history.opening_position.is_zero() {
            return Err(E::OpeningNotFlat);
        }
        if history.declared_executions != history.executions.len() as u64
            || history.declared_fundings != history.fundings.len() as u64
        {
            return Err(E::DeclaredCount {
                executions: history.declared_executions,
                fundings: history.declared_fundings,
            });
        }
        let executions = &history.executions;
        if u32::try_from(executions.len()).is_err() {
            return Err(E::HistoryTooLarge);
        }

        // The history on its own: ordering keys, quantities, currencies,
        // identity uniqueness, funding order.
        let mut previous: Option<u64> = None;
        for (at, ordered) in executions.iter().enumerate() {
            let e = &ordered.execution;
            if previous.is_some_and(|previous| ordered.sequence <= previous) {
                return Err(E::OrderingKey(at));
            }
            previous = Some(ordered.sequence);
            if e.quantity.is_zero() {
                return Err(E::ZeroQuantity(e.execution_id));
            }
            if e.fee_currency != currency {
                return Err(E::CurrencyMismatch);
            }
        }
        let mut ids: Vec<(ExecutionId, u32)> = executions
            .iter()
            .enumerate()
            .map(|(at, e)| (e.execution.execution_id, at as u32))
            .collect();
        ids.sort_unstable();
        if let Some(pair) = ids.windows(2).find(|pair| pair[0].0 == pair[1].0) {
            let (a, b) = (pair[0].1 as usize, pair[1].1 as usize);
            return Err(if executions[a].execution == executions[b].execution {
                E::DuplicateExecution(pair[0].0)
            } else {
                E::ConflictingExecution(pair[0].0)
            });
        }
        let mut last_funding: Option<FundingId> = None;
        for funding in &history.fundings {
            if funding.currency != currency {
                return Err(E::CurrencyMismatch);
            }
            if last_funding.is_some_and(|last| funding.id <= last) {
                return Err(E::FundingOrder(funding.id));
            }
            last_funding = Some(funding.id);
        }

        // Reconstruction in authoritative order (exact, checked).
        let mut accounting = PositionAccounting::FLAT;
        let mut fees = Fee::ZERO;
        for ordered in executions {
            let e = &ordered.execution;
            accounting = accounting
                .after_fill(e.side, e.price, e.quantity)
                .map_err(|_| E::Arithmetic)?
                .0;
            fees = fees.checked_add(e.fee).ok_or(E::Arithmetic)?;
        }
        let mut funding = Funding::ZERO;
        for event in &history.fundings {
            funding = funding.checked_add(event.amount).ok_or(E::Arithmetic)?;
        }
        if accounting.quantity() != evidence.position {
            return Err(E::PositionMismatch {
                history: accounting.quantity(),
                reported: evidence.position,
            });
        }

        // Per-order executed quantities, and alignment with the open orders.
        check_open_orders(&evidence.open_orders)?;
        let mut by_order: Vec<(ClientOrderId, Side, u64)> = executions
            .iter()
            .map(|o| {
                let e = &o.execution;
                (e.client_id, e.side, e.quantity.atoms())
            })
            .collect();
        by_order.sort_unstable_by_key(|(client, _, _)| *client);
        let mut totals: Vec<OrderTotal> = Vec::with_capacity(by_order.len());
        for (client_id, side, quantity) in by_order {
            match totals.last_mut() {
                Some(total) if total.client_id == client_id => {
                    if total.side != side {
                        return Err(E::MixedSides(client_id));
                    }
                    total.quantity += u128::from(quantity);
                    total.count += 1;
                }
                _ => totals.push(OrderTotal {
                    client_id,
                    side,
                    quantity: u128::from(quantity),
                    count: 1,
                }),
            }
        }
        let total_of = |client_id: ClientOrderId| {
            totals
                .binary_search_by_key(&client_id, |t| t.client_id)
                .ok()
                .map(|at| totals[at])
        };
        for reported in &evidence.open_orders {
            let executed = total_of(reported.client_id).map_or(0, |t| t.quantity);
            if executed != u128::from(reported.cumulative_filled.atoms()) {
                return Err(E::OpenOrderCumulative(reported.client_id));
            }
        }

        // Against local facts (contradictions from here on).
        let issued = self.orders.id_sequence();
        if let Some(foreign) = totals.iter().find(|t| !issued.has_issued(t.client_id)) {
            return Err(E::ForeignExecution(foreign.client_id));
        }
        let local_fills = self.position.fills_applied();
        if local_fills > executions.len() as u64 {
            return Err(E::HistoryShorter {
                local: local_fills,
                history: executions.len() as u64,
            });
        }
        for record in self.orders.remembered_executions() {
            let at = ids
                .binary_search_by_key(&record.execution_id, |(id, _)| *id)
                .map_err(|_| E::LocalExecutionMissing(record.execution_id))?;
            let e = &executions[ids[at].1 as usize].execution;
            if record.client_id != e.client_id
                || record.side != e.side
                || record.price != e.price
                || record.quantity != e.quantity
                || record.fee != e.fee
                || record.fee_currency != e.fee_currency
            {
                return Err(E::ExecutionPayload(record.execution_id));
            }
        }
        let local_fundings = self.position.fundings_applied();
        if local_fundings > history.fundings.len() as u64 {
            return Err(E::FundingShorter {
                local: local_fundings,
                history: history.fundings.len() as u64,
            });
        }
        for (id, amount) in self.position.remembered_fundings() {
            let at = history
                .fundings
                .binary_search_by_key(&id, |f| f.id)
                .map_err(|_| E::LocalFundingMissing(id))?;
            if history.fundings[at].amount != amount {
                return Err(E::FundingAmount(id));
            }
        }

        // Order lifecycle: every open order is a live local order with the
        // same confirmed fields; every live local order is open.
        for reported in &evidence.open_orders {
            let client_id = reported.client_id;
            let Some(order) = self.orders.by_client(client_id) else {
                return Err(E::UnknownOpenOrder(client_id));
            };
            let field = if order.status().is_terminal() || !order.is_acknowledged() {
                Some(OrderField::Status)
            } else if order.exchange_id() != Some(reported.exchange_id) {
                Some(OrderField::ExchangeId)
            } else if order.side() != reported.side {
                Some(OrderField::Side)
            } else if order.price() != reported.price {
                Some(OrderField::Price)
            } else if order.quantity() != reported.quantity {
                Some(OrderField::Quantity)
            } else {
                None
            };
            if let Some(field) = field {
                return Err(E::OrderLifecycle { client_id, field });
            }
        }
        let retained = self.orders.retained();
        let mut orders = Vec::with_capacity(retained);
        let mut pinned = Vec::with_capacity(retained);
        let mut pinned_records: u64 = 0;
        for (handle, order) in self.orders.orders() {
            let client_id = order.client_id();
            let live = !order.status().is_terminal();
            if live
                && evidence
                    .open_orders
                    .binary_search_by_key(&client_id, |r| r.client_id)
                    .is_err()
            {
                return Err(E::OrderLifecycle {
                    client_id,
                    field: OrderField::Missing,
                });
            }
            let total = total_of(client_id);
            if total.is_some_and(|t| t.side != order.side()) {
                return Err(E::ExecutionSide(client_id));
            }
            let executed = total.map_or(0, |t| t.quantity);
            let executed = u64::try_from(executed).map_err(|_| E::Arithmetic)?;
            let next = order
                .restated(Quantity::from_atoms(executed))
                .map_err(|_| E::OrderExecutions(client_id))?;
            if !next.is_settled() {
                pinned.push(client_id);
                pinned_records += total.map_or(0, |t| t.count);
            }
            orders.push((handle.index(), next));
        }
        if pinned_records > self.orders.execution_capacity() as u64 {
            return Err(E::Capacity(StoreKind::ExecutionIdentities));
        }
        pinned.sort_unstable();
        for tombstone in self.orders.tombstones() {
            let total = total_of(tombstone.client_id);
            if total.is_some_and(|t| t.side != tombstone.side) {
                return Err(E::ExecutionSide(tombstone.client_id));
            }
            if total.map_or(0, |t| t.quantity) != u128::from(tombstone.cumulative_filled.atoms()) {
                return Err(E::OrderExecutions(tombstone.client_id));
            }
        }
        Ok(Qualified {
            accounting,
            fees,
            funding,
            orders,
            pinned,
            ids,
        })
    }

    /// Qualifies the evidence, then builds and verifies a candidate state
    /// (a clone; cold path). Live state is never mutated here. Called only
    /// after admission (authoritative evidence at the current boundary).
    fn prepare(&self, evidence: &RestatementEvidence) -> Result<Prepared, RestatementError> {
        let qualified = self.qualify(evidence)?;
        let history = &evidence.history;
        let executions = &history.executions;
        let mut state = Box::new(self.clone());
        // The stores clone with their reserved capacity (`clone_reserved`):
        // the committed state keeps the preallocated footprint and never
        // allocates on the engine path (checked here and by the allocation
        // tests).
        if state.heap_bytes() != self.heap_bytes() {
            return Err(RestatementError::CandidateInconsistent);
        }
        state.position.restate(
            qualified.accounting,
            qualified.fees,
            qualified.funding,
            executions.len() as u64,
            &history.fundings,
        );
        state
            .orders
            .rebuild_executions(executions.iter().map(|o| &o.execution), |client| {
                qualified.pinned.binary_search(&client).is_ok()
            })
            .map_err(|_| RestatementError::Capacity(StoreKind::ExecutionIdentities))?;
        let (mut updated, mut settled) = (0_u32, 0_u32);
        for &(slot, next) in &qualified.orders {
            if state.orders.order_at(slot) != next {
                updated += 1;
            }
            if state.orders.restate_order(slot, next) {
                settled += 1;
            }
        }
        let execution = |id: ExecutionId| {
            qualified
                .ids
                .binary_search_by_key(&id, |(id, _)| *id)
                .ok()
                .map(|at| executions[qualified.ids[at].1 as usize].execution)
        };
        let funding = |id: FundingId| {
            history
                .fundings
                .binary_search_by_key(&id, |f| f.id)
                .ok()
                .map(|at| history.fundings[at])
        };
        let settlement = self.position.currency();
        let resolutions = state.reconciliation.resolve_with_evidence(
            Resolution::Restatement,
            |event| classify_authoritative(event, settlement, execution, funding),
            true,
        );
        state.verified = Some(super::Verified {
            fills: executions.len() as u64,
            fundings: history.fundings.len() as u64,
            restated: true,
            provenance: evidence.provenance,
        });
        state.recovery = None;

        // Verify the complete candidate before it may be committed.
        let consistent = state.orders.uncertain_orders() == 0
            && state.orders.orders_missing_executions() == 0
            && state.position.quantity() == evidence.position
            && state.position.funding_watermark() >= self.position.funding_watermark()
            && state.reservations_match_scan();
        if !consistent {
            return Err(RestatementError::CandidateInconsistent);
        }
        if let Err(error) = state.verify_orders(&evidence.open_orders) {
            return Err(match error {
                super::ReconcileError::OrderMismatch { client_id, field } => {
                    RestatementError::OrderLifecycle { client_id, field }
                }
                _ => RestatementError::CandidateInconsistent,
            });
        }
        let before = AccountingSnapshot::of(&self.position);
        let decision = RestatementDecision {
            added_executions: executions.len() as u64 - self.position.fills_applied(),
            added_fundings: history.fundings.len() as u64 - self.position.fundings_applied(),
            orders_updated: updated,
            orders_settled: settled,
            identities_retained: state.orders.remembered_execution_count() as u32,
            accounting_changed: AccountingSnapshot::of(&state.position) != before,
            resolutions,
        };
        Ok(Prepared { state, decision })
    }

    /// Reservation aggregates against a full scan of retained orders (cold
    /// path verification of a candidate).
    fn reservations_match_scan(&self) -> bool {
        use mm_domain::wide::U256;
        let mut scanned = [(0_u128, U256::ZERO, 0_usize); 2];
        for (_, order) in self.orders.orders() {
            let (quantity, notional, count) = &mut scanned[usize::from(order.side() == Side::Sell)];
            *quantity += u128::from(order.reserved().atoms());
            let Some(sum) = notional.checked_add(U256::from_u128(order.reserved_notional_atoms()))
            else {
                return false;
            };
            *notional = sum;
            *count += 1;
        }
        let aggregate = self.orders.reservations();
        [aggregate.buy, aggregate.sell]
            .map(|side| (side.quantity.atoms(), side.notional_atoms, side.retained))
            == scanned
    }
}

/// Convenience for producers: wraps evidence into the journaled input.
impl From<RestatementEvidence> for Input {
    fn from(evidence: RestatementEvidence) -> Self {
        Input::Restate(Box::new(evidence))
    }
}

#[cfg(test)]
mod tests {
    //! White-box checks of counters that cannot be exhausted through inputs
    //! in a test's lifetime (2⁶⁴ inputs).

    use super::{RestatementError, TradingState};
    use crate::trading::{ExecutionMode, Input, ProcessError, TradingConfig};
    use mm_domain::{CurrencyId, InstrumentId, SessionId};

    fn state() -> TradingState {
        let config = TradingConfig {
            mode: ExecutionMode::Simulation,
            ..TradingConfig::new(
                InstrumentId::new(1).expect("nonzero"),
                SessionId::new(1).expect("nonzero"),
                CurrencyId::new(1).expect("nonzero"),
            )
        };
        TradingState::new(config).expect("valid")
    }

    #[test]
    fn recovery_identities_never_wrap() {
        let mut state = state();
        state.recoveries = u64::MAX - 1;
        assert!(matches!(
            state.process(&Input::BeginRecovery),
            Ok(crate::trading::Outcome::RecoveryStarted { boundary })
                if boundary.recovery.get() == u64::MAX
        ));
        assert_eq!(
            state.process(&Input::BeginRecovery),
            Err(ProcessError::Restatement(
                RestatementError::SequenceExhausted
            ))
        );
        // The recovery that was open stays open: placement stays blocked.
        assert!(state.recovery().is_some());
        assert!(state.placement_block().is_some());
    }

    #[test]
    fn the_venue_sequence_never_wraps() {
        let mut state = state();
        state.venue_sequence = u64::MAX - 1;
        let observe = Input::PositionObservation(mm_domain::SignedQuantity::ZERO);
        state.process(&observe).expect("consistent");
        assert_eq!(state.venue_sequence(), u64::MAX);
        assert!(!state.sequence_exhausted);
        state.process(&observe).expect("still processed");
        assert_eq!(state.venue_sequence(), u64::MAX, "saturated, not wrapped");
        assert!(state.sequence_exhausted, "latched");
        // No boundary can be represented any more: a recovery cannot open.
        assert_eq!(
            state.process(&Input::BeginRecovery),
            Err(ProcessError::Restatement(
                RestatementError::SequenceExhausted
            ))
        );
    }
}
