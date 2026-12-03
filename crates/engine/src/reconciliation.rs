//! Reconciliation obligations and the bounded store of events that could not
//! be applied.
//!
//! A requirement is not a flag that one call clears: it is a count of
//! obligations per [`ReconciliationReason`], each of which needs its own
//! justified resolution.
//!
//! - **Event obligations.** A refused event that is retained (store not full)
//!   carries its reason. It is resolved only by an explicit resolution of that
//!   event: a successful retry (applied, or recognized as already applied with
//!   an identical payload), verified authoritative order evidence
//!   (non-financial events only) or a verified or restated authoritative
//!   complete history that covers it (included, proven invalid, superseded).
//! - **Unbacked obligations.** Raised without a retained event: an event lost
//!   because the store was full (reason plus `StorageSaturation`), a position
//!   divergence, a failed history verification or a contradicted
//!   restatement. No individual event can resolve them; only authoritative
//!   complete evidence at the current boundary does, and only for what it
//!   covers (a lost event in another currency stays).
//!
//! Evidence is authoritative only for its execution mode (Lot 04-R3, ADR
//! 0009): internally validated evidence resolves nothing and never proves an
//! absence. Every resolution is per event or per unbacked reason, with its
//! justification counted; nothing is cleared wholesale.
//!
//! Derived conditions (uncertain outcomes, missing executions, events awaiting
//! attribution) block placement while they last and end with the resolving
//! fact. Historical counters are never reset; obligation counts and counters
//! saturate instead of wrapping.

use crate::attribution::FundingSettlement;
use crate::execution::{ExecutionEvent, FundingEvent};
use std::fmt;

/// Why accounting integrity is uncertain. See
/// `docs/specs/04-order-position-management.md` for the resolution matrix.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum ReconciliationReason {
    /// An event names a client identifier this session never issued.
    UnknownOrder,
    /// An event names an order of this session that is no longer retained.
    ForgottenOrder,
    /// An execution with an unknown identity arrived for a settled order.
    UnverifiableExecution,
    ConflictingIdentifiers,
    /// The event contradicts confirmed facts (overfill, execution after a
    /// rejection, conflicting terminal statuses, conflicting payload for one
    /// execution or funding identity).
    ContradictoryEvent,
    UnexpectedCumulative,
    /// The event is malformed (zero quantity, no identifier).
    InvalidEvent,
    CurrencyMismatch,
    ArithmeticOverflow,
    /// An execution or funding identity could not be recorded or proven new.
    DeduplicationUncertain,
    /// An event was lost because the unresolved store was full.
    StorageSaturation,
    /// The venue position differed from the local position.
    PositionDivergence,
    /// A request answer cannot be correlated with its request (unknown,
    /// evicted, other order, other kind, contradictory outcome).
    RequestMismatch,
    /// An authoritative history did not reproduce local accounting (missing
    /// or extra executions, different payloads, or a different execution
    /// order).
    AccountingDivergence,
    /// A venue funding settlement could not be attributed to the engine
    /// (Lot 08-C-R2, ADR 0020): ownership or the historical position at the
    /// settlement time is not established.
    FundingUnattributed,
}

/// Number of reasons.
pub const REASONS: usize = 15;

impl ReconciliationReason {
    pub const ALL: [Self; REASONS] = [
        Self::UnknownOrder,
        Self::ForgottenOrder,
        Self::UnverifiableExecution,
        Self::ConflictingIdentifiers,
        Self::ContradictoryEvent,
        Self::UnexpectedCumulative,
        Self::InvalidEvent,
        Self::CurrencyMismatch,
        Self::ArithmeticOverflow,
        Self::DeduplicationUncertain,
        Self::StorageSaturation,
        Self::PositionDivergence,
        Self::RequestMismatch,
        Self::AccountingDivergence,
        Self::FundingUnattributed,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::UnknownOrder => "unknown_order",
            Self::ForgottenOrder => "forgotten_order",
            Self::UnverifiableExecution => "unverifiable_execution",
            Self::ConflictingIdentifiers => "conflicting_identifiers",
            Self::ContradictoryEvent => "contradictory_event",
            Self::UnexpectedCumulative => "unexpected_cumulative",
            Self::InvalidEvent => "invalid_event",
            Self::CurrencyMismatch => "currency_mismatch",
            Self::ArithmeticOverflow => "arithmetic_overflow",
            Self::DeduplicationUncertain => "deduplication_uncertain",
            Self::StorageSaturation => "storage_saturation",
            Self::PositionDivergence => "position_divergence",
            Self::RequestMismatch => "request_mismatch",
            Self::AccountingDivergence => "accounting_divergence",
            Self::FundingUnattributed => "funding_unattributed",
        }
    }

    const fn bit(self) -> u16 {
        1 << self as u16
    }
}

