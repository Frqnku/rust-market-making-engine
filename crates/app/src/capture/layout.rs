//! Fixed little-endian layout of record payloads (codec 1, schema version 2).
//!
//! ```text
//! prefix    kind:u8  level_stride:u8  block_len:u16
//! started   record_seq:u64  generation:u64  observed_mono_ns:u64
//! snapshot  record_seq:u64  generation:u64  observed_mono_ns:u64
//!           source_time_unix_ms:u64  sequence:u64  instrument_id:u32
//!           bid_count:u16  ask_count:u16
//!           then bid_count + ask_count levels of level_stride bytes:
//!           price_atoms:u64  quantity_atoms:u64  order_count:u32
//! ended     record_seq:u64  generation:u64  observed_mono_ns:u64  reason:u8
//! footer    last_record_seq:u64
//! ```
//!
//! `block_len` is the length of the fixed block after the prefix and
//! `level_stride` the length of one level. A later revision may append fields
//! at the end of a block or a level and announce them there: this reader skips
//! bytes it does not know. A block or level shorter than this version defines
//! is rejected. Every field is written with `to_le_bytes` and read with
//! `from_le_bytes`; no Rust value is serialized through its memory.

use super::container::OversizePayload;
pub use mm_domain::BookSide;
use mm_domain::{
    BookLevel, InstrumentId, MAX_BOOK_DEPTH, Price, Quantity, UnixMillis, ValidatedBookSnapshot,
};
use mm_engine::{FeedEvent, FeedRecord, GenerationEndReason, MarketDataUpdate, MonotonicNanos};
use std::fmt;
use std::num::NonZeroU64;
use std::sync::Arc;

pub const PREFIX_LEN: usize = 4;
pub const LEVEL_LEN: usize = 20;

pub const KIND_GENERATION_STARTED: u8 = 1;
pub const KIND_SNAPSHOT: u8 = 2;
pub const KIND_GENERATION_ENDED: u8 = 3;
pub const KIND_FOOTER: u8 = 4;

pub const STARTED_BLOCK_LEN: u16 = 24;
pub const SNAPSHOT_BLOCK_LEN: u16 = 48;
pub const ENDED_BLOCK_LEN: u16 = 25;
pub const FOOTER_BLOCK_LEN: u16 = 8;

/// Offsets inside the fixed blocks.
const RECORD_SEQ_AT: usize = 0;
const GENERATION_AT: usize = 8;
const OBSERVED_AT: usize = 16;
const SOURCE_TIME_AT: usize = 24;
const SEQUENCE_AT: usize = 32;
const INSTRUMENT_AT: usize = 40;
const BID_COUNT_AT: usize = 44;
const ASK_COUNT_AT: usize = 46;
const REASON_AT: usize = 24;
/// Offsets inside a level.
const PRICE_AT: usize = 0;
const QUANTITY_AT: usize = 8;
const ORDER_COUNT_AT: usize = 16;

/// Persistent code of each end reason. Zero is never assigned.
pub const fn end_reason_code(reason: GenerationEndReason) -> u8 {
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

pub fn end_reason_from_code(code: u8) -> Option<GenerationEndReason> {
    GenerationEndReason::ALL
        .into_iter()
        .find(|reason| end_reason_code(*reason) == code)
}

/// The per-side limit a codec call enforces: the header's `max_depth`, never
/// above the shared [`MAX_BOOK_DEPTH`].
const fn depth_limit(max_depth: usize) -> usize {
    if max_depth < MAX_BOOK_DEPTH {
        max_depth
    } else {
        MAX_BOOK_DEPTH
    }
}

/// A decoded snapshot. The sides borrow buffers the caller reuses.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SnapshotRecord<'a> {
    pub record_seq: u64,
    pub generation: u64,
    /// Local receipt time of the message.
    pub observed_mono_ns: u64,
    pub source_time_unix_ms: u64,
    /// Local snapshot sequence. It proves nothing about venue continuity.
    pub sequence: u64,
    pub instrument_id: u32,
    pub bids: &'a [BookLevel],
    pub asks: &'a [BookLevel],
}

/// One decoded record after the header.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Record<'a> {
    GenerationStarted {
        record_seq: u64,
        generation: u64,
        observed_mono_ns: u64,
    },
    Snapshot(SnapshotRecord<'a>),
    GenerationEnded {
        record_seq: u64,
        generation: u64,
        observed_mono_ns: u64,
        reason: GenerationEndReason,
    },
    Footer {
        last_record_seq: u64,
    },
}

