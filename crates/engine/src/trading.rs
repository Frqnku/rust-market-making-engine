//! The single-writer trading state: order manager, position manager, request
//! ledger and reconciliation, mutated only through [`TradingState::process`].
//!
//! Every input is processed atomically. Fallible work (identity and request
//! correlation, deduplication, lifecycle checks, checked arithmetic, capacity
//! checks) runs first and produces plans; plans are committed by code that
//! cannot fail. A refused input changes no financial state (orders, position,
//! fees, funding, reservations, execution identities); it may raise a
//! reconciliation obligation, retain the event and update counters.
//!
//! Accounting applies executions in engine input order. It is *provisional*
//! until a verified authoritative history reproduces it exactly
//! ([`AccountingStatus`]); WAC results depend on execution order, and input
//! order is not proven to be venue execution order.
//!
//! This is atomicity in memory only. Crash consistency requires the
//! write-ahead journal of [`crate::journal`], whose durable form is Lot 08.
//!
//! Authorization (Lot 04-R3) is separate from accounting: see
//! [`TradingState::authorization`]. Two guarantees are enforced by the type
//! system. Nothing outside this crate can construct a venue attestation, so
//! no evidence can claim external authentication:
//!
//! ```compile_fail
//! let _ = mm_engine::VenueAttestation { _sealed: () };
//! ```
//!
//! and the execution mode is fixed by the configuration (no input or public
//! method changes it):
//!
//! ```compile_fail
//! fn switch(state: &mut mm_engine::TradingState) {
//!     state.mode = mm_engine::ExecutionMode::Simulation;
//! }
//! ```

use crate::MonotonicNanos;
use crate::attribution::{
    FundingSettlement, Recorded, TimedFill, Timeline, TimelineView, Unattributed,
};
use crate::execution::{ExecutionEvent, Fill, FundingEvent, RequestAnswer};
use crate::orders::{
    ConfigError, Exposure, IdentityError, Located, OrderHandle, OrderManager, OrderManagerConfig,
    OrderPlan, OrderReservations, PlaceError, PlacePlan, Tombstone, execution_record,
};
use crate::position::{
    DEFAULT_FUNDING_CAPACITY, FundingError, FundingOutcome, PnlReport, PositionManager, Valuation,
};
use crate::reconciliation::{
    DEFAULT_UNRESOLVED_CAPACITY, EventResolution, PlacementBlock, ReasonSet, Reconciliation,
    ReconciliationReason, Resolution, UnresolvedEvent, UnresolvedId,
};
use crate::requests::{
    Correlation, DEFAULT_REQUEST_CAPACITY, RequestFault, RequestLedger, RequestOutcome,
    RequestRecord, correlate,
};
use mm_domain::{
    AccountingError, ClientOrderId, CurrencyId, ExchangeOrderId, ExecutionId, Fee, FillEffect,
    Funding, FundingId, InstrumentId, NoChange, Order, OrderError, OrderParams, OrderStatus,
    PositionAccounting, Price, Quantity, ReportedStatus, RequestId, RequestKind, SessionId, Side,
    SignedQuantity, Transition,
};

mod authorization;
mod budget;
mod restatement;

pub use authorization::{AuthorizationDenied, EvidenceAuthority, ExecutionMode};
pub use budget::{BudgetError, RecoveryBudget, RecoveryDemand, RecoveryFootprint, RecoveryWork};
pub use restatement::{
    AccountingSnapshot, EvidenceBoundary, HistoryProvenance, OrderedExecution, RecoveryId,
    RefusalClass, RestatementAudit, RestatementCounters, RestatementDecision, RestatementError,
    RestatementEvidence, RestatementHistory, RestatementResult, StoreKind, VenueAttestation,
};

/// Byte-model constants of the recovery budget.
pub mod recovery_budget {
    pub use super::budget::{
        AUDIT_BYTES, CANDIDATE_INLINE_BYTES, EVIDENCE_EXECUTION_BYTES, EVIDENCE_FUNDING_BYTES,
        EVIDENCE_HEADER_BYTES, EVIDENCE_HISTORY_EXECUTION_BYTES, EVIDENCE_OPEN_ORDER_BYTES,
        QUALIFICATION_EXECUTION_BYTES, QUALIFICATION_ORDER_BYTES, VERIFICATION_EXECUTION_BYTES,
        VERIFICATION_FUNDING_BYTES,
    };
}
use std::fmt;
use std::time::Duration;

/// Startup configuration of the trading state.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TradingConfig {
    /// The single instrument this state accounts for (catalog identity).
    pub instrument: InstrumentId,
    pub orders: OrderManagerConfig,
    /// Settlement currency of fees, funding and PnL.
    pub currency: CurrencyId,
    pub funding_capacity: usize,
    pub unresolved_capacity: usize,
    /// Request records remembered to correlate late answers.
    pub request_capacity: usize,
    /// First request identifier of the session (resume above the durable
    /// high-water mark after a restart, Lot 08).
    pub first_request_id: u64,
    /// Where exposure-increasing orders go; `Venue` (fail closed) by
    /// default. Part of the journal header: no input changes it.
    pub mode: ExecutionMode,
    /// Limits on history verification and restatement work.
    pub recovery: RecoveryBudget,
}

impl TradingConfig {
    /// Default capacities: 4,096 orders, 4,096 tombstones, 16,384 execution
    /// identities, 1,024 funding identities, 256 unresolved events, 8,192
    /// request records; the default [`RecoveryBudget`]; venue-connected mode
    /// (every exposure-increasing action refused until Lot 08: a simulation
    /// must say so explicitly).
    pub const fn new(instrument: InstrumentId, session: SessionId, currency: CurrencyId) -> Self {
        Self {
            instrument,
            orders: OrderManagerConfig::new(session),
            currency,
            funding_capacity: DEFAULT_FUNDING_CAPACITY,
            unresolved_capacity: DEFAULT_UNRESOLVED_CAPACITY,
            request_capacity: DEFAULT_REQUEST_CAPACITY,
            first_request_id: 1,
            mode: ExecutionMode::Venue,
            recovery: RecoveryBudget::DEFAULT,
        }
    }
}

/// One order the venue reports open, with every confirmed business field.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ReportedOrder {
    pub client_id: ClientOrderId,
    pub exchange_id: ExchangeOrderId,
    pub side: Side,
    /// Limit price in force.
    pub price: Price,
    /// Total quantity in force.
    pub quantity: Quantity,
    pub cumulative_filled: Quantity,
    /// Remaining quantity when the venue supplies it independently; it must
    /// equal `quantity − cumulative_filled`.
    pub remaining: Option<Quantity>,
    /// Must be `Open`: the evidence lists open orders only.
    pub status: ReportedStatus,
}

/// One execution of the venue's account history.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct HistoryExecution {
    pub execution_id: ExecutionId,
    pub client_id: ClientOrderId,
    pub side: Side,
    pub price: Price,
    pub quantity: Quantity,
    pub fee: Fee,
    pub fee_currency: CurrencyId,
}

/// The venue's complete account history for the instrument since the
/// session started flat, executions in venue execution order.
///
/// Contract (Lot 08): obtained from the venue's authoritative history with a
/// continuity proof (no gap from session start to the evidence point), in
/// execution order as the venue defines it. Lot 04 verifies its internal
/// consistency and that it reproduces local state exactly; it cannot verify
/// its provenance.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AccountHistory {
    pub executions: Vec<HistoryExecution>,
    pub fundings: Vec<FundingEvent>,
}

/// Venue state used to verify local state. It never overwrites local
/// accounting: corrections arrive as ordinary events (missing fills, status
/// reports) before reconciliation, or through an explicit restatement.
///
/// It describes the state at `venue_sequence` (the engine's count of venue
/// facts when it was collected) and must still be current when processed.
/// Only evidence authoritative for the execution mode resolves
/// obligations; any evidence that disagrees with local state fails closed.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReconciliationEvidence {
    /// Consistency boundary: [`TradingState::venue_sequence`] when the
    /// evidence was collected (Lot 04-R3).
    pub venue_sequence: u64,
    /// Where the evidence comes from; decides what it may resolve.
    pub provenance: HistoryProvenance,
    pub position: SignedQuantity,
    /// Every order the venue reports open, sorted by client identifier.
    pub open_orders: Vec<ReportedOrder>,
    /// Complete history; required to resolve financial obligations.
    pub history: Option<AccountHistory>,
}

/// One input to the writer, in engine sequence order. Inputs are the unit of
/// journaling and replay.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Input {
    /// Register a new order with the next client identifier.
    Place(OrderParams),
    Cancel {
        client_id: ClientOrderId,
    },
    Amend {
        client_id: ClientOrderId,
        price: Price,
        quantity: Quantity,
    },
    /// Request cancellation of `client_id` and register `replacement` in one
    /// step. Both orders stay reserved until the cancellation is confirmed.
    CancelReplace {
        client_id: ClientOrderId,
        replacement: OrderParams,
    },
    Execution(ExecutionEvent),
    /// A funding settlement the engine is authoritative for: the simulated
    /// venue, and journal records written before Lot 08-C-R2. Venue
    /// settlements use [`Input::VenueFunding`].
    Funding(FundingEvent),
    /// A venue fill with its venue time and the venue position before it
    /// (Lot 08-C-R2): applied like [`Input::Execution`] and traced for
    /// funding attribution (ADR 0020).
    VenueFill(TimedFill),
    /// A venue funding settlement with the venue position it was paid on.
    /// Applied only when the engine proves the whole position at the
    /// settlement time was its own; otherwise retained (ADR 0020).
    VenueFunding(FundingSettlement),
    /// A foreign or unattributable fill changed the venue position at this
    /// venue time without an engine fill.
    ForeignActivity {
        venue_time_ms: u64,
    },
    /// A venue position observation, compared with the local position.
    PositionObservation(SignedQuantity),
    /// Reprocess one retained event (explicit per-event resolution).
    Retry {
        id: UnresolvedId,
    },
    Reconcile(ReconciliationEvidence),
    /// Opens (or re-arms) a recovery: placements and amendments are blocked
    /// until it ends, cancellations stay available. Fixes the consistency
    /// boundary that restatement evidence must be collected at.
    BeginRecovery,
    /// Ends the open recovery without restating; obligations stay.
    AbandonRecovery,
    /// Restates accounting from complete qualified evidence collected at the
    /// open recovery's boundary (Lot 04-R2, ADR 0008). Distinct from
    /// [`Input::Reconcile`], which never replaces accounting.
    Restate(Box<RestatementEvidence>),
}