/// A set of reasons.
#[derive(Clone, Copy, Default, Eq, Hash, PartialEq)]
pub struct ReasonSet(u16);

impl fmt::Debug for ReasonSet {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ReasonSet({self})")
    }
}

impl ReasonSet {
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    pub const fn contains(self, reason: ReconciliationReason) -> bool {
        self.0 & reason.bit() != 0
    }

    /// This set with `reason` added.
    pub const fn with(self, reason: ReconciliationReason) -> Self {
        Self(self.0 | reason.bit())
    }

    pub fn iter(self) -> impl Iterator<Item = ReconciliationReason> {
        ReconciliationReason::ALL
            .into_iter()
            .filter(move |reason| self.contains(*reason))
    }
}

impl fmt::Display for ReasonSet {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut first = true;
        for reason in self.iter() {
            if !first {
                f.write_str(",")?;
            }
            f.write_str(reason.as_str())?;
            first = false;
        }
        if first {
            f.write_str("-")?;
        }
        Ok(())
    }
}

/// Why new placements are refused, by precedence.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PlacementBlock {
    ReconciliationRequired(ReasonSet),
    /// A recovery (restatement) is open, with its identity.
    RecoveryInProgress(u64),
    UnattributedEvents(usize),
    UncertainOutcomes(usize),
    MissingExecutions(usize),
}

impl fmt::Display for PlacementBlock {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ReconciliationRequired(reasons) => {
                write!(f, "reconciliation required ({reasons})")
            }
            Self::RecoveryInProgress(id) => write!(f, "recovery {id} in progress"),
            Self::UnattributedEvents(count) => write!(f, "{count} events await attribution"),
            Self::UncertainOutcomes(count) => write!(f, "{count} orders have uncertain outcomes"),
            Self::MissingExecutions(count) => write!(f, "{count} orders miss executions"),
        }
    }
}

/// An event kept because it could not be applied.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum UnresolvedEvent {
    Execution(ExecutionEvent),
    Funding(FundingEvent),
    /// A venue settlement that awaits attribution evidence (ADR 0020).
    VenueFunding(FundingSettlement),
}

