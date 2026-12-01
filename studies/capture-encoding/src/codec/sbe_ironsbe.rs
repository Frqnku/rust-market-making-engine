//! SBE through IronSBE generated code.
//!
//! The adapter checks the header length before dispatch and rejects an unknown
//! raw end reason itself, because the generated `From<u8>` maps unknown values
//! to the first variant.

use super::Codec;
use crate::generated::ironsbe_v0 as sbe;
use crate::model::{self, DecodeError, Decoded, Input, Kind, MAX_LEVELS};
use ironsbe_core::buffer::ReadBuffer;
use ironsbe_core::decoder::SbeDecoder;
use mm_engine::FeedEvent;

const HEADER: usize = 8;
const FAILED: DecodeError = DecodeError("ironsbe rejected the message");

#[derive(Default)]
pub struct IronSbe;

/// The generated encoders write into a caller-sized slice.
fn reserve(out: &mut Vec<u8>, len: usize) -> &mut [u8] {
    let at = out.len();
    out.resize(at + len, 0);
    &mut out[at..]
}

/// Decodes the header and block, then requires the message to fill `payload`.
fn open<'a, D: SbeDecoder<'a>>(payload: &'a [u8]) -> Result<D, DecodeError> {
    let decoder = D::decode(payload).map_err(|_| FAILED)?;
    if decoder.encoded_length().map_err(|_| FAILED)? != payload.len() {
        return Err(DecodeError("length does not match"));
    }
    Ok(decoder)
}

fn template(payload: &[u8]) -> Result<u16, DecodeError> {
    if payload.len() < HEADER {
        return Err(DecodeError("truncated header"));
    }
    Ok(payload.get_u16_le(2))
}

impl Codec for IronSbe {
    const NAME: &'static str = "sbe-ironsbe";
    const ID: u16 = 4;
    const BORROWS: bool = true;

    fn encode(&mut self, input: Input<'_>, out: &mut Vec<u8>) -> Result<(), DecodeError> {
        let fail = |_| DecodeError("ironsbe encoding failed");
        let record = match input {
            Input::Footer { last_record_seq } => {
                let dst = reserve(out, HEADER + 8);
                let mut e = sbe::FooterEncoder::wrap(dst, 0).map_err(fail)?;
                e.set_last_record_seq(last_record_seq);
                return Ok(());
            }
            Input::Feed(record) => record,
        };
        let record_seq = record.record_seq.get();
        match &record.event {
            FeedEvent::GenerationStarted {
                generation,
                observed_at,
            } => {
                let dst = reserve(out, HEADER + 24);
                let mut e = sbe::GenerationStartedEncoder::wrap(dst, 0).map_err(fail)?;
                e.set_record_seq(record_seq)
                    .set_generation(generation.get())
                    .set_observed_mono_ns(observed_at.get());
            }
            FeedEvent::Snapshot(update) => {
                let (bids, asks) = (update.snapshot.bids(), update.snapshot.asks());
                if bids.len() > MAX_LEVELS || asks.len() > MAX_LEVELS {
                    return Err(DecodeError("depth budget exceeded"));
                }
                let len = HEADER + 44 + 8 + 20 * (bids.len() + asks.len());
                let dst = reserve(out, len);
                let mut e = sbe::SnapshotEncoder::wrap(dst, 0).map_err(fail)?;
                e.set_record_seq(record_seq)
                    .set_generation(update.generation.get())
                    .set_observed_mono_ns(update.received_at.get())
                    .set_source_time_unix_ms(update.snapshot.exchange_time().get())
                    .set_sequence(update.sequence.get())
                    .set_instrument_id(update.snapshot.instrument().get());
                {
                    let mut group = e.bids_count(bids.len() as u16).map_err(fail)?;
                    for l in bids {
                        let mut entry = group.next_entry().map_err(fail)?.ok_or(FAILED)?;
                        entry
                            .set_price_atoms(l.price.atoms())
                            .set_quantity_atoms(l.quantity.atoms())
                            .set_order_count(l.order_count);
                    }
                }
                {
                    let mut group = e.asks_count(asks.len() as u16).map_err(fail)?;
                    for l in asks {
                        let mut entry = group.next_entry().map_err(fail)?.ok_or(FAILED)?;
                        entry
                            .set_price_atoms(l.price.atoms())
                            .set_quantity_atoms(l.quantity.atoms())
                            .set_order_count(l.order_count);
                    }
                }
                if e.finish().map_err(fail)? != len {
                    return Err(DecodeError("unexpected encoded length"));
                }
            }
            FeedEvent::GenerationEnded {
                generation,
                observed_at,
                reason,
            } => {
                let dst = reserve(out, HEADER + 25);
                let mut e = sbe::GenerationEndedEncoder::wrap(dst, 0).map_err(fail)?;
                e.set_record_seq(record_seq)
                    .set_generation(generation.get())
                    .set_observed_mono_ns(observed_at.get())
                    .set_reason(sbe::EndReason::from(model::reason_code(*reason)));
            }
        }
        Ok(())
    }

