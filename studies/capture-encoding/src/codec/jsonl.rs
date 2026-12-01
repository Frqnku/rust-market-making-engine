//! The baseline: the production JSON Lines v1 types and serializer.
//!
//! `encode` mirrors `CaptureWriter::append` and `write_line`; a test compares
//! its bytes with the production writer. `decode` performs the production
//! reader's `serde_json::from_slice::<Line<Vec<LevelRecord>>>`, then converts
//! to domain types.

use super::Codec;
use crate::legacy::{LevelRecord, Levels, Line};
use crate::model::{self, DecodeError, Decoded, Input, Kind, MAX_LEVELS};
use mm_domain::BookLevel;
use mm_engine::{FeedEvent, GenerationEndReason};

#[derive(Default)]
pub struct Jsonl;

pub fn line_of(input: Input<'_>) -> Line<Levels<'_>> {
    let record = match input {
        Input::Footer { last_record_seq } => return Line::Footer { last_record_seq },
        Input::Feed(record) => record,
    };
    let record_seq = record.record_seq.get();
    match &record.event {
        FeedEvent::GenerationStarted {
            generation,
            observed_at,
        } => Line::GenerationStarted {
            record_seq,
            generation: generation.get(),
            observed_mono_ns: observed_at.get(),
        },
        FeedEvent::Snapshot(update) => Line::Snapshot {
            record_seq,
            generation: update.generation.get(),
            observed_mono_ns: update.received_at.get(),
            instrument_id: update.snapshot.instrument().get(),
            source_time_unix_ms: update.snapshot.exchange_time().get(),
            sequence: update.sequence.get(),
            bids: Levels(update.snapshot.bids()),
            asks: Levels(update.snapshot.asks()),
        },
        FeedEvent::GenerationEnded {
            generation,
            observed_at,
            reason,
        } => Line::GenerationEnded {
            record_seq,
            generation: generation.get(),
            observed_mono_ns: observed_at.get(),
            reason: reason.as_str().into(),
        },
    }
}

fn copy_side(from: &[LevelRecord], to: &mut Vec<BookLevel>) -> Result<(), DecodeError> {
    if from.len() > MAX_LEVELS {
        return Err(DecodeError("depth budget exceeded"));
    }
    to.clear();
    for l in from {
        to.push(model::level(
            l.price_atoms,
            l.quantity_atoms,
            l.order_count,
        )?);
    }
    Ok(())
}

impl Codec for Jsonl {
    const NAME: &'static str = "jsonl";
    const ID: u16 = 0;
    const BORROWS: bool = false;

    fn encode(&mut self, input: Input<'_>, out: &mut Vec<u8>) -> Result<(), DecodeError> {
        serde_json::to_writer(&mut *out, &line_of(input))
            .map_err(|_| DecodeError("serialization failed"))?;
        out.push(b'\n');
        Ok(())
    }

    fn decode(&mut self, payload: &[u8], out: &mut Decoded) -> Result<(), DecodeError> {
        let line: Line<Vec<LevelRecord>> =
            serde_json::from_slice(payload).map_err(|_| DecodeError("invalid line"))?;
        match line {
            Line::Header(_) => return Err(DecodeError("unexpected header")),
            Line::GenerationStarted {
                record_seq,
                generation,
                observed_mono_ns,
            } => {
                out.kind = Kind::Started;
                out.record_seq = record_seq;
                out.generation = generation;
                out.observed_mono_ns = observed_mono_ns;
            }
            Line::Snapshot {
                record_seq,
                generation,
                observed_mono_ns,
                instrument_id,
                source_time_unix_ms,
                sequence,
                bids,
                asks,
            } => {
                out.kind = Kind::Snapshot;
                out.record_seq = record_seq;
                out.generation = generation;
                out.observed_mono_ns = observed_mono_ns;
                out.instrument_id = instrument_id;
                out.source_time_unix_ms = source_time_unix_ms;
                out.sequence = sequence;
                copy_side(&bids, &mut out.bids)?;
                copy_side(&asks, &mut out.asks)?;
            }
            Line::GenerationEnded {
                record_seq,
                generation,
                observed_mono_ns,
                reason,
            } => {
                out.kind = Kind::Ended;
                out.record_seq = record_seq;
                out.generation = generation;
                out.observed_mono_ns = observed_mono_ns;
                out.reason =
                    GenerationEndReason::parse(&reason).ok_or(DecodeError("unknown end reason"))?;
            }
            Line::Footer { last_record_seq } => {
                out.kind = Kind::Footer;
                out.record_seq = last_record_seq;
            }
        }
        Ok(())
    }
}
