//! The L2 order book owned by the engine writer.
//!
//! Each accepted snapshot replaces both sides. Storage is two fixed arrays of
//! [`MAX_BOOK_DEPTH`] levels with their prefix sums and logical lengths,
//! allocated once with the book. Contextual rules (instrument, generation,
//! sequence, receipt time, gate) are checked before anything is written; the
//! commit that follows cannot fail. Structural rules are not re-checked: the
//! [`ValidatedBookSnapshot`] type carries them.
//!
//! Trading code reads the book only through [`OrderBook::quotable_view`],
//! which re-checks the gate and freshness on every call. Diagnostics use
//! [`OrderBook::diagnostic_view`], which may return a book that must not be
//! traded on.

use crate::{GenerationGate, MarketDataUpdate, MonotonicNanos};
use mm_domain::{
    BookLevel, BookSide, CumulativeQuantity, Imbalance, ImbalanceError, InstrumentId,
    MAX_BOOK_DEPTH, MidPrice, Price, Quantity, Spread, UnixMillis, ValidatedBookSnapshot,
};
use std::fmt;
use std::num::NonZeroU64;
use std::time::Duration;

const ONE_ATOM: Price = match Price::from_atoms(1) {
    Some(price) => price,
    None => panic!("one atom is a positive price"),
};

/// Content of the slots beyond a side's logical length. Never exposed.
const UNUSED_LEVEL: BookLevel = BookLevel {
    price: ONE_ATOM,
    quantity: Quantity::from_atoms(0),
    order_count: 0,
};

// Running sums of `u64` quantities in a `u128` cannot overflow for any slice
// that fits in memory: at most 2^64 − 1 terms below 2^64 sum below 2^128.
const _: () = assert!(usize::BITS <= u64::BITS);

/// Writes the running sums `out[i] = quantity[0] + … + quantity[i]` for the
/// first `min(levels.len(), out.len())` levels. Overflow-free (see above).
fn accumulate(levels: &[BookLevel], out: &mut [CumulativeQuantity]) {
    let mut total: u128 = 0;
    for (slot, level) in out.iter_mut().zip(levels) {
        total += u128::from(level.quantity.atoms());
        *slot = CumulativeQuantity::from_atoms(total);
    }
}

/// Fills `out` with the running quantity sums of `levels`. Refuses, before
/// writing anything, a side longer than `out`.
pub fn fill_cumulative_quantities(
    levels: &[BookLevel],
    out: &mut [CumulativeQuantity],
) -> Result<(), CapacityExceeded> {
    let out = out.get_mut(..levels.len()).ok_or(CapacityExceeded {
        levels: levels.len(),
    })?;
    accumulate(levels, out);
    Ok(())
}

/// A side longer than the fixed storage. A [`ValidatedBookSnapshot`] never
/// produces one.
///
/// [`ValidatedBookSnapshot`]: mm_domain::ValidatedBookSnapshot
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CapacityExceeded {
    pub levels: usize,
}

/// One side in fixed storage. Only `levels[..len]` and `cumulative[..len]`
/// hold book data.
#[derive(Clone, Debug, Eq, PartialEq)]
struct Side {
    levels: [BookLevel; MAX_BOOK_DEPTH],
    cumulative: [CumulativeQuantity; MAX_BOOK_DEPTH],
    len: usize,
}

/// The destination of one side, borrowed before anything is written.
struct SideSlots<'a> {
    levels: &'a mut [BookLevel],
    cumulative: &'a mut [CumulativeQuantity],
    len: &'a mut usize,
}

impl SideSlots<'_> {
    /// Infallible: the slots have exactly the length of `source`.
    fn fill(self, source: &[BookLevel]) {
        self.levels.copy_from_slice(source);
        accumulate(source, self.cumulative);
        *self.len = source.len();
    }
}

impl Side {
    const EMPTY: Self = Self {
        levels: [UNUSED_LEVEL; MAX_BOOK_DEPTH],
        cumulative: [CumulativeQuantity::ZERO; MAX_BOOK_DEPTH],
        len: 0,
    };

    fn levels(&self) -> &[BookLevel] {
        &self.levels[..self.len]
    }

