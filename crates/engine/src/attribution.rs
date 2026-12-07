//! Funding attribution (Lot 08-C-R2, ADR 0020).
//!
//! A venue funding settlement belongs to the engine only when the engine can
//! show, from its own applied fills, that the whole venue position at the
//! settlement time was its own. A matching size is not enough: the
//! position must be traced from an ownership-neutral point (the account and
//! the engine both flat) through engine fills only, in venue time order,
//! with no foreign or unattributed activity, no lost facts and no fill in
//! the settlement millisecond.
//!
//! [`Timeline`] keeps that trace. It is fed by venue fills that carry their
//! venue time and the venue's position before the fill, and by foreign
//! activity times. It is bounded, preallocated at construction and
//! allocation-free afterwards. Every change is a function of journaled
//! inputs, so replay reproduces it exactly.

use crate::execution::{Fill, FundingEvent};
use mm_domain::SignedQuantity;

/// Fills retained for historical positions. A settlement older than the
/// oldest retained fill of the current segment cannot be attributed.
pub const TIMELINE_CAPACITY: usize = 1024;

/// A venue fill with its venue time and the venue account position just
/// before it (`startPosition`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TimedFill {
    pub fill: Fill,
    pub venue_time_ms: u64,
    pub venue_start_position: SignedQuantity,
}

/// A venue funding settlement with the signed venue position it was paid
/// on (`szi`). `funding.id` is the settlement time in milliseconds.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FundingSettlement {
    pub funding: FundingEvent,
    pub venue_position: SignedQuantity,
}

impl FundingSettlement {
    pub const fn time_ms(&self) -> u64 {
        self.funding.id.get()
    }
}

/// Why a settlement could not be attributed to the engine.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Unattributed {
    /// No ownership-neutral anchor at or before the settlement.
    NoAnchor,
    /// Continuity is unknown at the settlement time: foreign or
    /// unattributed activity, an ownership mismatch, or out-of-order fills.
    Broken,
    /// The fills before the settlement were evicted from the timeline.
    Evicted,
    /// A fill shares the settlement millisecond.
    EqualTimestamp,
    /// The engine position at the settlement differs from the venue's.
    PositionMismatch,
    /// The venue reports no position: nothing the engine could own.
    ZeroPosition,
    /// An own execution before the settlement may still be undelivered: an
    /// order can still fill, an outcome is uncertain, reported executions
    /// are missing, or a fill awaits attribution.
    InFlux,
}

/// What recording a fill revealed.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Recorded {
    /// In order and consistent with the venue position before it.
    Traced,
    /// Continuity broke at this fill; later settlements wait for an anchor.
    Broke,
    /// The fill is at or before a settlement already attributed: that
    /// attribution was made without it and is contradicted.
    Contradicts,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
struct Entry {
    time_ms: u64,
    position_after: i128,
}

/// The current traced segment: positions are known for venue times in
/// `[anchor_ms, valid_through_ms]`, starting flat just before `anchor_ms`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Segment {
    anchor_ms: u64,
    valid_through_ms: u64,
}

/// Snapshot for diagnostics and tests.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TimelineView {
    pub anchor_ms: Option<u64>,
    pub valid_through_ms: Option<u64>,
    pub entries: usize,
    pub evicted_through_ms: Option<u64>,
    pub attributed_through_ms: Option<u64>,
    pub breaks: u64,
}

#[derive(Clone, Debug)]
pub struct Timeline {
    ring: Box<[Entry]>,
    head: usize,
    len: usize,
    segment: Option<Segment>,
    /// Latest venue time seen by the timeline (fills and foreign activity).
    last_ms: Option<u64>,
    evicted_through_ms: Option<u64>,
    attributed_through_ms: Option<u64>,
    breaks: u64,
}

/// Logical equality: the same retained entries in order and the same
/// bounds, whatever the ring position.
impl PartialEq for Timeline {
    fn eq(&self, other: &Self) -> bool {
        self.len == other.len
            && self.segment == other.segment
            && self.last_ms == other.last_ms
            && self.evicted_through_ms == other.evicted_through_ms
            && self.attributed_through_ms == other.attributed_through_ms
            && self.breaks == other.breaks
            && (0..self.len).all(|index| self.entry(index) == other.entry(index))
    }
}

impl Eq for Timeline {}

impl Default for Timeline {
    fn default() -> Self {
        Self::new()
    }
}