    fn decode(&mut self, payload: &[u8], out: &mut Decoded) -> Result<(), DecodeError> {
        match template(payload)? {
            sbe::SnapshotDecoder::TEMPLATE_ID => {
                let m: sbe::SnapshotDecoder<'_> = open(payload)?;
                out.kind = Kind::Snapshot;
                out.record_seq = m.record_seq();
                out.generation = m.generation();
                out.observed_mono_ns = m.observed_mono_ns();
                out.source_time_unix_ms = m.source_time_unix_ms();
                out.sequence = m.sequence();
                out.instrument_id = m.instrument_id();
                let bids = m.bids().map_err(|_| FAILED)?;
                let asks = m.asks().map_err(|_| FAILED)?;
                if bids.len() > MAX_LEVELS || asks.len() > MAX_LEVELS {
                    return Err(DecodeError("depth budget exceeded"));
                }
                out.bids.clear();
                for entry in bids {
                    let l = entry.map_err(|_| FAILED)?;
                    out.bids.push(model::level(
                        l.price_atoms(),
                        l.quantity_atoms(),
                        l.order_count(),
                    )?);
                }
                out.asks.clear();
                for entry in asks {
                    let l = entry.map_err(|_| FAILED)?;
                    out.asks.push(model::level(
                        l.price_atoms(),
                        l.quantity_atoms(),
                        l.order_count(),
                    )?);
                }
            }
            sbe::GenerationStartedDecoder::TEMPLATE_ID => {
                let m: sbe::GenerationStartedDecoder<'_> = open(payload)?;
                out.kind = Kind::Started;
                out.record_seq = m.record_seq();
                out.generation = m.generation();
                out.observed_mono_ns = m.observed_mono_ns();
            }
            sbe::GenerationEndedDecoder::TEMPLATE_ID => {
                let m: sbe::GenerationEndedDecoder<'_> = open(payload)?;
                out.kind = Kind::Ended;
                out.record_seq = m.record_seq();
                out.generation = m.generation();
                out.observed_mono_ns = m.observed_mono_ns();
                // Header and block were validated, so offset 32 is in bounds.
                out.reason = model::reason_from_code(payload[HEADER + 24])?;
            }
            sbe::FooterDecoder::TEMPLATE_ID => {
                let m: sbe::FooterDecoder<'_> = open(payload)?;
                out.kind = Kind::Footer;
                out.record_seq = m.last_record_seq();
            }
            _ => return Err(DecodeError("unknown template")),
        }
        Ok(())
    }

    fn fold(&mut self, payload: &[u8]) -> Result<u64, DecodeError> {
        if template(payload)? != sbe::SnapshotDecoder::TEMPLATE_ID {
            return Err(DecodeError("not a snapshot"));
        }
        let m: sbe::SnapshotDecoder<'_> = open(payload)?;
        let mut sum = m
            .record_seq()
            .wrapping_add(m.generation())
            .wrapping_add(m.observed_mono_ns())
            .wrapping_add(m.source_time_unix_ms())
            .wrapping_add(m.sequence())
            .wrapping_add(m.instrument_id().into());
        for entry in m.bids().map_err(|_| FAILED)? {
            let l = entry.map_err(|_| FAILED)?;
            sum = sum
                .wrapping_add(l.price_atoms())
                .wrapping_add(l.quantity_atoms())
                .wrapping_add(l.order_count().into());
        }
        for entry in m.asks().map_err(|_| FAILED)? {
            let l = entry.map_err(|_| FAILED)?;
            sum = sum
                .wrapping_add(l.price_atoms())
                .wrapping_add(l.quantity_atoms())
                .wrapping_add(l.order_count().into());
        }
        Ok(sum)
    }
}