/// How the current accounting figures were established. A status says
/// nothing about permission to emit orders ([`TradingState::authorization`]);
/// the provenance of the evidence behind it is
/// [`TradingState::accounting_provenance`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AccountingStatus {
    /// Applied in input order, not verified against venue order.
    Provisional,
    /// A verified complete history reproduced the current state exactly.
    Reconciled,
    /// The current accounting was reconstructed by a committed restatement
    /// from a qualified, authoritative history and nothing changed it since.
    /// In Lot 04 the authority is at most the simulated venue's; nothing is
    /// externally authenticated.
    Restated,
}

/// What an accepted input did.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Outcome {
    Placed {
        handle: OrderHandle,
        client_id: ClientOrderId,
    },
    CancelRequested {
        request_id: RequestId,
    },
    AmendRequested {
        request_id: RequestId,
    },
    Replaced {
        handle: OrderHandle,
        client_id: ClientOrderId,
        cancel_request: RequestId,
    },
    /// An order event changed the order.
    OrderUpdated {
        status: OrderStatus,
        released: bool,
    },
    Filled {
        status: OrderStatus,
        released: bool,
        effect: FillEffect,
    },
    /// The event repeated or predated recorded facts.
    Unchanged(NoChange),
    /// The execution identity was already applied with the same payload.
    DuplicateExecution,
    /// Only a venue identifier not yet bound: retained until attribution.
    AwaitingAttribution,
    Funding(FundingOutcome),
    /// Foreign activity was recorded for funding attribution.
    ForeignActivityRecorded,
    PositionConsistent,
    /// Pending executions or uncertain outcomes make the comparison
    /// meaningless now; nothing is concluded.
    PositionInconclusive,
    /// A retried event was resolved (`Some`) or parked again (`None`).
    Retried(Option<Resolution>),
    /// Position and orders verified; `resolved` retained events resolved;
    /// `remaining` reasons still require evidence.
    Reconciled {
        resolved: usize,
        history_verified: bool,
        remaining: ReasonSet,
    },
    /// A recovery is open at this boundary.
    RecoveryStarted {
        boundary: EvidenceBoundary,
    },
    RecoveryAbandoned,
    /// A restatement committed; its audit is
    /// [`TradingState::last_restatement`].
    Restated {
        ordinal: u64,
        accounting_changed: bool,
    },
}

/// Why a request (cancel, amend, cancel-replace) is refused.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RequestError {
    /// No retained order has this client identifier.
    UnknownOrder,
    Order(OrderError),
    /// The request identifier space is exhausted.
    IdsExhausted,
    /// An amendment or cancel-replace would use one of the last
    /// request identifiers, reserved for cancellations (one per order slot).
    ReservedForCancellation,
}

/// What made an event inapplicable.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EventFault {
    Identity(IdentityError),
    Order(OrderError),
    Accounting(AccountingError),
    Funding(FundingError),
    Request(RequestFault),
    /// The client identifier was never issued or is no longer retained.
    NotRetained,
    /// An execution for a settled order whose identity is not remembered.
    LateExecution,
    /// Same execution identity, different payload.
    ExecutionConflict,
    /// Every execution record is pinned by a retained order.
    ExecutionStoreSaturated,
    ZeroQuantity,
    CurrencyMismatch,
    /// The unresolved store was full: the event could not be retained.
    EventLost,
    /// A venue settlement could not be attributed to the engine.
    FundingUnattributed(Unattributed),
    PositionMismatch {
        local: SignedQuantity,
        reported: SignedQuantity,
    },
}

/// A field in which local and venue order evidence differ.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OrderField {
    /// The local order is absent from the evidence.
    Missing,
    ExchangeId,
    Side,
    Price,
    Quantity,
    Cumulative,
    /// The local order is terminal.
    Status,
}

/// Why a history does not establish accounting integrity.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HistoryMismatch {
    DuplicateExecution(ExecutionId),
    DuplicateFunding(FundingId),
    Currency,
    ExecutionCount {
        local: u64,
        history: u64,
    },
    FundingCount {
        local: u64,
        history: u64,
    },
    /// A locally recorded execution differs from the history's.
    ExecutionPayload(ExecutionId),
    FundingAmount(FundingId),
    /// An order's executions in the history differ from the local ones.
    OrderExecutions(ClientOrderId),
    /// Replaying the history overflows.
    Arithmetic,
    /// Replaying the history in venue order gives other accounting.
    Accounting,
    Fees,
    Funding,
}

/// Why reconciliation failed. Nothing is resolved.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ReconcileError {
    UncertainOutcomes(usize),
    MissingExecutions(usize),
    PositionMismatch {
        local: SignedQuantity,
        reported: SignedQuantity,
    },
    /// The evidence describes another venue sequence than the current one:
    /// it is not current (nothing is concluded or raised).
    StaleEvidence {
        evidence: u64,
        current: u64,
    },
    /// Simulated-venue evidence in a venue-connected session.
    ProvenanceInadmissible,
    /// The evidence exceeds the recovery budget (checked before anything
    /// else).
    Budget(BudgetError),
    /// The venue sequence is exhausted: no boundary can be represented.
    SequenceExhausted,
    /// Evidence orders must be sorted by client identifier, without repeats.
    UnsortedEvidence,
    /// The evidence contradicts itself for this order (cumulative beyond
    /// quantity, wrong remaining quantity, non-open status).
    InconsistentEvidence(ClientOrderId),
    /// A pending amendment makes it impossible to establish which
    /// parameters are in force.
    PendingAmendment(ClientOrderId),
    OrderMismatch {
        client_id: ClientOrderId,
        field: OrderField,
    },
    /// The evidence reports an open order no local live order matches.
    UnknownOpenOrder(ClientOrderId),
    History(HistoryMismatch),
    /// No retained event has this identity.
    UnknownUnresolved(UnresolvedId),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ProcessError {
    PlacementBlocked(PlacementBlock),
    Place(PlaceError),
    Request(RequestError),
    /// The event was refused. `retained` says whether it is kept for
    /// reconciliation; when false it is lost from memory and an unbacked
    /// obligation records it.
    Event {
        reason: ReconciliationReason,
        fault: EventFault,
        retained: bool,
    },
    Reconcile(ReconcileError),
    /// A recovery or restatement input was refused; financial state is
    /// unchanged.
    Restatement(RestatementError),
    /// Venue-connected mode: no exposure-increasing action is authorized in
    /// this build (fail closed until Lot 08). Cancellations are unaffected.
    VenueExecutionUnavailable,
}

impl fmt::Display for ProcessError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::PlacementBlocked(block) => write!(f, "placement blocked: {block}"),
            Self::Place(error) => write!(f, "placement refused: {error:?}"),
            Self::Request(error) => write!(f, "request refused: {error:?}"),
            Self::Event {
                reason,
                fault,
                retained,
            } => write!(
                f,
                "event refused ({}): {fault:?}{}",
                reason.as_str(),
                if *retained {
                    ", retained"
                } else {
                    ", not retained"
                }
            ),
            Self::Reconcile(error) => write!(f, "reconciliation failed: {error:?}"),
            Self::Restatement(error) => write!(
                f,
                "restatement refused ({}): {error:?}",
                error.class().as_str()
            ),
            Self::VenueExecutionUnavailable => {
                write!(f, "{}", AuthorizationDenied::VenueExecutionUnavailable)
            }
        }
    }
}

impl std::error::Error for ProcessError {}

fn order_reason(error: OrderError) -> ReconciliationReason {
    match error {
        OrderError::ExchangeIdConflict { .. } => ReconciliationReason::ConflictingIdentifiers,
        OrderError::UnexpectedCumulative => ReconciliationReason::UnexpectedCumulative,
        OrderError::ZeroQuantity => ReconciliationReason::InvalidEvent,
        OrderError::Overflow => ReconciliationReason::ArithmeticOverflow,
        OrderError::Overfill
        | OrderError::SideMismatch
        | OrderError::Contradiction
        | OrderError::Terminal
        | OrderError::NotAcknowledged
        | OrderError::RequestPending
        | OrderError::InvalidAmendment => ReconciliationReason::ContradictoryEvent,
    }
}

fn identity_reason(error: IdentityError) -> ReconciliationReason {
    match error {
        IdentityError::NoIdentifier => ReconciliationReason::InvalidEvent,
        IdentityError::Conflict => ReconciliationReason::ConflictingIdentifiers,
    }
}

/// The accounting a verified history or a committed restatement reproduced:
/// valid while the fill and funding counts are unchanged.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Verified {
    fills: u64,
    fundings: u64,
    restated: bool,
    provenance: HistoryProvenance,
}