impl Timeline {
    /// Allocates the ring once.
    pub fn new() -> Self {
        Self {
            ring: vec![Entry::default(); TIMELINE_CAPACITY].into_boxed_slice(),
            head: 0,
            len: 0,
            segment: None,
            last_ms: None,
            evicted_through_ms: None,
            attributed_through_ms: None,
            breaks: 0,
        }
    }

    /// Heap bytes of the preallocated ring (constant after construction).
    pub fn heap_bytes(&self) -> usize {
        self.ring.len() * size_of::<Entry>()
    }

    pub fn view(&self) -> TimelineView {
        TimelineView {
            anchor_ms: self.segment.map(|segment| segment.anchor_ms),
            valid_through_ms: self.segment.map(|segment| segment.valid_through_ms),
            entries: self.len,
            evicted_through_ms: self.evicted_through_ms,
            attributed_through_ms: self.attributed_through_ms,
            breaks: self.breaks,
        }
    }

    fn entry(&self, index: usize) -> Entry {
        self.ring[(self.head + index) % TIMELINE_CAPACITY]
    }

    fn clear_entries(&mut self) {
        self.head = 0;
        self.len = 0;
        self.evicted_through_ms = None;
    }

    /// Facts may have been lost (queue fault, disconnect, restart, session
    /// mismatch, restatement): the whole segment is unknown until the next
    /// anchor. Settlements already attributed stay attributed.
    pub fn reset(&mut self) {
        if self.segment.is_some() {
            self.breaks += 1;
        }
        self.segment = None;
        self.clear_entries();
    }

    /// Positions after `last_known_ms` are unknown.
    fn break_after(&mut self, last_known_ms: u64) {
        if let Some(segment) = &mut self.segment
            && last_known_ms < segment.valid_through_ms
        {
            segment.valid_through_ms = last_known_ms;
            self.breaks += 1;
        }
    }

    fn push(&mut self, entry: Entry) {
        if self.len == TIMELINE_CAPACITY {
            let evicted = self.entry(0);
            self.evicted_through_ms = Some(evicted.time_ms);
            self.head = (self.head + 1) % TIMELINE_CAPACITY;
            self.len -= 1;
        }
        let index = (self.head + self.len) % TIMELINE_CAPACITY;
        self.ring[index] = entry;
        self.len += 1;
    }

    fn contradicts(&self, time_ms: u64) -> bool {
        self.attributed_through_ms
            .is_some_and(|last| time_ms <= last)
    }

    /// Activity that changes the venue position without an engine fill:
    /// a foreign fill, or a fill the engine could not attribute to its own
    /// order. Positions from `time_ms` on are unknown.
    pub fn foreign(&mut self, time_ms: u64) -> Recorded {
        let contradicts = self.contradicts(time_ms);
        self.last_ms = Some(self.last_ms.map_or(time_ms, |last| last.max(time_ms)));
        self.break_after(time_ms.saturating_sub(1));
        if contradicts {
            Recorded::Contradicts
        } else {
            Recorded::Broke
        }
    }

    /// Records an applied engine fill. `before` and `after` are the engine
    /// position around the fill.
    pub fn fill(
        &mut self,
        timed: &TimedFill,
        before: SignedQuantity,
        after: SignedQuantity,
    ) -> Recorded {
        let time_ms = timed.venue_time_ms;
        let contradicts = self.contradicts(time_ms);
        let in_order = self.last_ms.is_none_or(|last| time_ms >= last);
        let flat = before.is_zero() && timed.venue_start_position.is_zero();
        let mut result = Recorded::Traced;
        if in_order
            && flat
            && self
                .segment
                .is_none_or(|segment| segment.valid_through_ms < time_ms)
        {
            // Ownership-neutral anchor: the account and the engine are both
            // flat just before this fill. Earlier history no longer matters.
            if self.segment.is_some() || self.len > 0 {
                self.clear_entries();
            }
            self.segment = Some(Segment {
                anchor_ms: time_ms,
                valid_through_ms: u64::MAX,
            });
        } else if !in_order {
            // Recorded positions after this time were computed without it.
            self.break_after(time_ms.saturating_sub(1));
            result = Recorded::Broke;
        } else if timed.venue_start_position != before {
            // Something the engine does not know changed the venue position
            // since the previous traced point.
            let last_known = self.last_ms.unwrap_or(0);
            self.break_after(last_known.min(time_ms.saturating_sub(1)));
            result = Recorded::Broke;
        }
        self.last_ms = Some(self.last_ms.map_or(time_ms, |last| last.max(time_ms)));
        if self.segment.is_some() {
            self.push(Entry {
                time_ms,
                position_after: after.atoms(),
            });
        }
        if contradicts {
            Recorded::Contradicts
        } else {
            result
        }
    }

