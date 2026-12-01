//! Sequential replay: read, check integrity, decode, apply the product
//! reader's qualification rules and materialize engine events. Every format
//! runs the same validator.

use crate::container::{Format, FormatError};
use crate::legacy::Header;
use crate::model::{self, Decoded, Kind};
use mm_domain::BookLevel;
use std::io::BufRead;

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Summary {
    pub records: u64,
    pub snapshots: u64,
    pub generations: u64,
    pub bytes: u64,
    /// Digest of the materialized events; zero when not materializing.
    pub digest: u64,
}

struct Open {
    id: u64,
    next_sequence: u64,
    last_source_time: u64,
}

/// Mirrors the checks of the Lot 02 `verify_stream` (`legacy`).
struct Validator {
    instrument_id: u32,
    max_depth: u32,
    open: Option<Open>,
    last_observed: u64,
    summary: Summary,
}

fn check_book(bids: &[BookLevel], asks: &[BookLevel], max_depth: u32) -> Result<(), FormatError> {
    for side in [bids, asks] {
        if side.len() as u64 > u64::from(max_depth) {
            return Err(FormatError::Invalid("side exceeds the depth limit"));
        }
        if side
            .iter()
            .any(|l| l.quantity.is_zero() || l.order_count == 0)
        {
            return Err(FormatError::Invalid("level has a zero field"));
        }
    }
    if !bids.windows(2).all(|p| p[0].price > p[1].price)
        || !asks.windows(2).all(|p| p[0].price < p[1].price)
    {
        return Err(FormatError::Invalid("side is not strictly ordered"));
    }
    match (bids.first(), asks.first()) {
        (Some(bid), Some(ask)) if bid.price >= ask.price => {
            Err(FormatError::Invalid("book is crossed or locked"))
        }
        _ => Ok(()),
    }
}

impl Validator {
    /// Returns `true` at a valid footer.
    fn apply(&mut self, record: &Decoded) -> Result<bool, FormatError> {
        let fail = FormatError::Invalid;
        let summary = &mut self.summary;
        if record.kind == Kind::Footer {
            if self.open.is_some() {
                return Err(fail("a generation has no end record"));
            }
            if record.record_seq != summary.records {
                return Err(fail("footer count differs"));
            }
            return Ok(true);
        }
        if record.record_seq != summary.records + 1 {
            return Err(fail("record sequence"));
        }
        summary.records = record.record_seq;
        if record.observed_mono_ns < self.last_observed {
            return Err(fail("observation time goes backwards"));
        }
        self.last_observed = record.observed_mono_ns;
        match record.kind {
            Kind::Started => {
                if self.open.is_some() || record.generation != summary.generations + 1 {
                    return Err(fail("generation start"));
                }
                summary.generations = record.generation;
                self.open = Some(Open {
                    id: record.generation,
                    next_sequence: 1,
                    last_source_time: 0,
                });
            }
            Kind::Snapshot => {
                let open = self
                    .open
                    .as_mut()
                    .filter(|open| open.id == record.generation)
                    .ok_or(fail("snapshot outside its generation"))?;
                if record.sequence != open.next_sequence
                    || record.source_time_unix_ms < open.last_source_time
                    || record.instrument_id != self.instrument_id
                {
                    return Err(fail("snapshot identity or order"));
                }
                check_book(&record.bids, &record.asks, self.max_depth)?;
                open.next_sequence += 1;
                open.last_source_time = record.source_time_unix_ms;
                summary.snapshots += 1;
            }
            Kind::Ended => {
                if self.open.as_ref().map(|open| open.id) != Some(record.generation) {
                    return Err(fail("end without generation"));
                }
                self.open = None;
            }
            Kind::Footer => unreachable!("handled above"),
        }
        Ok(false)
    }
}

/// Replays a complete capture. With `materialize`, every record becomes the
/// owned engine event a replay driver would apply.
pub fn replay<F: Format>(
    mut input: impl BufRead,
    materialize: bool,
) -> Result<(Header, Summary), FormatError> {
    let mut format = F::default();
    let (mut buffer, mut decoded) = (Vec::new(), Decoded::default());
    let (header, consumed) = format.read_header(&mut input, &mut buffer)?;
    let mut validator = Validator {
        instrument_id: header.instrument.instrument_id,
        max_depth: header.config.max_depth,
        open: None,
        last_observed: 0,
        summary: Summary {
            bytes: consumed,
            ..Summary::default()
        },
    };
    loop {
        let Some(consumed) = format.read_record(&mut input, &mut buffer, &mut decoded)? else {
            return Err(FormatError::Invalid("no footer"));
        };
        validator.summary.bytes += consumed;
        if validator.apply(&decoded)? {
            if format
                .read_record(&mut input, &mut buffer, &mut decoded)?
                .is_some()
            {
                return Err(FormatError::Invalid("data after the footer"));
            }
            return Ok((header, validator.summary));
        }
        if materialize {
            let record = decoded.to_record()?;
            validator.summary.digest = model::digest(validator.summary.digest, &record);
            std::hint::black_box(&record);
        } else {
            std::hint::black_box(&decoded);
        }
    }
}
