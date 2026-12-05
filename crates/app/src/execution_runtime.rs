//! Durable execution coordination for the single risk writer.

use crate::execution_journal::{
    Budget, Commit, Error as JournalError, Frame, Identity, Journal, JournalWorker, Kind, Lane,
    Lifecycle, Limits, MAX_RECORD_BYTES, Part, PendingCommit, Reservation,
};
use mm_domain::{
    BookLevel, ClientOrderId, CumulativeQuantity, CurrencyId, ExchangeOrderId, ExecutionId, Fee,
    Funding, FundingId, InstrumentId, Notional, OrderParams, Pnl, Price, Quantity, ReportedStatus,
    RequestId, SessionId, Side, SignedQuantity, UnixMillis, ValidatedBookSnapshot,
};
use mm_engine::attribution::{FundingSettlement, TimedFill};
use mm_engine::risk::{
    AccountObservation, EventOutcome, ExecutionPermit, IdentityFence, JournalLimits, Operation,
    PrivateObservation, Proposal, QuoteOrigin, RiskConfig, RiskEngine, RiskEvent, SimulatedHandoff,
};
use mm_engine::{
    AccountHistory, EvidenceBoundary, ExecutionEvent, ExecutionMode, Fill, FundingEvent,
    GenerationGate, HistoryExecution, HistoryProvenance, Input, MarketDataUpdate, MonotonicNanos,
    OrderRef, OrderedExecution, Outcome, ReconciliationEvidence, RecoveryDemand, RecoveryId,
    RecoveryWork, ReportedOrder, RestatementEvidence, RestatementHistory, TradingConfig,
};
use mm_hyperliquid::exchange::{
    Action, BtcActions, ExchangeError, SignedAction, TestnetSigner, TestnetSigning, WalletAddress,
};
use mm_hyperliquid::nonce::{self, BlockTimeBounds};
use serde::{Deserialize, Serialize};
use std::fmt;
use std::io;
use std::num::{NonZeroU32, NonZeroU64};
use std::path::Path;
use std::sync::Arc;

#[derive(Debug)]
pub enum Error {
    Journal(JournalError),
    Risk(mm_engine::risk::Rejection),
    State(&'static str),
    Check(&'static str),
    Exchange(ExchangeError),
    /// A WAL receipt does not match the record the writer queued.
    Receipt,
    /// Reopen cannot establish the capacity its recovery records need.
    /// Nothing was appended. The session stays held.
    RecoveryHeld(RecoveryHold),
}

/// Why reopen refused to write its recovery records.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RecoveryHold {
    /// The recovered lifecycle reservations do not fit the recovered WAL.
    Reservations(JournalError),
    /// The protected control budget cannot hold the restart record.
    Wal(JournalError),
    /// The risk writer has no restart record left in this session.
    RestartReserve,
    /// A possible handoff has no reserved outcome record.
    OutcomeReserve,
}

impl Error {
    /// Expected refusals that leave the WAL and the writer healthy.
    pub fn is_admission_refusal(&self) -> bool {
        matches!(self, Self::Journal(error) if error.is_admission_refusal())
    }
}

impl fmt::Display for Error {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Journal(error) => write!(formatter, "{error}"),
            Self::Risk(error) => write!(formatter, "{error:?}"),
            Self::Exchange(error) => write!(formatter, "{error}"),
            Self::State(detail) | Self::Check(detail) => formatter.write_str(detail),
            Self::Receipt => formatter.write_str("durable receipt mismatch"),
            Self::RecoveryHeld(hold) => write!(formatter, "recovery held: {hold:?}"),
        }
    }
}

/// Payload upper bounds of lifecycle records. Each is at least the largest
/// encoding of its record with every numeric field at its maximum width; the
/// `record_bounds_cover_maximal_encodings` test checks them.
/// Measured maxima: intent 649, marker 374, response 225, retirement 87.
pub(crate) const INTENT_BOUND: usize = 704;
pub(crate) const MARKER_BOUND: usize = 384;
pub(crate) const RESPONSE_BOUND: usize = 240;
pub(crate) const UNSENT_BOUND: usize = 96;

/// Lifecycle bounds of an intent queued on `lane`.
pub(crate) const fn lifecycle(lane: Lane) -> Lifecycle {
    Lifecycle {
        marker: MARKER_BOUND,
        response: RESPONSE_BOUND,
        unsent: UNSENT_BOUND,
        // An ordinary intent cannot spend the protected control floor.
        unsent_budget: if matches!(lane, Lane::Emergency) {
            Budget::Protected
        } else {
            Budget::Control
        },
    }
}

/// Byte budget of an intent lane.
pub(crate) const fn lane_budget(lane: Lane) -> Budget {
    match lane {
        Lane::Ordinary => Budget::Ordinary,
        Lane::Emergency => Budget::Emergency,
        Lane::Control => Budget::Protected,
    }
}

impl From<ExchangeError> for Error {
    fn from(error: ExchangeError) -> Self {
        Self::Exchange(error)
    }
}

impl From<JournalError> for Error {
    fn from(error: JournalError) -> Self {
        Self::Journal(error)
    }
}

impl From<mm_engine::risk::Rejection> for Error {
    fn from(error: mm_engine::risk::Rejection) -> Self {
        Self::Risk(error)
    }
}

/// Validated writer configuration and WAL namespace for one simulation.
#[derive(Clone, Copy)]
pub struct RuntimeConfig {
    pub identity: Identity,
    pub storage: Limits,
    pub queues: [usize; 3],
    pub trading: TradingConfig,
    pub risk: RiskConfig,
    pub journal: JournalLimits,
    pub outcome_timeout: std::time::Duration,
}

/// Start of a bounded, chunked accounting restatement.
#[derive(Clone, Copy, Debug)]
pub struct RestatementManifest {
    pub private_session: NonZeroU64,
    pub boundary: EvidenceBoundary,
    pub session: SessionId,
    pub instrument: InstrumentId,
    pub currency: CurrencyId,
    pub provenance: HistoryProvenance,
    pub position: SignedQuantity,
    pub opening_position: SignedQuantity,
    pub executions: u32,
    pub fundings: u32,
    pub orders: u32,
}

#[derive(Clone, Copy, Debug)]
pub enum RestatementChunk {
    Execution(OrderedExecution),
    Funding(FundingEvent),
    OpenOrder(ReportedOrder),
}

// Lot 08-A/B's fixture records left terms implicit. Only that composition
// supplies the migration context. New records carry their actual inputs.
#[derive(Clone, Copy)]
struct LegacyRecords {
    bid: Price,
    ask: Price,
    amend: Price,
    book: fn(NonZeroU64, MonotonicNanos) -> Result<MarketDataUpdate, Error>,
    account: fn(NonZeroU64, MonotonicNanos) -> AccountObservation,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
enum IdentitySpace {
    Client,
    Request,
    Emergency,
}

impl IdentitySpace {
    fn for_command(command: Command) -> Self {
        if command.lane() == Lane::Emergency {
            Self::Emergency
        } else if command.is_cancel() || command.is_amend() {
            Self::Request
        } else {
            Self::Client
        }
    }

    fn lane(self) -> Lane {
        match self {
            Self::Emergency => Lane::Emergency,
            _ => Lane::Ordinary,
        }
    }

    fn get(self, fence: &IdentityFence) -> Option<u64> {
        match self {
            Self::Client => fence.client,
            Self::Request => fence.request,
            Self::Emergency => fence.emergency,
        }
    }