/// See the module documentation.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TradingState {
    orders: OrderManager,
    position: PositionManager,
    requests: RequestLedger,
    emergency_requests: Option<(u64, RequestLedger)>,
    reconciliation: Reconciliation,
    processed: u64,
    /// Placements refused because every slot was occupied. A fault counter,
    /// kept outside the order manager so a refusal leaves it untouched.
    capacity_rejections: u64,
    /// What a verified history or a committed restatement reproduced last.
    verified: Option<Verified>,
    instrument: InstrumentId,
    mode: ExecutionMode,
    budget: RecoveryBudget,
    /// Venue facts processed: executions, funding, position observations
    /// and retries. The consistency boundary of reconciliation and
    /// restatement evidence. Saturates at `u64::MAX` and latches
    /// `sequence_exhausted`, which refuses every boundary from then on.
    venue_sequence: u64,
    sequence_exhausted: bool,
    /// The open recovery, if any, with its boundary.
    recovery: Option<EvidenceBoundary>,
    /// Recoveries opened so far (the last [`RecoveryId`] issued).
    recoveries: u64,
    restatements: RestatementCounters,
    last_restatement: Option<RestatementAudit>,
    /// Venue-time position trace for funding attribution (ADR 0020).
    timeline: Timeline,
}

impl TradingState {
    /// Allocates every store. The only allocating operation of the state
    /// outside the cold restatement path.
    pub fn new(config: TradingConfig) -> Result<Self, ConfigError> {
        crate::orders::check_capacity("unresolved capacity", config.unresolved_capacity)?;
        crate::orders::check_capacity("request capacity", config.request_capacity)?;
        config.recovery.check()?;
        Ok(Self {
            orders: OrderManager::new(config.orders)?,
            position: PositionManager::new(config.currency, config.funding_capacity)?,
            requests: RequestLedger::new(config.request_capacity, config.first_request_id),
            emergency_requests: None,
            reconciliation: Reconciliation::new(config.unresolved_capacity),
            processed: 0,
            capacity_rejections: 0,
            verified: None,
            instrument: config.instrument,
            mode: config.mode,
            budget: config.recovery,
            venue_sequence: 0,
            sequence_exhausted: false,
            recovery: None,
            recoveries: 0,
            restatements: RestatementCounters::default(),
            last_restatement: None,
            timeline: Timeline::new(),
        })
    }

    /// The funding-attribution trace (ADR 0020).
    pub fn attribution(&self) -> TimelineView {
        self.timeline.view()
    }

    /// Facts may have been lost or the accounting replaced: funding cannot
    /// be attributed until a new ownership-neutral anchor.
    pub(crate) fn reset_attribution(&mut self) {
        self.timeline.reset();
    }

    /// Venue facts processed so far (the restatement consistency boundary).
    pub const fn venue_sequence(&self) -> u64 {
        self.venue_sequence
    }

    /// The open recovery's boundary, if a recovery is open.
    pub const fn recovery(&self) -> Option<EvidenceBoundary> {
        self.recovery
    }

    pub const fn restatement_counters(&self) -> RestatementCounters {
        self.restatements
    }

    /// Audit record of the last restatement attempt, committed or refused.
    pub const fn last_restatement(&self) -> Option<&RestatementAudit> {
        self.last_restatement.as_ref()
    }

    pub const fn instrument(&self) -> InstrumentId {
        self.instrument
    }

    pub const fn mode(&self) -> ExecutionMode {
        self.mode
    }

    pub const fn recovery_budget(&self) -> RecoveryBudget {
        self.budget
    }

    /// Whether the venue sequence is exhausted (no consistency boundary can
    /// be represented; a new session is required).
    pub const fn sequence_exhausted(&self) -> bool {
        self.sequence_exhausted
    }

    pub const fn orders(&self) -> &OrderManager {
        &self.orders
    }

    pub const fn position(&self) -> &PositionManager {
        &self.position
    }

    pub const fn requests(&self) -> &RequestLedger {
        &self.requests
    }

    pub fn request(&self, id: RequestId) -> Option<&RequestRecord> {
        self.ledger_for(id).get(id)
    }

    pub(crate) fn isolate_emergency_requests(&mut self, capacity: usize) {
        let first = u64::MAX - capacity as u64 + 1;
        self.emergency_requests = Some((first, RequestLedger::new(capacity, first)));
    }

    pub(crate) fn emergency_request_sequence(
        &self,
    ) -> Option<(u64, &mm_domain::RequestIdSequence)> {
        self.emergency_requests
            .as_ref()
            .map(|(first, ledger)| (*first, ledger.sequence()))
    }

    pub(crate) fn skip_identities_through(
        &mut self,
        client: Option<u64>,
        request: Option<u64>,
        emergency: Option<u64>,
    ) {
        if let Some(through) = client {
            self.orders.skip_identities_through(through);
        }
        if let Some(through) = request {
            self.requests.skip_identities_through(through);
        }
        if let (Some(through), Some((_, ledger))) = (emergency, &mut self.emergency_requests) {
            ledger.skip_identities_through(through);
        }
    }

    fn ledger_for(&self, id: RequestId) -> &RequestLedger {
        match &self.emergency_requests {
            Some((first, ledger)) if id.get() >= *first => ledger,
            _ => &self.requests,
        }
    }

    fn ledger_for_mut(&mut self, id: RequestId) -> &mut RequestLedger {
        match &mut self.emergency_requests {
            Some((first, ledger)) if id.get() >= *first => ledger,
            _ => &mut self.requests,
        }
    }

    pub const fn reconciliation(&self) -> &Reconciliation {
        &self.reconciliation
    }

    /// Test support: sets the generation of a free slot to exercise slot
    /// retirement. Has no effect on an occupied slot.
    #[doc(hidden)]
    pub fn set_free_slot_generation(&mut self, index: u32, generation: u32) -> bool {
        self.orders.set_free_slot_generation(index, generation)
    }

    /// Placements refused for capacity: an explicit capacity fault.
    pub const fn capacity_rejections(&self) -> u64 {
        self.capacity_rejections
    }

    /// Inputs processed, accepted or refused.
    pub const fn processed(&self) -> u64 {
        self.processed
    }

    /// Heap bytes of every preallocated store.
    pub fn heap_bytes(&self) -> usize {
        self.orders.heap_bytes()
            + self.position.heap_bytes()
            + self.requests.heap_bytes()
            + self.reconciliation.heap_bytes()
            + self.timeline.heap_bytes()
            + self
                .emergency_requests
                .as_ref()
                .map_or(0, |(_, ledger)| ledger.heap_bytes())
    }

    /// Position and reservations: `maximum = position + reserved_buy`,
    /// `minimum = position − reserved_sell`. O(1).
    pub fn exposure(&self) -> Exposure {
        Exposure {
            position: self.position.quantity(),
            reserved_buy: self.orders.reserved_buy(),
            reserved_sell: self.orders.reserved_sell(),
        }
    }

    /// PnL at a valuation; unrealized and net are errors when it is missing
    /// or stale. The figures are provisional unless
    /// [`Self::accounting_status`] is `Reconciled`.
    pub fn pnl(
        &self,
        valuation: Option<&Valuation>,
        now: MonotonicNanos,
        max_age: Duration,
    ) -> PnlReport {
        self.position.pnl(valuation, now, max_age)
    }

    /// The verification still describing the current accounting, if any.
    fn current_verification(&self) -> Option<Verified> {
        self.verified.filter(|v| {
            v.fills == self.position.fills_applied()
                && v.fundings == self.position.fundings_applied()
        })
    }

    /// How the current accounting was established. Grants nothing.
    pub fn accounting_status(&self) -> AccountingStatus {
        match self.current_verification() {
            None => AccountingStatus::Provisional,
            Some(v) if v.restated => AccountingStatus::Restated,
            Some(_) => AccountingStatus::Reconciled,
        }
    }

    /// Provenance of the evidence behind a `Reconciled` or `Restated`
    /// status (`None` while provisional).
    pub fn accounting_provenance(&self) -> Option<HistoryProvenance> {
        self.current_verification().map(|v| v.provenance)
    }

    /// Whether an exposure-increasing action (placement, amendment,
    /// cancel-replace) may proceed now, and where to. Business blocks first
    /// ([`Self::placement_block`]), then the mode: venue-connected execution
    /// is unavailable in this build whatever the accounting status.
    /// Cancellations need no authorization. Lot 07 risk approval comes on
    /// top of this.
    pub fn authorization(&self) -> Result<ExecutionMode, AuthorizationDenied> {
        if let Some(block) = self.placement_block() {
            return Err(AuthorizationDenied::Blocked(block));
        }
        match self.mode {
            ExecutionMode::Simulation => Ok(ExecutionMode::Simulation),
            ExecutionMode::Venue => Err(AuthorizationDenied::VenueExecutionUnavailable),
        }
    }

    fn authorize(&self) -> Result<(), ProcessError> {
        self.authorization()
            .map(|_| ())
            .map_err(|denied| match denied {
                AuthorizationDenied::Blocked(block) => ProcessError::PlacementBlocked(block),
                AuthorizationDenied::VenueExecutionUnavailable => {
                    ProcessError::VenueExecutionUnavailable
                }
            })
    }

    /// Why a new placement would be refused now, if it would.
    pub fn placement_block(&self) -> Option<PlacementBlock> {
        let required = self.reconciliation.required();
        if !required.is_empty() {
            return Some(PlacementBlock::ReconciliationRequired(required));
        }
        if let Some(boundary) = self.recovery {
            return Some(PlacementBlock::RecoveryInProgress(boundary.recovery.get()));
        }
        let awaiting = self.reconciliation.awaiting_attribution();
        if awaiting > 0 {
            return Some(PlacementBlock::UnattributedEvents(awaiting));
        }
        let uncertain = self.orders.uncertain_orders();
        if uncertain > 0 {
            return Some(PlacementBlock::UncertainOutcomes(uncertain));
        }
        let missing = self.orders.orders_missing_executions();
        if missing > 0 {
            return Some(PlacementBlock::MissingExecutions(missing));
        }
        None
    }