    /// The engine position at `time_ms` when the timeline proves it was the
    /// whole venue position. `in_flux` is the engine's own statement that
    /// executions with unknown times may still change the position.
    pub fn position_at(&self, time_ms: u64, in_flux: bool) -> Result<SignedQuantity, Unattributed> {
        let Some(segment) = self.segment else {
            return Err(Unattributed::NoAnchor);
        };
        if time_ms < segment.anchor_ms {
            return Err(Unattributed::NoAnchor);
        }
        if time_ms > segment.valid_through_ms {
            return Err(Unattributed::Broken);
        }
        if in_flux {
            return Err(Unattributed::InFlux);
        }
        let mut position = None;
        for index in 0..self.len {
            let entry = self.entry(index);
            if entry.time_ms == time_ms {
                return Err(Unattributed::EqualTimestamp);
            }
            if entry.time_ms < time_ms {
                position = Some(entry.position_after);
            }
        }
        match position {
            Some(atoms) => Ok(SignedQuantity::from_atoms(atoms)),
            // No retained fill before the settlement: flat at the anchor,
            // unless the fills before it were evicted.
            None if self.evicted_through_ms.is_some() => Err(Unattributed::Evicted),
            None => Ok(SignedQuantity::from_atoms(0)),
        }
    }

    /// Checks a settlement against the timeline. Pure.
    pub fn attribute(
        &self,
        settlement: &FundingSettlement,
        in_flux: bool,
    ) -> Result<(), Unattributed> {
        if settlement.venue_position.is_zero() {
            return Err(Unattributed::ZeroPosition);
        }
        let position = self.position_at(settlement.time_ms(), in_flux)?;
        if position != settlement.venue_position {
            return Err(Unattributed::PositionMismatch);
        }
        Ok(())
    }

