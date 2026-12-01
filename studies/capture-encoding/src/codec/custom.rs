//! Fixed little-endian layout in safe Rust with no dependency.
//!
//! ```text
//! prefix   kind:u8  level_stride:u8  block_len:u16
//! started  record_seq:u64 generation:u64 observed_mono_ns:u64
//! snapshot record_seq:u64 generation:u64 observed_mono_ns:u64
//!          source_time_unix_ms:u64 sequence:u64 instrument_id:u32
//!          bid_count:u16 ask_count:u16
//!          then bid_count + ask_count levels of level_stride bytes:
//!          price_atoms:u64 quantity_atoms:u64 order_count:u32
//! ended    record_seq:u64 generation:u64 observed_mono_ns:u64 reason:u8
//! footer   last_record_seq:u64
//! ```
//!
//! `block_len` and `level_stride` let an older reader skip fields appended by a
//! newer writer, which is the mechanism SBE uses.

use super::Codec;
use crate::model::{self, DecodeError, Decoded, Input, Kind, MAX_LEVELS};
use mm_domain::BookLevel;
use mm_engine::FeedEvent;

pub const PREFIX: usize = 4;
pub const LEVEL: usize = 20;
const STARTED: usize = 24;
const SNAPSHOT: usize = 48;
const ENDED: usize = 25;
const FOOTER: usize = 8;

#[derive(Default)]
pub struct Custom;

const SHORT: DecodeError = DecodeError("truncated record");

#[inline]
fn array<const N: usize>(bytes: &[u8], at: usize) -> Result<[u8; N], DecodeError> {
    bytes
        .get(at..)
        .and_then(<[u8]>::first_chunk::<N>)
        .copied()
        .ok_or(SHORT)
}

#[inline]
fn u64_at(bytes: &[u8], at: usize) -> Result<u64, DecodeError> {
    array(bytes, at).map(u64::from_le_bytes)
}

#[inline]
fn u16_at(bytes: &[u8], at: usize) -> Result<u16, DecodeError> {
    array(bytes, at).map(u16::from_le_bytes)
}

/// A snapshot read where it lies: the fixed block and both level regions.
pub struct SnapshotView<'a> {
    block: &'a [u8; SNAPSHOT],
    pub bid_bytes: &'a [u8],
    pub ask_bytes: &'a [u8],
    stride: usize,
}

impl<'a> SnapshotView<'a> {
    pub fn parse(payload: &'a [u8]) -> Result<Self, DecodeError> {
        let (kind, stride, block_len) = prefix(payload)?;
        if kind != 2 {
            return Err(DecodeError("not a snapshot"));
        }
        let stride = usize::from(stride);
        if block_len < SNAPSHOT || stride < LEVEL {
            return Err(DecodeError("layout shorter than this version"));
        }
        let body = &payload[PREFIX..];
        let block = body.first_chunk::<SNAPSHOT>().ok_or(SHORT)?;
        let bids = usize::from(u16_at(block, 44)?);
        let asks = usize::from(u16_at(block, 46)?);
        if bids > MAX_LEVELS || asks > MAX_LEVELS {
            return Err(DecodeError("depth budget exceeded"));
        }
        let levels = body.get(block_len..).ok_or(SHORT)?;
        if levels.len() != (bids + asks) * stride {
            return Err(DecodeError("length does not match the level counts"));
        }
        let (bid_bytes, ask_bytes) = levels.split_at(bids * stride);
        Ok(Self {
            block,
            bid_bytes,
            ask_bytes,
            stride,
        })
    }

    #[inline]
    fn field(&self, at: usize) -> u64 {
        // The block is a fixed-size array, so the offsets are checked once.
        u64::from_le_bytes(*self.block[at..].first_chunk().expect("offset in block"))
    }

    pub fn record_seq(&self) -> u64 {
        self.field(0)
    }
    pub fn generation(&self) -> u64 {
        self.field(8)
    }
    pub fn observed_mono_ns(&self) -> u64 {
        self.field(16)
    }
    pub fn source_time_unix_ms(&self) -> u64 {
        self.field(24)
    }
    pub fn sequence(&self) -> u64 {
        self.field(32)
    }
    pub fn instrument_id(&self) -> u32 {
        u32::from_le_bytes(*self.block[40..].first_chunk().expect("offset in block"))
    }

    /// `(price_atoms, quantity_atoms, order_count)` read from `side`.
    pub fn levels(&self, side: &'a [u8]) -> impl ExactSizeIterator<Item = (u64, u64, u32)> + 'a {
        side.chunks_exact(self.stride).map(|chunk| {
            let c: &[u8; LEVEL] = chunk.first_chunk().expect("stride covers a level");
            (
                u64::from_le_bytes(*c[0..].first_chunk().expect("price")),
                u64::from_le_bytes(*c[8..].first_chunk().expect("quantity")),
                u32::from_le_bytes(*c[16..].first_chunk().expect("count")),
            )
        })
    }
}

#[inline]
fn prefix(payload: &[u8]) -> Result<(u8, u8, usize), DecodeError> {
    let [kind, stride, low, high] = array::<PREFIX>(payload, 0)?;
    Ok((kind, stride, usize::from(u16::from_le_bytes([low, high]))))
}

fn open(out: &mut Vec<u8>, kind: u8, stride: u8, block: usize) {
    out.extend_from_slice(&[kind, stride]);
    out.extend_from_slice(&(block as u16).to_le_bytes());
}

fn put_side(chunks: &mut [u8], levels: &[BookLevel]) {
    for (chunk, level) in chunks.chunks_exact_mut(LEVEL).zip(levels) {
        chunk[0..8].copy_from_slice(&level.price.atoms().to_le_bytes());
        chunk[8..16].copy_from_slice(&level.quantity.atoms().to_le_bytes());
        chunk[16..20].copy_from_slice(&level.order_count.to_le_bytes());
    }
}

impl Codec for Custom {
    const NAME: &'static str = "custom";
    const ID: u16 = 1;
    const BORROWS: bool = true;