    /// Processes one input. See the module documentation.
    pub fn process(&mut self, input: &Input) -> Result<Outcome, ProcessError> {
        self.processed = self.processed.saturating_add(1);
        if input.is_venue_fact() {
            self.fence_private_evidence();
        }
        match input {
            Input::Place(params) => self.place(*params),
            Input::Cancel { client_id } => self.cancel(*client_id),
            Input::Amend {
                client_id,
                price,
                quantity,
            } => self.amend(*client_id, *price, *quantity),
            Input::CancelReplace {
                client_id,
                replacement,
            } => self.cancel_replace(*client_id, *replacement),
            Input::Execution(event) => self.execution(event),
            Input::Funding(event) => self.funding(event),
            Input::VenueFill(timed) => self.venue_fill(timed),
            Input::VenueFunding(settlement) => self.venue_funding(settlement),
            Input::ForeignActivity { venue_time_ms } => self.foreign_activity(*venue_time_ms),
            Input::PositionObservation(reported) => self.observe_position(*reported),
            Input::Retry { id } => self.retry(*id),
            Input::Reconcile(evidence) => self.reconcile(evidence),
            Input::BeginRecovery => self.begin_recovery(),
            Input::AbandonRecovery => self.abandon_recovery(),
            Input::Restate(evidence) => {
                let result = self.restate(evidence);
                if matches!(result, Ok(Outcome::Restated { .. })) {
                    self.timeline.reset();
                }
                result
            }
        }
    }

    /// Fences all previously collected evidence without applying any new
    /// financial or order fact. The risk writer uses this at continuity gaps
    /// and on private session changes.
    pub(crate) fn fence_private_evidence(&mut self) {
        match self.venue_sequence.checked_add(1) {
            Some(next) => self.venue_sequence = next,
            None => self.sequence_exhausted = true,
        }
    }

    /// Request identities kept for cancellations: one per order slot, so
    /// every retained order can still be canceled once after amendments
    /// consumed the rest of the space.
    fn amendment_allowed(&self) -> Result<(), ProcessError> {
        let reserve = self.orders.capacity() as u64;
        if self.requests.sequence().remaining() <= reserve {
            return Err(ProcessError::Request(RequestError::ReservedForCancellation));
        }
        Ok(())
    }

    fn place(&mut self, params: OrderParams) -> Result<Outcome, ProcessError> {
        self.authorize()?;
        let plan = self.plan_place(params)?;
        let client_id = plan.client_id();
        let handle = self.orders.commit_place(plan);
        Ok(Outcome::Placed { handle, client_id })
    }

    fn live_slot(&self, client_id: ClientOrderId) -> Result<u32, ProcessError> {
        match self.orders.locate(Some(client_id), None) {
            Ok(Located::Live(slot)) => Ok(slot),
            Ok(Located::Retained(_)) => Err(ProcessError::Request(RequestError::Order(
                OrderError::Terminal,
            ))),
            _ => Err(ProcessError::Request(RequestError::UnknownOrder)),
        }
    }

    fn plan_place(
        &mut self,
        params: OrderParams,
    ) -> Result<crate::orders::PlacePlan, ProcessError> {
        self.orders.plan_place(params).map_err(|error| {
            if error == PlaceError::CapacityExhausted {
                self.capacity_rejections += 1;
            }
            ProcessError::Place(error)
        })
    }

    fn next_request(&self) -> Result<RequestId, ProcessError> {
        let exhausted = ProcessError::Request(RequestError::IdsExhausted);
        let id = self.requests.peek().map_err(|_| exhausted)?;
        if self
            .emergency_requests
            .as_ref()
            .is_some_and(|(first, _)| id.get() >= *first)
        {
            return Err(exhausted);
        }
        Ok(id)
    }

    /// Cancellation is never blocked by reconciliation: it reduces exposure.
    fn cancel(&mut self, client_id: ClientOrderId) -> Result<Outcome, ProcessError> {
        let slot = self.live_slot(client_id)?;
        let request_id = self.next_request()?;
        let next = self
            .orders
            .order_at(slot)
            .on_cancel_requested(request_id)
            .map_err(|error| ProcessError::Request(RequestError::Order(error)))?;
        let plan = self.orders.plan_update(slot, next);
        self.orders.commit_update(plan);
        let issued = self.requests.issue(client_id, RequestKind::Cancel);
        debug_assert_eq!(issued, request_id);
        Ok(Outcome::CancelRequested { request_id })
    }

    /// An amendment can increase exposure, so it is blocked like a placement.
    fn amend(
        &mut self,
        client_id: ClientOrderId,
        price: Price,
        quantity: Quantity,
    ) -> Result<Outcome, ProcessError> {
        self.authorize()?;
        let slot = self.live_slot(client_id)?;
        self.amendment_allowed()?;
        let request_id = self.next_request()?;
        let next = self
            .orders
            .order_at(slot)
            .on_amend_requested(request_id, price, quantity)
            .map_err(|error| ProcessError::Request(RequestError::Order(error)))?;
        let plan = self.orders.plan_update(slot, next);
        self.orders.commit_update(plan);
        let issued = self.requests.issue(client_id, RequestKind::Amend);
        debug_assert_eq!(issued, request_id);
        Ok(Outcome::AmendRequested { request_id })
    }

    fn cancel_replace(
        &mut self,
        client_id: ClientOrderId,
        replacement: OrderParams,
    ) -> Result<Outcome, ProcessError> {
        self.authorize()?;
        let slot = self.live_slot(client_id)?;
        self.amendment_allowed()?;
        let cancel_request = self.next_request()?;
        let canceling = self
            .orders
            .order_at(slot)
            .on_cancel_requested(cancel_request)
            .map_err(|error| ProcessError::Request(RequestError::Order(error)))?;
        let place = self.plan_place(replacement)?;
        // A cancellation request leaves the reservation unchanged, so both
        // plans start from the same aggregates and commit in sequence.
        let cancel = self.orders.plan_update(slot, canceling);
        self.orders.commit_update(cancel);
        self.requests.issue(client_id, RequestKind::Cancel);
        let client_id = place.client_id();
        let handle = self.orders.commit_place(place);
        Ok(Outcome::Replaced {
            handle,
            client_id,
            cancel_request,
        })
    }

    /// Raises `reason` and retains the event, or records it as lost.
    fn refuse(
        &mut self,
        reason: ReconciliationReason,
        fault: EventFault,
        event: UnresolvedEvent,
    ) -> ProcessError {
        let retained = self.reconciliation.quarantine(reason, event).is_some();
        ProcessError::Event {
            reason,
            fault,
            retained,
        }
    }

    /// Parks an unattributed event; a lost one is an explicit failure.
    fn park(&mut self, event: UnresolvedEvent) -> Result<Outcome, ProcessError> {
        match self.reconciliation.park(event) {
            Some(_) => Ok(Outcome::AwaitingAttribution),
            None => Err(ProcessError::Event {
                reason: ReconciliationReason::StorageSaturation,
                fault: EventFault::EventLost,
                retained: false,
            }),
        }
    }

    fn execution(&mut self, event: &ExecutionEvent) -> Result<Outcome, ProcessError> {
        let (result, bound) = self.apply_execution(event);
        if let Some(exchange_id) = bound {
            self.attribute(exchange_id);
        }
        result
    }

    /// Applies parked events that `exchange_id` now attributes. Each is
    /// processed as its own atomic step; a parked event names only the venue
    /// identifier, so it cannot bind another one. A refused one is
    /// re-retained (its slot was just freed) and counted.
    fn attribute(&mut self, exchange_id: ExchangeOrderId) {
        while let Some(event) = self.reconciliation.take_awaiting(exchange_id) {
            let (result, _) = self.apply_execution(&event);
            self.reconciliation.count_attribution(result.is_ok());
        }
    }

    /// Whether the live order `client_id` holds `request` as its pending
    /// request of `kind`.
    fn holds_pending(
        &self,
        client_id: ClientOrderId,
        request: RequestId,
        kind: RequestKind,
    ) -> bool {
        self.orders
            .by_client(client_id)
            .is_some_and(|order| match kind {
                RequestKind::Cancel => order.pending_cancel().is_some_and(|p| p.request == request),
                RequestKind::Amend => order.pending_amend().is_some_and(|p| p.request == request),
            })
    }

    /// Records the outcome of requests that `next` no longer has pending.
    fn settle_requests(
        &mut self,
        old: &Order,
        next: &Order,
        answered: Option<(RequestId, RequestAnswer)>,
    ) {
        let outcome_for = |id: RequestId, evidenced: bool| match answered {
            Some((answer_id, RequestAnswer::Accepted)) if answer_id == id => {
                RequestOutcome::Accepted
            }
            Some((answer_id, RequestAnswer::Rejected)) if answer_id == id => {
                RequestOutcome::Rejected
            }
            _ if evidenced => RequestOutcome::Evidenced,
            _ => RequestOutcome::Moot,
        };
        if let Some(cancel) = old.pending_cancel()
            && next.pending_cancel().map(|p| p.request) != Some(cancel.request)
        {
            let outcome = outcome_for(cancel.request, false);
            self.ledger_for_mut(cancel.request)
                .resolve(cancel.request, outcome);
        }
        if let Some(amend) = old.pending_amend()
            && next.pending_amend().map(|p| p.request) != Some(amend.request)
        {
            // Ended without an answer: executions beyond the confirmed
            // quantity prove the amended quantity was in force (Evidenced),
            // never the amended price or an acceptance.
            let executed = next.filled().max(next.reported());
            let evidenced = executed > old.quantity();
            let outcome = outcome_for(amend.request, evidenced);
            self.ledger_for_mut(amend.request)
                .resolve(amend.request, outcome);
        }
    }

