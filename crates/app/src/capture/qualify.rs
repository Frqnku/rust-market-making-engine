//! The qualification rules of a capture stream, shared by the reader and the
//! writer so that each rule exists once.
//!
//! The reader applies them to every decoded record. The writer applies them
//! to every record it is about to persist, after decoding its own encoded
//! frame, so a capture it publishes qualifies by construction.

use super::header::Header;
use super::layout::{Record, SnapshotRecord};
use super::reader::VerifyError;
use mm_domain::{BookInvariantError, BookLevel, check_book_sides};
use mm_engine::GenerationEndReason;
use std::fmt;

/// Count of generation endings per reason, in fixed storage.
#[derive(Clone, Copy, Default, Eq, PartialEq)]
pub struct EndReasonCounts([u64; 8]);

/// Explicit storage slot of each reason. It does not rely on enum
/// discriminants, and every reason has its own slot.
const fn slot(reason: GenerationEndReason) -> usize {
    match reason {
        GenerationEndReason::ConnectFailed => 0,
        GenerationEndReason::SubscribeFailed => 1,
        GenerationEndReason::TransportClosed => 2,
        GenerationEndReason::HeartbeatTimeout => 3,
        GenerationEndReason::Stale => 4,
        GenerationEndReason::InvalidInput => 5,
        GenerationEndReason::MarketOverflow => 6,
        GenerationEndReason::Shutdown => 7,
    }
}

/// Every reason, sorted by name: the order of [`EndReasonCounts::iter`].
const BY_NAME: [GenerationEndReason; 8] = [
    GenerationEndReason::ConnectFailed,
    GenerationEndReason::HeartbeatTimeout,
    GenerationEndReason::InvalidInput,
    GenerationEndReason::MarketOverflow,
    GenerationEndReason::Shutdown,
    GenerationEndReason::Stale,
    GenerationEndReason::SubscribeFailed,
    GenerationEndReason::TransportClosed,
];

impl EndReasonCounts {
    fn record(&mut self, reason: GenerationEndReason) {
        let count = &mut self.0[slot(reason)];
        *count = count.saturating_add(1);
    }

    pub fn get(&self, reason: GenerationEndReason) -> u64 {
        self.0[slot(reason)]
    }

    pub fn total(&self) -> u64 {
        self.0
            .iter()
            .fold(0, |total, count| total.saturating_add(*count))
    }

