//! Codec-neutral view of capture records.

use mm_domain::{BookLevel, InstrumentId, Price, Quantity, UnixMillis, ValidatedBookSnapshot};
use mm_engine::{FeedEvent, FeedRecord, GenerationEndReason, MarketDataUpdate, MonotonicNanos};
use std::fmt;
use std::num::NonZeroU64;
use std::sync::Arc;

/// Level budget of a decoder, equal to the product's default `max_depth`.
pub const MAX_LEVELS: usize = 64;

/// What a writer is asked to persist.
#[derive(Clone, Copy, Debug)]
pub enum Input<'a> {
    Feed(&'a FeedRecord),
    Footer { last_record_seq: u64 },
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Kind {
    #[default]
    Started,
    Snapshot,
    Ended,
    Footer,
}

/// Decode target, reused across records. Fields a kind does not carry keep
/// stale values. For a footer, `record_seq` holds `last_record_seq`.
#[derive(Debug)]
pub struct Decoded {
    pub kind: Kind,
    pub record_seq: u64,
    pub generation: u64,
    pub observed_mono_ns: u64,
    pub instrument_id: u32,
    pub source_time_unix_ms: u64,
    pub sequence: u64,
    pub reason: GenerationEndReason,
    pub bids: Vec<BookLevel>,
    pub asks: Vec<BookLevel>,
}

impl Default for Decoded {
    fn default() -> Self {
        Self {
            kind: Kind::Started,
            record_seq: 0,
            generation: 0,
            observed_mono_ns: 0,
            instrument_id: 0,
            source_time_unix_ms: 0,
            sequence: 0,
            reason: GenerationEndReason::Shutdown,
            bids: Vec::with_capacity(MAX_LEVELS),
            asks: Vec::with_capacity(MAX_LEVELS),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DecodeError(pub &'static str);

impl fmt::Display for DecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.0)
    }
}

impl std::error::Error for DecodeError {}

/// Builds a domain level, rejecting what the domain cannot represent.
#[inline]
pub fn level(price: u64, quantity: u64, order_count: u32) -> Result<BookLevel, DecodeError> {
    Ok(BookLevel {
        price: Price::from_atoms(price).ok_or(DecodeError("zero price"))?,
        quantity: Quantity::from_atoms(quantity),
        order_count,
    })
}

impl Decoded {
    /// Materializes the owned engine event a replay driver would apply. This is
    /// the same shape the live feed publishes: one `Arc` and one `Vec` per side.
    pub fn to_record(&self) -> Result<FeedRecord, DecodeError> {
        let nonzero = |v: u64| NonZeroU64::new(v).ok_or(DecodeError("zero identifier"));
        let event = match self.kind {
            Kind::Started => FeedEvent::GenerationStarted {
                generation: nonzero(self.generation)?,
                observed_at: MonotonicNanos::new(self.observed_mono_ns),
            },
            Kind::Snapshot => FeedEvent::Snapshot(Arc::new(MarketDataUpdate {
                generation: nonzero(self.generation)?,
                sequence: nonzero(self.sequence)?,
                received_at: MonotonicNanos::new(self.observed_mono_ns),
                snapshot: ValidatedBookSnapshot::new(
                    InstrumentId::new(self.instrument_id).ok_or(DecodeError("zero instrument"))?,
                    UnixMillis::new(self.source_time_unix_ms),
                    self.bids.as_slice().to_vec(),
                    self.asks.as_slice().to_vec(),
                )
                .map_err(|_| DecodeError("invalid book"))?,
            })),
            Kind::Ended => FeedEvent::GenerationEnded {
                generation: nonzero(self.generation)?,
                observed_at: MonotonicNanos::new(self.observed_mono_ns),
                reason: self.reason,
            },
            Kind::Footer => return Err(DecodeError("a footer is not a feed event")),
        };
        Ok(FeedRecord {
            record_seq: nonzero(self.record_seq)?,
            event,
        })
    }

    /// Lossless comparison against the record that was encoded.
    pub fn matches(&self, input: Input<'_>) -> bool {
        match input {
            Input::Footer { last_record_seq } => {
                self.kind == Kind::Footer && self.record_seq == last_record_seq
            }
            Input::Feed(record) => self.to_record().is_ok_and(|decoded| decoded == *record),
        }
    }
}

/// Order-sensitive digest of every field a record carries. Replays of the same
/// data in different encodings must agree on it.
pub fn digest(mut state: u64, record: &FeedRecord) -> u64 {
    let mut mix = |value: u64| {
        state = (state ^ value).wrapping_mul(0x0000_0100_0000_01b3);
    };
    mix(record.record_seq.get());
    match &record.event {
        FeedEvent::GenerationStarted {
            generation,
            observed_at,
        } => {
            mix(1);
            mix(generation.get());
            mix(observed_at.get());
        }
        FeedEvent::Snapshot(update) => {
            mix(2);
            mix(update.generation.get());
            mix(update.received_at.get());
            mix(update.sequence.get());
            mix(u64::from(update.snapshot.instrument().get()));
            mix(update.snapshot.exchange_time().get());
            for side in [update.snapshot.bids(), update.snapshot.asks()] {
                mix(side.len() as u64);
                for level in side {
                    mix(level.price.atoms());
                    mix(level.quantity.atoms());
                    mix(u64::from(level.order_count));
                }
            }
        }
        FeedEvent::GenerationEnded {
            generation,
            observed_at,
            reason,
        } => {
            mix(3);
            mix(generation.get());
            mix(observed_at.get());
            mix(reason_code(*reason).into());
        }
    }
    state
}

/// Wire code shared by the binary layouts. Zero stays unassigned.
pub const fn reason_code(reason: GenerationEndReason) -> u8 {
    match reason {
        GenerationEndReason::ConnectFailed => 1,
        GenerationEndReason::SubscribeFailed => 2,
        GenerationEndReason::TransportClosed => 3,
        GenerationEndReason::HeartbeatTimeout => 4,
        GenerationEndReason::Stale => 5,
        GenerationEndReason::InvalidInput => 6,
        GenerationEndReason::MarketOverflow => 7,
        GenerationEndReason::Shutdown => 8,
    }
}

pub fn reason_from_code(code: u8) -> Result<GenerationEndReason, DecodeError> {
    GenerationEndReason::ALL
        .into_iter()
        .find(|reason| reason_code(*reason) == code)
        .ok_or(DecodeError("unknown end reason"))
}