impl Record<'_> {
    pub const fn kind_name(&self) -> &'static str {
        match self {
            Self::GenerationStarted { .. } => "generation_started",
            Self::Snapshot(_) => "snapshot",
            Self::GenerationEnded { .. } => "generation_ended",
            Self::Footer { .. } => "footer",
        }
    }

    /// The owned engine event a replay driver applies: the shape the live
    /// source publishes, one shared update and one vector per nonempty side.
    /// `None` for the footer, for zero identifiers and for a book that breaks
    /// the domain invariant, none of which a qualified capture holds.
    pub fn to_feed_record(&self) -> Option<FeedRecord> {
        let (record_seq, event) = match *self {
            Self::GenerationStarted {
                record_seq,
                generation,
                observed_mono_ns,
            } => (
                record_seq,
                FeedEvent::GenerationStarted {
                    generation: NonZeroU64::new(generation)?,
                    observed_at: MonotonicNanos::new(observed_mono_ns),
                },
            ),
            Self::Snapshot(snapshot) => (
                snapshot.record_seq,
                FeedEvent::Snapshot(Arc::new(MarketDataUpdate {
                    generation: NonZeroU64::new(snapshot.generation)?,
                    sequence: NonZeroU64::new(snapshot.sequence)?,
                    received_at: MonotonicNanos::new(snapshot.observed_mono_ns),
                    snapshot: ValidatedBookSnapshot::from_slices(
                        InstrumentId::new(snapshot.instrument_id)?,
                        UnixMillis::new(snapshot.source_time_unix_ms),
                        snapshot.bids,
                        snapshot.asks,
                    )
                    .ok()?,
                })),
            ),
            Self::GenerationEnded {
                record_seq,
                generation,
                observed_mono_ns,
                reason,
            } => (
                record_seq,
                FeedEvent::GenerationEnded {
                    generation: NonZeroU64::new(generation)?,
                    observed_at: MonotonicNanos::new(observed_mono_ns),
                    reason,
                },
            ),
            Self::Footer { .. } => return None,
        };
        Some(FeedRecord {
            record_seq: NonZeroU64::new(record_seq)?,
            event,
        })
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EncodeError {
    /// A side holds more levels than the header `max_depth` or the shared
    /// book depth allows. `max_depth` is the limit that applied.
    Depth {
        side: BookSide,
        count: usize,
        max_depth: usize,
    },
    Oversize(usize),
}

impl fmt::Display for EncodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Depth {
                side,
                count,
                max_depth,
            } => write!(
                f,
                "{} hold {count} levels, above the limit of {max_depth}",
                side.as_str()
            ),
            Self::Oversize(length) => OversizePayload(*length).fmt(f),
        }
    }
}

impl std::error::Error for EncodeError {}

impl From<OversizePayload> for EncodeError {
    fn from(error: OversizePayload) -> Self {
        Self::Oversize(error.0)
    }
}

fn put_prefix(out: &mut Vec<u8>, kind: u8, level_stride: u8, block_len: u16) {
    out.push(kind);
    out.push(level_stride);
    out.extend_from_slice(&block_len.to_le_bytes());
}

fn put_u64(out: &mut Vec<u8>, value: u64) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn level_count(side: BookSide, levels: &[BookLevel], max_depth: usize) -> Result<u16, EncodeError> {
    let limit = depth_limit(max_depth);
    let error = EncodeError::Depth {
        side,
        count: levels.len(),
        max_depth: limit,
    };
    if levels.len() > limit {
        return Err(error);
    }
    u16::try_from(levels.len()).map_err(|_| error)
}

/// Appends the payload of one feed record. Nothing is appended on error.
/// A side above `max_depth`, or above [`MAX_BOOK_DEPTH`] whatever
/// `max_depth` says, is refused. Performs no allocation when `out` has the
/// capacity.
pub fn encode_feed_record(
    record: &FeedRecord,
    max_depth: usize,
    out: &mut Vec<u8>,
) -> Result<(), EncodeError> {
    let record_seq = record.record_seq.get();
    match &record.event {
        FeedEvent::GenerationStarted {
            generation,
            observed_at,
        } => {
            put_prefix(out, KIND_GENERATION_STARTED, 0, STARTED_BLOCK_LEN);
            put_u64(out, record_seq);
            put_u64(out, generation.get());
            put_u64(out, observed_at.get());
        }
        FeedEvent::Snapshot(update) => {
            let snapshot = &update.snapshot;
            let (bids, asks) = (snapshot.bids(), snapshot.asks());
            let bid_count = level_count(BookSide::Bids, bids, max_depth)?;
            let ask_count = level_count(BookSide::Asks, asks, max_depth)?;
            out.reserve(
                PREFIX_LEN
                    + usize::from(SNAPSHOT_BLOCK_LEN)
                    + (bids.len() + asks.len()) * LEVEL_LEN,
            );
            put_prefix(out, KIND_SNAPSHOT, LEVEL_LEN as u8, SNAPSHOT_BLOCK_LEN);
            put_u64(out, record_seq);
            put_u64(out, update.generation.get());
            put_u64(out, update.received_at.get());
            put_u64(out, snapshot.exchange_time().get());
            put_u64(out, update.sequence.get());
            out.extend_from_slice(&snapshot.instrument().get().to_le_bytes());
            out.extend_from_slice(&bid_count.to_le_bytes());
            out.extend_from_slice(&ask_count.to_le_bytes());
            for level in bids.iter().chain(asks) {
                put_u64(out, level.price.atoms());
                put_u64(out, level.quantity.atoms());
                out.extend_from_slice(&level.order_count.to_le_bytes());
            }
        }
        FeedEvent::GenerationEnded {
            generation,
            observed_at,
            reason,
        } => {
            put_prefix(out, KIND_GENERATION_ENDED, 0, ENDED_BLOCK_LEN);
            put_u64(out, record_seq);
            put_u64(out, generation.get());
            put_u64(out, observed_at.get());
            out.push(end_reason_code(*reason));
        }
    }
    Ok(())
}