    /// Reasons that occurred, by name in ascending order, with their counts.
    pub fn iter(&self) -> impl Iterator<Item = (&'static str, u64)> + '_ {
        BY_NAME
            .into_iter()
            .map(|reason| (reason.as_str(), self.get(reason)))
            .filter(|(_, count)| *count > 0)
    }
}

/// Printed as a map of the reasons that occurred, sorted by name:
/// `{"shutdown": 1, "transport_closed": 2}`.
impl fmt::Debug for EndReasonCounts {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_map().entries(self.iter()).finish()
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CaptureSummary {
    pub header: Header,
    /// Feed records, without the header and the footer.
    pub records: u64,
    pub generations: u64,
    pub snapshots: u64,
    pub one_sided_snapshots: u64,
    /// Smallest and largest level count observed on either side.
    pub depth_range: Option<(usize, usize)>,
    /// Count of generation endings by reason.
    pub end_reasons: EndReasonCounts,
    pub source_time_range_unix_ms: Option<(u64, u64)>,
    pub observed_range_mono_ns: Option<(u64, u64)>,
    pub bytes: u64,
}

impl CaptureSummary {
    pub(crate) fn new(header: Header, bytes: u64) -> Self {
        Self {
            header,
            records: 0,
            generations: 0,
            snapshots: 0,
            one_sided_snapshots: 0,
            depth_range: None,
            end_reasons: EndReasonCounts::default(),
            source_time_range_unix_ms: None,
            observed_range_mono_ns: None,
            bytes,
        }
    }
}

struct OpenGeneration {
    id: u64,
    next_sequence: u64,
    last_source_time: u64,
}

/// Qualification state carried across records. Fixed size: applying a rule
/// never allocates.
#[derive(Default)]
pub(crate) struct Qualifier {
    open: Option<OpenGeneration>,
    last_observed: u64,
}

fn widen(range: &mut Option<(u64, u64)>, value: u64) {
    *range = Some(match *range {
        None => (value, value),
        Some((low, high)) => (low.min(value), high.max(value)),
    });
}

/// The domain structural rules. Depth and nonzero fields are already layout
/// checks, so in practice this reports ordering and crossing.
fn check_book(bids: &[BookLevel], asks: &[BookLevel]) -> Result<(), &'static str> {
    check_book_sides(bids, asks).map_err(|error| match error {
        BookInvariantError::Unordered { .. } | BookInvariantError::DuplicatePrice { .. } => {
            "side is not strictly ordered"
        }
        BookInvariantError::Crossed | BookInvariantError::Locked => "book is crossed or locked",
        BookInvariantError::DepthExceeded { .. } => "side exceeds the book depth",
        BookInvariantError::ZeroQuantity { .. } | BookInvariantError::ZeroOrderCount { .. } => {
            "level has a zero field"
        }
    })
}

impl Qualifier {
    /// Applies the rules of a complete capture to the next record, `frame`
    /// being its frame number (the header frame is 1). The summary changes
    /// only when the record passes.
    pub(crate) fn apply(
        &mut self,
        record: &Record<'_>,
        frame: u64,
        summary: &mut CaptureSummary,
    ) -> Result<(), VerifyError> {
        let invalid = |detail| VerifyError::Invalid { frame, detail };
        let (record_seq, observed) = match *record {
            Record::Footer { last_record_seq } => {
                if self.open.is_some() {
                    return Err(invalid("a generation has no end record"));
                }
                if last_record_seq != summary.records {
                    return Err(VerifyError::RecordSequence {
                        frame,
                        expected: summary.records,
                        found: last_record_seq,
                    });
                }
                return Ok(());
            }
            Record::GenerationStarted {
                record_seq,
                observed_mono_ns,
                ..
            }
            | Record::GenerationEnded {
                record_seq,
                observed_mono_ns,
                ..
            }
            | Record::Snapshot(SnapshotRecord {
                record_seq,
                observed_mono_ns,
                ..
            }) => (record_seq, observed_mono_ns),
        };
        let expected = summary
            .records
            .checked_add(1)
            .ok_or(invalid("record count overflows"))?;
        if record_seq != expected {
            return Err(VerifyError::RecordSequence {
                frame,
                expected,
                found: record_seq,
            });
        }
        if observed < self.last_observed {
            return Err(invalid("local observation time goes backwards"));
        }

        match *record {
            Record::GenerationStarted { generation, .. } => {
                if self.open.is_some() {
                    return Err(invalid("the previous generation has not ended"));
                }
                if Some(generation) != summary.generations.checked_add(1) {
                    return Err(invalid("generation is not the next one"));
                }
                summary.generations = generation;
                self.open = Some(OpenGeneration {
                    id: generation,
                    next_sequence: 1,
                    last_source_time: 0,
                });
            }
            Record::Snapshot(snapshot) => {
                let current = self
                    .open
                    .as_mut()
                    .filter(|current| current.id == snapshot.generation)
                    .ok_or(invalid("snapshot is outside its generation"))?;
                if snapshot.sequence != current.next_sequence {
                    return Err(invalid("snapshot sequence is not contiguous"));
                }
                if snapshot.source_time_unix_ms < current.last_source_time {
                    return Err(invalid("source time goes backwards in a generation"));
                }
                if snapshot.instrument_id != summary.header.instrument.instrument_id {
                    return Err(invalid("instrument differs from the header"));
                }
                check_book(snapshot.bids, snapshot.asks).map_err(invalid)?;
                current.next_sequence = current
                    .next_sequence
                    .checked_add(1)
                    .ok_or(invalid("snapshot sequence overflows"))?;
                current.last_source_time = snapshot.source_time_unix_ms;
                summary.snapshots += 1;
                summary.one_sided_snapshots +=
                    u64::from(snapshot.bids.is_empty() || snapshot.asks.is_empty());
                for depth in [snapshot.bids.len(), snapshot.asks.len()] {
                    let (low, high) = summary.depth_range.unwrap_or((depth, depth));
                    summary.depth_range = Some((low.min(depth), high.max(depth)));
                }
                widen(
                    &mut summary.source_time_range_unix_ms,
                    snapshot.source_time_unix_ms,
                );
            }
            Record::GenerationEnded {
                generation, reason, ..
            } => {
                if self.open.as_ref().map(|current| current.id) != Some(generation) {
                    return Err(invalid("end record has no matching generation"));
                }
                summary.end_reasons.record(reason);
                self.open = None;
            }
            // Handled before the record sequence check.
            Record::Footer { .. } => return Ok(()),
        }
        summary.records = record_seq;
        self.last_observed = observed;
        widen(&mut summary.observed_range_mono_ns, observed);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::{BY_NAME, EndReasonCounts, slot};
    use mm_engine::GenerationEndReason;

    #[test]
    fn every_reason_has_its_own_slot_and_names_are_sorted() {
        let mut slots: Vec<usize> = GenerationEndReason::ALL.into_iter().map(slot).collect();
        slots.sort_unstable();
        assert_eq!(slots, (0..8).collect::<Vec<_>>());
        let names: Vec<&str> = BY_NAME.iter().map(|reason| reason.as_str()).collect();
        let mut sorted = names.clone();
        sorted.sort_unstable();
        assert_eq!(names, sorted);
        for reason in GenerationEndReason::ALL {
            assert!(BY_NAME.contains(&reason));
        }
    }

    #[test]
    fn counts_print_like_a_sorted_map() {
        let mut counts = EndReasonCounts::default();
        assert_eq!(format!("{counts:?}"), "{}");
        counts.record(GenerationEndReason::TransportClosed);
        counts.record(GenerationEndReason::Shutdown);
        counts.record(GenerationEndReason::TransportClosed);
        assert_eq!(
            format!("{counts:?}"),
            r#"{"shutdown": 1, "transport_closed": 2}"#
        );
        assert_eq!(counts.get(GenerationEndReason::TransportClosed), 2);
        assert_eq!(counts.get(GenerationEndReason::Stale), 0);
        assert_eq!(counts.total(), 3);
        for reason in GenerationEndReason::ALL {
            counts.record(reason);
        }
        assert_eq!(counts.iter().count(), 8);
        assert_eq!(counts.total(), 11);
    }
}