    fn slots(&mut self, depth: usize) -> Result<SideSlots<'_>, CapacityExceeded> {
        let exceeded = CapacityExceeded { levels: depth };
        Ok(SideSlots {
            levels: self.levels.get_mut(..depth).ok_or(exceeded)?,
            cumulative: self.cumulative.get_mut(..depth).ok_or(exceeded)?,
            len: &mut self.len,
        })
    }

    /// Quantity of the first `levels` levels, or of every stored level when
    /// `levels` exceeds the stored depth. Zero for `levels == 0` or an empty
    /// side.
    fn quantity(&self, levels: usize) -> CumulativeQuantity {
        match levels.min(self.len).checked_sub(1) {
            Some(last) => self.cumulative[last],
            None => CumulativeQuantity::ZERO,
        }
    }
}

/// Fixed-capacity storage of both sides and their prefix sums: two arrays of
/// [`MAX_BOOK_DEPTH`] levels (Array of Structures), two arrays of running
/// quantities and two logical lengths. It holds data only; eligibility
/// belongs to [`OrderBook`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BookDepth {
    bids: Side,
    asks: Side,
}

impl Default for BookDepth {
    fn default() -> Self {
        Self::EMPTY
    }
}

impl BookDepth {
    pub const EMPTY: Self = Self {
        bids: Side::EMPTY,
        asks: Side::EMPTY,
    };

    /// Replaces both sides with the snapshot's and rebuilds their prefix
    /// sums. The destination slices are borrowed before the first write, so
    /// the only fallible step, unreachable for a validated snapshot, leaves
    /// the storage untouched. A shorter snapshot hides every previously used
    /// slot.
    pub fn replace(&mut self, snapshot: &ValidatedBookSnapshot) -> Result<(), CapacityExceeded> {
        let (bids, asks) = (snapshot.bids(), snapshot.asks());
        let bid_slots = self.bids.slots(bids.len())?;
        let ask_slots = self.asks.slots(asks.len())?;
        bid_slots.fill(bids);
        ask_slots.fill(asks);
        Ok(())
    }

    /// Bids, best first. Unused storage is never included.
    pub fn bids(&self) -> &[BookLevel] {
        self.bids.levels()
    }

    /// Asks, best first.
    pub fn asks(&self) -> &[BookLevel] {
        self.asks.levels()
    }

    /// Quantity of the first `levels` levels of `side`. `levels == 0` and an
    /// empty side give zero; `levels` beyond the stored depth uses every
    /// stored level.
    pub fn quantity(&self, side: BookSide, levels: usize) -> CumulativeQuantity {
        match side {
            BookSide::Bids => self.bids.quantity(levels),
            BookSide::Asks => self.asks.quantity(levels),
        }
    }
}

/// Context of the stored snapshot.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct SnapshotMeta {
    generation: NonZeroU64,
    sequence: NonZeroU64,
    received_at: MonotonicNanos,
    exchange_time: UnixMillis,
}

/// A contextual rule an update of the current generation breaks. The
/// update's generation is faulted: it stays non-quotable until a snapshot of
/// a newer generation is accepted.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ApplyError {
    InstrumentMismatch {
        expected: InstrumentId,
        found: InstrumentId,
    },
    /// The gate admitted a generation older than the stored book's.
    GenerationRegression {
        stored: NonZeroU64,
        found: NonZeroU64,
    },
    /// Sequences are contiguous within a generation and start at 1.
    SequenceGap { expected: u64, found: u64 },
    /// Receipt time precedes the last accepted receipt time.
    ObservationTimeRegression {
        last: MonotonicNanos,
        found: MonotonicNanos,
    },
    /// A side exceeds the fixed storage. Unreachable for a validated snapshot.
    CapacityExceeded { levels: usize },
}

impl fmt::Display for ApplyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Self::InstrumentMismatch { expected, found } => write!(
                f,
                "instrument {} differs from the book instrument {}",
                found.get(),
                expected.get()
            ),
            Self::GenerationRegression { stored, found } => write!(
                f,
                "generation {found} is older than the stored generation {stored}"
            ),
            Self::SequenceGap { expected, found } => {
                write!(f, "sequence {found} where {expected} was expected")
            }
            Self::ObservationTimeRegression { last, found } => write!(
                f,
                "receipt time {} ns precedes the last accepted {} ns",
                found.get(),
                last.get()
            ),
            Self::CapacityExceeded { levels } => write!(
                f,
                "a side of {levels} levels exceeds the book capacity of {MAX_BOOK_DEPTH}"
            ),
        }
    }
}

impl std::error::Error for ApplyError {}