    fn encode(&mut self, input: Input<'_>, out: &mut Vec<u8>) -> Result<(), DecodeError> {
        let record = match input {
            Input::Footer { last_record_seq } => {
                open(out, 4, 0, FOOTER);
                out.extend_from_slice(&last_record_seq.to_le_bytes());
                return Ok(());
            }
            Input::Feed(record) => record,
        };
        let seq = record.record_seq.get();
        let put = |out: &mut Vec<u8>, values: &[u64]| {
            for value in values {
                out.extend_from_slice(&value.to_le_bytes());
            }
        };
        match &record.event {
            FeedEvent::GenerationStarted {
                generation,
                observed_at,
            } => {
                open(out, 1, 0, STARTED);
                put(out, &[seq, generation.get(), observed_at.get()]);
            }
            FeedEvent::Snapshot(update) => {
                let (bids, asks) = (&update.snapshot.bids(), &update.snapshot.asks());
                if bids.len() > MAX_LEVELS || asks.len() > MAX_LEVELS {
                    return Err(DecodeError("depth budget exceeded"));
                }
                open(out, 2, LEVEL as u8, SNAPSHOT);
                put(
                    out,
                    &[
                        seq,
                        update.generation.get(),
                        update.received_at.get(),
                        update.snapshot.exchange_time().get(),
                        update.sequence.get(),
                    ],
                );
                out.extend_from_slice(&update.snapshot.instrument().get().to_le_bytes());
                out.extend_from_slice(&(bids.len() as u16).to_le_bytes());
                out.extend_from_slice(&(asks.len() as u16).to_le_bytes());
                let at = out.len();
                out.resize(at + (bids.len() + asks.len()) * LEVEL, 0);
                let (bid_out, ask_out) = out[at..].split_at_mut(bids.len() * LEVEL);
                put_side(bid_out, bids);
                put_side(ask_out, asks);
            }
            FeedEvent::GenerationEnded {
                generation,
                observed_at,
                reason,
            } => {
                open(out, 3, 0, ENDED);
                put(out, &[seq, generation.get(), observed_at.get()]);
                out.push(model::reason_code(*reason));
            }
        }
        Ok(())
    }

    fn decode(&mut self, payload: &[u8], out: &mut Decoded) -> Result<(), DecodeError> {
        let (kind, _, block_len) = prefix(payload)?;
        if kind == 2 {
            let view = SnapshotView::parse(payload)?;
            out.kind = Kind::Snapshot;
            out.record_seq = view.record_seq();
            out.generation = view.generation();
            out.observed_mono_ns = view.observed_mono_ns();
            out.source_time_unix_ms = view.source_time_unix_ms();
            out.sequence = view.sequence();
            out.instrument_id = view.instrument_id();
            for (bytes, side) in [
                (view.bid_bytes, &mut out.bids),
                (view.ask_bytes, &mut out.asks),
            ] {
                side.clear();
                for (price, quantity, count) in view.levels(bytes) {
                    side.push(model::level(price, quantity, count)?);
                }
            }
            return Ok(());
        }
        let (kind, needed) = match kind {
            1 => (Kind::Started, STARTED),
            3 => (Kind::Ended, ENDED),
            4 => (Kind::Footer, FOOTER),
            _ => return Err(DecodeError("unknown record kind")),
        };
        let body = &payload[PREFIX..];
        if block_len < needed || body.len() != block_len {
            return Err(DecodeError("length does not match the block"));
        }
        out.kind = kind;
        out.record_seq = u64_at(body, 0)?;
        if kind != Kind::Footer {
            out.generation = u64_at(body, 8)?;
            out.observed_mono_ns = u64_at(body, 16)?;
        }
        if kind == Kind::Ended {
            out.reason = model::reason_from_code(body[24])?;
        }
        Ok(())
    }

    fn fold(&mut self, payload: &[u8]) -> Result<u64, DecodeError> {
        let view = SnapshotView::parse(payload)?;
        let mut sum = view
            .record_seq()
            .wrapping_add(view.generation())
            .wrapping_add(view.observed_mono_ns())
            .wrapping_add(view.source_time_unix_ms())
            .wrapping_add(view.sequence())
            .wrapping_add(view.instrument_id().into());
        for side in [view.bid_bytes, view.ask_bytes] {
            for (price, quantity, count) in view.levels(side) {
                sum = sum
                    .wrapping_add(price)
                    .wrapping_add(quantity)
                    .wrapping_add(count.into());
            }
        }
        Ok(sum)
    }
}