/// Appends the payload of the footer.
pub fn encode_footer(last_record_seq: u64, out: &mut Vec<u8>) {
    put_prefix(out, KIND_FOOTER, 0, FOOTER_BLOCK_LEN);
    put_u64(out, last_record_seq);
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DecodeError {
    /// Shorter than the record prefix.
    Truncated(usize),
    UnknownKind(u8),
    /// The block is shorter than this version defines.
    BlockLen {
        kind: u8,
        block_len: u16,
    },
    /// Records without levels declare a stride of zero. A snapshot level is
    /// at least 20 bytes.
    LevelStride {
        kind: u8,
        level_stride: u8,
    },
    /// The payload length differs from what its prefix and counts declare.
    Length {
        expected: usize,
        found: usize,
    },
    Depth {
        side: BookSide,
        count: u16,
        max_depth: usize,
    },
    /// A level with a zero price, quantity or order count.
    Level {
        side: BookSide,
        index: usize,
        field: &'static str,
    },
    UnknownEndReason(u8),
}

impl fmt::Display for DecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Truncated(length) => write!(f, "payload of {length} bytes has no prefix"),
            Self::UnknownKind(kind) => write!(f, "unknown record kind {kind}"),
            Self::BlockLen { kind, block_len } => {
                write!(f, "kind {kind} block of {block_len} bytes is too short")
            }
            Self::LevelStride { kind, level_stride } => {
                write!(f, "kind {kind} has an invalid level stride {level_stride}")
            }
            Self::Length { expected, found } => {
                write!(
                    f,
                    "payload holds {found} bytes, its layout declares {expected}"
                )
            }
            Self::Depth {
                side,
                count,
                max_depth,
            } => write!(
                f,
                "{} hold {count} levels, above the limit of {max_depth}",
                side.as_str()
            ),
            Self::Level { side, index, field } => {
                write!(f, "{} level {index} has a zero {field}", side.as_str())
            }
            Self::UnknownEndReason(code) => write!(f, "unknown end reason code {code}"),
        }
    }
}

impl std::error::Error for DecodeError {}

fn u64_at(bytes: &[u8], at: usize) -> Option<u64> {
    bytes
        .get(at..)?
        .first_chunk::<8>()
        .map(|word| u64::from_le_bytes(*word))
}

fn u32_at(bytes: &[u8], at: usize) -> Option<u32> {
    bytes
        .get(at..)?
        .first_chunk::<4>()
        .map(|word| u32::from_le_bytes(*word))
}

fn u16_at(bytes: &[u8], at: usize) -> Option<u16> {
    bytes
        .get(at..)?
        .first_chunk::<2>()
        .map(|word| u16::from_le_bytes(*word))
}

/// Minimum block length and whether the kind carries levels.
fn layout(kind: u8) -> Result<(u16, bool), DecodeError> {
    match kind {
        KIND_GENERATION_STARTED => Ok((STARTED_BLOCK_LEN, false)),
        KIND_SNAPSHOT => Ok((SNAPSHOT_BLOCK_LEN, true)),
        KIND_GENERATION_ENDED => Ok((ENDED_BLOCK_LEN, false)),
        KIND_FOOTER => Ok((FOOTER_BLOCK_LEN, false)),
        other => Err(DecodeError::UnknownKind(other)),
    }
}

fn decode_side(
    side: BookSide,
    bytes: &[u8],
    stride: usize,
    out: &mut Vec<BookLevel>,
) -> Result<(), DecodeError> {
    out.clear();
    for (index, level) in bytes.chunks_exact(stride).enumerate() {
        let invalid = |field| DecodeError::Level { side, index, field };
        let length = DecodeError::Length {
            expected: LEVEL_LEN,
            found: level.len(),
        };
        let price = u64_at(level, PRICE_AT).ok_or(length)?;
        let quantity = u64_at(level, QUANTITY_AT).ok_or(length)?;
        let order_count = u32_at(level, ORDER_COUNT_AT).ok_or(length)?;
        let price = Price::from_atoms(price).ok_or(invalid("price"))?;
        if quantity == 0 {
            return Err(invalid("quantity"));
        }
        if order_count == 0 {
            return Err(invalid("order count"));
        }
        out.push(BookLevel {
            price,
            quantity: Quantity::from_atoms(quantity),
            order_count,
        });
    }
    Ok(())
}

