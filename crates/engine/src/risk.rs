//! Single-writer, simulation-only risk authorization and execution handoff.

mod checks;
mod config;
mod monitor;
mod permit;

pub use checks::ExposureMetrics;
pub use config::*;
pub use monitor::{LossReport, RiskSnapshot};
pub use permit::{CancellationPlan, ExecutionPermit, PreparedExecution, SimulatedHandoff};

use crate::pricing::{quote::QuoteProvenance, repricing::Recommendation};
use crate::{
    Applied, ApplyError, AuthorizationDenied, BookState, ExecutionMode, GenerationGate,
    HistoryProvenance, Input, MarketDataUpdate, MonotonicNanos, OrderBook, Outcome, ProcessError,
    TradingConfig, TradingState,
};
use mm_domain::{ClientOrderId, InstrumentId, Notional, OrderParams, Pnl, Price, Quantity};
use std::num::NonZeroU64;
use std::sync::Arc;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PrivateObservation {
    pub session: NonZeroU64,
    pub observed_at: MonotonicNanos,
    pub connected: bool,
}

/// An account observation on the same monotonic timeline and private session.
/// Margin used is an observation. A configured collateral rule uses a
/// separate local estimate for admission.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct AccountObservation {
    pub session: NonZeroU64,
    pub observed_at: MonotonicNanos,
    pub provenance: HistoryProvenance,
    pub valid: bool,
    pub equity: Pnl,
    pub available_collateral: Notional,
    pub margin_used: Notional,
    pub mark: Option<Price>,
}