    /// Returns the result and the venue identifier newly bound, if any.
    fn apply_execution(
        &mut self,
        event: &ExecutionEvent,
    ) -> (Result<Outcome, ProcessError>, Option<ExchangeOrderId>) {
        if let ExecutionEvent::Fill(fill) = event {
            return self.apply_fill(fill);
        }
        let unresolved = UnresolvedEvent::Execution(*event);
        let order_ref = event.order_ref();

        // Request correlation, before any order lookup.
        let request = event.request();
        let mut record = None;
        if let Some((request_id, kind, _)) = request {
            let client_id = order_ref
                .client_id
                .unwrap_or_else(|| unreachable!("request answers name their order"));
            match self
                .ledger_for(request_id)
                .check(request_id, client_id, kind)
            {
                Ok(found) => record = Some(found),
                // The ledger evicted the record of a request the order still
                // holds as pending: the order carries its identity, so the
                // answer is correlated (Lot 04-R2 cancellation audit; before,
                // a saturated ledger made such answers unmatchable).
                Err(RequestFault::Evicted) if self.holds_pending(client_id, request_id, kind) => {
                    record = Some(RequestRecord {
                        id: request_id,
                        client_id,
                        kind,
                        outcome: RequestOutcome::Pending,
                    });
                }
                Err(fault) => {
                    let error = self.refuse(
                        ReconciliationReason::RequestMismatch,
                        EventFault::Request(fault),
                        unresolved,
                    );
                    return (Err(error), None);
                }
            }
        }

        let located = self
            .orders
            .locate(order_ref.client_id, order_ref.exchange_id);
        let pending_matches = |order: &Order| match request {
            Some((id, RequestKind::Cancel, _)) => {
                order.pending_cancel().is_some_and(|p| p.request == id)
            }
            Some((id, RequestKind::Amend, _)) => {
                order.pending_amend().is_some_and(|p| p.request == id)
            }
            None => false,
        };
        let is_confirmation = matches!(event, ExecutionEvent::CancelConfirmed { .. });
        if let (Some((_, _, answer)), Some(record)) = (request, record) {
            let live_match = match located {
                Ok(Located::Live(slot)) => pending_matches(&self.orders.order_at(slot)),
                _ => false,
            };
            if !live_match {
                // Not the pending request: never applied to another request.
                match correlate(&record, answer) {
                    Correlation::Contradicts => {
                        let error = self.refuse(
                            ReconciliationReason::RequestMismatch,
                            EventFault::Request(RequestFault::ContradictsOutcome),
                            unresolved,
                        );
                        return (Err(error), None);
                    }
                    // A confirmation is an authoritative order fact: it is
                    // processed below whatever request it names.
                    _ if is_confirmation => {}
                    Correlation::Duplicate => {
                        return (Ok(Outcome::Unchanged(NoChange::Duplicate)), None);
                    }
                    Correlation::Stale => return (Ok(Outcome::Unchanged(NoChange::Stale)), None),
                }
            }
        }

        let slot = match located {
            Ok(Located::Live(slot)) => slot,
            Ok(Located::Retained(position)) => {
                let tombstone = self.orders.tombstone_at(position);
                let result = match retained_event(&tombstone, event) {
                    Ok(change) => Ok(Outcome::Unchanged(change)),
                    Err((reason, fault)) => Err(self.refuse(reason, fault, unresolved)),
                };
                return (result, None);
            }
            Ok(Located::Unattributed) => return (self.park(unresolved), None),
            Ok(Located::Forgotten) => {
                let error = self.refuse(
                    ReconciliationReason::ForgottenOrder,
                    EventFault::NotRetained,
                    unresolved,
                );
                return (Err(error), None);
            }
            Ok(Located::Unknown) => {
                let error = self.refuse(
                    ReconciliationReason::UnknownOrder,
                    EventFault::NotRetained,
                    unresolved,
                );
                return (Err(error), None);
            }
            Err(identity) => {
                let error = self.refuse(
                    identity_reason(identity),
                    EventFault::Identity(identity),
                    unresolved,
                );
                return (Err(error), None);
            }
        };
        let order = self.orders.order_at(slot);
        let transition = match *event {
            ExecutionEvent::Acknowledged { exchange_id, .. } => order.on_acknowledged(exchange_id),
            ExecutionEvent::PlacementRejected { .. } => order.on_placement_rejected(),
            ExecutionEvent::PlacementTimedOut { .. } => Ok(order.on_placement_timed_out()),
            ExecutionEvent::OrderReport {
                exchange_id,
                status,
                cumulative_filled,
                ..
            } => order.on_report(status, exchange_id, cumulative_filled),
            ExecutionEvent::CancelConfirmed {
                cumulative_filled, ..
            } => order.on_cancel_confirmed(cumulative_filled),
            ExecutionEvent::CancelRejected { request_id, .. } => {
                Ok(order.on_cancel_rejected(request_id))
            }
            ExecutionEvent::CancelTimedOut { request_id, .. } => {
                Ok(order.on_cancel_timed_out(request_id))
            }
            ExecutionEvent::AmendAccepted { request_id, .. } => order.on_amend_accepted(request_id),
            ExecutionEvent::AmendRejected { request_id, .. } => order.on_amend_rejected(request_id),
            ExecutionEvent::AmendTimedOut { request_id, .. } => {
                Ok(order.on_amend_timed_out(request_id))
            }
            ExecutionEvent::Fill(_) => unreachable!("fills are handled above"),
        };
        match transition {
            Ok(Transition::Unchanged(change)) => (Ok(Outcome::Unchanged(change)), None),
            Ok(Transition::Changed(next)) => {
                let plan = self.orders.plan_update(slot, next);
                let bound = plan.binds();
                let status = plan.next().status();
                let released = self.orders.commit_update(plan);
                let answered = request.map(|(id, _, answer)| (id, answer));
                self.settle_requests(&order, &next, answered);
                (Ok(Outcome::OrderUpdated { status, released }), bound)
            }
            Err(error) => {
                let error = self.refuse(order_reason(error), EventFault::Order(error), unresolved);
                (Err(error), None)
            }
        }
    }

    fn apply_fill(
        &mut self,
        fill: &Fill,
    ) -> (Result<Outcome, ProcessError>, Option<ExchangeOrderId>) {
        let unresolved = UnresolvedEvent::Execution(ExecutionEvent::Fill(*fill));
        let refused =
            |state: &mut Self, reason, fault| (Err(state.refuse(reason, fault, unresolved)), None);
        if fill.quantity.is_zero() {
            return refused(
                self,
                ReconciliationReason::InvalidEvent,
                EventFault::ZeroQuantity,
            );
        }
        if fill.fee_currency != self.position.currency() {
            return refused(
                self,
                ReconciliationReason::CurrencyMismatch,
                EventFault::CurrencyMismatch,
            );
        }
        if let Some(record) = self.orders.execution(fill.execution_id) {
            if record.matches(fill) {
                return (Ok(Outcome::DuplicateExecution), None);
            }
            return refused(
                self,
                ReconciliationReason::ContradictoryEvent,
                EventFault::ExecutionConflict,
            );
        }
        let slot = match self
            .orders
            .locate(fill.order.client_id, fill.order.exchange_id)
        {
            Ok(Located::Live(slot)) => slot,
            Ok(Located::Retained(_)) => {
                return refused(
                    self,
                    ReconciliationReason::UnverifiableExecution,
                    EventFault::LateExecution,
                );
            }
            Ok(Located::Unattributed) => return (self.park(unresolved), None),
            Ok(Located::Forgotten) => {
                return refused(
                    self,
                    ReconciliationReason::ForgottenOrder,
                    EventFault::NotRetained,
                );
            }
            Ok(Located::Unknown) => {
                return refused(
                    self,
                    ReconciliationReason::UnknownOrder,
                    EventFault::NotRetained,
                );
            }
            Err(identity) => {
                return refused(
                    self,
                    identity_reason(identity),
                    EventFault::Identity(identity),
                );
            }
        };

        // Prepare: every fallible step, no mutation.
        let order = self.orders.order_at(slot);
        let next = match order.on_fill(fill.side, fill.quantity).and_then(|next| {
            fill.order
                .exchange_id
                .map_or(Ok(next), |id| next.on_identified(id))
        }) {
            Ok(next) => next,
            Err(error) => return refused(self, order_reason(error), EventFault::Order(error)),
        };
        let update =
            match self
                .position
                .prepare_fill(fill.side, fill.price, fill.quantity, fill.fee)
            {
                Ok(update) => update,
                Err(error) => {
                    return refused(
                        self,
                        ReconciliationReason::ArithmeticOverflow,
                        EventFault::Accounting(error),
                    );
                }
            };
        let record = execution_record(fill, order.client_id(), next.exchange_id());
        let plan = match self.orders.plan_fill(slot, next, record) {
            Ok(plan) => plan,
            Err(_) => {
                return refused(
                    self,
                    ReconciliationReason::DeduplicationUncertain,
                    EventFault::ExecutionStoreSaturated,
                );
            }
        };

        // Commit: assignments and infallible index updates only.
        let bound = plan.binds();
        let status = plan.next().status();
        let released = self.orders.commit_update(plan);
        self.position.commit_fill(update);
        self.settle_requests(&order, &next, None);
        let outcome = Outcome::Filled {
            status,
            released,
            effect: update.effect(),
        };
        (Ok(outcome), bound)
    }

