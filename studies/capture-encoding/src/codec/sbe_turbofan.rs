//! SBE through `turbofan-sbe` generated code.

use super::Codec;
use crate::generated::turbofan_v0 as sbe;
use crate::model::{self, DecodeError, Decoded, Input, Kind, MAX_LEVELS};
use mm_domain::BookLevel;
use mm_engine::FeedEvent;

/// The generated encoder takes a slice of generated entry structs, so each side
/// is first copied into one of these reused buffers.
pub struct Turbofan {
    bids: Vec<sbe::SnapshotBids>,
    asks: Vec<sbe::SnapshotAsks>,
}

impl Default for Turbofan {
    fn default() -> Self {
        Self {
            bids: Vec::with_capacity(MAX_LEVELS),
            asks: Vec::with_capacity(MAX_LEVELS),
        }
    }
}

const FAILED: DecodeError = DecodeError("turbofan rejected the message");

fn message(payload: &[u8]) -> Result<sbe::Decoded<'_>, DecodeError> {
    let (message, len) = sbe::decode(payload).map_err(|_| FAILED)?;
    if len != payload.len() {
        return Err(DecodeError("trailing bytes"));
    }
    Ok(message)
}

impl Codec for Turbofan {
    const NAME: &'static str = "sbe-turbofan";
    const ID: u16 = 2;
    const BORROWS: bool = true;

    fn encode(&mut self, input: Input<'_>, out: &mut Vec<u8>) -> Result<(), DecodeError> {
        let encoded = match input {
            Input::Footer { last_record_seq } => sbe::Footer { last_record_seq }.encode_into(out),
            Input::Feed(record) => {
                let record_seq = record.record_seq.get();
                match &record.event {
                    FeedEvent::GenerationStarted {
                        generation,
                        observed_at,
                    } => sbe::GenerationStarted {
                        record_seq,
                        generation: generation.get(),
                        observed_mono_ns: observed_at.get(),
                    }
                    .encode_into(out),
                    FeedEvent::Snapshot(update) => {
                        self.bids.clear();
                        self.bids.extend(update.snapshot.bids().iter().map(|l| {
                            sbe::SnapshotBids {
                                price_atoms: l.price.atoms(),
                                quantity_atoms: l.quantity.atoms(),
                                order_count: l.order_count,
                            }
                        }));
                        self.asks.clear();
                        self.asks.extend(update.snapshot.asks().iter().map(|l| {
                            sbe::SnapshotAsks {
                                price_atoms: l.price.atoms(),
                                quantity_atoms: l.quantity.atoms(),
                                order_count: l.order_count,
                            }
                        }));
                        sbe::Snapshot {
                            record_seq,
                            generation: update.generation.get(),
                            observed_mono_ns: update.received_at.get(),
                            source_time_unix_ms: update.snapshot.exchange_time().get(),
                            sequence: update.sequence.get(),
                            instrument_id: update.snapshot.instrument().get(),
                            bids: &self.bids,
                            asks: &self.asks,
                        }
                        .encode_into(out)
                    }
                    FeedEvent::GenerationEnded {
                        generation,
                        observed_at,
                        reason,
                    } => sbe::GenerationEnded {
                        record_seq,
                        generation: generation.get(),
                        observed_mono_ns: observed_at.get(),
                        reason: sbe::EndReason::from_raw(model::reason_code(*reason)),
                    }
                    .encode_into(out),
                }
            }
        };
        encoded.map_err(|_| DecodeError("turbofan encoding failed"))
    }

    fn decode(&mut self, payload: &[u8], out: &mut Decoded) -> Result<(), DecodeError> {
        match message(payload)? {
            sbe::Decoded::Snapshot(m) => {
                out.kind = Kind::Snapshot;
                out.record_seq = m.record_seq();
                out.generation = m.generation();
                out.observed_mono_ns = m.observed_mono_ns();
                out.source_time_unix_ms = m.source_time_unix_ms();
                out.sequence = m.sequence();
                out.instrument_id = m.instrument_id();
                let (bids, asks) = (m.bids(), m.asks());
                if bids.len() > MAX_LEVELS || asks.len() > MAX_LEVELS {
                    return Err(DecodeError("depth budget exceeded"));
                }
                out.bids.clear();
                for l in bids {
                    out.bids
                        .push(level(l.price_atoms(), l.quantity_atoms(), l.order_count())?);
                }
                out.asks.clear();
                for l in asks {
                    out.asks
                        .push(level(l.price_atoms(), l.quantity_atoms(), l.order_count())?);
                }
            }
            sbe::Decoded::GenerationStarted(m) => {
                out.kind = Kind::Started;
                out.record_seq = m.record_seq();
                out.generation = m.generation();
                out.observed_mono_ns = m.observed_mono_ns();
            }
            sbe::Decoded::GenerationEnded(m) => {
                out.kind = Kind::Ended;
                out.record_seq = m.record_seq();
                out.generation = m.generation();
                out.observed_mono_ns = m.observed_mono_ns();
                out.reason = model::reason_from_code(m.reason().raw())?;
            }
            sbe::Decoded::Footer(m) => {
                out.kind = Kind::Footer;
                out.record_seq = m.last_record_seq();
            }
        }
        Ok(())
    }

    fn fold(&mut self, payload: &[u8]) -> Result<u64, DecodeError> {
        let sbe::Decoded::Snapshot(m) = message(payload)? else {
            return Err(DecodeError("not a snapshot"));
        };
        let mut sum = m
            .record_seq()
            .wrapping_add(m.generation())
            .wrapping_add(m.observed_mono_ns())
            .wrapping_add(m.source_time_unix_ms())
            .wrapping_add(m.sequence())
            .wrapping_add(m.instrument_id().into());
        for l in m.bids() {
            sum = sum
                .wrapping_add(l.price_atoms())
                .wrapping_add(l.quantity_atoms())
                .wrapping_add(l.order_count().into());
        }
        for l in m.asks() {
            sum = sum
                .wrapping_add(l.price_atoms())
                .wrapping_add(l.quantity_atoms())
                .wrapping_add(l.order_count().into());
        }
        Ok(sum)
    }
}

#[inline]
fn level(price: u64, quantity: u64, count: u32) -> Result<BookLevel, DecodeError> {
    model::level(price, quantity, count)
}
