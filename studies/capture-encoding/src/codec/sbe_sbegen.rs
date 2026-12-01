//! SBE through `sbe_gen` generated code (`zerocopy` views).
//!
//! The adapter adds checks the generated code does not make: schema identity,
//! the number of group entries actually yielded (its iterators stop early on
//! truncated input) and trailing bytes.

use super::Codec;
use crate::generated::sbe_gen_v0 as sbe;
use crate::model::{self, DecodeError, Decoded, Input, Kind, MAX_LEVELS};
use mm_domain::BookLevel;
use mm_engine::FeedEvent;
use sbe::message_header::MessageHeader;
use sbe::snapshot::{parse_asks, parse_bids};
use sbe::types::{EndReason, u32le, u64le};

const HEADER: usize = 8;
const FAILED: DecodeError = DecodeError("sbe_gen rejected the message");
const SHORT: DecodeError = DecodeError("truncated group");

#[derive(Default)]
pub struct SbeGen;

fn header(template: u16, block: u16, schema: u16, version: u16) -> MessageHeader {
    MessageHeader {
        block_length: block.into(),
        template_id: template.into(),
        schema_id: schema.into(),
        version: version.into(),
    }
}

/// Grows `out` to hold exactly `len` more bytes and returns them.
fn reserve(out: &mut Vec<u8>, len: usize) -> &mut [u8] {
    let at = out.len();
    out.resize(at + len, 0);
    &mut out[at..]
}

macro_rules! header_of {
    ($message:ty) => {
        header(
            <$message>::TEMPLATE_ID,
            <$message>::BLOCK_LENGTH,
            <$message>::SCHEMA_ID,
            <$message>::SCHEMA_VERSION,
        )
    };
}

impl Codec for SbeGen {
    const NAME: &'static str = "sbe-sbe_gen";
    const ID: u16 = 3;
    const BORROWS: bool = true;

    fn encode(&mut self, input: Input<'_>, out: &mut Vec<u8>) -> Result<(), DecodeError> {
        use sbe::{Footer, GenerationEnded, GenerationStarted, Snapshot};
        let written = match input {
            Input::Footer { last_record_seq } => {
                let h = header_of!(Footer);
                let dst = reserve(out, HEADER + usize::from(Footer::BLOCK_LENGTH));
                Footer::encode_with_header_into(dst, h, |e| {
                    e.last_record_seq(u64le::new(last_record_seq));
                    Ok(())
                })
                .map_err(|_| FAILED)
            }
            Input::Feed(record) => {
                let record_seq = u64le::new(record.record_seq.get());
                match &record.event {
                    FeedEvent::GenerationStarted {
                        generation,
                        observed_at,
                    } => {
                        let h = header_of!(GenerationStarted);
                        let dst =
                            reserve(out, HEADER + usize::from(GenerationStarted::BLOCK_LENGTH));
                        GenerationStarted::encode_with_header_into(dst, h, |e| {
                            e.record_seq(record_seq)
                                .generation(u64le::new(generation.get()))
                                .observed_mono_ns(u64le::new(observed_at.get()));
                            Ok(())
                        })
                        .map_err(|_| FAILED)
                    }
                    FeedEvent::Snapshot(update) => {
                        let (bids, asks) = (update.snapshot.bids(), update.snapshot.asks());
                        let len = HEADER
                            + usize::from(Snapshot::BLOCK_LENGTH)
                            + 8
                            + 20 * (bids.len() + asks.len());
                        let h = header_of!(Snapshot);
                        let dst = reserve(out, len);
                        Snapshot::encode_with_header_into(dst, h, |e| {
                            e.record_seq(record_seq)
                                .generation(u64le::new(update.generation.get()))
                                .observed_mono_ns(u64le::new(update.received_at.get()))
                                .source_time_unix_ms(u64le::new(
                                    update.snapshot.exchange_time().get(),
                                ))
                                .sequence(u64le::new(update.sequence.get()))
                                .instrument_id(u32le::new(update.snapshot.instrument().get()));
                            e.bids(|group| {
                                for l in bids {
                                    group.entry(|entry| {
                                        entry
                                            .price_atoms(u64le::new(l.price.atoms()))
                                            .quantity_atoms(u64le::new(l.quantity.atoms()))
                                            .order_count(u32le::new(l.order_count));
                                        Ok(())
                                    })?;
                                }
                                Ok(())
                            })?;
                            e.asks(|group| {
                                for l in asks {
                                    group.entry(|entry| {
                                        entry
                                            .price_atoms(u64le::new(l.price.atoms()))
                                            .quantity_atoms(u64le::new(l.quantity.atoms()))
                                            .order_count(u32le::new(l.order_count));
                                        Ok(())
                                    })?;
                                }
                                Ok(())
                            })?;
                            Ok(())
                        })
                        .map_err(|_| FAILED)
                    }
                    FeedEvent::GenerationEnded {
                        generation,
                        observed_at,
                        reason,
                    } => {
                        let h = header_of!(GenerationEnded);
                        let dst = reserve(out, HEADER + usize::from(GenerationEnded::BLOCK_LENGTH));
                        GenerationEnded::encode_with_header_into(dst, h, |e| {
                            e.record_seq(record_seq)
                                .generation(u64le::new(generation.get()))
                                .observed_mono_ns(u64le::new(observed_at.get()))
                                .reason(EndReason(model::reason_code(*reason)));
                            Ok(())
                        })
                        .map_err(|_| FAILED)
                    }
                }
            }
        };
        written.map(|_| ())
    }