    fn floor(self, fence: &mut IdentityFence) -> &mut Option<u64> {
        match self {
            Self::Client => &mut fence.client,
            Self::Request => &mut fence.request,
            Self::Emergency => &mut fence.emergency,
        }
    }
}

mod records;
use records::*;
mod driver;
#[cfg(test)]
#[path = "execution_runtime/tests.rs"]
mod runtime_tests;
pub use driver::{
    Admission, ClockDomain, ExecutionRuntime, ExecutionStage, HaltDurability, SimulatedWorkers,
    SimulationTransport, Submission, TransportOutcome, TransportStopped,
};

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Direction {
    Bid,
    Ask,
}

impl Direction {
    fn side(self) -> Side {
        match self {
            Self::Bid => Side::Buy,
            Self::Ask => Side::Sell,
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
enum Command {
    Exact {
        operation: ExactOperation,
        origin: Option<Origin>,
    },
    Place {
        direction: Direction,
        quantity: u64,
    },
    Amend {
        client: u128,
        quantity: u64,
    },
    Cancel {
        client: u128,
        emergency: bool,
    },
    CancelForReplacement {
        client: u128,
    },
    Replace {
        prior: u128,
        direction: Direction,
        quantity: u64,
    },
}

impl Command {
    fn proposal(
        self,
        generation: NonZeroU64,
        instrument: InstrumentId,
        legacy: Option<LegacyRecords>,
    ) -> Result<Proposal, Error> {
        if let Self::Exact { operation, origin } = self {
            return Ok(Proposal::with_origin(
                instrument,
                operation.into_operation()?,
                origin.map(Origin::into_origin),
            ));
        }
        let legacy = legacy.ok_or(Error::State("legacy command without migration profile"))?;
        let params = |direction: Direction, quantity| OrderParams {
            side: direction.side(),
            price: match direction {
                Direction::Bid => legacy.bid,
                Direction::Ask => legacy.ask,
            },
            quantity: Quantity::from_atoms(quantity),
        };
        let operation = match self {
            Self::Place {
                direction,
                quantity,
            } => Operation::Place {
                generation,
                params: params(direction, quantity),
            },
            Self::Amend { client, quantity } => Operation::Amend {
                generation,
                client_id: ClientOrderId::from_u128(client),
                price: legacy.amend,
                quantity: Quantity::from_atoms(quantity),
            },
            Self::Cancel {
                client,
                emergency: false,
            } => Operation::Cancel {
                client_id: ClientOrderId::from_u128(client),
            },
            Self::Cancel {
                client,
                emergency: true,
            } => Operation::EmergencyCancel {
                client_id: ClientOrderId::from_u128(client),
            },
            Self::CancelForReplacement { client } => Operation::CancelForReplacement {
                client_id: ClientOrderId::from_u128(client),
            },
            Self::Replace {
                prior,
                direction,
                quantity,
            } => Operation::PlaceAfterCancellation {
                generation,
                prior: ClientOrderId::from_u128(prior),
                params: params(direction, quantity),
            },
            Self::Exact { .. } => unreachable!(),
        };
        Ok(Proposal::new(instrument, operation))
    }

    fn exact(proposal: Proposal, instrument: InstrumentId) -> Result<Self, Error> {
        if proposal.instrument != instrument {
            return Err(Error::State("proposal instrument differs from runtime"));
        }
        Ok(Self::Exact {
            operation: ExactOperation::from_operation(proposal.operation),
            origin: proposal.origin().map(Origin::from_origin),
        })
    }

    fn proposal_for(self, runtime: &Runtime, generation: NonZeroU64) -> Result<Proposal, Error> {
        self.proposal(
            generation,
            runtime.profile.trading.instrument,
            runtime.legacy,
        )
    }

    fn is_amend(self) -> bool {
        matches!(
            self,
            Self::Amend { .. }
                | Self::Exact {
                    operation: ExactOperation::Amend { .. },
                    ..
                }
        )
    }

    fn is_cancel(self) -> bool {
        matches!(
            self,
            Self::Cancel { .. }
                | Self::CancelForReplacement { .. }
                | Self::Exact {
                    operation: ExactOperation::Cancel { .. }
                        | ExactOperation::CancelForReplacement { .. },
                    ..
                }
        )
    }

    fn lane(self) -> Lane {
        if matches!(
            self,
            Self::Cancel {
                emergency: true,
                ..
            } | Self::Exact {
                operation: ExactOperation::Cancel {
                    emergency: true,
                    ..
                },
                ..
            }
        ) {
            Lane::Emergency
        } else {
            Lane::Ordinary
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct Intent {
    command: Command,
    client: u128,
    exchange: Option<u64>,
    request: Option<u64>,
    expires_ns: u64,
    generation: u64,
    private_session: u64,
    nonce: u64,
}

impl Intent {
    fn timeout(self) -> Result<Fact, Error> {
        match self.command {
            Command::Place { .. }
            | Command::Replace { .. }
            | Command::Exact {
                operation: ExactOperation::Place { .. },
                ..
            } => Ok(Fact::PlaceUnknown {
                client: self.client,
            }),
            Command::Cancel { .. }
            | Command::CancelForReplacement { .. }
            | Command::Exact {
                operation:
                    ExactOperation::Cancel { .. } | ExactOperation::CancelForReplacement { .. },
                ..
            } => Ok(Fact::CancelUnknown {
                client: self.client,
                request: self
                    .request
                    .ok_or(Error::State("missing cancel correlation"))?,
            }),
            Command::Amend { .. }
            | Command::Exact {
                operation: ExactOperation::Amend { .. },
                ..
            } => Ok(Fact::AmendUnknown {
                client: self.client,
                request: self
                    .request
                    .ok_or(Error::State("missing amend correlation"))?,
            }),
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct Trade {
    id: u128,
    client: u128,
    oid: u64,
    direction: Direction,
    price: u64,
    quantity: u64,
    fee_atoms: i128,
}

impl Trade {
    fn history(self, currency: CurrencyId) -> Result<HistoryExecution, Error> {
        Ok(HistoryExecution {
            execution_id: ExecutionId::new(self.id),
            client_id: ClientOrderId::from_u128(self.client),
            side: self.direction.side(),
            price: Price::from_atoms(self.price).ok_or(Error::State("invalid fill price"))?,
            quantity: Quantity::from_atoms(self.quantity),
            fee: Fee::from_atoms(self.fee_atoms),
            fee_currency: currency,
        })
    }

    fn fill(self, currency: CurrencyId) -> Result<Fill, Error> {
        let history = self.history(currency)?;
        Ok(Fill {
            execution_id: history.execution_id,
            order: OrderRef::both(history.client_id, ExchangeOrderId::new(self.oid)),
            side: history.side,
            price: history.price,
            quantity: history.quantity,
            fee: history.fee,
            fee_currency: history.fee_currency,
        })
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
enum Fact {
    ExactFill {
        fill: FillRecord,
    },
    ExactFunding {
        funding: FundingRecord,
    },
    OrderReport {
        client: Option<u128>,
        oid: u64,
        status: Status,
        cumulative: u64,
    },
    CancelRejected {
        client: u128,
        request: u64,
    },
    AmendRejected {
        client: u128,
        request: u64,
    },
    Acknowledged {
        client: u128,
        oid: u64,
    },
    PlaceRejected {
        client: u128,
    },
    PlaceUnknown {
        client: u128,
    },
    AmendAccepted {
        client: u128,
        request: u64,
    },
    AmendUnknown {
        client: u128,
        request: u64,
    },
    CancelUnknown {
        client: u128,
        request: u64,
    },
    Canceled {
        client: u128,
        request: Option<u64>,
        cumulative: u64,
    },
    Fill {
        trade: Trade,
    },
    Funding {
        funding: Cash,
    },
    /// Payload revision Lot 08-C-R2 (ADR 0020): a venue fill with its venue
    /// time and the venue position before it. Older readers refuse it.
    VenueFill {
        fill: FillRecord,
        venue_ms: u64,
        start: i128,
    },
    /// Payload revision Lot 08-C-R2: a venue settlement with the signed
    /// venue position it was paid on, applied only when attributed.
    /// `exact_funding` and `funding` keep their original meaning: funding
    /// the engine is authoritative for, applied without attribution.
    VenueFunding {
        funding: FundingRecord,
        position: i128,
    },
    /// Payload revision Lot 08-C-R2: a foreign or unattributable fill
    /// changed the venue position at this venue time.
    ForeignActivity {
        venue_ms: u64,
    },
}

impl Fact {
    fn is_unknown(self) -> bool {
        matches!(
            self,
            Self::PlaceUnknown { .. } | Self::CancelUnknown { .. } | Self::AmendUnknown { .. }
        )
    }

    fn from_execution(event: ExecutionEvent) -> Self {
        match event {
            ExecutionEvent::Acknowledged {
                client_id,
                exchange_id,
            } => Self::Acknowledged {
                client: client_id.as_u128(),
                oid: exchange_id.get(),
            },
            ExecutionEvent::PlacementRejected { client_id } => Self::PlaceRejected {
                client: client_id.as_u128(),
            },
            ExecutionEvent::PlacementTimedOut { client_id } => Self::PlaceUnknown {
                client: client_id.as_u128(),
            },
            ExecutionEvent::Fill(fill) => Self::ExactFill {
                fill: FillRecord::from_fill(fill),
            },
            ExecutionEvent::OrderReport {
                client_id,
                exchange_id,
                status,
                cumulative_filled,
            } => Self::OrderReport {
                client: client_id.map(ClientOrderId::as_u128),
                oid: exchange_id.get(),
                status: Status::encode(status),
                cumulative: cumulative_filled.atoms(),
            },
            ExecutionEvent::CancelConfirmed {
                client_id,
                request_id,
                cumulative_filled,
            } => Self::Canceled {
                client: client_id.as_u128(),
                request: request_id.map(RequestId::get),
                cumulative: cumulative_filled.atoms(),
            },
            ExecutionEvent::CancelRejected {
                client_id,
                request_id,
            } => Self::CancelRejected {
                client: client_id.as_u128(),
                request: request_id.get(),
            },
            ExecutionEvent::CancelTimedOut {
                client_id,
                request_id,
            } => Self::CancelUnknown {
                client: client_id.as_u128(),
                request: request_id.get(),
            },
            ExecutionEvent::AmendAccepted {
                client_id,
                request_id,
            } => Self::AmendAccepted {
                client: client_id.as_u128(),
                request: request_id.get(),
            },
            ExecutionEvent::AmendRejected {
                client_id,
                request_id,
            } => Self::AmendRejected {
                client: client_id.as_u128(),
                request: request_id.get(),
            },
            ExecutionEvent::AmendTimedOut {
                client_id,
                request_id,
            } => Self::AmendUnknown {
                client: client_id.as_u128(),
                request: request_id.get(),
            },
        }
    }

    fn input(self, currency: CurrencyId) -> Result<Input, Error> {
        let client_id = ClientOrderId::from_u128;
        let request_id = |value| RequestId::new(value).ok_or(Error::State("invalid request ID"));
        let event = match self {
            Self::ExactFill { fill } => ExecutionEvent::Fill(fill.fill()?),
            Self::ExactFunding { funding } => return Ok(Input::Funding(funding.event()?)),
            Self::OrderReport {
                client,
                oid,
                status,
                cumulative,
            } => ExecutionEvent::OrderReport {
                client_id: client.map(client_id),
                exchange_id: ExchangeOrderId::new(oid),
                status: status.decode(),
                cumulative_filled: Quantity::from_atoms(cumulative),
            },
            Self::CancelRejected { client, request } => ExecutionEvent::CancelRejected {
                client_id: client_id(client),
                request_id: request_id(request)?,
            },
            Self::AmendRejected { client, request } => ExecutionEvent::AmendRejected {
                client_id: client_id(client),
                request_id: request_id(request)?,
            },
            Self::Acknowledged { client, oid } => ExecutionEvent::Acknowledged {
                client_id: client_id(client),
                exchange_id: ExchangeOrderId::new(oid),
            },
            Self::PlaceRejected { client } => ExecutionEvent::PlacementRejected {
                client_id: client_id(client),
            },
            Self::PlaceUnknown { client } => ExecutionEvent::PlacementTimedOut {
                client_id: client_id(client),
            },
            Self::AmendAccepted { client, request } => ExecutionEvent::AmendAccepted {
                client_id: client_id(client),
                request_id: request_id(request)?,
            },
            Self::AmendUnknown { client, request } => ExecutionEvent::AmendTimedOut {
                client_id: client_id(client),
                request_id: request_id(request)?,
            },
            Self::CancelUnknown { client, request } => ExecutionEvent::CancelTimedOut {
                client_id: client_id(client),
                request_id: request_id(request)?,
            },
            Self::Canceled {
                client,
                request,
                cumulative,
            } => ExecutionEvent::CancelConfirmed {
                client_id: client_id(client),
                request_id: request.map(request_id).transpose()?,
                cumulative_filled: Quantity::from_atoms(cumulative),
            },
            Self::Fill { trade } => ExecutionEvent::Fill(trade.fill(currency)?),
            Self::Funding { funding } => return Ok(Input::Funding(funding.event(currency))),
            Self::VenueFill {
                fill,
                venue_ms,
                start,
            } => {
                return Ok(Input::VenueFill(TimedFill {
                    fill: fill.fill()?,
                    venue_time_ms: venue_ms,
                    venue_start_position: SignedQuantity::from_atoms(start),
                }));
            }
            Self::VenueFunding { funding, position } => {
                return Ok(Input::VenueFunding(FundingSettlement {
                    funding: funding.event()?,
                    venue_position: SignedQuantity::from_atoms(position),
                }));
            }
            Self::ForeignActivity { venue_ms } => {
                return Ok(Input::ForeignActivity {
                    venue_time_ms: venue_ms,
                });
            }
        };
        Ok(Input::Execution(event))
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct Cash {
    id: u64,
    amount: i128,
}

impl Cash {
    fn event(self, currency: CurrencyId) -> FundingEvent {
        FundingEvent {
            id: FundingId::new(self.id),
            amount: Funding::from_atoms(self.amount),
            currency,
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Open {
    client: u128,
    oid: u64,
    direction: Direction,
    price: u64,
    quantity: u64,
    filled: u64,
}

impl Open {
    fn report(self) -> Result<ReportedOrder, Error> {
        Ok(ReportedOrder {
            client_id: ClientOrderId::from_u128(self.client),
            exchange_id: ExchangeOrderId::new(self.oid),
            side: self.direction.side(),
            price: Price::from_atoms(self.price).ok_or(Error::State("invalid order price"))?,
            quantity: Quantity::from_atoms(self.quantity),
            cumulative_filled: Quantity::from_atoms(self.filled),
            remaining: Some(Quantity::from_atoms(
                self.quantity
                    .checked_sub(self.filled)
                    .ok_or(Error::State("invalid cumulative fill"))?,
            )),
            status: ReportedStatus::Open,
        })
    }
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
enum Entry {
    Session,
    Profile {
        configuration: String,
    },
    IdentityRange {
        space: IdentitySpace,
        through: u64,
    },
    Market {
        market: MarketRecord,
    },
    Valuation {
        account: AccountRecord,
    },
    PrivateObserved {
        session: NonZeroU64,
        observed_ns: u64,
        connected: bool,
    },
    Position {
        session: NonZeroU64,
        position: i128,
    },
    ReconcileExact {
        session: NonZeroU64,
        evidence: ReconcileRecord,
    },
    RestateExact {
        session: NonZeroU64,
        evidence: RestateRecord,
    },
    ResetManualHalt,
    RestartLossSession,
    ResetExecutionFailures,
    AbandonRecovery,
    Retry {
        unresolved: u64,
    },
    Book {
        generation: NonZeroU64,
    },
    Private {
        session: NonZeroU64,
        connected: bool,
    },
    Account {
        session: NonZeroU64,
    },
    Reconcile {
        session: NonZeroU64,
        position: i128,
        orders: Vec<Open>,
        trades: Vec<Trade>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        fundings: Vec<Cash>,
    },
    Activate,
    Halt,
    RevokeMarket,
    Timer,
    QueueFault,
    ReconstructWriter,
    BeginRecovery,
    RestatementManifest {
        manifest: ManifestRecord,
    },
    RestatementChunk {
        start: u64,
        chunk: ChunkRecord,
    },
    RestatementStart {
        session: NonZeroU64,
        recovery: u64,
        venue_sequence: u64,
        position: i128,
        executions: u32,
        fundings: u32,
        orders: u32,
    },
    RestatementExecution {
        start: u64,
        sequence: u64,
        trade: Trade,
    },
    RestatementFunding {
        start: u64,
        funding: Cash,
    },
    RestatementOrder {
        start: u64,
        order: Open,
    },
    RestatementCommit {
        start: u64,
    },
    Intent {
        intent: Intent,
    },
    Handoff {
        intent_sequence: u64,
    },
    SignedHandoff {
        intent_sequence: u64,
        signing: SigningEvidence,
    },
    Unsent {
        intent_sequence: u64,
    },
    Response {
        intent_sequence: u64,
        fact: Fact,
    },
    Fact {
        session: NonZeroU64,
        fact: Fact,
    },
    Shutdown,
    ShutdownResult {
        disposition: ShutdownDisposition,
    },
    Restart,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ShutdownDisposition {
    Settled,
    Unresolved,
    TransportFailure,
}

impl Entry {
    fn from_event(event: RiskEvent) -> Result<Self, Error> {
        Ok(match event {
            RiskEvent::Market(market) => Self::Market {
                market: MarketRecord::from_observation(&market),
            },
            RiskEvent::Private(value) => Self::PrivateObserved {
                session: value.session,
                observed_ns: value.observed_at.get(),
                connected: value.connected,
            },
            RiskEvent::Account(account) => Self::Valuation {
                account: AccountRecord::from_observation(account)?,
            },
            RiskEvent::PrivateFact { session, input } => match input {
                Input::Execution(fact) => Self::Fact {
                    session,
                    fact: Fact::from_execution(fact),
                },
                Input::Funding(funding) => Self::Fact {
                    session,
                    fact: Fact::ExactFunding {
                        funding: FundingRecord::encode(funding),
                    },
                },
                Input::VenueFill(timed) => Self::Fact {
                    session,
                    fact: Fact::VenueFill {
                        fill: FillRecord::from_fill(timed.fill),
                        venue_ms: timed.venue_time_ms,
                        start: timed.venue_start_position.atoms(),
                    },
                },
                Input::VenueFunding(settlement) => Self::Fact {
                    session,
                    fact: Fact::VenueFunding {
                        funding: FundingRecord::encode(settlement.funding),
                        position: settlement.venue_position.atoms(),
                    },
                },
                Input::ForeignActivity { venue_time_ms } => Self::Fact {
                    session,
                    fact: Fact::ForeignActivity {
                        venue_ms: venue_time_ms,
                    },
                },
                Input::PositionObservation(position) => Self::Position {
                    session,
                    position: position.atoms(),
                },
                Input::Reconcile(evidence) => Self::ReconcileExact {
                    session,
                    evidence: ReconcileRecord::encode(evidence)?,
                },
                Input::Restate(evidence) => Self::RestateExact {
                    session,
                    evidence: RestateRecord::encode(*evidence)?,
                },
                _ => return Err(Error::State("unsupported private input")),
            },
            RiskEvent::Trading(input) => match input {
                Input::BeginRecovery => Self::BeginRecovery,
                Input::AbandonRecovery => Self::AbandonRecovery,
                Input::Retry { id } => Self::Retry {
                    unresolved: id.get(),
                },
                _ => return Err(Error::State("unsupported operator input")),
            },
            RiskEvent::Timer => Self::Timer,
            RiskEvent::QueueFault => Self::QueueFault,
            RiskEvent::Activate => Self::Activate,
            RiskEvent::Halt => Self::Halt,
            RiskEvent::ResetManualHalt => Self::ResetManualHalt,
            RiskEvent::RestartLossSession => Self::RestartLossSession,
            RiskEvent::ResetExecutionFailures => Self::ResetExecutionFailures,
            RiskEvent::ExecutionRestart(_)
            | RiskEvent::TransportUnknown(_)
            | RiskEvent::TransportAnswer { .. } => {
                return Err(Error::State("input is reserved to the runtime"));
            }
        })
    }

    /// Halt, revocation, recovery, retirement and shutdown records may use
    /// the protected control floor and slot.
    fn is_protected_control(&self) -> bool {
        matches!(
            self,
            Self::Halt
                | Self::QueueFault
                | Self::RevokeMarket
                | Self::ReconstructWriter
                | Self::Unsent { .. }
                | Self::Restart
                | Self::Shutdown
                | Self::ShutdownResult { .. }
        )
    }

    fn budget(&self, lane: Lane) -> Budget {
        match lane {
            Lane::Control if self.is_protected_control() => Budget::Protected,
            Lane::Control => Budget::Control,
            lane => lane_budget(lane),
        }
    }

    fn input_lane(&self) -> Lane {
        match self {
            Self::Activate
            | Self::Halt
            | Self::QueueFault
            | Self::RevokeMarket
            | Self::Timer
            | Self::PrivateObserved { .. }
            | Self::ResetManualHalt
            | Self::RestartLossSession
            | Self::ResetExecutionFailures
            | Self::AbandonRecovery
            | Self::BeginRecovery
            | Self::ReconstructWriter
            | Self::Shutdown
            | Self::ShutdownResult { .. }
            | Self::RestatementManifest { .. }
            | Self::RestatementCommit { .. } => Lane::Control,
            _ => Lane::Ordinary,
        }
    }

    fn kind(&self) -> Kind {
        match self {
            Self::Session | Self::Profile { .. } => Kind::Session,
            Self::IdentityRange { .. } => Kind::IdentityRange,
            Self::Book { .. }
            | Self::Market { .. }
            | Self::Private { .. }
            | Self::PrivateObserved { .. }
            | Self::RevokeMarket
            | Self::Timer => Kind::Input,
            Self::Account { .. } | Self::Valuation { .. } => Kind::Account,
            Self::Reconcile { .. }
            | Self::ReconcileExact { .. }
            | Self::Position { .. }
            | Self::BeginRecovery
            | Self::AbandonRecovery
            | Self::Retry { .. } => Kind::Reconciliation,
            Self::Activate
            | Self::QueueFault
            | Self::ResetManualHalt
            | Self::RestartLossSession
            | Self::ResetExecutionFailures => Kind::RiskTransition,
            Self::Halt => Kind::Halt,
            Self::ReconstructWriter => Kind::WriterReconstruction,
            Self::RestateExact { .. }
            | Self::RestatementManifest { .. }
            | Self::RestatementChunk { .. }
            | Self::RestatementStart { .. }
            | Self::RestatementExecution { .. }
            | Self::RestatementFunding { .. }
            | Self::RestatementOrder { .. }
            | Self::RestatementCommit { .. } => Kind::Restatement,
            Self::Intent { .. } => Kind::Intent,
            Self::Handoff { .. } | Self::SignedHandoff { .. } => Kind::Handoff,
            Self::Unsent { .. } => Kind::RetiredUnsent,
            Self::Response { .. } => Kind::Response,
            Self::Fact {
                fact: Fact::Fill { .. } | Fact::ExactFill { .. } | Fact::VenueFill { .. },
                ..
            } => Kind::Fill,
            Self::Fact {
                fact: Fact::Funding { .. } | Fact::ExactFunding { .. } | Fact::VenueFunding { .. },
                ..
            } => Kind::Funding,
            Self::Fact {
                fact: Fact::ForeignActivity { .. },
                ..
            } => Kind::Account,
            Self::Fact { .. } => Kind::Lifecycle,
            Self::Shutdown | Self::ShutdownResult { .. } => Kind::Shutdown,
            Self::Restart => Kind::RecoveryComplete,
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct SigningEvidence {
    signer: [u8; 20],
    digest: [u8; 32],
    expires_after: u64,
}

struct SimulatedSubmission {
    approval: SimulatedHandoff,
    signed: Option<SignedAction>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Event {
    ns: u64,
    entry: Entry,
}

fn encode(event: &Event) -> Result<Arc<[u8]>, Error> {
    #[derive(Default)]
    struct Bounded(Vec<u8>);

    impl io::Write for Bounded {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            if bytes.len() > MAX_RECORD_BYTES - self.0.len() {
                return Err(io::ErrorKind::InvalidData.into());
            }
            self.0.extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    let mut buffer = Bounded::default();
    serde_json::to_writer(&mut buffer, event).map_err(|_| Error::State("record encode"))?;
    Ok(buffer.0.into())
}

struct Runtime {
    profile: RuntimeConfig,
    legacy: Option<LegacyRecords>,
    actions: BtcActions,
    signer_address: WalletAddress,
    risk: RiskEngine,
    generation: Option<NonZeroU64>,
    private: NonZeroU64,
    at: MonotonicNanos,
    nonce: Option<u64>,
    activation: bool,
    prepared: Option<(u64, Intent, ExecutionPermit)>,
    inflight: [Option<(u64, Intent)>; 2],
    identities: IdentityFence,
    restatement: Option<RestatementDraft>,
    /// In-memory manual halt latch, set as soon as a halt is requested.
    manual_hold: bool,
    /// Ordinal of the last applied manual halt not followed by a reset.
    last_halt: Option<u64>,
}

struct RestatementDraft {
    start: u64,
    session: NonZeroU64,
    executions: usize,
    fundings: usize,
    orders: usize,
    evidence: RestatementEvidence,
}

impl Runtime {
    fn new(
        profile: RuntimeConfig,
        actions: BtcActions,
        signer_address: WalletAddress,
        legacy: Option<LegacyRecords>,
    ) -> Result<Self, Error> {
        if profile.outcome_timeout.is_zero()
            || profile.trading.mode != ExecutionMode::Simulation
            || profile.trading.orders.session.get() != profile.identity.session.get()
            || profile.identity.config_digest == [0; 32]
            || (legacy.is_none() && profile.identity.signer != signer_address.bytes())
        {
            return Err(Error::State(
                "execution profile does not bind writer and signer",
            ));
        }
        let risk = RiskEngine::new(
            profile.trading,
            profile.risk,
            profile.journal,
            Arc::new(GenerationGate::new()),
        )
        .map_err(|_| Error::State("invalid writer configuration"))?;
        Ok(Self {
            profile,
            legacy,
            actions,
            signer_address,
            risk,
            generation: None,
            private: NonZeroU64::MIN,
            at: MonotonicNanos::new(0),
            nonce: None,
            activation: false,
            prepared: None,
            inflight: [None; 2],
            identities: IdentityFence {
                client: None,
                request: None,
                emergency: None,
            },
            restatement: None,
            manual_hold: false,
            last_halt: None,
        })
    }

    fn configuration(&self) -> String {
        let config = self.profile;
        format!(
            "offline-1 trading={:?} risk={:?} retention={:?} storage={:?} queues={:?} outcome_timeout={:?} actions={:?}",
            config.trading,
            config.risk,
            config.journal,
            config.storage,
            config.queues,
            config.outcome_timeout,
            self.actions,
        )
    }

    fn identity_cursor(&self, space: IdentitySpace) -> (Option<u64>, u64) {
        let (cursor, emergency_start) = self.risk.execution_identity_cursors();
        let ceiling = if space == IdentitySpace::Request {
            emergency_start.map_or(u64::MAX, |first| first - 1)
        } else {
            u64::MAX
        };
        (space.get(&cursor), ceiling)
    }

    fn identity_available(&self, space: IdentitySpace, cursor: Option<u64>) -> bool {
        cursor
            .zip(space.get(&self.identities))
            .is_some_and(|(next, through)| next <= through)
    }

    fn derive_intent(
        &mut self,
        command: Command,
        nonce: u64,
    ) -> Result<(Intent, ExecutionPermit), Error> {
        if self.prepared.is_some() || self.inflight[command.lane() as usize].is_some() {
            return Err(Error::State("admission already in flight"));
        }
        if !self.activation && !command.is_cancel() {
            return Err(Error::State("operator activation required"));
        }
        if self.manual_hold && !command.is_cancel() {
            return Err(Error::State("manual halt holds ordinary execution"));
        }
        let generation = self
            .generation
            .ok_or(Error::State("no market generation"))?;
        let permit = self
            .risk
            .authorize(command.proposal_for(self, generation)?, self.at)?;
        let prepared = self.risk.prepared_execution(&permit)?;
        Ok((
            Intent {
                command,
                client: prepared.client_id.as_u128(),
                exchange: prepared.exchange_id.map(ExchangeOrderId::get),
                request: prepared.request_id.map(RequestId::get),
                expires_ns: prepared.expires_at.get(),
                generation: generation.get(),
                private_session: self.private.get(),
                nonce,
            },
            permit,
        ))
    }

    fn observe(&mut self, event: RiskEvent) -> Result<EventOutcome, Error> {
        Ok(self.risk.observe(event, self.at)?)
    }

    fn matches_lane(&self, entry: &Entry, lane: Lane) -> bool {
        match entry {
            Entry::Intent { intent } => intent.command.lane() == lane,
            Entry::IdentityRange { space, .. } => space.lane() == lane,
            Entry::Handoff { intent_sequence }
            | Entry::SignedHandoff {
                intent_sequence, ..
            } => self.prepared.as_ref().is_some_and(|(sequence, intent, _)| {
                sequence == intent_sequence && intent.command.lane() == lane
            }),
            Entry::Response {
                intent_sequence, ..
            } => self
                .cut(*intent_sequence)
                .is_ok_and(|(_, intent)| intent.command.lane() == lane),
            Entry::Unsent { .. } | Entry::Restart | Entry::Session | Entry::Profile { .. } => {
                lane == Lane::Control
            }
            _ => self.legacy.is_some() || entry.input_lane() == lane,
        }
    }

    fn cut(&self, expected: u64) -> Result<(u64, Intent), Error> {
        self.inflight
            .iter()
            .flatten()
            .copied()
            .find(|(sequence, _)| *sequence == expected)
            .ok_or(Error::State("response mismatches handoff"))
    }

    fn apply(&mut self, sequence: u64, event: Event) -> Result<Option<EventOutcome>, Error> {
        let now = MonotonicNanos::new(event.ns);
        if now < self.at
            || (sequence == 1) != matches!(event.entry, Entry::Session | Entry::Profile { .. })
        {
            return Err(Error::State("invalid replay time or session record"));
        }
        self.at = now;
        let result = match event.entry {
            Entry::Session if self.legacy.is_some() => None,
            Entry::Profile { configuration } if configuration == self.configuration() => None,
            Entry::Session | Entry::Profile { .. } => {
                return Err(Error::State("durable execution profile mismatch"));
            }
            Entry::IdentityRange { space, through } => {
                let (cursor, ceiling) = self.identity_cursor(space);
                let floor = space.get(&self.identities);
                let first = floor.map_or(cursor, |last| last.checked_add(1));
                if first.is_none_or(|first| through < first) || through > ceiling {
                    return Err(Error::State("invalid durable identity range"));
                }
                *space.floor(&mut self.identities) = Some(through);
                None
            }
            Entry::Book { generation } => {
                let legacy = self
                    .legacy
                    .ok_or(Error::State("legacy market without migration profile"))?;
                let update = (legacy.book)(generation, now)?;
                Some(self.market(update)?)
            }
            Entry::Market { market } => Some(self.market(market.observation()?)?),
            Entry::Valuation { account } => {
                Some(self.observe(RiskEvent::Account(account.observation()?))?)
            }
            Entry::Private { session, connected } => {
                Some(self.private_observation(PrivateObservation {
                    session,
                    connected,
                    observed_at: now,
                })?)
            }
            Entry::PrivateObserved {
                session,
                connected,
                observed_ns,
            } => Some(self.private_observation(PrivateObservation {
                session,
                connected,
                observed_at: MonotonicNanos::new(observed_ns),
            })?),
            Entry::Position { session, position } => {
                Some(self.observe(RiskEvent::PrivateFact {
                    session,
                    input: Input::PositionObservation(SignedQuantity::from_atoms(position)),
                })?)
            }
            Entry::ReconcileExact { session, evidence } => {
                Some(self.observe(RiskEvent::PrivateFact {
                    session,
                    input: Input::Reconcile(evidence.decode()?),
                })?)
            }
            Entry::RestateExact { session, evidence } => {
                Some(self.observe(RiskEvent::PrivateFact {
                    session,
                    input: Input::Restate(Box::new(evidence.decode()?)),
                })?)
            }
            Entry::ResetManualHalt => {
                let result = self.observe(RiskEvent::ResetManualHalt)?;
                if result == EventOutcome::Observed {
                    self.last_halt = None;
                    self.manual_hold = false;
                }
                Some(result)
            }
            Entry::RestartLossSession => Some(self.observe(RiskEvent::RestartLossSession)?),
            Entry::ResetExecutionFailures => Some(self.observe(RiskEvent::ResetExecutionFailures)?),
            Entry::AbandonRecovery => {
                self.restatement = None;
                Some(self.observe(RiskEvent::Trading(Input::AbandonRecovery))?)
            }
            Entry::Retry { unresolved } => {
                Some(self.observe(RiskEvent::Trading(Input::Retry {
                    id: mm_engine::reconciliation::UnresolvedId::new(unresolved),
                }))?)
            }
            Entry::Account { session } => {
                let legacy = self
                    .legacy
                    .ok_or(Error::State("legacy account without migration profile"))?;
                Some(self.observe(RiskEvent::Account((legacy.account)(session, now)))?)
            }
            Entry::Reconcile {
                session,
                position,
                orders,
                trades,
                fundings,
            } => {
                let evidence = ReconciliationEvidence {
                    venue_sequence: self.risk.state().venue_sequence(),
                    provenance: HistoryProvenance::SimulatedVenue,
                    position: SignedQuantity::from_atoms(position),
                    open_orders: orders
                        .into_iter()
                        .map(Open::report)
                        .collect::<Result<_, _>>()?,
                    history: Some(AccountHistory {
                        executions: trades
                            .into_iter()
                            .map(|trade| trade.history(self.profile.trading.currency))
                            .collect::<Result<_, _>>()?,
                        fundings: fundings
                            .into_iter()
                            .map(|cash| cash.event(self.profile.trading.currency))
                            .collect(),
                    }),
                };
                Some(self.observe(RiskEvent::PrivateFact {
                    session,
                    input: Input::Reconcile(evidence),
                })?)
            }
            Entry::Activate => {
                let result = self.observe(RiskEvent::Activate)?;
                self.activation = result == EventOutcome::Observed;
                Some(result)
            }
            Entry::Halt => {
                self.activation = false;
                self.manual_hold = true;
                self.last_halt = Some(sequence);
                Some(self.observe(RiskEvent::Halt)?)
            }
            Entry::RevokeMarket => {
                self.risk.gate().revoke();
                None
            }
            Entry::Timer => Some(self.observe(RiskEvent::Timer)?),
            Entry::QueueFault => {
                self.activation = false;
                Some(self.observe(RiskEvent::QueueFault)?)
            }
            Entry::ReconstructWriter => {
                if self.prepared.is_some() || self.inflight.iter().any(Option::is_some) {
                    return Err(Error::State(
                        "settle pending handoff before writer reconstruction",
                    ));
                }
                self.activation = false;
                self.risk.reconstruct(now)?;
                None
            }
            Entry::BeginRecovery => {
                self.activation = false;
                Some(self.observe(RiskEvent::Trading(Input::BeginRecovery))?)
            }
            Entry::RestatementManifest { manifest } => {
                self.begin_draft(sequence, manifest.decode()?)?;
                None
            }
            Entry::RestatementChunk { start, chunk } => {
                self.append_draft(start, chunk.decode()?)?;
                None
            }
            Entry::RestatementStart {
                session,
                recovery,
                venue_sequence,
                position,
                executions,
                fundings,
                orders,
            } => {
                self.begin_draft(
                    sequence,
                    RestatementManifest {
                        private_session: session,
                        boundary: EvidenceBoundary {
                            recovery: RecoveryId::new(recovery),
                            venue_sequence,
                        },
                        session: self.profile.trading.orders.session,
                        instrument: self.profile.trading.instrument,
                        currency: self.profile.trading.currency,
                        provenance: HistoryProvenance::SimulatedVenue,
                        position: SignedQuantity::from_atoms(position),
                        opening_position: SignedQuantity::from_atoms(0),
                        executions,
                        fundings,
                        orders,
                    },
                )?;
                None
            }
            Entry::RestatementExecution {
                start,
                sequence,
                trade,
            } => {
                let execution = trade.history(self.profile.trading.currency)?;
                self.append_draft(
                    start,
                    RestatementChunk::Execution(OrderedExecution {
                        sequence,
                        execution,
                    }),
                )?;
                None
            }
            Entry::RestatementFunding { start, funding } => {
                self.append_draft(
                    start,
                    RestatementChunk::Funding(funding.event(self.profile.trading.currency)),
                )?;
                None
            }
            Entry::RestatementOrder { start, order } => {
                self.append_draft(start, RestatementChunk::OpenOrder(order.report()?))?;
                None
            }
            Entry::RestatementCommit { start } => {
                self.check_draft_complete(start)?;
                let draft = self.restatement.take().expect("restatement draft checked");
                Some(self.observe(RiskEvent::PrivateFact {
                    session: draft.session,
                    input: Input::Restate(Box::new(draft.evidence)),
                })?)
            }
            Entry::Intent { intent } => {
                if self.nonce.is_some_and(|prior| intent.nonce <= prior) {
                    return Err(Error::State("non-increasing durable nonce"));
                }
                if self.legacy.is_none() {
                    let space = IdentitySpace::for_command(intent.command);
                    let (cursor, _) = self.identity_cursor(space);
                    if !self.identity_available(space, cursor) {
                        return Err(Error::State("intent uses an unreserved identity"));
                    }
                }
                let (derived, permit) = self.derive_intent(intent.command, intent.nonce)?;
                if derived != intent {
                    return Err(Error::State("reservation does not match replay"));
                }
                self.nonce = Some(intent.nonce);
                self.prepared = Some((sequence, intent, permit));
                None
            }
            Entry::Handoff { intent_sequence } => self.restore_marker(intent_sequence, None)?,
            Entry::SignedHandoff {
                intent_sequence,
                signing,
            } => self.restore_marker(intent_sequence, Some(signing))?,
            Entry::Unsent { intent_sequence } => {
                let (sequence, _, permit) = self
                    .prepared
                    .take()
                    .ok_or(Error::State("no unused permit"))?;
                if sequence != intent_sequence {
                    return Err(Error::State("retirement mismatches intent"));
                }
                match self.risk.abandon(permit, now) {
                    Ok(()) | Err(mm_engine::risk::Rejection::WrongPermit) => {}
                    Err(error) => return Err(error.into()),
                }
                None
            }
            Entry::Response {
                intent_sequence,
                fact,
            } => {
                let (_, intent) = self.cut(intent_sequence)?;
                if !correlates(intent, fact) {
                    return Err(Error::State("response mismatches action or identifiers"));
                }
                let session = NonZeroU64::new(intent.private_session)
                    .ok_or(Error::State("invalid private session"))?;
                let observed = self.observe(response_event(
                    fact,
                    session,
                    self.profile.trading.currency,
                )?)?;
                self.inflight[intent.command.lane() as usize] = None;
                Some(observed)
            }
            Entry::Fact { session, fact } => Some(self.observe(RiskEvent::PrivateFact {
                session,
                input: fact.input(self.profile.trading.currency)?,
            })?),
            Entry::Restart if self.legacy.is_none() => {
                self.activation = false;
                self.restatement = None;
                self.risk.gate().revoke();
                Some(self.observe(RiskEvent::ExecutionRestart(self.identities))?)
            }
            Entry::Shutdown | Entry::ShutdownResult { .. } | Entry::Restart => {
                self.activation = false;
                self.restatement = None;
                self.risk.gate().revoke();
                Some(self.observe(RiskEvent::Private(PrivateObservation {
                    session: self.private,
                    connected: false,
                    observed_at: now,
                }))?)
            }
        };
        Ok(result)
    }

    fn private_observation(&mut self, value: PrivateObservation) -> Result<EventOutcome, Error> {
        if self.private != value.session || !value.connected {
            self.activation = false;
        }
        let result = self.observe(RiskEvent::Private(value))?;
        if self.risk.private_session() == Some(value.session) {
            self.private = value.session;
        }
        Ok(result)
    }

    fn market(&mut self, observation: MarketDataUpdate) -> Result<EventOutcome, Error> {
        if self
            .generation
            .is_none_or(|generation| generation < observation.generation)
        {
            self.risk
                .gate()
                .open(observation.generation)
                .map_err(|_| Error::State("market generation"))?;
            self.generation = Some(observation.generation);
        }
        self.observe(RiskEvent::Market(Arc::new(observation)))
    }

    fn check_manifest(&self, manifest: RestatementManifest) -> Result<(), Error> {
        let state = self.risk.state();
        let demand = RecoveryDemand {
            work: RecoveryWork::Restatement,
            executions: u64::from(manifest.executions),
            fundings: u64::from(manifest.fundings),
            open_orders: u64::from(manifest.orders),
            execution_slots: u64::from(manifest.executions),
            funding_slots: u64::from(manifest.fundings),
            open_order_slots: u64::from(manifest.orders),
            order_capacity: state.orders().capacity() as u64,
            state_heap_bytes: state.heap_bytes() as u64,
        };
        if self.restatement.is_some()
            || self.prepared.is_some()
            || self.inflight.iter().any(Option::is_some)
            || self.private != manifest.private_session
            || state.recovery() != Some(manifest.boundary)
            || manifest.session != self.profile.trading.orders.session
            || manifest.instrument != self.profile.trading.instrument
            || manifest.currency != self.profile.trading.currency
            || state.recovery_budget().admit(&demand).is_err()
        {
            return Err(Error::State("invalid restatement boundary or counts"));
        }
        Ok(())
    }

    fn begin_draft(&mut self, start: u64, manifest: RestatementManifest) -> Result<(), Error> {
        self.check_manifest(manifest)?;
        let executions = manifest.executions as usize;
        let fundings = manifest.fundings as usize;
        let orders = manifest.orders as usize;
        self.restatement = Some(RestatementDraft {
            start,
            session: manifest.private_session,
            executions,
            fundings,
            orders,
            evidence: RestatementEvidence {
                boundary: manifest.boundary,
                session: manifest.session,
                instrument: manifest.instrument,
                currency: manifest.currency,
                provenance: manifest.provenance,
                position: manifest.position,
                open_orders: Vec::with_capacity(orders),
                history: RestatementHistory {
                    opening_position: manifest.opening_position,
                    declared_executions: u64::from(manifest.executions),
                    declared_fundings: u64::from(manifest.fundings),
                    executions: Vec::with_capacity(executions),
                    fundings: Vec::with_capacity(fundings),
                },
            },
        });
        Ok(())
    }

    fn draft(&self, start: u64) -> Result<&RestatementDraft, Error> {
        self.restatement
            .as_ref()
            .filter(|draft| draft.start == start)
            .ok_or(Error::State("restatement record has no matching start"))
    }

    fn check_draft_chunk(&self, start: u64, chunk: RestatementChunk) -> Result<(), Error> {
        let draft = self.draft(start)?;
        let full = match chunk {
            RestatementChunk::Execution(_) => {
                draft.evidence.history.executions.len() == draft.executions
            }
            RestatementChunk::Funding(_) => draft.evidence.history.fundings.len() == draft.fundings,
            RestatementChunk::OpenOrder(_) => draft.evidence.open_orders.len() == draft.orders,
        };
        if full {
            return Err(Error::State("restatement count would be exceeded"));
        }
        Ok(())
    }

    fn append_draft(&mut self, start: u64, chunk: RestatementChunk) -> Result<(), Error> {
        self.check_draft_chunk(start, chunk)?;
        let draft = self.restatement.as_mut().expect("draft checked");
        match chunk {
            RestatementChunk::Execution(value) => draft.evidence.history.executions.push(value),
            RestatementChunk::Funding(value) => draft.evidence.history.fundings.push(value),
            RestatementChunk::OpenOrder(value) => draft.evidence.open_orders.push(value),
        }
        Ok(())
    }

    fn check_draft_complete(&self, start: u64) -> Result<(), Error> {
        let draft = self.draft(start)?;
        if draft.evidence.history.executions.len() != draft.executions
            || draft.evidence.history.fundings.len() != draft.fundings
            || draft.evidence.open_orders.len() != draft.orders
        {
            return Err(Error::State("incomplete restatement commit"));
        }
        Ok(())
    }

    fn restore_marker(
        &mut self,
        sequence: u64,
        signing: Option<SigningEvidence>,
    ) -> Result<Option<EventOutcome>, Error> {
        let (_, intent, permit) = self
            .prepared
            .as_ref()
            .filter(|(ordinal, _, _)| *ordinal == sequence)
            .ok_or(Error::State("marker has no matching intent"))?;
        if signing.is_none() && !intent.command.is_amend() && self.legacy.is_none() {
            return Err(Error::State("missing signature evidence"));
        }
        if let Some(signing) = signing {
            let action = self
                .actions
                .from_prepared(self.risk.prepared_execution(permit)?)?;
            let digest = action.signing_digest(
                TestnetSigning::testnet(),
                intent.nonce,
                Some(signing.expires_after),
            )?;
            if digest.0 != signing.digest
                || signing.expires_after <= intent.nonce
                || signing.signer != self.signer_address.bytes()
            {
                return Err(Error::State("signed marker differs from recovered intent"));
            }
        }
        let (intent, permit) = self.mark_possible(sequence)?;
        self.risk.restore_possible_handoff(permit, self.at)?;
        self.inflight[intent.command.lane() as usize] = Some((sequence, intent));
        Ok(None)
    }

    fn mark_possible(&mut self, expected: u64) -> Result<(Intent, ExecutionPermit), Error> {
        if self.prepared.as_ref().is_none_or(|(sequence, intent, _)| {
            *sequence != expected || self.inflight[intent.command.lane() as usize].is_some()
        }) {
            return Err(Error::State("handoff mismatches prepared intent"));
        }
        let (_, intent, permit) = self
            .prepared
            .take()
            .ok_or(Error::State("no prepared intent"))?;
        Ok((intent, permit))
    }

    fn consume(&mut self, sequence: u64) -> Result<SimulatedHandoff, Error> {
        let (intent, permit) = self.mark_possible(sequence)?;
        let generation =
            NonZeroU64::new(intent.generation).ok_or(Error::State("invalid generation"))?;
        let handoff = self.risk.consume_after_durable_marker(
            permit,
            intent.command.proposal_for(self, generation)?,
            self.at,
        );
        self.inflight[intent.command.lane() as usize] = Some((sequence, intent));
        Ok(handoff?)
    }
}

/// Correlated responses consume the outcome record their handoff reserved.
fn response_event(
    fact: Fact,
    session: NonZeroU64,
    currency: CurrencyId,
) -> Result<RiskEvent, Error> {
    let Input::Execution(event) = fact.input(currency)? else {
        return Err(Error::State("response is not an execution answer"));
    };
    Ok(if fact.is_unknown() {
        RiskEvent::TransportUnknown(event)
    } else {
        RiskEvent::TransportAnswer { session, event }
    })
}

fn correlates(intent: Intent, fact: Fact) -> bool {
    match (intent.command, fact) {
        (
            Command::Place { .. }
            | Command::Replace { .. }
            | Command::Exact {
                operation: ExactOperation::Place { .. },
                ..
            },
            Fact::Acknowledged { client, .. }
            | Fact::PlaceUnknown { client }
            | Fact::PlaceRejected { client },
        ) => client == intent.client && intent.request.is_none(),
        (
            Command::Amend { .. }
            | Command::Exact {
                operation: ExactOperation::Amend { .. },
                ..
            },
            Fact::AmendAccepted { client, request }
            | Fact::AmendUnknown { client, request }
            | Fact::AmendRejected { client, request },
        )
        | (
            Command::Cancel { .. }
            | Command::CancelForReplacement { .. }
            | Command::Exact {
                operation:
                    ExactOperation::Cancel { .. } | ExactOperation::CancelForReplacement { .. },
                ..
            },
            Fact::Canceled {
                client,
                request: Some(request),
                ..
            }
            | Fact::CancelUnknown { client, request }
            | Fact::CancelRejected { client, request },
        ) => client == intent.client && Some(request) == intent.request,
        _ => false,
    }
}

struct Coordinator {
    sequence: u64,
    journal: JournalWorker,
    runtime: Runtime,
    signer: Arc<TestnetSigner>,
    admission_failed: bool,
    /// Reservations restored at reopen until the recovery records use them.
    recovered: [Option<Reservation>; 2],
}

/// Intent ordinal, intent and encoded record of one recovered response.
type RecoveredResponse = (u64, Intent, Arc<[u8]>);

/// Encoded recovery records, checked before the first is written.
struct RecoveryPlan {
    responses: [Option<RecoveredResponse>; 2],
    unsent: Option<(u64, Lane, Arc<[u8]>)>,
    restart: Arc<[u8]>,
}

#[cfg(test)]
struct PendingIntent {
    intent: Intent,
    permit: ExecutionPermit,
    record: Arc<[u8]>,
    pending: PendingCommit,
}

#[cfg(test)]
struct PendingHandoff {
    intent_sequence: u64,
    lane: Lane,
    record: Arc<[u8]>,
    pending: PendingCommit,
    signed: Option<(Action, SignedAction, SigningEvidence)>,
}

impl Coordinator {
    fn create(
        path: &Path,
        profile: RuntimeConfig,
        actions: BtcActions,
        signer: TestnetSigner,
        legacy: Option<LegacyRecords>,
    ) -> Result<Self, Error> {
        let mut coordinator = Self {
            journal: JournalWorker::start(
                Journal::create(path, profile.identity, profile.storage)?,
                profile.queues,
            )?,
            runtime: Runtime::new(profile, actions, signer.address(), legacy)?,
            signer: Arc::new(signer),
            sequence: 0,
            admission_failed: false,
            recovered: [None, None],
        };
        let entry = if legacy.is_some() {
            Entry::Session
        } else {
            Entry::Profile {
                configuration: coordinator.runtime.configuration(),
            }
        };
        coordinator.record(entry, Lane::Control)?;
        Ok(coordinator)
    }

    fn open(
        path: &Path,
        profile: RuntimeConfig,
        actions: BtcActions,
        signer: TestnetSigner,
        legacy: Option<LegacyRecords>,
    ) -> Result<Self, Error> {
        let mut runtime = Runtime::new(profile, actions, signer.address(), legacy)?;
        let mut initialized = false;
        let journal = Journal::reopen(
            path,
            profile.identity,
            profile.storage,
            |frame: Frame<'_>| {
                let payload_error = |_| JournalError::Payload(frame.sequence);
                let event: Event = serde_json::from_slice(frame.body).map_err(payload_error)?;
                if frame.kind != event.entry.kind() {
                    return Err(JournalError::Payload(frame.sequence));
                }
                if !runtime.matches_lane(&event.entry, frame.lane) {
                    return Err(JournalError::Payload(frame.sequence));
                }
                initialized = true;
                match runtime.apply(frame.sequence, event) {
                    Ok(_) | Err(Error::Risk(mm_engine::risk::Rejection::JournalFull)) => {}
                    Err(_) => return Err(JournalError::Payload(frame.sequence)),
                }
                Ok(())
            },
        )?;
        if !initialized {
            return Err(Error::State("journal has no session"));
        }
        let mut coordinator = Self {
            sequence: journal.sequence(),
            journal: JournalWorker::start(journal, profile.queues)?,
            runtime,
            signer: Arc::new(signer),
            admission_failed: false,
            recovered: [None, None],
        };
        if coordinator.runtime.legacy.is_some() {
            for (intent_sequence, intent) in coordinator.runtime.inflight.into_iter().flatten() {
                coordinator.record_response(intent_sequence, intent.timeout()?)?;
            }
            if let Some((intent_sequence, _, _)) = coordinator.runtime.prepared {
                coordinator.record(Entry::Unsent { intent_sequence }, Lane::Control)?;
            }
            coordinator.record(Entry::Restart, Lane::Control)?;
            return Ok(coordinator);
        }
        let plan = coordinator.recovery_plan()?;
        coordinator.write_recovery(plan)?;
        Ok(coordinator)
    }

    /// Establishes every capacity the recovery records need before writing
    /// any of them: reserved outcome and retirement records, the risk restart
    /// reserve and the protected restart record. Pure except for restoring
    /// the reservations of the recovered lifecycles in the admission ledger.
    fn recovery_plan(&mut self) -> Result<RecoveryPlan, Error> {
        let held = |hold| Error::RecoveryHeld(hold);
        let runtime = &self.runtime;
        let mut plan = RecoveryPlan {
            responses: [None, None],
            unsent: None,
            restart: encode(&Event {
                ns: runtime.at.get(),
                entry: Entry::Restart,
            })?,
        };
        let (restarts, outcomes) = runtime.risk.recovery_reserves();
        let inflight = runtime.inflight.iter().flatten().count();
        if outcomes < inflight {
            return Err(held(RecoveryHold::OutcomeReserve));
        }
        if restarts == 0 {
            return Err(held(RecoveryHold::RestartReserve));
        }
        for (index, (intent_sequence, intent)) in runtime.inflight.into_iter().flatten().enumerate()
        {
            let record = encode(&Event {
                ns: runtime.at.get(),
                entry: Entry::Response {
                    intent_sequence,
                    fact: intent.timeout()?,
                },
            })?;
            plan.responses[index] = Some((intent_sequence, intent, record));
        }
        if let Some((intent_sequence, intent, _)) = runtime.prepared.as_ref() {
            let record = encode(&Event {
                ns: runtime.at.get(),
                entry: Entry::Unsent {
                    intent_sequence: *intent_sequence,
                },
            })?;
            plan.unsent = Some((*intent_sequence, intent.command.lane(), record));
        }
        // Each recovered lifecycle holds the parts it can still need.
        let mut reservations: [Option<Reservation>; 2] = [None, None];
        for (_, intent, _) in plan.responses.iter().flatten() {
            let lane = intent.command.lane();
            let reservation = self
                .journal
                .restore(lane_budget(lane), lifecycle(lane), [false, true, false])
                .map_err(|error| held(RecoveryHold::Reservations(error)))?;
            reservations[lane as usize] = Some(reservation);
        }
        if let Some((_, lane, _)) = plan.unsent.as_ref() {
            let reservation = self
                .journal
                .restore(lane_budget(*lane), lifecycle(*lane), [true, true, true])
                .map_err(|error| held(RecoveryHold::Reservations(error)))?;
            reservations[*lane as usize] = Some(reservation);
        }
        let bounded = plan
            .responses
            .iter()
            .flatten()
            .all(|(_, _, record)| record.len() <= RESPONSE_BOUND)
            && plan
                .unsent
                .as_ref()
                .is_none_or(|(_, _, record)| record.len() <= UNSENT_BOUND);
        if !bounded {
            return Err(Error::Journal(JournalError::Invariant(
                "recovery record exceeds its bound",
            )));
        }
        self.journal
            .check_bytes(&[(Budget::Protected, plan.restart.len())])
            .map_err(|error| held(RecoveryHold::Wal(error)))?;
        self.recovered = reservations;
        Ok(plan)
    }

    fn write_recovery(&mut self, plan: RecoveryPlan) -> Result<(), Error> {
        for (intent_sequence, intent, record) in plan.responses.into_iter().flatten() {
            let lane = intent.command.lane();
            let fact = intent.timeout()?;
            let event = Event {
                ns: self.runtime.at.get(),
                entry: Entry::Response {
                    intent_sequence,
                    fact,
                },
            };
            let reservation = self.recovered[lane as usize]
                .as_mut()
                .ok_or(Error::State("recovered response has no reservation"))?;
            let commit = self
                .journal
                .try_append_reserved(Kind::Response, record, reservation, Part::Response)?
                .wait()?;
            self.sequence = commit.sequence();
            self.runtime.apply(commit.sequence(), event)?;
            self.recovered[lane as usize] = None;
        }
        if let Some((intent_sequence, lane, record)) = plan.unsent {
            let event = Event {
                ns: self.runtime.at.get(),
                entry: Entry::Unsent { intent_sequence },
            };
            let reservation = self.recovered[lane as usize]
                .as_mut()
                .ok_or(Error::State("recovered intent has no reservation"))?;
            let pending = self.journal.try_append_reserved(
                Kind::RetiredUnsent,
                record,
                reservation,
                Part::Unsent,
            )?;
            self.journal.release(reservation, Part::Marker)?;
            self.journal.release(reservation, Part::Response)?;
            let commit = pending.wait()?;
            self.sequence = commit.sequence();
            self.runtime.apply(commit.sequence(), event)?;
            self.recovered[lane as usize] = None;
        }
        let event = Event {
            ns: self.runtime.at.get(),
            entry: Entry::Restart,
        };
        let commit = self
            .journal
            .try_append(Kind::RecoveryComplete, Budget::Protected, plan.restart)?
            .wait()?;
        self.sequence = commit.sequence();
        self.runtime.apply(commit.sequence(), event)?;
        Ok(())
    }

    fn append(&mut self, event: &Event, lane: Lane) -> Result<Commit, Error> {
        Ok(self
            .journal
            .try_append(event.entry.kind(), event.entry.budget(lane), encode(event)?)?
            .wait()?)
    }

    fn record(&mut self, entry: Entry, lane: Lane) -> Result<Option<EventOutcome>, Error> {
        let event = Event {
            ns: self.runtime.at.get(),
            entry,
        };
        let commit = self.append(&event, lane)?;
        self.sequence = commit.sequence();
        self.runtime.apply(commit.sequence(), event)
    }

    fn record_response(&mut self, intent_sequence: u64, fact: Fact) -> Result<(), Error> {
        let (_, intent) = self.runtime.cut(intent_sequence)?;
        if !correlates(intent, fact) {
            return Err(Error::State("response mismatches action or identifiers"));
        }
        self.record(
            Entry::Response {
                intent_sequence,
                fact,
            },
            intent.command.lane(),
        )?;
        Ok(())
    }

    #[cfg(test)]
    fn prepare_with_clock(
        &mut self,
        command: Command,
        wall_ms: u64,
        bounds: BlockTimeBounds,
    ) -> Result<Commit, Error> {
        let PendingIntent {
            intent,
            permit,
            record,
            pending,
        } = self.begin_intent_with_clock(command, wall_ms, bounds)?;
        let receipt = pending.wait();
        self.finish_intent(intent, permit, &record, receipt)
    }

    #[cfg(test)]
    fn begin_intent_with_clock(
        &mut self,
        command: Command,
        wall_ms: u64,
        bounds: BlockTimeBounds,
    ) -> Result<PendingIntent, Error> {
        if self.admission_failed || self.journal.is_faulted() {
            return Err(JournalError::Faulted.into());
        }
        let nonce = nonce::candidate(self.runtime.nonce, wall_ms, bounds)
            .map_err(|_| Error::State("nonce refused"))?;
        let (intent, permit) = self.runtime.derive_intent(command, nonce)?;
        self.runtime.nonce = Some(nonce);
        let event = Event {
            ns: self.runtime.at.get(),
            entry: Entry::Intent { intent },
        };
        let result = encode(&event).and_then(|record| {
            let pending = self.journal.try_append(
                Kind::Intent,
                lane_budget(command.lane()),
                record.clone(),
            )?;
            Ok((record, pending))
        });
        match result {
            Ok((record, pending)) => Ok(PendingIntent {
                intent,
                permit,
                record,
                pending,
            }),
            Err(error) => {
                self.admission_failed = true;
                self.runtime.risk.abandon(permit, self.runtime.at)?;
                Err(error)
            }
        }
    }

    #[cfg(test)]
    fn finish_intent(
        &mut self,
        intent: Intent,
        permit: ExecutionPermit,
        record: &[u8],
        receipt: Result<Commit, JournalError>,
    ) -> Result<Commit, Error> {
        let commit = match receipt {
            Ok(commit)
                if self.journal.recognizes(&commit, Kind::Intent)
                    && commit.matches_record(
                        commit.sequence(),
                        Kind::Intent,
                        intent.command.lane(),
                        record,
                    ) =>
            {
                commit
            }
            result => {
                self.admission_failed = true;
                self.runtime.risk.abandon(permit, self.runtime.at)?;
                return Err(result
                    .err()
                    .map_or(Error::State("intent receipt mismatch"), Error::Journal));
            }
        };
        self.sequence = commit.sequence();
        self.runtime.prepared = Some((commit.sequence(), intent, permit));
        Ok(commit)
    }

    #[cfg(test)]
    fn handoff_with_expiry(
        &mut self,
        commit: Commit,
        expires_after: u64,
    ) -> Result<(u64, SimulatedSubmission), Error> {
        let PendingHandoff {
            intent_sequence,
            lane,
            record,
            pending,
            signed,
        } = self.begin_handoff_with_expiry(commit, expires_after)?;
        let receipt = pending.wait()?;
        self.finish_handoff(intent_sequence, lane, &record, receipt, signed)
    }

    #[cfg(test)]
    fn begin_handoff_with_expiry(
        &mut self,
        commit: Commit,
        expires_after: u64,
    ) -> Result<PendingHandoff, Error> {
        if !self.journal.recognizes(&commit, Kind::Intent) {
            return Err(Error::State("intent has no matching durable receipt"));
        }
        let intent_sequence = commit.sequence();
        let (_, intent, permit) = self
            .runtime
            .prepared
            .as_ref()
            .filter(|(sequence, _, _)| *sequence == intent_sequence)
            .ok_or(Error::State("no matching prepared intent"))?;
        self.runtime.risk.permit_status(permit, self.runtime.at)?;
        let signed = if intent.command.is_amend() {
            None
        } else {
            let action = self
                .runtime
                .actions
                .from_prepared(self.runtime.risk.prepared_execution(permit)?)?;
            let signed = self.signer.sign(
                TestnetSigning::testnet(),
                &action,
                intent.nonce,
                expires_after,
            )?;
            let evidence = SigningEvidence {
                signer: self.signer.address().bytes(),
                digest: signed.digest(),
                expires_after,
            };
            Some((action, signed, evidence))
        };
        let entry =
            signed
                .as_ref()
                .map_or(Entry::Handoff { intent_sequence }, |(_, _, signing)| {
                    Entry::SignedHandoff {
                        intent_sequence,
                        signing: *signing,
                    }
                });
        let event = Event {
            ns: self.runtime.at.get(),
            entry,
        };
        let lane = intent.command.lane();
        let record = encode(&event)?;
        let pending = self
            .journal
            .try_append(Kind::Handoff, lane_budget(lane), record.clone())?;
        Ok(PendingHandoff {
            intent_sequence,
            lane,
            record,
            pending,
            signed,
        })
    }

    #[cfg(test)]
    fn finish_handoff(
        &mut self,
        intent_sequence: u64,
        lane: Lane,
        record: &[u8],
        receipt: Commit,
        signed: Option<(Action, SignedAction, SigningEvidence)>,
    ) -> Result<(u64, SimulatedSubmission), Error> {
        if !self.journal.recognizes(&receipt, Kind::Handoff)
            || !receipt.matches_record(receipt.sequence(), Kind::Handoff, lane, record)
            || receipt.sequence() <= intent_sequence
        {
            return Err(Error::State("handoff receipt mismatch"));
        }
        self.sequence = self.sequence.max(receipt.sequence());
        self.validate_and_consume(intent_sequence, record, signed)
    }

    fn validate_and_consume(
        &mut self,
        intent_sequence: u64,
        record: &[u8],
        signed: Option<(Action, SignedAction, SigningEvidence)>,
    ) -> Result<(u64, SimulatedSubmission), Error> {
        let (_, intent, permit) = self
            .runtime
            .prepared
            .as_ref()
            .filter(|(sequence, _, _)| *sequence == intent_sequence)
            .ok_or(Error::State("handoff has no pending intent"))?;
        let marker: Event =
            serde_json::from_slice(record).map_err(|_| Error::State("marker decode"))?;
        let signed = match (signed, marker.entry) {
            (
                Some((action, signed, evidence)),
                Entry::SignedHandoff {
                    intent_sequence: ordinal,
                    signing,
                },
            ) if ordinal == intent_sequence
                && signing == evidence
                && evidence.signer == self.signer.address().bytes()
                && signed.signer().bytes() == signing.signer
                && signed.digest() == signing.digest
                && signed.matches(&action, intent.nonce, signing.expires_after)
                && signed.matches(
                    &self
                        .runtime
                        .actions
                        .from_prepared(self.runtime.risk.prepared_execution(permit)?)?,
                    intent.nonce,
                    signing.expires_after,
                ) =>
            {
                Some(signed)
            }
            (
                None,
                Entry::Handoff {
                    intent_sequence: ordinal,
                },
            ) if ordinal == intent_sequence && intent.command.is_amend() => None,
            _ => return Err(Error::State("signed action differs from durable marker")),
        };
        // The WAL must contain possible transmission before the final
        // revalidation. A crash from here forward yields an unknown outcome.
        let approval = self.runtime.consume(intent_sequence)?;
        Ok((intent_sequence, SimulatedSubmission { approval, signed }))
    }
}

#[path = "execution_scenario.rs"]
pub mod execution_scenario;