    fn funding(&mut self, event: &FundingEvent) -> Result<Outcome, ProcessError> {
        match self.position.apply_funding(event) {
            Ok(outcome) => Ok(Outcome::Funding(outcome)),
            Err(error) => Err(self.refuse(
                funding_reason(error),
                EventFault::Funding(error),
                UnresolvedEvent::Funding(*event),
            )),
        }
    }

    /// A venue fill: applied like any execution, then traced. A fill the
    /// engine parks or refuses changed the venue position without an
    /// engine fill, so it breaks the trace at its venue time.
    fn venue_fill(&mut self, timed: &TimedFill) -> Result<Outcome, ProcessError> {
        let before = self.position.quantity();
        let result = self.execution(&ExecutionEvent::Fill(timed.fill));
        let recorded = match result {
            Ok(Outcome::Filled { .. }) => {
                self.timeline.fill(timed, before, self.position.quantity())
            }
            // Already applied, and traced when it was.
            Ok(Outcome::DuplicateExecution | Outcome::Unchanged(_)) => return result,
            _ => self.timeline.foreign(timed.venue_time_ms),
        };
        if recorded == Recorded::Contradicts {
            self.reconciliation
                .raise_unbacked(ReconciliationReason::AccountingDivergence);
        }
        result
    }

    fn foreign_activity(&mut self, venue_time_ms: u64) -> Result<Outcome, ProcessError> {
        if self.timeline.foreign(venue_time_ms) == Recorded::Contradicts {
            self.reconciliation
                .raise_unbacked(ReconciliationReason::AccountingDivergence);
        }
        Ok(Outcome::ForeignActivityRecorded)
    }

    /// A venue settlement: a known identical one is a duplicate; a new one
    /// is applied only when attributed, otherwise retained with its
    /// evidence (ADR 0020). One obligation per settlement identity.
    fn venue_funding(&mut self, settlement: &FundingSettlement) -> Result<Outcome, ProcessError> {
        let event = settlement.funding;
        let retain = UnresolvedEvent::VenueFunding(*settlement);
        match self.position.check_funding(&event) {
            Err(error) => {
                return Err(self.refuse(funding_reason(error), EventFault::Funding(error), retain));
            }
            Ok(Some(outcome)) => return Ok(Outcome::Funding(outcome)),
            Ok(None) => {}
        }
        let retained =
            self.reconciliation
                .unresolved()
                .iter()
                .find_map(|entry| match entry.event {
                    UnresolvedEvent::VenueFunding(other) if other.funding.id == event.id => {
                        Some(other)
                    }
                    _ => None,
                });
        if let Some(other) = retained {
            return if other == *settlement {
                Ok(Outcome::Funding(FundingOutcome::Duplicate))
            } else {
                Err(self.refuse(
                    ReconciliationReason::ContradictoryEvent,
                    EventFault::Funding(FundingError::Conflict),
                    retain,
                ))
            };
        }
        if let Err(reason) = self
            .timeline
            .attribute(settlement, self.attribution_in_flux())
        {
            return Err(self.refuse(
                ReconciliationReason::FundingUnattributed,
                EventFault::FundingUnattributed(reason),
                retain,
            ));
        }
        match self.position.apply_funding(&event) {
            Ok(outcome) => {
                if outcome == FundingOutcome::Applied {
                    self.timeline.attributed(settlement.time_ms());
                }
                Ok(Outcome::Funding(outcome))
            }
            Err(error) => {
                Err(self.refuse(funding_reason(error), EventFault::Funding(error), retain))
            }
        }
    }

    /// Whether executions may still change the position without local
    /// knowledge: then no position comparison is conclusive.
    fn position_in_flux(&self) -> bool {
        self.orders.orders_missing_executions() > 0
            || self.orders.uncertain_orders() > 0
            || self.reconciliation.awaiting_attribution() > 0
    }

    /// Whether an own fill before a settlement may still be undelivered. No
    /// ordering is documented within or across the venue streams, so any
    /// order that can still fill (a reserved remaining quantity), besides
    /// the conditions of [`Self::position_in_flux`], leaves the historical
    /// position unprovable. A settlement is then retained and retried once
    /// the engine is quiescent (ADR 0020).
    fn attribution_in_flux(&self) -> bool {
        self.position_in_flux()
            || self.orders.reserved_buy().atoms() > 0
            || self.orders.reserved_sell().atoms() > 0
    }

    fn observe_position(&mut self, reported: SignedQuantity) -> Result<Outcome, ProcessError> {
        if self.position_in_flux() {
            return Ok(Outcome::PositionInconclusive);
        }
        let local = self.position.quantity();
        if local == reported {
            return Ok(Outcome::PositionConsistent);
        }
        self.reconciliation
            .raise_unbacked(ReconciliationReason::PositionDivergence);
        Err(ProcessError::Event {
            reason: ReconciliationReason::PositionDivergence,
            fault: EventFault::PositionMismatch { local, reported },
            retained: false,
        })
    }

    /// Reprocesses one retained event through the normal path. Success
    /// (applied, or recognized as already applied or stale) resolves it; a
    /// new refusal retains it again under a new identity.
    fn retry(&mut self, id: UnresolvedId) -> Result<Outcome, ProcessError> {
        let Some(entry) = self.reconciliation.take(id) else {
            return Err(ProcessError::Reconcile(ReconcileError::UnknownUnresolved(
                id,
            )));
        };
        let result = match entry.event {
            UnresolvedEvent::Execution(event) => self.execution(&event),
            UnresolvedEvent::Funding(event) => self.funding(&event),
            UnresolvedEvent::VenueFunding(settlement) => self.venue_funding(&settlement),
        };
        let resolution = match result {
            Ok(Outcome::AwaitingAttribution) => None,
            Ok(Outcome::Filled { .. })
            | Ok(Outcome::OrderUpdated { .. })
            | Ok(Outcome::Funding(FundingOutcome::Applied)) => Some(Resolution::Applied),
            Ok(_) => Some(Resolution::AlreadyApplied),
            Err(error) => {
                self.reconciliation.count_retry_failure();
                return Err(error);
            }
        };
        if let Some(resolution) = resolution {
            self.reconciliation.count_resolution(resolution, 1);
        }
        Ok(Outcome::Retried(resolution))
    }

    /// Checks every confirmed field of every retained order against the
    /// evidence. O(n) lookups for n evidence entries, plus O(r) for the
    /// retained orders when the counts differ (failure path only).
    fn verify_orders(&self, evidence: &[ReportedOrder]) -> Result<(), ReconcileError> {
        let mut previous: Option<ClientOrderId> = None;
        for reported in evidence {
            let client_id = reported.client_id;
            if previous.is_some_and(|previous| previous >= client_id) {
                return Err(ReconcileError::UnsortedEvidence);
            }
            previous = Some(client_id);
            let remaining_ok = match reported
                .quantity
                .atoms()
                .checked_sub(reported.cumulative_filled.atoms())
            {
                Some(remaining) => reported
                    .remaining
                    .is_none_or(|stated| stated.atoms() == remaining),
                None => false,
            };
            if !remaining_ok
                || reported.cumulative_filled >= reported.quantity
                || reported.status != ReportedStatus::Open
            {
                return Err(ReconcileError::InconsistentEvidence(client_id));
            }
            let Some(order) = self.orders.by_client(client_id) else {
                return Err(ReconcileError::UnknownOpenOrder(client_id));
            };
            let mismatch = |field| Err(ReconcileError::OrderMismatch { client_id, field });
            if order.status().is_terminal() {
                return mismatch(OrderField::Status);
            }
            if order.pending_amend().is_some() {
                return Err(ReconcileError::PendingAmendment(client_id));
            }
            if order.exchange_id() != Some(reported.exchange_id) {
                return mismatch(OrderField::ExchangeId);
            }
            if order.side() != reported.side {
                return mismatch(OrderField::Side);
            }
            if order.price() != reported.price {
                return mismatch(OrderField::Price);
            }
            if order.quantity() != reported.quantity {
                return mismatch(OrderField::Quantity);
            }
            if order.filled() != reported.cumulative_filled {
                return mismatch(OrderField::Cumulative);
            }
        }
        if evidence.len() != self.orders.retained() {
            let missing = self
                .orders
                .orders()
                .map(|(_, order)| order.client_id())
                .find(|id| {
                    evidence
                        .binary_search_by_key(id, |reported| reported.client_id)
                        .is_err()
                });
            if let Some(client_id) = missing {
                return Err(ReconcileError::OrderMismatch {
                    client_id,
                    field: OrderField::Missing,
                });
            }
        }
        Ok(())
    }

