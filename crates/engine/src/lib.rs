//! Runtime-neutral contracts for driving the engine.

use mm_domain::ValidatedBookSnapshot;
use std::num::NonZeroU64;
use std::time::Duration;

pub mod attribution;
pub mod book;
pub mod execution;
mod gate;
pub mod index;
pub mod inventory;
pub mod journal;
pub mod orders;
pub mod position;
pub mod pricing;
pub mod reconciliation;
mod record;
pub mod requests;
pub mod risk;
pub mod trading;

pub use book::{
    Admission, Applied, ApplyError, BookCounters, BookDepth, BookState, BookView, Discard,
    NonQuotableReason, OrderBook, QuotableView,
};
pub use execution::{ExecutionEvent, Fill, FundingEvent, OrderRef, RequestAnswer};
pub use gate::{GateError, GenerationGate};
pub use journal::{
    DEFAULT_JOURNAL_MEMORY_BYTES, InMemoryJournal, JournalEntry, JournalError, JournalRecord,
    JournaledState, ReplayError, replay,
};
pub use orders::{
    Exposure, OrderHandle, OrderManager, OrderManagerConfig, OrderReservations, SideReservation,
};
pub use position::{PnlReport, PositionManager, Valuation, ValuationError, ValuationSource};
pub use reconciliation::{
    EventResolution, PlacementBlock, ReasonSet, ReconciliationReason, Resolution,
    RestatementResolutions, Unresolved, UnresolvedId,
};
pub use record::{CaptureMessage, FeedEvent, FeedRecord, GenerationEndReason};
pub use requests::{RequestFault, RequestLedger, RequestOutcome};
pub use trading::{
    AccountHistory, AccountingStatus, EventFault, HistoryExecution, HistoryMismatch, Input,
    OrderField, Outcome, ProcessError, ReconcileError, ReconciliationEvidence, ReportedOrder,
    RequestError, TradingConfig, TradingState,
};
pub use trading::{
    AccountingSnapshot, EvidenceBoundary, HistoryProvenance, OrderedExecution, RecoveryId,
    RefusalClass, RestatementAudit, RestatementCounters, RestatementDecision, RestatementError,
    RestatementEvidence, RestatementHistory, RestatementResult, StoreKind, VenueAttestation,
};
pub use trading::{
    AuthorizationDenied, BudgetError, EvidenceAuthority, ExecutionMode, RecoveryBudget,
    RecoveryDemand, RecoveryFootprint, RecoveryWork, recovery_budget,
};

/// Nanoseconds elapsed in a single engine session or replay timeline.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct MonotonicNanos(u64);

impl MonotonicNanos {
    pub const fn new(nanos: u64) -> Self {
        Self(nanos)
    }

    pub const fn get(self) -> u64 {
        self.0
    }

    pub const fn checked_duration_since(self, earlier: Self) -> Option<Duration> {
        match self.0.checked_sub(earlier.0) {
            Some(nanos) => Some(Duration::from_nanos(nanos)),
            None => None,
        }
    }

    /// Deadline arithmetic. Returns `None` when the result leaves the timeline.
    pub fn checked_add(self, duration: Duration) -> Option<Self> {
        let nanos = u64::try_from(duration.as_nanos()).ok()?;
        self.0.checked_add(nanos).map(Self)
    }
}

/// Supplies nondecreasing time in the same session timeline as ingress events.
/// Successive readings may be equal.
pub trait Clock {
    fn now(&self) -> MonotonicNanos;
}

/// A validated snapshot retained in source order within a feed generation.
/// The snapshot type carries the structural book invariant; the generation,
/// sequence and receipt time are its context.
#[derive(Debug, Eq, PartialEq)]
pub struct MarketDataUpdate {
    pub generation: NonZeroU64,
    pub sequence: NonZeroU64,
    pub received_at: MonotonicNanos,
    pub snapshot: ValidatedBookSnapshot,
}

#[cfg(test)]
mod tests {
    use super::{Duration, MonotonicNanos};

    #[test]
    fn elapsed_time_is_exact_and_rejects_reversed_order() {
        let start = MonotonicNanos::new(10);
        let end = MonotonicNanos::new(15);
        assert_eq!(
            end.checked_duration_since(start),
            Some(Duration::from_nanos(5))
        );
        assert_eq!(start.checked_duration_since(start), Some(Duration::ZERO));
        assert_eq!(start.checked_duration_since(end), None);
    }

    #[test]
    fn deadline_arithmetic_rejects_overflow() {
        let start = MonotonicNanos::new(10);
        assert_eq!(
            start.checked_add(Duration::from_nanos(5)),
            Some(MonotonicNanos::new(15))
        );
        assert_eq!(
            MonotonicNanos::new(u64::MAX).checked_add(Duration::from_nanos(1)),
            None
        );
        assert_eq!(start.checked_add(Duration::MAX), None);
    }
}