impl From<CapacityExceeded> for ApplyError {
    fn from(error: CapacityExceeded) -> Self {
        Self::CapacityExceeded {
            levels: error.levels,
        }
    }
}

/// Why an update was dropped without being judged.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Discard {
    /// The gate does not name the update's generation: an old update still
    /// queued after revocation or reconnection.
    GenerationNotCurrent,
    /// The update's generation has faulted.
    GenerationFaulted,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Applied {
    Accepted,
    Discarded(Discard),
}

/// Outcome of the contextual checks, before any mutation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Admission {
    Accept,
    Discard(Discard),
}

/// Why a retained book must not be traded on, in order of precedence.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum NonQuotableReason {
    /// A terminal failure closed the gate for the session.
    GateLatched,
    /// The gate names no generation: revoked, or not yet reopened.
    GateRevoked,
    /// The generation the gate names faulted on a contextual rule.
    GenerationFaulted(ApplyError),
    /// The gate names another generation, usually a newer one that has not
    /// delivered a snapshot yet.
    GenerationNotCurrent,
    /// `now` precedes the receipt time of the book.
    ClockFault,
    /// The book's age reached the freshness limit.
    Stale,
    EmptyBook,
    MissingBids,
    MissingAsks,
}

impl NonQuotableReason {
    /// Stable name for diagnostics.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::GateLatched => "gate_latched",
            Self::GateRevoked => "gate_revoked",
            Self::GenerationFaulted(_) => "generation_faulted",
            Self::GenerationNotCurrent => "generation_not_current",
            Self::ClockFault => "clock_fault",
            Self::Stale => "stale",
            Self::EmptyBook => "empty_book",
            Self::MissingBids => "missing_bids",
            Self::MissingAsks => "missing_asks",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BookState {
    /// No snapshot has been accepted.
    Unavailable,
    /// Current generation, fresh, two-sided, not faulted.
    Quotable,
    /// A book is retained for diagnostics only.
    NonQuotable(NonQuotableReason),
}

impl BookState {
    pub const fn is_quotable(self) -> bool {
        matches!(self, Self::Quotable)
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct BookCounters {
    pub accepted: u64,
    pub discarded: u64,
    pub rejected: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Fault {
    generation: NonZeroU64,
    error: ApplyError,
}

/// Order book of one instrument, owned and mutated by one writer.
///
/// About 5.3 KB, allocated with its owner; applying a snapshot or querying the
/// book never allocates.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OrderBook {
    instrument: InstrumentId,
    max_age: Duration,
    depth: BookDepth,
    snapshot: Option<SnapshotMeta>,
    fault: Option<Fault>,
    counters: BookCounters,
}

impl OrderBook {
    /// An empty book. `max_age` is the freshness limit of a quotable book;
    /// `None` when it is zero.
    pub fn new(instrument: InstrumentId, max_age: Duration) -> Option<Self> {
        (!max_age.is_zero()).then_some(Self {
            instrument,
            max_age,
            depth: BookDepth::EMPTY,
            snapshot: None,
            fault: None,
            counters: BookCounters::default(),
        })
    }

    pub const fn instrument(&self) -> InstrumentId {
        self.instrument
    }

    pub const fn max_age(&self) -> Duration {
        self.max_age
    }

    pub const fn counters(&self) -> BookCounters {
        self.counters
    }

    /// The generation that faulted last and why, until a newer generation
    /// delivers an accepted snapshot.
    pub fn fault(&self) -> Option<(NonZeroU64, ApplyError)> {
        self.fault.map(|fault| (fault.generation, fault.error))
    }

    /// The contextual checks of [`Self::apply`], without mutation.
    pub fn admit(
        &self,
        update: &MarketDataUpdate,
        gate: &GenerationGate,
    ) -> Result<Admission, ApplyError> {
        if gate.current() != Some(update.generation) {
            return Ok(Admission::Discard(Discard::GenerationNotCurrent));
        }
        if self
            .fault
            .is_some_and(|fault| fault.generation == update.generation)
        {
            return Ok(Admission::Discard(Discard::GenerationFaulted));
        }
        let found = update.snapshot.instrument();
        if found != self.instrument {
            return Err(ApplyError::InstrumentMismatch {
                expected: self.instrument,
                found,
            });
        }
        let expected = match self.snapshot {
            Some(stored) if update.generation < stored.generation => {
                return Err(ApplyError::GenerationRegression {
                    stored: stored.generation,
                    found: update.generation,
                });
            }
            Some(stored) if update.generation == stored.generation => {
                stored.sequence.get().checked_add(1)
            }
            _ => Some(1),
        };
        if expected != Some(update.sequence.get()) {
            return Err(ApplyError::SequenceGap {
                expected: expected.unwrap_or(u64::MAX),
                found: update.sequence.get(),
            });
        }
        if let Some(stored) = self.snapshot
            && update.received_at < stored.received_at
        {
            return Err(ApplyError::ObservationTimeRegression {
                last: stored.received_at,
                found: update.received_at,
            });
        }
        Ok(Admission::Accept)
    }

    /// Applies one update. An accepted update replaces both sides completely;
    /// a discarded or rejected one leaves levels, depths, prefix sums and
    /// snapshot metadata unchanged. A rejection faults the update's
    /// generation.
    ///
    /// The gate may be revoked right after the check; [`Self::state`] and
    /// [`Self::quotable_view`] read it again.
    pub fn apply(
        &mut self,
        update: &MarketDataUpdate,
        gate: &GenerationGate,
    ) -> Result<Applied, ApplyError> {
        let result = match self.admit(update, gate) {
            Ok(Admission::Accept) => self.commit(update),
            Ok(Admission::Discard(reason)) => {
                self.counters.discarded = self.counters.discarded.saturating_add(1);
                return Ok(Applied::Discarded(reason));
            }
            Err(error) => Err(error),
        };
        match result {
            Ok(()) => {
                self.counters.accepted = self.counters.accepted.saturating_add(1);
                Ok(Applied::Accepted)
            }
            Err(error) => {
                self.counters.rejected = self.counters.rejected.saturating_add(1);
                self.fault = Some(Fault {
                    generation: update.generation,
                    error,
                });
                Err(error)
            }
        }
    }

    /// Replaces the book. [`BookDepth::replace`] fails, if ever, before its
    /// first write; the metadata is written after it.
    fn commit(&mut self, update: &MarketDataUpdate) -> Result<(), ApplyError> {
        let snapshot = &update.snapshot;
        self.depth.replace(snapshot)?;
        self.snapshot = Some(SnapshotMeta {
            generation: update.generation,
            sequence: update.sequence,
            received_at: update.received_at,
            exchange_time: snapshot.exchange_time(),
        });
        // Faulted generations are discarded before this point, so a fault
        // belongs to another (older) generation.
        self.fault = None;
        Ok(())
    }

    /// Eligibility of the stored book at `now`.
    pub fn state(&self, gate: &GenerationGate, now: MonotonicNanos) -> BookState {
        let Some(meta) = self.snapshot else {
            return BookState::Unavailable;
        };
        let reason = |reason| BookState::NonQuotable(reason);
        if gate.is_latched() {
            return reason(NonQuotableReason::GateLatched);
        }
        let Some(current) = gate.current() else {
            return reason(NonQuotableReason::GateRevoked);
        };
        if let Some(fault) = self.fault.filter(|fault| fault.generation == current) {
            return reason(NonQuotableReason::GenerationFaulted(fault.error));
        }
        if meta.generation != current {
            return reason(NonQuotableReason::GenerationNotCurrent);
        }
        match now.checked_duration_since(meta.received_at) {
            None => return reason(NonQuotableReason::ClockFault),
            Some(age) if age >= self.max_age => return reason(NonQuotableReason::Stale),
            Some(_) => {}
        }
        match (self.depth.bids.len, self.depth.asks.len) {
            (0, 0) => reason(NonQuotableReason::EmptyBook),
            (0, _) => reason(NonQuotableReason::MissingBids),
            (_, 0) => reason(NonQuotableReason::MissingAsks),
            _ => BookState::Quotable,
        }
    }

    /// The trading-facing view: `Some` only while the book is quotable at
    /// `now` under the current gate. Call it immediately before each use.
    pub fn quotable_view(
        &self,
        gate: &GenerationGate,
        now: MonotonicNanos,
    ) -> Option<QuotableView<'_>> {
        if !self.state(gate, now).is_quotable() {
            return None;
        }
        let view = self.diagnostic_view()?;
        let best_bid = view.best_bid()?;
        let best_ask = view.best_ask()?;
        let spread = Spread::between(best_bid.price, best_ask.price)?;
        Some(QuotableView {
            view,
            best_bid,
            best_ask,
            spread,
        })
    }

    /// The last accepted book whatever its state, for diagnostics. It may be
    /// stale, revoked, faulted or one-sided: never trade on it.
    pub fn diagnostic_view(&self) -> Option<BookView<'_>> {
        self.snapshot.map(|meta| BookView { book: self, meta })
    }

