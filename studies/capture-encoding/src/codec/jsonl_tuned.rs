//! Same bytes as schema version 1, with the implementation costs of the
//! baseline removed. It separates what JSON costs from what the current code
//! costs.
//!
//! Encoding formats integers directly instead of going through `core::fmt`.
//! Decoding still uses `serde_json`, but borrows decimal strings and writes
//! levels into reused buffers, in one pass and without the buffering that an
//! internally tagged enum needs. Like the baseline, it ignores unknown fields.

use super::Codec;
use crate::model::{self, DecodeError, Decoded, Input, Kind, MAX_LEVELS};
use mm_domain::BookLevel;
use mm_engine::{FeedEvent, GenerationEndReason};
use serde::Deserializer;
use serde::de::{DeserializeSeed, Error, IgnoredAny, MapAccess, SeqAccess, Visitor};
use std::fmt;

#[derive(Default)]
pub struct JsonlTuned;

fn digits(out: &mut Vec<u8>, mut value: u64) {
    let mut buffer = [0_u8; 20];
    let mut at = buffer.len();
    loop {
        at -= 1;
        buffer[at] = b'0' + (value % 10) as u8;
        value /= 10;
        if value == 0 {
            break;
        }
    }
    out.extend_from_slice(&buffer[at..]);
}

/// `prefix` followed by a quoted decimal.
fn text(out: &mut Vec<u8>, prefix: &str, value: u64) {
    out.extend_from_slice(prefix.as_bytes());
    out.push(b'"');
    digits(out, value);
    out.push(b'"');
}

fn side(out: &mut Vec<u8>, prefix: &str, levels: &[BookLevel]) {
    out.extend_from_slice(prefix.as_bytes());
    out.push(b'[');
    for (index, level) in levels.iter().enumerate() {
        if index > 0 {
            out.push(b',');
        }
        text(out, "{\"price_atoms\":", level.price.atoms());
        text(out, ",\"quantity_atoms\":", level.quantity.atoms());
        out.extend_from_slice(b",\"order_count\":");
        digits(out, level.order_count.into());
        out.push(b'}');
    }
    out.push(b']');
}

struct DecimalText;

impl<'de> DeserializeSeed<'de> for DecimalText {
    type Value = u64;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<u64, D::Error> {
        deserializer.deserialize_str(self)
    }
}

impl Visitor<'_> for DecimalText {
    type Value = u64;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a u64 decimal string")
    }

    fn visit_str<E: Error>(self, text: &str) -> Result<u64, E> {
        let fail = || E::custom("expected a u64 decimal string");
        if text.is_empty() {
            return Err(fail());
        }
        text.bytes().try_fold(0_u64, |value, byte| {
            let digit = byte.wrapping_sub(b'0');
            if digit > 9 {
                return Err(fail());
            }
            value
                .checked_mul(10)
                .and_then(|v| v.checked_add(digit.into()))
                .ok_or_else(fail)
        })
    }
}

/// A map key borrowed or copied by `serde_json`, matched without allocating.
#[derive(Clone, Copy)]
enum Field {
    Kind,
    RecordSeq,
    Generation,
    Observed,
    Instrument,
    SourceTime,
    Sequence,
    Bids,
    Asks,
    Reason,
    LastRecordSeq,
    Price,
    Quantity,
    Count,
    Other,
}

struct Key;

impl<'de> DeserializeSeed<'de> for Key {
    type Value = Field;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Field, D::Error> {
        deserializer.deserialize_str(self)
    }
}

impl Visitor<'_> for Key {
    type Value = Field;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a field name")
    }

    fn visit_str<E: Error>(self, key: &str) -> Result<Field, E> {
        Ok(match key {
            "kind" => Field::Kind,
            "record_seq" => Field::RecordSeq,
            "generation" => Field::Generation,
            "observed_mono_ns" => Field::Observed,
            "instrument_id" => Field::Instrument,
            "source_time_unix_ms" => Field::SourceTime,
            "sequence" => Field::Sequence,
            "bids" => Field::Bids,
            "asks" => Field::Asks,
            "reason" => Field::Reason,
            "last_record_seq" => Field::LastRecordSeq,
            "price_atoms" => Field::Price,
            "quantity_atoms" => Field::Quantity,
            "order_count" => Field::Count,
            _ => Field::Other,
        })
    }
}