    fn decode(&mut self, payload: &[u8], out: &mut Decoded) -> Result<(), DecodeError> {
        let (head, body) = MessageHeader::parse_prefix(payload).ok_or(FAILED)?;
        if head.schema_id.get() != sbe::Snapshot::SCHEMA_ID {
            return Err(DecodeError("another schema"));
        }
        match head.template_id.get() {
            sbe::Snapshot::TEMPLATE_ID => {
                let (view, rest) = sbe::snapshot::parse_with_header(body, head).ok_or(FAILED)?;
                out.kind = Kind::Snapshot;
                out.record_seq = view.record_seq_value().ok_or(FAILED)?;
                out.generation = view.generation_value().ok_or(FAILED)?;
                out.observed_mono_ns = view.observed_mono_ns_value().ok_or(FAILED)?;
                out.source_time_unix_ms = view.source_time_unix_ms_value().ok_or(FAILED)?;
                out.sequence = view.sequence_value().ok_or(FAILED)?;
                out.instrument_id = view.instrument_id_value().ok_or(FAILED)?;

                let bids = parse_bids(rest).ok_or(SHORT)?;
                let expected = bids.count();
                if expected > MAX_LEVELS {
                    return Err(DecodeError("depth budget exceeded"));
                }
                out.bids.clear();
                let mut iter = bids.iter();
                for entry in iter.by_ref() {
                    out.bids.push(level(
                        entry.price_atoms().map(|v| v.get()),
                        entry.quantity_atoms().map(|v| v.get()),
                        entry.order_count().map(|v| v.get()),
                    )?);
                }
                if out.bids.len() != expected {
                    return Err(SHORT);
                }

                let asks = parse_asks(iter.remainder()).ok_or(SHORT)?;
                let expected = asks.count();
                if expected > MAX_LEVELS {
                    return Err(DecodeError("depth budget exceeded"));
                }
                out.asks.clear();
                let mut iter = asks.iter();
                for entry in iter.by_ref() {
                    out.asks.push(level(
                        entry.price_atoms().map(|v| v.get()),
                        entry.quantity_atoms().map(|v| v.get()),
                        entry.order_count().map(|v| v.get()),
                    )?);
                }
                if out.asks.len() != expected || !iter.remainder().is_empty() {
                    return Err(SHORT);
                }
            }
            sbe::GenerationStarted::TEMPLATE_ID => {
                let (view, rest) =
                    sbe::generation_started::parse_with_header(body, head).ok_or(FAILED)?;
                trailing(rest)?;
                out.kind = Kind::Started;
                out.record_seq = view.record_seq_value().ok_or(FAILED)?;
                out.generation = view.generation_value().ok_or(FAILED)?;
                out.observed_mono_ns = view.observed_mono_ns_value().ok_or(FAILED)?;
            }
            sbe::GenerationEnded::TEMPLATE_ID => {
                let (view, rest) =
                    sbe::generation_ended::parse_with_header(body, head).ok_or(FAILED)?;
                trailing(rest)?;
                out.kind = Kind::Ended;
                out.record_seq = view.record_seq_value().ok_or(FAILED)?;
                out.generation = view.generation_value().ok_or(FAILED)?;
                out.observed_mono_ns = view.observed_mono_ns_value().ok_or(FAILED)?;
                out.reason = model::reason_from_code(view.reason_value().ok_or(FAILED)?.0)?;
            }
            sbe::Footer::TEMPLATE_ID => {
                let (view, rest) = sbe::footer::parse_with_header(body, head).ok_or(FAILED)?;
                trailing(rest)?;
                out.kind = Kind::Footer;
                out.record_seq = view.last_record_seq_value().ok_or(FAILED)?;
            }
            _ => return Err(DecodeError("unknown template")),
        }
        Ok(())
    }