    /// Verifies that a complete history reproduces local accounting exactly.
    /// Pure; cold path (it sorts copies of the identifiers, within the
    /// recovery budget). O(h log h). On success returns the sorted
    /// identities, which classify retained events.
    fn verify_history(&self, history: &AccountHistory) -> Result<HistoryIndex, HistoryMismatch> {
        let currency = self.position.currency();
        if history
            .executions
            .iter()
            .any(|e| e.fee_currency != currency)
            || history.fundings.iter().any(|f| f.currency != currency)
        {
            return Err(HistoryMismatch::Currency);
        }
        let mut ids: Vec<(ExecutionId, u32)> = history
            .executions
            .iter()
            .enumerate()
            .map(|(at, e)| (e.execution_id, at as u32))
            .collect();
        ids.sort_unstable();
        if let Some(pair) = ids.windows(2).find(|pair| pair[0].0 == pair[1].0) {
            return Err(HistoryMismatch::DuplicateExecution(pair[0].0));
        }
        let mut funding_ids: Vec<(FundingId, u32)> = history
            .fundings
            .iter()
            .enumerate()
            .map(|(at, f)| (f.id, at as u32))
            .collect();
        funding_ids.sort_unstable();
        if let Some(pair) = funding_ids.windows(2).find(|pair| pair[0].0 == pair[1].0) {
            return Err(HistoryMismatch::DuplicateFunding(pair[0].0));
        }
        let (local_fills, local_fundings) = (
            self.position.fills_applied(),
            self.position.fundings_applied(),
        );
        if history.executions.len() as u64 != local_fills {
            return Err(HistoryMismatch::ExecutionCount {
                local: local_fills,
                history: history.executions.len() as u64,
            });
        }
        if history.fundings.len() as u64 != local_fundings {
            return Err(HistoryMismatch::FundingCount {
                local: local_fundings,
                history: history.fundings.len() as u64,
            });
        }
        // Replay in venue order.
        let mut accounting = PositionAccounting::FLAT;
        let mut fees = Fee::ZERO;
        for execution in &history.executions {
            let (next, _) = accounting
                .after_fill(execution.side, execution.price, execution.quantity)
                .map_err(|_| HistoryMismatch::Arithmetic)?;
            accounting = next;
            fees = fees
                .checked_add(execution.fee)
                .ok_or(HistoryMismatch::Arithmetic)?;
            if let Some(record) = self.orders.execution(execution.execution_id)
                && (record.client_id != execution.client_id
                    || record.side != execution.side
                    || record.price != execution.price
                    || record.quantity != execution.quantity
                    || record.fee != execution.fee)
            {
                return Err(HistoryMismatch::ExecutionPayload(execution.execution_id));
            }
        }
        let mut funding = Funding::ZERO;
        for event in &history.fundings {
            funding = funding
                .checked_add(event.amount)
                .ok_or(HistoryMismatch::Arithmetic)?;
            if let Some(amount) = self.position.funding_amount(event.id)
                && amount != event.amount
            {
                return Err(HistoryMismatch::FundingAmount(event.id));
            }
        }
        if accounting != self.position.accounting() {
            return Err(HistoryMismatch::Accounting);
        }
        if fees != self.position.fees() {
            return Err(HistoryMismatch::Fees);
        }
        if funding != self.position.funding() {
            return Err(HistoryMismatch::Funding);
        }
        // Per-order executed quantities of retained orders and tombstones.
        let mut per_order: Vec<(ClientOrderId, u128)> = history
            .executions
            .iter()
            .map(|e| (e.client_id, u128::from(e.quantity.atoms())))
            .collect();
        per_order.sort_unstable_by_key(|(id, _)| *id);
        let mut totals: Vec<(ClientOrderId, u128)> = Vec::with_capacity(per_order.len());
        for (id, quantity) in per_order {
            match totals.last_mut() {
                Some((last, total)) if *last == id => *total += quantity,
                _ => totals.push((id, quantity)),
            }
        }
        let total_of = |id: ClientOrderId| {
            totals
                .binary_search_by_key(&id, |(client, _)| *client)
                .map_or(0, |at| totals[at].1)
        };
        for (_, order) in self.orders.orders() {
            if u128::from(order.filled().atoms()) != total_of(order.client_id()) {
                return Err(HistoryMismatch::OrderExecutions(order.client_id()));
            }
        }
        for &(client_id, total) in &totals {
            if let Some(tombstone) = self.orders.tombstone(client_id)
                && u128::from(tombstone.cumulative_filled.atoms()) != total
            {
                return Err(HistoryMismatch::OrderExecutions(client_id));
            }
        }
        Ok(HistoryIndex {
            executions: ids,
            fundings: funding_ids,
        })
    }

    /// Verifies the evidence against local state, then resolves what the
    /// evidence justifies, event by event:
    ///
    /// - admission (nothing concluded or raised when refused): the evidence
    ///   is current (`venue_sequence`), within the recovery budget and
    ///   admissible in the execution mode;
    /// - verification: no uncertain outcome or missing execution, position,
    ///   complete open orders (every confirmed field), and with a history,
    ///   exact venue-order reproduction of local accounting. A disagreement
    ///   fails closed (position or accounting divergence) whatever the
    ///   provenance;
    /// - resolution, only with evidence authoritative for the mode: without
    ///   a history, non-financial retained events; with a history, every
    ///   retained event it covers (included, proven invalid, superseded,
    ///   non-financial) and the unbacked obligations it covers. Evidence
    ///   without authority resolves nothing (Lot 04-R3, decisions 24 and 28).
    ///
    /// Reconciliation never writes accounting.
    fn reconcile(&mut self, evidence: &ReconciliationEvidence) -> Result<Outcome, ProcessError> {
        let fail = |error| Err(ProcessError::Reconcile(error));
        if self.sequence_exhausted {
            return fail(ReconcileError::SequenceExhausted);
        }
        if evidence.venue_sequence != self.venue_sequence {
            return fail(ReconcileError::StaleEvidence {
                evidence: evidence.venue_sequence,
                current: self.venue_sequence,
            });
        }
        if let Err(error) = self.budget.admit(&RecoveryDemand::reconciliation(evidence)) {
            return fail(ReconcileError::Budget(error));
        }
        let authority = self.mode.authority(evidence.provenance);
        if authority == EvidenceAuthority::Inadmissible {
            return fail(ReconcileError::ProvenanceInadmissible);
        }
        let uncertain = self.orders.uncertain_orders();
        if uncertain > 0 {
            return fail(ReconcileError::UncertainOutcomes(uncertain));
        }
        let missing = self.orders.orders_missing_executions();
        if missing > 0 {
            return fail(ReconcileError::MissingExecutions(missing));
        }
        let local = self.position.quantity();
        if local != evidence.position {
            self.reconciliation
                .raise_unbacked(ReconciliationReason::PositionDivergence);
            return fail(ReconcileError::PositionMismatch {
                local,
                reported: evidence.position,
            });
        }
        if let Err(error) = self.verify_orders(&evidence.open_orders) {
            return fail(error);
        }
        let index = match &evidence.history {
            Some(history) => match self.verify_history(history) {
                Ok(index) => Some((history, index)),
                Err(mismatch) => {
                    self.reconciliation
                        .raise_unbacked(ReconciliationReason::AccountingDivergence);
                    self.reconciliation.count_history_failure();
                    return fail(ReconcileError::History(mismatch));
                }
            },
            None => None,
        };
        self.reconciliation.count_snapshot_verification();
        let history_verified = index.is_some();
        if history_verified {
            self.reconciliation.count_history_verification();
            self.verified = Some(Verified {
                fills: self.position.fills_applied(),
                fundings: self.position.fundings_applied(),
                restated: false,
                provenance: evidence.provenance,
            });
        }
        let mut resolved = 0;
        if authority == EvidenceAuthority::Authoritative {
            let settlement = self.position.currency();
            let summary = match index {
                Some((history, index)) => {
                    let execution = |id: ExecutionId| {
                        index
                            .executions
                            .binary_search_by_key(&id, |(id, _)| *id)
                            .ok()
                            .map(|at| history.executions[index.executions[at].1 as usize])
                    };
                    let funding = |id: FundingId| {
                        index
                            .fundings
                            .binary_search_by_key(&id, |(id, _)| *id)
                            .ok()
                            .map(|at| history.fundings[index.fundings[at].1 as usize])
                    };
                    self.reconciliation.resolve_with_evidence(
                        Resolution::History,
                        |event| {
                            restatement::classify_authoritative(
                                event, settlement, execution, funding,
                            )
                        },
                        true,
                    )
                }
                // Without a history only lifecycle facts are settled; every
                // financial event and unbacked obligation remains.
                None => self.reconciliation.resolve_with_evidence(
                    Resolution::OrderEvidence,
                    |event| {
                        if event.is_financial() {
                            EventResolution::Unresolved
                        } else {
                            EventResolution::NonFinancial
                        }
                    },
                    false,
                ),
            };
            resolved =
                (summary.included + summary.invalid + summary.non_financial + summary.superseded)
                    as usize;
        }
        Ok(Outcome::Reconciled {
            resolved,
            history_verified,
            remaining: self.reconciliation.required(),
        })
    }
}

/// Sorted identities of a verified history with their positions.
struct HistoryIndex {
    executions: Vec<(ExecutionId, u32)>,
    fundings: Vec<(FundingId, u32)>,
}

impl Input {
    /// Whether the input is a venue fact: it can change financial or
    /// authoritative lifecycle facts, so it advances the venue sequence and
    /// invalidates any consistency boundary taken before it. Commands
    /// (placements, cancellations, amendments), reconciliations and
    /// recovery inputs are not: placements and amendments are blocked during
    /// a recovery, and a cancellation request only records a pending request
    /// that the candidate state preserves.
    pub const fn is_venue_fact(&self) -> bool {
        matches!(
            self,
            Self::Execution(_)
                | Self::Funding(_)
                | Self::VenueFill(_)
                | Self::VenueFunding(_)
                | Self::ForeignActivity { .. }
                | Self::PositionObservation(_)
                | Self::Retry { .. }
        )
    }