struct KindName;

impl<'de> DeserializeSeed<'de> for KindName {
    type Value = Kind;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Kind, D::Error> {
        deserializer.deserialize_str(self)
    }
}

impl Visitor<'_> for KindName {
    type Value = Kind;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a record kind")
    }

    fn visit_str<E: Error>(self, name: &str) -> Result<Kind, E> {
        match name {
            "generation_started" => Ok(Kind::Started),
            "snapshot" => Ok(Kind::Snapshot),
            "generation_ended" => Ok(Kind::Ended),
            "footer" => Ok(Kind::Footer),
            _ => Err(E::custom("unknown kind")),
        }
    }
}

struct Reason;

impl<'de> DeserializeSeed<'de> for Reason {
    type Value = GenerationEndReason;

    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<GenerationEndReason, D::Error> {
        d.deserialize_str(self)
    }
}

impl Visitor<'_> for Reason {
    type Value = GenerationEndReason;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("an end reason")
    }

    fn visit_str<E: Error>(self, name: &str) -> Result<GenerationEndReason, E> {
        GenerationEndReason::parse(name).ok_or_else(|| E::custom("unknown end reason"))
    }
}

fn set<T, E: Error>(slot: &mut Option<T>, value: T) -> Result<(), E> {
    if slot.replace(value).is_some() {
        return Err(E::custom("duplicate field"));
    }
    Ok(())
}

fn required<T, E: Error>(slot: Option<T>) -> Result<T, E> {
    slot.ok_or_else(|| E::custom("missing field"))
}

struct LevelSeed;

impl<'de> DeserializeSeed<'de> for LevelSeed {
    type Value = BookLevel;

    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<BookLevel, D::Error> {
        d.deserialize_map(self)
    }
}

impl<'de> Visitor<'de> for LevelSeed {
    type Value = BookLevel;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a level")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<BookLevel, A::Error> {
        let (mut price, mut quantity, mut count) = (None, None, None);
        while let Some(field) = map.next_key_seed(Key)? {
            match field {
                Field::Price => set(&mut price, map.next_value_seed(DecimalText)?)?,
                Field::Quantity => set(&mut quantity, map.next_value_seed(DecimalText)?)?,
                Field::Count => set(&mut count, map.next_value::<u32>()?)?,
                _ => {
                    map.next_value::<IgnoredAny>()?;
                }
            }
        }
        model::level(required(price)?, required(quantity)?, required(count)?)
            .map_err(A::Error::custom)
    }
}

struct SideSeed<'a>(&'a mut Vec<BookLevel>);

impl<'de> DeserializeSeed<'de> for SideSeed<'_> {
    type Value = ();

    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<(), D::Error> {
        d.deserialize_seq(self)
    }
}

impl<'de> Visitor<'de> for SideSeed<'_> {
    type Value = ();

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a side")
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<(), A::Error> {
        self.0.clear();
        while let Some(level) = seq.next_element_seed(LevelSeed)? {
            if self.0.len() == MAX_LEVELS {
                return Err(A::Error::custom("depth budget exceeded"));
            }
            self.0.push(level);
        }
        Ok(())
    }
}

struct RecordSeed<'a>(&'a mut Decoded);