impl UnresolvedEvent {
    /// Whether the event can carry or change executed quantity or cash.
    pub const fn is_financial(&self) -> bool {
        match self {
            Self::Execution(event) => event.is_financial(),
            Self::Funding(_) | Self::VenueFunding(_) => true,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Disposition {
    /// Names only a venue identifier not yet bound: applied automatically
    /// when an acknowledgement, report or fill binds it.
    AwaitingAttribution,
    /// Refused; kept until an explicit resolution.
    Quarantined(ReconciliationReason),
}

/// Stable identity of a retained event, monotonic in a session.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct UnresolvedId(u64);

impl UnresolvedId {
    pub const fn new(id: u64) -> Self {
        Self(id)
    }

    pub const fn get(self) -> u64 {
        self.0
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Unresolved {
    pub id: UnresolvedId,
    pub disposition: Disposition,
    pub event: UnresolvedEvent,
}

/// How a retained event was resolved.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Resolution {
    /// Reprocessed and applied.
    Applied,
    /// Reprocessed and recognized as already applied with an identical
    /// payload, or as a duplicate or stale non-financial fact.
    AlreadyApplied,
    /// Verified order evidence settled an identity or lifecycle discrepancy
    /// carried by a non-financial event.
    OrderEvidence,
    /// A verified complete history accounts for it (applied, or absent from
    /// the venue's history: invalid).
    History,
    /// A committed restatement accounts for it: included in the qualified
    /// history, or proven invalid or superseded by the complete evidence.
    Restatement,
}

pub const DEFAULT_UNRESOLVED_CAPACITY: usize = 256;

/// Counters of reconciliation activity. Never reset.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ReconciliationCounters {
    /// Raises per reason, in [`ReconciliationReason::ALL`] order.
    pub raised: [u64; REASONS],
    /// Events that could not be retained (store full).
    pub lost: u64,
    /// Parked events attributed and applied.
    pub attributed_applied: u64,
    /// Parked events attributed and then refused (re-retained or lost).
    pub attributed_refused: u64,
    /// Retries that failed again.
    pub retry_failures: u64,
    /// Resolutions by kind: applied, already applied, order evidence,
    /// history, restatement.
    pub resolved: [u64; 5],
    /// Snapshot verifications (position and orders) that passed.
    pub snapshot_verifications: u64,
    /// Complete-history verifications that passed and failed.
    pub history_verifications: u64,
    pub history_failures: u64,
}

/// Obligations and the unresolved event store, preallocated.
#[derive(Debug, Eq, PartialEq)]
pub struct Reconciliation {
    /// Retained events per reason.
    open: [u32; REASONS],
    /// Obligations without a retained event, per reason.
    unbacked: [u32; REASONS],
    unresolved: Vec<Unresolved>,
    /// Configured capacity; the vector never holds more and never reallocates.
    limit: usize,
    awaiting: usize,
    next_id: u64,
    counters: ReconciliationCounters,
}

impl Reconciliation {
    pub(crate) fn new(capacity: usize) -> Self {
        Self {
            open: [0; REASONS],
            unbacked: [0; REASONS],
            unresolved: Vec::with_capacity(capacity),
            limit: capacity,
            awaiting: 0,
            next_id: 1,
            counters: ReconciliationCounters::default(),
        }
    }

    /// Reasons with at least one open or unbacked obligation.
    pub fn required(&self) -> ReasonSet {
        let mut set = 0;
        for reason in ReconciliationReason::ALL {
            if self.open[reason as usize] > 0 || self.unbacked[reason as usize] > 0 {
                set |= reason.bit();
            }
        }
        ReasonSet(set)
    }

    /// Retained events and unbacked obligations for `reason`.
    pub const fn obligations(&self, reason: ReconciliationReason) -> (u32, u32) {
        (self.open[reason as usize], self.unbacked[reason as usize])
    }

    /// Obligations that only a verified complete history can resolve: every
    /// unbacked obligation.
    pub fn unbacked(&self) -> ReasonSet {
        let mut set = 0;
        for reason in ReconciliationReason::ALL {
            if self.unbacked[reason as usize] > 0 {
                set |= reason.bit();
            }
        }
        ReasonSet(set)
    }

    pub fn unresolved(&self) -> &[Unresolved] {
        &self.unresolved
    }

    pub const fn awaiting_attribution(&self) -> usize {
        self.awaiting
    }

    pub const fn counters(&self) -> ReconciliationCounters {
        self.counters
    }

    pub const fn capacity(&self) -> usize {
        self.limit
    }

    pub fn heap_bytes(&self) -> usize {
        self.unresolved.capacity() * size_of::<Unresolved>()
    }

    /// Room for one more retained event: a free entry and an unused
    /// identity (identities are never reused, so the last one, `u64::MAX`,
    /// is never issued and the store behaves as full instead of wrapping).
    pub(crate) fn has_room(&self) -> bool {
        self.unresolved.len() < self.limit && self.next_id < u64::MAX
    }

    /// Records a refused event's reason and retains the event. When the store
    /// is full the event is lost: the reason and storage saturation become
    /// unbacked obligations. Returns the retained identity, if any.
    pub(crate) fn quarantine(
        &mut self,
        reason: ReconciliationReason,
        event: UnresolvedEvent,
    ) -> Option<UnresolvedId> {
        let raised = &mut self.counters.raised[reason as usize];
        *raised = raised.saturating_add(1);
        if !self.has_room() {
            self.lose(reason);
            return None;
        }
        self.open[reason as usize] += 1;
        Some(self.push(Disposition::Quarantined(reason), event))
    }

    /// Parks an unattributed event. When the store is full the event is
    /// lost (storage saturation, unbacked). Returns the retained identity.
    pub(crate) fn park(&mut self, event: UnresolvedEvent) -> Option<UnresolvedId> {
        if !self.has_room() {
            self.lose(ReconciliationReason::StorageSaturation);
            return None;
        }
        self.awaiting += 1;
        Some(self.push(Disposition::AwaitingAttribution, event))
    }

    /// An obligation that no retained event backs. The count saturates: an
    /// obligation is never cleared by a counter wrapping to zero (Lot 04-R3,
    /// defect D7), only by a justified resolution.
    pub(crate) fn raise_unbacked(&mut self, reason: ReconciliationReason) {
        let raised = &mut self.counters.raised[reason as usize];
        *raised = raised.saturating_add(1);
        let unbacked = &mut self.unbacked[reason as usize];
        *unbacked = unbacked.saturating_add(1);
    }

    fn lose(&mut self, reason: ReconciliationReason) {
        self.counters.lost = self.counters.lost.saturating_add(1);
        if reason != ReconciliationReason::StorageSaturation {
            let unbacked = &mut self.unbacked[reason as usize];
            *unbacked = unbacked.saturating_add(1);
        }
        self.raise_unbacked(ReconciliationReason::StorageSaturation);
    }

    fn push(&mut self, disposition: Disposition, event: UnresolvedEvent) -> UnresolvedId {
        let id = UnresolvedId(self.next_id);
        // `has_room` keeps `next_id` below `u64::MAX`.
        self.next_id += 1;
        self.unresolved.push(Unresolved {
            id,
            disposition,
            event,
        });
        id
    }

    /// Removes the entry at `position`, releasing its obligation.
    fn take_at(&mut self, position: usize) -> Unresolved {
        let entry = self.unresolved.remove(position);
        match entry.disposition {
            Disposition::AwaitingAttribution => self.awaiting -= 1,
            Disposition::Quarantined(reason) => self.open[reason as usize] -= 1,
        }
        entry
    }

    /// Removes and returns the retained event `id`.
    pub(crate) fn take(&mut self, id: UnresolvedId) -> Option<Unresolved> {
        let position = self.unresolved.iter().position(|entry| entry.id == id)?;
        Some(self.take_at(position))
    }

    /// Removes and returns the first parked event naming `exchange_id`.
    pub(crate) fn take_awaiting(
        &mut self,
        exchange_id: mm_domain::ExchangeOrderId,
    ) -> Option<ExecutionEvent> {
        if self.awaiting == 0 {
            return None;
        }
        let position = self.unresolved.iter().position(|entry| {
            entry.disposition == Disposition::AwaitingAttribution
                && matches!(entry.event, UnresolvedEvent::Execution(event)
                    if event.order_ref().exchange_id == Some(exchange_id))
        })?;
        match self.take_at(position).event {
            UnresolvedEvent::Execution(event) => Some(event),
            UnresolvedEvent::Funding(_) | UnresolvedEvent::VenueFunding(_) => None,
        }
    }

    pub(crate) fn count_attribution(&mut self, applied: bool) {
        let counter = if applied {
            &mut self.counters.attributed_applied
        } else {
            &mut self.counters.attributed_refused
        };
        *counter = counter.saturating_add(1);
    }

    pub(crate) fn count_retry_failure(&mut self) {
        self.counters.retry_failures = self.counters.retry_failures.saturating_add(1);
    }

    pub(crate) fn count_resolution(&mut self, resolution: Resolution, count: usize) {
        let counter = &mut self.counters.resolved[resolution as usize];
        *counter = counter.saturating_add(count as u64);
    }

    /// A snapshot verification (position and complete open orders) passed.
    pub(crate) fn count_snapshot_verification(&mut self) {
        let counter = &mut self.counters.snapshot_verifications;
        *counter = counter.saturating_add(1);
    }

    /// A complete-history verification passed.
    pub(crate) fn count_history_verification(&mut self) {
        let counter = &mut self.counters.history_verifications;
        *counter = counter.saturating_add(1);
    }

    pub(crate) fn count_history_failure(&mut self) {
        self.counters.history_failures = self.counters.history_failures.saturating_add(1);
    }

    /// Resolves, one by one, the retained or parked events to which
    /// `classify` gives a resolution, and keeps the others
    /// ([`EventResolution::OutOfScope`], [`EventResolution::Unresolved`]).
    /// Then, when `complete_history` (authoritative, complete evidence at the
    /// current boundary was verified or restated), resolves the unbacked
    /// obligations that evidence covers (see [`Self::covered_unbacked`]).
    /// Historical counters are never reset; each resolution is counted under
    /// `resolution` and summarized by justification.
    pub(crate) fn resolve_with_evidence(
        &mut self,
        resolution: Resolution,
        classify: impl Fn(&UnresolvedEvent) -> EventResolution,
        complete_history: bool,
    ) -> RestatementResolutions {
        let mut summary = RestatementResolutions {
            required_before: self.required(),
            ..RestatementResolutions::default()
        };
        let mut resolved = 0_usize;
        let (open, awaiting) = (&mut self.open, &mut self.awaiting);
        self.unresolved.retain(|entry| {
            let verdict = classify(&entry.event);
            let count = match verdict {
                EventResolution::Included => &mut summary.included,
                EventResolution::Invalid => &mut summary.invalid,
                EventResolution::NonFinancial => &mut summary.non_financial,
                EventResolution::Superseded => &mut summary.superseded,
                EventResolution::OutOfScope => &mut summary.out_of_scope,
                EventResolution::Unresolved => &mut summary.unresolved,
            };
            *count += 1;
            if !verdict.resolves() {
                return true;
            }
            match entry.disposition {
                Disposition::AwaitingAttribution => *awaiting -= 1,
                Disposition::Quarantined(reason) => open[reason as usize] -= 1,
            }
            resolved += 1;
            false
        });
        if complete_history {
            let covered = self.covered_unbacked();
            for reason in ReconciliationReason::ALL {
                let count = covered[reason as usize];
                if count > 0 {
                    self.unbacked[reason as usize] -= count;
                    summary.unbacked = summary.unbacked.saturating_add(count);
                    summary.unbacked_reasons = summary.unbacked_reasons.with(reason);
                }
            }
        }
        self.count_resolution(resolution, resolved);
        summary
    }

    /// Unbacked obligations that authoritative, complete evidence at the
    /// current boundary covers, per reason:
    ///
    /// - `AccountingDivergence`, `PositionDivergence`: the accounting and the
    ///   position were verified (or reconstructed) against that evidence;
    /// - a lost event's reason and its `StorageSaturation`: the complete
    ///   history holds every financial fact received before the boundary, and
    ///   the complete open-order evidence every order's lifecycle;
    /// - except `CurrencyMismatch`: a lost event in another currency is
    ///   outside a settlement-currency history, so it stays, and so does one
    ///   `StorageSaturation` per such loss.
    fn covered_unbacked(&self) -> [u32; REASONS] {
        let mut covered = self.unbacked;
        let foreign = self.unbacked[ReconciliationReason::CurrencyMismatch as usize];
        covered[ReconciliationReason::CurrencyMismatch as usize] = 0;
        let saturation = &mut covered[ReconciliationReason::StorageSaturation as usize];
        *saturation = saturation.saturating_sub(foreign);
        covered
    }
}

/// How evidence accounts for one retained or parked event.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EventResolution {
    /// A fill or funding present in the authoritative history with an
    /// identical payload: part of the verified or restated accounting,
    /// exactly once.
    Included,
    /// A fill or funding absent from the authoritative, complete history at
    /// the current boundary, or whose payload differs from the history's:
    /// proven invalid, never applied.
    Invalid,
    /// An acknowledgement, placement rejection or timeout, or a request
    /// answer: settled by verified, authoritative, complete open-order
    /// evidence (which establishes the lifecycle of every order it names
    /// and that no other order is open).
    NonFinancial,
    /// An order report or cancel confirmation: superseded by authoritative,
    /// complete open-order evidence and per-order executions verified
    /// against the complete history.
    Superseded,
    /// Kept: the evidence does not cover the event (a funding in another
    /// currency than the settlement currency of the history).
    OutOfScope,
    /// Kept: the evidence is not sufficient for it (no history for a
    /// financial event, or evidence without authority).
    Unresolved,
}

impl EventResolution {
    /// Whether the event's obligation is resolved.
    pub const fn resolves(self) -> bool {
        matches!(
            self,
            Self::Included | Self::Invalid | Self::NonFinancial | Self::Superseded
        )
    }
}

/// What a verification or restatement resolved and kept, by justification.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct RestatementResolutions {
    pub included: u32,
    pub invalid: u32,
    pub non_financial: u32,
    pub superseded: u32,
    /// Events kept because the evidence does not cover them.
    pub out_of_scope: u32,
    /// Events kept because the evidence is not sufficient for them.
    pub unresolved: u32,
    /// Unbacked obligations resolved (lost events, position and accounting
    /// divergences covered by the evidence).
    pub unbacked: u32,
    /// Reasons whose unbacked obligations were (at least partly) resolved.
    pub unbacked_reasons: ReasonSet,
    /// Reasons required before.
    pub required_before: ReasonSet,
}

/// Keeps the reserved capacity of the unresolved store (see
/// `crate::orders::clone_reserved`).
impl Clone for Reconciliation {
    fn clone(&self) -> Self {
        Self {
            open: self.open,
            unbacked: self.unbacked,
            unresolved: crate::orders::clone_reserved(&self.unresolved),
            limit: self.limit,
            awaiting: self.awaiting,
            next_id: self.next_id,
            counters: self.counters,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Reconciliation, ReconciliationReason, UnresolvedEvent};
    use crate::execution::FundingEvent;
    use mm_domain::{CurrencyId, Funding, FundingId};

    /// Lot 04-R3 D7: an unbacked obligation count incremented once per
    /// raise (a position divergence per observation, for example) used to
    /// overflow at `u32::MAX`: a panic in debug builds, a wrap to zero in
    /// release builds that silently cleared the obligation. It saturates.
    #[test]
    fn d7_unbacked_obligation_count_cannot_wrap_to_zero() {
        let mut r = Reconciliation::new(1);
        r.unbacked[ReconciliationReason::PositionDivergence as usize] = u32::MAX;
        r.raise_unbacked(ReconciliationReason::PositionDivergence);
        assert!(
            r.required()
                .contains(ReconciliationReason::PositionDivergence)
        );
        assert_eq!(
            r.obligations(ReconciliationReason::PositionDivergence),
            (0, u32::MAX)
        );
    }

    /// Retained-event identities are never reused: when the last identity
    /// would be needed the store behaves as full (the event is lost, an
    /// unbacked obligation) instead of wrapping.
    #[test]
    fn unresolved_identities_never_wrap() {
        let mut r = Reconciliation::new(4);
        r.next_id = u64::MAX - 1;
        let event = UnresolvedEvent::Funding(FundingEvent {
            id: FundingId::new(1),
            amount: Funding::from_atoms(1),
            currency: CurrencyId::new(1).expect("nonzero"),
        });
        let first = r.quarantine(ReconciliationReason::ContradictoryEvent, event);
        assert_eq!(first.map(|id| id.get()), Some(u64::MAX - 1));
        assert_eq!(
            r.quarantine(ReconciliationReason::ContradictoryEvent, event),
            None
        );
        assert_eq!(r.counters().lost, 1);
        assert!(
            r.required()
                .contains(ReconciliationReason::StorageSaturation)
        );
    }
}