    fn fold(&mut self, payload: &[u8]) -> Result<u64, DecodeError> {
        let (head, body) = MessageHeader::parse_prefix(payload).ok_or(FAILED)?;
        if head.schema_id.get() != sbe::Snapshot::SCHEMA_ID
            || head.template_id.get() != sbe::Snapshot::TEMPLATE_ID
        {
            return Err(DecodeError("not a snapshot"));
        }
        let (view, rest) = sbe::snapshot::parse_with_header(body, head).ok_or(FAILED)?;
        let mut sum = view
            .record_seq_value()
            .ok_or(FAILED)?
            .wrapping_add(view.generation_value().ok_or(FAILED)?)
            .wrapping_add(view.observed_mono_ns_value().ok_or(FAILED)?)
            .wrapping_add(view.source_time_unix_ms_value().ok_or(FAILED)?)
            .wrapping_add(view.sequence_value().ok_or(FAILED)?)
            .wrapping_add(view.instrument_id_value().ok_or(FAILED)?.into());
        macro_rules! side {
            ($group:expr) => {{
                let group = $group.ok_or(SHORT)?;
                let (expected, mut seen) = (group.count(), 0);
                let mut iter = group.iter();
                for entry in iter.by_ref() {
                    seen += 1;
                    sum = sum
                        .wrapping_add(entry.price_atoms().ok_or(SHORT)?.get())
                        .wrapping_add(entry.quantity_atoms().ok_or(SHORT)?.get())
                        .wrapping_add(entry.order_count().ok_or(SHORT)?.get().into());
                }
                if seen != expected {
                    return Err(SHORT);
                }
                iter.remainder()
            }};
        }
        let rest = side!(parse_bids(rest));
        let rest = side!(parse_asks(rest));
        trailing(rest)?;
        Ok(sum)
    }
}

fn trailing(rest: &[u8]) -> Result<(), DecodeError> {
    if rest.is_empty() {
        Ok(())
    } else {
        Err(DecodeError("trailing bytes"))
    }
}

#[inline]
fn level(
    price: Option<u64>,
    quantity: Option<u64>,
    count: Option<u32>,
) -> Result<BookLevel, DecodeError> {
    model::level(
        price.ok_or(SHORT)?,
        quantity.ok_or(SHORT)?,
        count.ok_or(SHORT)?,
    )
}