impl<'de> Visitor<'de> for RecordSeed<'_> {
    type Value = ();

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a capture record")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
        let out = self.0;
        let (mut kind, mut record_seq, mut generation, mut observed) = (None, None, None, None);
        let (mut instrument, mut source_time, mut sequence) = (None, None, None);
        let (mut bids, mut asks, mut reason, mut last) = (None, None, None, None);
        while let Some(field) = map.next_key_seed(Key)? {
            match field {
                Field::Kind => set(&mut kind, map.next_value_seed(KindName)?)?,
                Field::RecordSeq => set(&mut record_seq, map.next_value_seed(DecimalText)?)?,
                Field::Generation => set(&mut generation, map.next_value_seed(DecimalText)?)?,
                Field::Observed => set(&mut observed, map.next_value_seed(DecimalText)?)?,
                Field::Instrument => set(&mut instrument, map.next_value::<u32>()?)?,
                Field::SourceTime => set(&mut source_time, map.next_value_seed(DecimalText)?)?,
                Field::Sequence => set(&mut sequence, map.next_value_seed(DecimalText)?)?,
                Field::Bids => set(&mut bids, map.next_value_seed(SideSeed(&mut out.bids))?)?,
                Field::Asks => set(&mut asks, map.next_value_seed(SideSeed(&mut out.asks))?)?,
                Field::Reason => set(&mut reason, map.next_value_seed(Reason)?)?,
                Field::LastRecordSeq => set(&mut last, map.next_value_seed(DecimalText)?)?,
                Field::Price | Field::Quantity | Field::Count | Field::Other => {
                    map.next_value::<IgnoredAny>()?;
                }
            }
        }
        out.kind = required(kind)?;
        match out.kind {
            Kind::Footer => out.record_seq = required(last)?,
            other => {
                out.record_seq = required(record_seq)?;
                out.generation = required(generation)?;
                out.observed_mono_ns = required(observed)?;
                if other == Kind::Snapshot {
                    out.instrument_id = required(instrument)?;
                    out.source_time_unix_ms = required(source_time)?;
                    out.sequence = required(sequence)?;
                    required::<(), A::Error>(bids)?;
                    required::<(), A::Error>(asks)?;
                }
                if other == Kind::Ended {
                    out.reason = required(reason)?;
                }
            }
        }
        Ok(())
    }
}

impl Codec for JsonlTuned {
    const NAME: &'static str = "jsonl-tuned";
    const ID: u16 = 0;
    const BORROWS: bool = false;

    fn encode(&mut self, input: Input<'_>, out: &mut Vec<u8>) -> Result<(), DecodeError> {
        let record = match input {
            Input::Footer { last_record_seq } => {
                text(
                    out,
                    "{\"kind\":\"footer\",\"last_record_seq\":",
                    last_record_seq,
                );
                out.extend_from_slice(b"}\n");
                return Ok(());
            }
            Input::Feed(record) => record,
        };
        let head = |out: &mut Vec<u8>, kind: &str, generation: u64, observed: u64| {
            out.extend_from_slice(kind.as_bytes());
            text(out, ",\"record_seq\":", record.record_seq.get());
            text(out, ",\"generation\":", generation);
            text(out, ",\"observed_mono_ns\":", observed);
        };
        match &record.event {
            FeedEvent::GenerationStarted {
                generation,
                observed_at,
            } => head(
                out,
                "{\"kind\":\"generation_started\"",
                generation.get(),
                observed_at.get(),
            ),
            FeedEvent::Snapshot(update) => {
                head(
                    out,
                    "{\"kind\":\"snapshot\"",
                    update.generation.get(),
                    update.received_at.get(),
                );
                out.extend_from_slice(b",\"instrument_id\":");
                digits(out, update.snapshot.instrument().get().into());
                text(
                    out,
                    ",\"source_time_unix_ms\":",
                    update.snapshot.exchange_time().get(),
                );
                text(out, ",\"sequence\":", update.sequence.get());
                side(out, ",\"bids\":", update.snapshot.bids());
                side(out, ",\"asks\":", update.snapshot.asks());
            }
            FeedEvent::GenerationEnded {
                generation,
                observed_at,
                reason,
            } => {
                head(
                    out,
                    "{\"kind\":\"generation_ended\"",
                    generation.get(),
                    observed_at.get(),
                );
                out.extend_from_slice(b",\"reason\":\"");
                out.extend_from_slice(reason.as_str().as_bytes());
                out.push(b'"');
            }
        }
        out.extend_from_slice(b"}\n");
        Ok(())
    }

    fn decode(&mut self, payload: &[u8], out: &mut Decoded) -> Result<(), DecodeError> {
        let mut deserializer = serde_json::Deserializer::from_slice(payload);
        (&mut deserializer)
            .deserialize_map(RecordSeed(out))
            .and_then(|()| deserializer.end())
            .map_err(|_| DecodeError("invalid line"))
    }
}