/// Durable allocator state supplied only after an execution WAL restart.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct IdentityFence {
    pub client: Option<u64>,
    pub request: Option<u64>,
    pub emergency: Option<u64>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RiskEvent {
    /// Consumes the session restart reserve, never an ordinary fact record.
    ExecutionRestart(IdentityFence),
    /// The local transport lost an answer. Cannot report positive venue evidence.
    /// Consumes the outcome record reserved by a possible handoff.
    TransportUnknown(crate::ExecutionEvent),
    /// A correlated transport answer to a possible handoff. Applied as a private
    /// fact and charged to the outcome record that handoff reserved.
    TransportAnswer {
        session: NonZeroU64,
        event: crate::ExecutionEvent,
    },
    Market(Arc<MarketDataUpdate>),
    Private(PrivateObservation),
    Account(AccountObservation),
    PrivateFact {
        session: NonZeroU64,
        input: Input,
    },
    Trading(Input),
    Timer,
    QueueFault,
    Activate,
    Halt,
    ResetManualHalt,
    RestartLossSession,
    ResetExecutionFailures,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EventOutcome {
    Observed,
    Market(Result<Applied, ApplyError>),
    Trading(Result<Outcome, ProcessError>),
    PrivateSessionMismatch,
    PrivateDuplicate,
    RecoveryRefused,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Proposal {
    pub instrument: InstrumentId,
    pub operation: Operation,
    origin: Option<QuoteOrigin>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct QuoteOrigin {
    pub sequence: NonZeroU64,
    pub received_at: MonotonicNanos,
    pub created_at: MonotonicNanos,
    pub valid_until: MonotonicNanos,
}

impl From<QuoteProvenance> for QuoteOrigin {
    fn from(value: QuoteProvenance) -> Self {
        Self {
            sequence: value.sequence,
            received_at: value.book_received_at,
            created_at: value.created_at,
            valid_until: value.valid_until,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Operation {
    Place {
        generation: NonZeroU64,
        params: OrderParams,
    },
    Amend {
        generation: NonZeroU64,
        client_id: ClientOrderId,
        price: Price,
        quantity: Quantity,
    },
    Cancel {
        client_id: ClientOrderId,
    },
    CancelForReplacement {
        client_id: ClientOrderId,
    },
    PlaceAfterCancellation {
        generation: NonZeroU64,
        prior: ClientOrderId,
        params: OrderParams,
    },
    EmergencyCancel {
        client_id: ClientOrderId,
    },
}

impl Proposal {
    pub const fn new(instrument: InstrumentId, operation: Operation) -> Self {
        Self {
            instrument,
            operation,
            origin: None,
        }
    }

    pub const fn with_origin(
        instrument: InstrumentId,
        operation: Operation,
        origin: Option<QuoteOrigin>,
    ) -> Self {
        Self {
            instrument,
            operation,
            origin,
        }
    }

    pub const fn origin(self) -> Option<QuoteOrigin> {
        self.origin
    }

    /// Preserves the recommendation's source deadline and book identity.
    /// Every financial and health claim requires independent checking.
    pub fn from_recommendation(
        instrument: InstrumentId,
        recommendation: Recommendation,
    ) -> Option<Self> {
        let operation = match recommendation {
            Recommendation::Place { intent } => {
                return Some(Self {
                    instrument: intent.provenance.instrument,
                    origin: Some(intent.provenance.into()),
                    operation: Operation::Place {
                        generation: intent.provenance.generation,
                        params: OrderParams {
                            side: intent.side,
                            price: intent.price,
                            quantity: intent.quantity,
                        },
                    },
                });
            }
            Recommendation::Amend {
                client_id,
                price,
                quantity,
                intent,
                ..
            } => {
                return Some(Self {
                    instrument: intent.provenance.instrument,
                    origin: Some(intent.provenance.into()),
                    operation: Operation::Amend {
                        generation: intent.provenance.generation,
                        client_id,
                        price,
                        quantity,
                    },
                });
            }
            Recommendation::CancelReplace { client_id, .. } => {
                Operation::CancelForReplacement { client_id }
            }
            Recommendation::Cancel { client_id, .. } => Operation::Cancel { client_id },
            _ => return None,
        };
        Some(Self::new(instrument, operation))
    }
}

impl Operation {
    const fn is_cancel(self) -> bool {
        matches!(
            self,
            Self::Cancel { .. } | Self::CancelForReplacement { .. } | Self::EmergencyCancel { .. }
        )
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ActionClass {
    Placement,
    PassiveReduction,
    AmendIncreasing,
    AmendNeutral,
    AmendReducing,
    Cancellation,
    SequentialCancellation,
    EmergencyCancellation,
}

impl ActionClass {
    const fn corrective(self) -> bool {
        matches!(self, Self::PassiveReduction | Self::AmendReducing)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RiskState {
    Initializing,
    Operational,
    Degraded,
    ReduceOnly,
    Halted,
    RecoveryRequired,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum RiskReason {
    Startup,
    ManualHalt,
    RealizedLoss,
    MarkedLoss,
    Drawdown,
    ExecutionFailures,
    QueueFault,
    FactJournalFault,
    Market,
    PrivateHealth,
    PrivateReconciliation,
    TradingBlocked,
    Accounting,
    Valuation,
    Exposure,
    Collateral,
    Arithmetic,
    ExposureJournal,
    RequestIdentity,
    OrderArena,
    PrivateHistoryGap,
    EmergencyResources,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct RiskReasons(u32);

impl RiskReasons {
    pub const fn contains(self, reason: RiskReason) -> bool {
        self.0 & (1 << reason as u8) != 0
    }

    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    fn set(&mut self, reason: RiskReason, active: bool) {
        let mask = 1 << reason as u8;
        self.0 = if active {
            self.0 | mask
        } else {
            self.0 & !mask
        };
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Rejection {
    VenueUnavailable,
    Instrument,
    Clock,
    Halted,
    Initializing,
    Trading(AuthorizationDenied),
    Generation,
    Market(BookState),
    MarketAge,
    StaleRecommendation,
    PrivateHealth,
    PrivateReconciliation,
    Accounting,
    Valuation,
    PriceGrid,
    QuantityGrid,
    MinimumNotional,
    PriceDeviation,
    Passivity,
    Spread,
    Position,
    OutstandingQuantity,
    OrderQuantity,
    OrderNotional,
    OutstandingNotional,
    PositionNotional,
    OrderCount,
    Collateral,
    Arithmetic,
    RateLimited,
    RequestIdentity,
    JournalFull,
    InvalidFact,
    Order(ProcessError),
    Amendment,
    ReplacementUnsettled,
    EmergencyPolicy,
    PermitPending,
    WrongPermit,
    ActionMismatch,
    Expired,
    StateChanged,
    ReconstructionNotRequired,
    ReconstructionCapacity,
    /// The session restart reserve is exhausted.
    RecoveryCapacity,
}

/// Pure admission result of an event. The runtime journals an event only
/// when its writer transition is accepted or deterministically faults.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Preflight {
    /// The event uses a reserved or ordinary record and is applied.
    Accept,
    /// The first event that does not fit the fact segment. It records the
    /// fact-journal fault and returns `JournalFull`.
    Fault,
    /// No state change. The event must not be journaled.
    Refuse(Rejection),
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct RiskCounters {
    pub rejected_actions: u64,
    pub rejected_handoffs: u64,
    pub halt_activations: u64,
    pub consumed: u64,
    pub abandoned: u64,
}

/// Owns the sole trading state that can produce a simulation handoff. The
/// legacy TradingState and journal are model/replay interfaces with no access
/// to this writer or to handoff construction.
pub struct RiskEngine {
    runtime: monitor::Runtime,
    gate: Arc<GenerationGate>,
    journal: permit::RiskJournal,
    pending: Option<permit::Grant>,
    // The allocation is made at construction. Permit issuance only acquires
    // a reference, binding it to this exact writer even across moves.
    identity: Arc<()>,
    counters: RiskCounters,
}

impl RiskEngine {
    pub fn new(
        trading: TradingConfig,
        config: RiskConfig,
        journal: JournalLimits,
        gate: Arc<GenerationGate>,
    ) -> Result<Self, ActivationError> {
        config.validate(trading)?;
        let capacity = journal.capacity(trading)?;
        let mut state = TradingState::new(trading).map_err(ActivationError::Trading)?;
        state.isolate_emergency_requests(journal.emergency_attempts);
        Ok(Self {
            runtime: monitor::Runtime::new(state, config),
            gate,
            journal: permit::RiskJournal::new(trading, journal, capacity),
            pending: None,
            identity: Arc::new(()),
            counters: RiskCounters::default(),
        })
    }

    pub const fn state(&self) -> &TradingState {
        &self.runtime.trade
    }

    pub const fn book(&self) -> &OrderBook {
        &self.runtime.book
    }

    pub fn gate(&self) -> &GenerationGate {
        &self.gate
    }

    /// Next identity per lane and first value of the protected request space.
    pub fn execution_identity_cursors(&self) -> (IdentityFence, Option<u64>) {
        let state = self.state();
        let emergency = state.emergency_request_sequence();
        (
            IdentityFence {
                client: state
                    .orders()
                    .id_sequence()
                    .peek()
                    .ok()
                    .map(ClientOrderId::counter),
                request: state
                    .requests()
                    .sequence()
                    .peek()
                    .ok()
                    .map(mm_domain::RequestId::get),
                emergency: emergency
                    .and_then(|(_, sequence)| sequence.peek().ok())
                    .map(mm_domain::RequestId::get),
            },
            emergency.map(|(first, _)| first),
        )
    }

    pub fn private_session(&self) -> Option<NonZeroU64> {
        self.runtime.private.map(|observation| observation.session)
    }

    pub const fn config(&self) -> &RiskConfig {
        &self.runtime.config
    }

    /// The feed owner can act on this only if that generation is still current.
    pub fn resubscribe_generation(&self) -> Option<NonZeroU64> {
        let (generation, _) = self.runtime.book.fault()?;
        (self.gate.current() == Some(generation)).then_some(generation)
    }

    fn simulation_only(&self) -> Result<(), Rejection> {
        if self.runtime.trade.mode() == ExecutionMode::Simulation {
            Ok(())
        } else {
            Err(Rejection::VenueUnavailable)
        }
    }
}