    /// Heap bytes the input owns (evidence lists and boxes), counted by
    /// allocated capacity with checked arithmetic (`u64::MAX` on overflow).
    /// Inputs without evidence own nothing.
    pub fn owned_bytes(&self) -> u64 {
        use budget::{
            EVIDENCE_EXECUTION_BYTES, EVIDENCE_FUNDING_BYTES, EVIDENCE_HEADER_BYTES,
            EVIDENCE_HISTORY_EXECUTION_BYTES, EVIDENCE_OPEN_ORDER_BYTES,
        };
        let entries = |count: usize, bytes: u64| (count as u64).checked_mul(bytes);
        let total = match self {
            Self::Restate(evidence) => entries(
                evidence.history.executions.capacity(),
                EVIDENCE_EXECUTION_BYTES,
            )
            .and_then(|e| {
                e.checked_add(entries(
                    evidence.history.fundings.capacity(),
                    EVIDENCE_FUNDING_BYTES,
                )?)
            })
            .and_then(|e| {
                e.checked_add(entries(
                    evidence.open_orders.capacity(),
                    EVIDENCE_OPEN_ORDER_BYTES,
                )?)
            })
            .and_then(|e| e.checked_add(EVIDENCE_HEADER_BYTES)),
            Self::Reconcile(evidence) => {
                let history = evidence.history.as_ref().map_or(Some(0), |history| {
                    entries(
                        history.executions.capacity(),
                        EVIDENCE_HISTORY_EXECUTION_BYTES,
                    )?
                    .checked_add(entries(
                        history.fundings.capacity(),
                        EVIDENCE_FUNDING_BYTES,
                    )?)
                });
                history.and_then(|h| {
                    h.checked_add(entries(
                        evidence.open_orders.capacity(),
                        EVIDENCE_OPEN_ORDER_BYTES,
                    )?)
                })
            }
            _ => Some(0),
        };
        total.unwrap_or(u64::MAX)
    }
}

/// Internal transaction prepared against the single risk writer's state.
pub(crate) enum PreparedRiskRequest {
    Place(PlacePlan),
    Update {
        plan: OrderPlan,
        request: RequestId,
        kind: RequestKind,
    },
}

impl PreparedRiskRequest {
    pub(crate) const fn reservations(&self) -> OrderReservations {
        match self {
            Self::Place(plan) => plan.reservations(),
            Self::Update { plan, .. } => plan.reservations(),
        }
    }

    pub(crate) const fn identity(
        &self,
    ) -> (ClientOrderId, Option<ExchangeOrderId>, Option<RequestId>) {
        match self {
            Self::Place(plan) => (plan.client_id(), None, None),
            Self::Update { plan, request, .. } => (
                plan.next().client_id(),
                plan.next().exchange_id(),
                Some(*request),
            ),
        }
    }
}

impl TradingState {
    pub(crate) fn risk_order(&self, client_id: ClientOrderId) -> Result<Order, ProcessError> {
        Ok(self.orders.order_at(self.live_slot(client_id)?))
    }

    pub(crate) fn risk_request_available(&self, emergency: bool) -> bool {
        self.risk_request_id(emergency).is_ok()
    }

    pub(crate) fn emergency_request_ids_remaining(&self) -> u64 {
        self.emergency_requests
            .as_ref()
            .map_or(0, |(_, ledger)| ledger.sequence().remaining())
    }

    fn risk_request_id(&self, emergency: bool) -> Result<RequestId, ProcessError> {
        if emergency {
            return self
                .emergency_requests
                .as_ref()
                .and_then(|(_, ledger)| ledger.peek().ok())
                .ok_or(ProcessError::Request(RequestError::IdsExhausted));
        }
        self.next_request()
    }

    pub(crate) fn prepare_risk_request(
        &self,
        input: &Input,
        emergency: bool,
    ) -> Result<PreparedRiskRequest, ProcessError> {
        if !matches!(input, Input::Cancel { .. }) {
            self.authorize()?;
        }
        let (client_id, kind) = match *input {
            Input::Place(params) => {
                return self
                    .orders
                    .plan_place(params)
                    .map(PreparedRiskRequest::Place)
                    .map_err(ProcessError::Place);
            }
            Input::Cancel { client_id } => (client_id, RequestKind::Cancel),
            Input::Amend { client_id, .. } => (client_id, RequestKind::Amend),
            _ => unreachable!("risk prepares only individual order requests"),
        };
        let slot = self.live_slot(client_id)?;
        let request = self.risk_request_id(emergency)?;
        let old = self.orders.order_at(slot);
        let next = match *input {
            Input::Amend {
                price, quantity, ..
            } => old.on_amend_requested(request, price, quantity),
            _ => old.on_cancel_requested(request),
        }
        .map_err(|error| ProcessError::Request(RequestError::Order(error)))?;
        let plan = self.orders.plan_update(slot, next);
        Ok(PreparedRiskRequest::Update {
            plan,
            request,
            kind,
        })
    }

    pub(crate) fn commit_risk_request(&mut self, prepared: PreparedRiskRequest) {
        self.processed = self.processed.saturating_add(1);
        match prepared {
            PreparedRiskRequest::Place(plan) => {
                self.orders.commit_place(plan);
            }
            PreparedRiskRequest::Update {
                plan,
                request,
                kind,
            } => {
                let client_id = plan.next().client_id();
                self.orders.commit_update(plan);
                let issued = self.ledger_for_mut(request).issue(client_id, kind);
                debug_assert_eq!(issued, request);
            }
        }
    }

    /// The caller owns proof this local request never reached simulation.
    /// Uses the lifecycle transition without fabricating a private fact.
    pub(crate) fn abandon_risk_request(
        &mut self,
        client_id: ClientOrderId,
        request: Option<RequestId>,
        kind: Option<RequestKind>,
    ) {
        let Ok(slot) = self.live_slot(client_id) else {
            return;
        };
        let old = self.orders.order_at(slot);
        let transition = match (request, kind) {
            (None, None) => old.on_placement_rejected(),
            (Some(id), Some(RequestKind::Amend)) => old.on_amend_rejected(id),
            (Some(id), Some(RequestKind::Cancel)) => Ok(old.on_cancel_rejected(id)),
            _ => unreachable!("the reservation records the identity and kind together"),
        };
        if let Ok(Transition::Changed(next)) = transition {
            let plan = self.orders.plan_update(slot, next);
            self.orders.commit_update(plan);
            if let Some(id) = request {
                self.ledger_for_mut(id).resolve(id, RequestOutcome::Moot);
            }
            self.processed = self.processed.saturating_add(1);
        }
    }
}

/// Checks an event naming a settled order against its tombstone. Consistent
/// repetitions are duplicates or stale; anything else needs reconciliation.
fn retained_event(
    tombstone: &Tombstone,
    event: &ExecutionEvent,
) -> Result<NoChange, (ReconciliationReason, EventFault)> {
    let contradiction = Err((
        ReconciliationReason::ContradictoryEvent,
        EventFault::Order(OrderError::Contradiction),
    ));
    let cumulative = Err((
        ReconciliationReason::UnexpectedCumulative,
        EventFault::Order(OrderError::UnexpectedCumulative),
    ));
    match *event {
        ExecutionEvent::Acknowledged { .. } if tombstone.status == OrderStatus::Rejected => {
            contradiction
        }
        ExecutionEvent::PlacementRejected { .. } => {
            if tombstone.status == OrderStatus::Rejected {
                Ok(NoChange::Duplicate)
            } else {
                contradiction
            }
        }
        ExecutionEvent::CancelConfirmed {
            cumulative_filled, ..
        } => match tombstone.status {
            OrderStatus::Canceled if cumulative_filled == tombstone.cumulative_filled => {
                Ok(NoChange::Duplicate)
            }
            OrderStatus::Canceled => cumulative,
            _ => contradiction,
        },
        ExecutionEvent::OrderReport {
            status,
            cumulative_filled,
            ..
        } => {
            let expected = match status {
                ReportedStatus::Open => {
                    return if cumulative_filled <= tombstone.cumulative_filled
                        && tombstone.status != OrderStatus::Rejected
                    {
                        Ok(NoChange::Stale)
                    } else if tombstone.status == OrderStatus::Rejected {
                        contradiction
                    } else {
                        cumulative
                    };
                }
                ReportedStatus::Filled => OrderStatus::Filled,
                ReportedStatus::Canceled => OrderStatus::Canceled,
                ReportedStatus::Rejected => OrderStatus::Rejected,
            };
            if tombstone.status != expected {
                contradiction
            } else if cumulative_filled != tombstone.cumulative_filled {
                cumulative
            } else {
                Ok(NoChange::Duplicate)
            }
        }
        // Acknowledgements, timeouts and request answers about a settled
        // order carry no execution: they are stale (request answers were
        // already correlated with the ledger).
        ExecutionEvent::Acknowledged { .. }
        | ExecutionEvent::PlacementTimedOut { .. }
        | ExecutionEvent::CancelRejected { .. }
        | ExecutionEvent::CancelTimedOut { .. }
        | ExecutionEvent::AmendAccepted { .. }
        | ExecutionEvent::AmendRejected { .. }
        | ExecutionEvent::AmendTimedOut { .. } => Ok(NoChange::Stale),
        ExecutionEvent::Fill(_) => Err((
            ReconciliationReason::UnverifiableExecution,
            EventFault::LateExecution,
        )),
    }
}

/// The obligation a refused funding settlement raises.
const fn funding_reason(error: FundingError) -> ReconciliationReason {
    match error {
        FundingError::CurrencyMismatch { .. } => ReconciliationReason::CurrencyMismatch,
        FundingError::Conflict => ReconciliationReason::ContradictoryEvent,
        FundingError::Unverifiable => ReconciliationReason::DeduplicationUncertain,
        FundingError::Overflow => ReconciliationReason::ArithmeticOverflow,
    }
}