/// Decodes one record payload. Snapshot sides are written to `bids` and
/// `asks`, which keep their capacity: with `max_depth` reserved in each, the
/// decoder does not allocate. Lengths and counts are checked before any level
/// is read: a side above `max_depth`, or above [`MAX_BOOK_DEPTH`] whatever
/// `max_depth` says, is refused. Every level must have a nonzero price,
/// quantity and order count.
pub fn decode_record<'a>(
    payload: &[u8],
    max_depth: usize,
    bids: &'a mut Vec<BookLevel>,
    asks: &'a mut Vec<BookLevel>,
) -> Result<Record<'a>, DecodeError> {
    let [kind, level_stride, low, high] = *payload
        .first_chunk::<PREFIX_LEN>()
        .ok_or(DecodeError::Truncated(payload.len()))?;
    let block_len = u16::from_le_bytes([low, high]);
    let (minimum, has_levels) = layout(kind)?;
    if block_len < minimum {
        return Err(DecodeError::BlockLen { kind, block_len });
    }
    let stride_valid = if has_levels {
        usize::from(level_stride) >= LEVEL_LEN
    } else {
        level_stride == 0
    };
    if !stride_valid {
        return Err(DecodeError::LevelStride { kind, level_stride });
    }
    let body = &payload[PREFIX_LEN..];
    let block_end = usize::from(block_len);
    let short = DecodeError::Length {
        expected: PREFIX_LEN + block_end,
        found: payload.len(),
    };
    let block = body.get(..block_end).ok_or(short)?;
    let field = |at| u64_at(block, at).ok_or(short);
    if !has_levels {
        if body.len() != block_end {
            return Err(short);
        }
        return match kind {
            KIND_GENERATION_STARTED => Ok(Record::GenerationStarted {
                record_seq: field(RECORD_SEQ_AT)?,
                generation: field(GENERATION_AT)?,
                observed_mono_ns: field(OBSERVED_AT)?,
            }),
            KIND_GENERATION_ENDED => {
                let code = *block.get(REASON_AT).ok_or(short)?;
                Ok(Record::GenerationEnded {
                    record_seq: field(RECORD_SEQ_AT)?,
                    generation: field(GENERATION_AT)?,
                    observed_mono_ns: field(OBSERVED_AT)?,
                    reason: end_reason_from_code(code)
                        .ok_or(DecodeError::UnknownEndReason(code))?,
                })
            }
            _ => Ok(Record::Footer {
                last_record_seq: field(RECORD_SEQ_AT)?,
            }),
        };
    }

    let bid_count = u16_at(block, BID_COUNT_AT).ok_or(short)?;
    let ask_count = u16_at(block, ASK_COUNT_AT).ok_or(short)?;
    let limit = depth_limit(max_depth);
    for (side, count) in [(BookSide::Bids, bid_count), (BookSide::Asks, ask_count)] {
        if usize::from(count) > limit {
            return Err(DecodeError::Depth {
                side,
                count,
                max_depth: limit,
            });
        }
    }
    let stride = usize::from(level_stride);
    // At most 2 * 64 levels of 255 bytes: no overflow, checked anyway.
    let bid_bytes = usize::from(bid_count).checked_mul(stride).ok_or(short)?;
    let level_bytes = usize::from(ask_count)
        .checked_mul(stride)
        .and_then(|ask_bytes| ask_bytes.checked_add(bid_bytes))
        .ok_or(short)?;
    let levels = &body[block_end..];
    if levels.len() != level_bytes {
        return Err(DecodeError::Length {
            expected: PREFIX_LEN + block_end + level_bytes,
            found: payload.len(),
        });
    }
    let (bid_levels, ask_levels) = levels.split_at(bid_bytes);
    decode_side(BookSide::Bids, bid_levels, stride, bids)?;
    decode_side(BookSide::Asks, ask_levels, stride, asks)?;
    Ok(Record::Snapshot(SnapshotRecord {
        record_seq: field(RECORD_SEQ_AT)?,
        generation: field(GENERATION_AT)?,
        observed_mono_ns: field(OBSERVED_AT)?,
        source_time_unix_ms: field(SOURCE_TIME_AT)?,
        sequence: field(SEQUENCE_AT)?,
        instrument_id: u32_at(block, INSTRUMENT_AT).ok_or(short)?,
        bids,
        asks,
    }))
}