    /// Records that a settlement was attributed and applied.
    pub fn attributed(&mut self, time_ms: u64) {
        self.attributed_through_ms = Some(
            self.attributed_through_ms
                .map_or(time_ms, |last| last.max(time_ms)),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mm_domain::{
        ClientOrderId, CurrencyId, ExecutionId, Fee, Funding, FundingId, Price, Quantity, Side,
    };

    fn timed(time_ms: u64, start: i128) -> TimedFill {
        TimedFill {
            fill: Fill {
                execution_id: ExecutionId::new(u128::from(time_ms)),
                order: crate::execution::OrderRef::client(ClientOrderId::from_u128(1)),
                side: Side::Buy,
                price: Price::from_atoms(1).unwrap(),
                quantity: Quantity::from_atoms(1),
                fee: Fee::from_atoms(0),
                fee_currency: CurrencyId::new(1).unwrap(),
            },
            venue_time_ms: time_ms,
            venue_start_position: SignedQuantity::from_atoms(start),
        }
    }

    fn settlement(time_ms: u64, position: i128) -> FundingSettlement {
        FundingSettlement {
            funding: FundingEvent {
                id: FundingId::new(time_ms),
                amount: Funding::from_atoms(-1),
                currency: CurrencyId::new(1).unwrap(),
            },
            venue_position: SignedQuantity::from_atoms(position),
        }
    }

    fn q(atoms: i128) -> SignedQuantity {
        SignedQuantity::from_atoms(atoms)
    }

    #[test]
    fn a_traced_position_from_a_flat_anchor_is_attributed_at_the_settlement_time() {
        let mut timeline = Timeline::new();
        assert_eq!(
            timeline.attribute(&settlement(50, 10), false),
            Err(Unattributed::NoAnchor)
        );
        assert_eq!(timeline.fill(&timed(100, 0), q(0), q(10)), Recorded::Traced);
        assert_eq!(
            timeline.fill(&timed(200, 10), q(10), q(25)),
            Recorded::Traced
        );
        // Historical position, not the current one.
        assert_eq!(timeline.attribute(&settlement(150, 10), false), Ok(()));
        assert_eq!(timeline.attribute(&settlement(250, 25), false), Ok(()));
        assert_eq!(
            timeline.attribute(&settlement(150, 25), false),
            Err(Unattributed::PositionMismatch)
        );
        assert_eq!(
            timeline.attribute(&settlement(99, 10), false),
            Err(Unattributed::NoAnchor)
        );
        assert_eq!(
            timeline.attribute(&settlement(100, 10), false),
            Err(Unattributed::EqualTimestamp)
        );
        assert_eq!(
            timeline.attribute(&settlement(200, 10), false),
            Err(Unattributed::EqualTimestamp)
        );
        assert_eq!(
            timeline.attribute(&settlement(250, 25), true),
            Err(Unattributed::InFlux)
        );
        assert_eq!(
            timeline.attribute(&settlement(250, 0), false),
            Err(Unattributed::ZeroPosition)
        );
    }

    #[test]
    fn foreign_activity_mismatch_and_reordering_break_continuity_after_their_time() {
        let mut timeline = Timeline::new();
        timeline.fill(&timed(100, 0), q(0), q(10));
        assert_eq!(timeline.foreign(300), Recorded::Broke);
        assert_eq!(timeline.attribute(&settlement(299, 10), false), Ok(()));
        assert_eq!(
            timeline.attribute(&settlement(300, 10), false),
            Err(Unattributed::Broken)
        );

        let mut timeline = Timeline::new();
        timeline.fill(&timed(100, 0), q(0), q(10));
        timeline.fill(&timed(150, 10), q(10), q(15));
        // The venue held 17 before this fill, the engine 15: unknown activity
        // after the last traced point (150), at an unknown time.
        assert_eq!(
            timeline.fill(&timed(200, 17), q(15), q(25)),
            Recorded::Broke
        );
        assert_eq!(timeline.attribute(&settlement(120, 10), false), Ok(()));
        assert_eq!(
            timeline.attribute(&settlement(175, 15), false),
            Err(Unattributed::Broken)
        );
        assert_eq!(
            timeline.attribute(&settlement(250, 25), false),
            Err(Unattributed::Broken)
        );
        // A matching size after the break is still not ownership.
        assert_eq!(
            timeline.attribute(&settlement(250, 25), false),
            Err(Unattributed::Broken)
        );

        let mut timeline = Timeline::new();
        timeline.fill(&timed(100, 0), q(0), q(10));
        timeline.fill(&timed(300, 10), q(10), q(20));
        // A delayed fill: everything from its time on was recorded without it.
        assert_eq!(
            timeline.fill(&timed(200, 10), q(20), q(30)),
            Recorded::Broke
        );
        assert_eq!(timeline.attribute(&settlement(150, 10), false), Ok(()));
        assert_eq!(
            timeline.attribute(&settlement(250, 10), false),
            Err(Unattributed::Broken)
        );
    }

    #[test]
    fn a_late_fill_contradicts_an_attributed_settlement_and_a_reset_needs_a_new_anchor() {
        let mut timeline = Timeline::new();
        timeline.fill(&timed(100, 0), q(0), q(10));
        timeline.fill(&timed(300, 10), q(10), q(20));
        timeline.attributed(250);
        assert_eq!(
            timeline.fill(&timed(240, 10), q(20), q(30)),
            Recorded::Contradicts
        );
        assert_eq!(timeline.foreign(250), Recorded::Contradicts);
        assert_eq!(timeline.foreign(251), Recorded::Broke);

        timeline.reset();
        assert_eq!(
            timeline.attribute(&settlement(400, 30), false),
            Err(Unattributed::NoAnchor)
        );
        // Not flat: no anchor.
        timeline.fill(&timed(500, 30), q(30), q(40));
        assert_eq!(
            timeline.attribute(&settlement(600, 40), false),
            Err(Unattributed::NoAnchor)
        );
        // Both flat again: a new anchor.
        timeline.fill(&timed(700, 0), q(0), q(-5));
        assert_eq!(timeline.attribute(&settlement(800, -5), false), Ok(()));
        assert_eq!(timeline.view().anchor_ms, Some(700));
    }

    #[test]
    fn eviction_bounds_the_history_that_can_be_attributed() {
        let mut timeline = Timeline::new();
        timeline.fill(&timed(10, 0), q(0), q(1));
        for index in 1..=TIMELINE_CAPACITY as u64 {
            let before = index as i128;
            timeline.fill(&timed(10 + index * 10, before), q(before), q(before + 1));
        }
        assert_eq!(timeline.view().entries, TIMELINE_CAPACITY);
        assert_eq!(timeline.view().evicted_through_ms, Some(10));
        assert_eq!(
            timeline.attribute(&settlement(15, 1), false),
            Err(Unattributed::Evicted)
        );
        assert_eq!(timeline.attribute(&settlement(25, 2), false), Ok(()));
    }
}