    /// When the stored book becomes stale, for the owner's timer.
    pub fn expires_at(&self) -> Option<MonotonicNanos> {
        self.snapshot?.received_at.checked_add(self.max_age)
    }
}

/// Immutable view of a stored book. Borrowing it prevents mutation of the
/// book for its lifetime.
#[derive(Clone, Copy, Debug)]
pub struct BookView<'a> {
    book: &'a OrderBook,
    meta: SnapshotMeta,
}

impl<'a> BookView<'a> {
    pub const fn instrument(&self) -> InstrumentId {
        self.book.instrument
    }

    pub const fn generation(&self) -> NonZeroU64 {
        self.meta.generation
    }

    pub const fn sequence(&self) -> NonZeroU64 {
        self.meta.sequence
    }

    /// Local monotonic receipt time, the basis of freshness.
    pub const fn received_at(&self) -> MonotonicNanos {
        self.meta.received_at
    }

    /// Venue time, metadata only.
    pub const fn exchange_time(&self) -> UnixMillis {
        self.meta.exchange_time
    }

    /// `None` when `now` precedes the receipt time.
    pub fn age(&self, now: MonotonicNanos) -> Option<Duration> {
        now.checked_duration_since(self.meta.received_at)
    }

    /// Bids, best first. Unused storage is never included.
    pub fn bids(&self) -> &'a [BookLevel] {
        self.book.depth.bids()
    }

    /// Asks, best first.
    pub fn asks(&self) -> &'a [BookLevel] {
        self.book.depth.asks()
    }

    pub fn levels(&self, side: BookSide) -> &'a [BookLevel] {
        match side {
            BookSide::Bids => self.bids(),
            BookSide::Asks => self.asks(),
        }
    }

    pub fn best_bid(&self) -> Option<BookLevel> {
        self.bids().first().copied()
    }

    pub fn best_ask(&self) -> Option<BookLevel> {
        self.asks().first().copied()
    }

    /// `None` for a one-sided or empty book.
    pub fn spread(&self) -> Option<Spread> {
        Spread::between(self.best_bid()?.price, self.best_ask()?.price)
    }

    /// `None` for a one-sided or empty book.
    pub fn mid(&self) -> Option<MidPrice> {
        Some(MidPrice::between(
            self.best_bid()?.price,
            self.best_ask()?.price,
        ))
    }

    /// Quantity of the first `levels` levels of `side`. `levels == 0` and an
    /// empty side give zero; `levels` beyond the stored depth uses every
    /// stored level.
    pub fn quantity(&self, side: BookSide, levels: usize) -> CumulativeQuantity {
        self.book.depth.quantity(side, levels)
    }

    /// Quantity imbalance over the first `levels` levels of each side, with
    /// the depth rules of [`Self::quantity`].
    pub fn imbalance(&self, levels: usize) -> Result<Imbalance, ImbalanceError> {
        Imbalance::from_quantities(
            self.book.depth.quantity(BookSide::Bids, levels),
            self.book.depth.quantity(BookSide::Asks, levels),
        )
    }
}

/// A book that was quotable when the view was taken: current generation,
/// fresh, two-sided. Top-of-book values are not optional.
#[derive(Clone, Copy, Debug)]
pub struct QuotableView<'a> {
    view: BookView<'a>,
    best_bid: BookLevel,
    best_ask: BookLevel,
    spread: Spread,
}

impl<'a> QuotableView<'a> {
    /// Depth and metadata.
    pub const fn book(&self) -> &BookView<'a> {
        &self.view
    }

    pub const fn best_bid(&self) -> BookLevel {
        self.best_bid
    }

    pub const fn best_ask(&self) -> BookLevel {
        self.best_ask
    }

    pub const fn spread(&self) -> Spread {
        self.spread
    }

    pub const fn mid(&self) -> MidPrice {
        MidPrice::between(self.best_bid.price, self.best_ask.price)
    }

    pub fn quantity(&self, side: BookSide, levels: usize) -> CumulativeQuantity {
        self.view.quantity(side, levels)
    }

    pub fn imbalance(&self, levels: usize) -> Result<Imbalance, ImbalanceError> {
        self.view.imbalance(levels)
    }
}
