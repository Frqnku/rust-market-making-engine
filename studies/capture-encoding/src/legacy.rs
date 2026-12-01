//! Frozen copy of the JSON Lines v1 capture that `mm-app` shipped in Lot 02
//! and removed in Lot 02B. It stays here only as the reproducible baseline of
//! this study. It is not product code.
//!
//! Copied from `crates/app/src/capture/{format,reader,writer}.rs` as of Lot 02.
//! Changes: imports, the removal of the writer's private backlog counter, and
//! of the output-path handling that `mm_app::capture::CaptureFile` still owns.

use mm_app::capture::{CaptureSink, CaptureStats};
use mm_domain::BookLevel;
use mm_engine::{CaptureMessage, FeedEvent, FeedRecord, GenerationEndReason};
use serde::ser::SerializeSeq;
use serde::{Deserialize, Serialize, Serializer};
use std::borrow::Cow;
use std::collections::BTreeMap;
use std::fmt;
use std::fs::File;
use std::io::{self, BufRead, BufReader, Read};
use std::path::Path;
use std::sync::Arc;
use std::time::Instant;
use tokio::sync::mpsc::{self, error::TryRecvError};

pub const SCHEMA_VERSION: u32 = 1;
pub const ENVIRONMENT: &str = "testnet";

mod text_u64 {
    use serde::de::Error as _;
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(value: &u64, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(value)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<u64, D::Error> {
        let text = String::deserialize(deserializer)?;
        text.bytes()
            .all(|byte| byte.is_ascii_digit())
            .then(|| text.parse().ok())
            .flatten()
            .ok_or_else(|| D::Error::custom("expected a u64 decimal string"))
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct InstrumentRecord {
    pub instrument_id: u32,
    pub venue: String,
    pub symbol: String,
    pub asset_index: u32,
    pub size_decimals: u32,
    #[serde(with = "text_u64")]
    pub price_scale: u64,
    #[serde(with = "text_u64")]
    pub quantity_scale: u64,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct MetadataRecord {
    pub source: String,
    #[serde(with = "text_u64")]
    pub fetched_at_unix_ms: u64,
    pub universe_len: u32,
    #[serde(with = "text_u64")]
    pub response_bytes: u64,
    #[serde(with = "text_u64")]
    pub response_fingerprint: u64,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ConfigRecord {
    pub book_profile: String,
    #[serde(with = "text_u64")]
    pub metadata_timeout_ms: u64,
    #[serde(with = "text_u64")]
    pub connect_timeout_ms: u64,
    #[serde(with = "text_u64")]
    pub subscribe_timeout_ms: u64,
    #[serde(with = "text_u64")]
    pub freshness_ms: u64,
    #[serde(with = "text_u64")]
    pub max_source_age_ms: u64,
    #[serde(with = "text_u64")]
    pub future_tolerance_ms: u64,
    #[serde(with = "text_u64")]
    pub heartbeat_interval_ms: u64,
    #[serde(with = "text_u64")]
    pub pong_timeout_ms: u64,
    #[serde(with = "text_u64")]
    pub shutdown_timeout_ms: u64,
    #[serde(with = "text_u64")]
    pub backoff_min_ms: u64,
    #[serde(with = "text_u64")]
    pub backoff_max_ms: u64,
    #[serde(with = "text_u64")]
    pub backoff_reset_ms: u64,
    pub max_depth: u32,
    pub max_message_bytes: u32,
    pub market_queue: u32,
    pub capture_queue: u32,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Header {
    pub schema_version: u32,
    pub run_id: String,
    pub environment: String,
    #[serde(with = "text_u64")]
    pub started_at_unix_ms: u64,
    pub instrument: InstrumentRecord,
    pub metadata: MetadataRecord,
    pub config: ConfigRecord,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct LevelRecord {
    #[serde(with = "text_u64")]
    pub price_atoms: u64,
    #[serde(with = "text_u64")]
    pub quantity_atoms: u64,
    pub order_count: u32,
}

impl From<&BookLevel> for LevelRecord {
    fn from(level: &BookLevel) -> Self {
        Self {
            price_atoms: level.price.atoms(),
            quantity_atoms: level.quantity.atoms(),
            order_count: level.order_count,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Levels<'a>(pub &'a [BookLevel]);

impl Serialize for Levels<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut sequence = serializer.serialize_seq(Some(self.0.len()))?;
        for level in self.0 {
            sequence.serialize_element(&LevelRecord::from(level))?;
        }
        sequence.end()
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Line<S> {
    Header(Box<Header>),
    GenerationStarted {
        #[serde(with = "text_u64")]
        record_seq: u64,
        #[serde(with = "text_u64")]
        generation: u64,
        #[serde(with = "text_u64")]
        observed_mono_ns: u64,
    },
    Snapshot {
        #[serde(with = "text_u64")]
        record_seq: u64,
        #[serde(with = "text_u64")]
        generation: u64,
        #[serde(with = "text_u64")]
        observed_mono_ns: u64,
        instrument_id: u32,
        #[serde(with = "text_u64")]
        source_time_unix_ms: u64,
        #[serde(with = "text_u64")]
        sequence: u64,
        bids: S,
        asks: S,
    },
    GenerationEnded {
        #[serde(with = "text_u64")]
        record_seq: u64,
        #[serde(with = "text_u64")]
        generation: u64,
        #[serde(with = "text_u64")]
        observed_mono_ns: u64,
        reason: Cow<'static, str>,
    },
    Footer {
        #[serde(with = "text_u64")]
        last_record_seq: u64,
    },
}

// ---------------------------------------------------------------- writer

#[derive(Debug)]
pub enum CaptureError {
    Io(io::Error),
    Encode(serde_json::Error),
    Sequence { expected: u64, found: u64 },
    Abandoned,
}

impl fmt::Display for CaptureError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => write!(f, "capture I/O failed: {error}"),
            Self::Encode(error) => write!(f, "capture encoding failed: {error}"),
            Self::Sequence { expected, found } => {
                write!(f, "capture expected record {expected} and received {found}")
            }
            Self::Abandoned => f.write_str("capture stream ended without completion"),
        }
    }
}

impl std::error::Error for CaptureError {}

impl From<io::Error> for CaptureError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

pub struct CaptureWriter<S> {
    sink: S,
    line: Vec<u8>,
    stats: Arc<CaptureStats>,
    next_record_seq: u64,
}

impl<S: CaptureSink> CaptureWriter<S> {
    pub fn new(sink: S, header: Header, stats: Arc<CaptureStats>) -> Result<Self, CaptureError> {
        let mut writer = Self {
            sink,
            line: Vec::with_capacity(16 * 1_024),
            stats,
            next_record_seq: 1,
        };
        writer.write_line(&Line::<Levels<'_>>::Header(Box::new(header)))?;
        writer.sink.flush()?;
        Ok(writer)
    }

    /// Consumes the stream until completion and returns the record count.
    pub fn run(
        mut self,
        mut messages: mpsc::Receiver<CaptureMessage>,
    ) -> Result<u64, CaptureError> {
        loop {
            let message = match messages.try_recv() {
                Ok(message) => message,
                Err(TryRecvError::Empty) => {
                    self.sink.flush()?;
                    messages.blocking_recv().ok_or(CaptureError::Abandoned)?
                }
                Err(TryRecvError::Disconnected) => return Err(CaptureError::Abandoned),
            };
            match message {
                CaptureMessage::Record(record) => self.append(&record)?,
                CaptureMessage::Complete { last_record_seq } => {
                    return self.finish(last_record_seq);
                }
            }
        }
    }

    fn append(&mut self, record: &FeedRecord) -> Result<(), CaptureError> {
        let started = Instant::now();
        let record_seq = record.record_seq.get();
        if record_seq != self.next_record_seq {
            return Err(CaptureError::Sequence {
                expected: self.next_record_seq,
                found: record_seq,
            });
        }
        let line = match &record.event {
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
        };
        self.write_line(&line)?;
        self.next_record_seq += 1;
        self.stats.records.increment();
        self.stats.write_latency.record(started.elapsed());
        Ok(())
    }

    fn finish(&mut self, last_record_seq: u64) -> Result<u64, CaptureError> {
        let written = self.next_record_seq - 1;
        if last_record_seq != written {
            return Err(CaptureError::Sequence {
                expected: written,
                found: last_record_seq,
            });
        }
        self.write_line(&Line::<Levels<'_>>::Footer { last_record_seq })?;
        self.sink.flush()?;
        self.sink.sync()?;
        self.sink.publish()?;
        Ok(written)
    }

    fn write_line(&mut self, line: &Line<Levels<'_>>) -> Result<(), CaptureError> {
        self.line.clear();
        serde_json::to_writer(&mut self.line, line).map_err(CaptureError::Encode)?;
        self.line.push(b'\n');
        self.sink.write_all(&self.line)?;
        self.stats.bytes.add(self.line.len() as u64);
        Ok(())
    }
}

// ---------------------------------------------------------------- reader

const MAX_LINE_BYTES: u64 = 1_024 * 1_024;

#[derive(Debug)]
pub enum VerifyError {
    Partial,
    Io(io::Error),
    LineTooLong(u64),
    Truncated(u64),
    Invalid {
        line: u64,
        detail: String,
    },
    MissingHeader,
    UnknownSchema(u64),
    RecordSequence {
        line: u64,
        expected: u64,
        found: u64,
    },
    MissingFooter,
    TrailingData(u64),
}

impl fmt::Display for VerifyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{self:?}")
    }
}

impl std::error::Error for VerifyError {}

impl From<io::Error> for VerifyError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CaptureSummary {
    pub header: Header,
    pub records: u64,
    pub generations: u64,
    pub snapshots: u64,
    pub one_sided_snapshots: u64,
    pub depth_range: Option<(usize, usize)>,
    pub end_reasons: BTreeMap<&'static str, u64>,
    pub source_time_range_unix_ms: Option<(u64, u64)>,
    pub observed_range_mono_ns: Option<(u64, u64)>,
    pub bytes: u64,
}

struct OpenGeneration {
    id: u64,
    next_sequence: u64,
    last_source_time: u64,
}

pub fn verify_capture(path: &Path) -> Result<CaptureSummary, VerifyError> {
    if path.extension().is_some_and(|ext| ext == "partial") {
        return Err(VerifyError::Partial);
    }
    verify_stream(BufReader::new(File::open(path)?))
}

fn read_line(
    input: &mut impl BufRead,
    buffer: &mut Vec<u8>,
    number: u64,
) -> Result<bool, VerifyError> {
    buffer.clear();
    let read = input
        .by_ref()
        .take(MAX_LINE_BYTES + 1)
        .read_until(b'\n', buffer)?;
    if read == 0 {
        return Ok(false);
    }
    if read as u64 > MAX_LINE_BYTES {
        return Err(VerifyError::LineTooLong(number));
    }
    if buffer.last() != Some(&b'\n') {
        return Err(VerifyError::Truncated(number));
    }
    Ok(true)
}

fn parse_header(bytes: &[u8]) -> Result<Header, VerifyError> {
    let invalid = |detail: String| VerifyError::Invalid { line: 1, detail };
    let value: serde_json::Value =
        serde_json::from_slice(bytes).map_err(|error| invalid(error.to_string()))?;
    if value.get("kind").and_then(|kind| kind.as_str()) != Some("header") {
        return Err(VerifyError::MissingHeader);
    }
    let version = value
        .get("schema_version")
        .and_then(serde_json::Value::as_u64)
        .ok_or_else(|| invalid("header has no schema version".into()))?;
    if version != u64::from(SCHEMA_VERSION) {
        return Err(VerifyError::UnknownSchema(version));
    }
    match serde_json::from_value::<Line<Vec<LevelRecord>>>(value) {
        Ok(Line::Header(header)) if header.environment == ENVIRONMENT => Ok(*header),
        Ok(_) => Err(invalid("header environment is not testnet".into())),
        Err(error) => Err(invalid(error.to_string())),
    }
}

fn check_book(
    bids: &[LevelRecord],
    asks: &[LevelRecord],
    max_depth: u32,
) -> Result<(), &'static str> {
    for side in [bids, asks] {
        if side.len() as u64 > u64::from(max_depth) {
            return Err("side exceeds the recorded depth limit");
        }
        if side
            .iter()
            .any(|l| l.price_atoms == 0 || l.quantity_atoms == 0 || l.order_count == 0)
        {
            return Err("level has a zero field");
        }
    }
    if !bids.windows(2).all(|p| p[0].price_atoms > p[1].price_atoms)
        || !asks.windows(2).all(|p| p[0].price_atoms < p[1].price_atoms)
    {
        return Err("side is not strictly ordered");
    }
    match (bids.first(), asks.first()) {
        (Some(bid), Some(ask)) if bid.price_atoms >= ask.price_atoms => {
            Err("book is crossed or locked")
        }
        _ => Ok(()),
    }
}

fn widen(range: &mut Option<(u64, u64)>, value: u64) {
    *range = Some(match *range {
        None => (value, value),
        Some((low, high)) => (low.min(value), high.max(value)),
    });
}

pub fn verify_stream(mut input: impl BufRead) -> Result<CaptureSummary, VerifyError> {
    let mut buffer = Vec::new();
    if !read_line(&mut input, &mut buffer, 1)? {
        return Err(VerifyError::MissingHeader);
    }
    let header = parse_header(&buffer)?;
    let mut summary = CaptureSummary {
        header,
        records: 0,
        generations: 0,
        snapshots: 0,
        one_sided_snapshots: 0,
        depth_range: None,
        end_reasons: BTreeMap::new(),
        source_time_range_unix_ms: None,
        observed_range_mono_ns: None,
        bytes: buffer.len() as u64,
    };
    let mut open: Option<OpenGeneration> = None;
    let mut last_observed = 0;
    let mut line = 1;
    loop {
        line += 1;
        if !read_line(&mut input, &mut buffer, line)? {
            return Err(VerifyError::MissingFooter);
        }
        summary.bytes += buffer.len() as u64;
        let invalid = |detail: &str| VerifyError::Invalid {
            line,
            detail: detail.to_owned(),
        };
        let record: Line<Vec<LevelRecord>> =
            serde_json::from_slice(&buffer).map_err(|error| VerifyError::Invalid {
                line,
                detail: error.to_string(),
            })?;
        let (record_seq, observed) = match &record {
            Line::Header(_) => return Err(invalid("header is repeated")),
            Line::Footer { last_record_seq } => {
                if open.is_some() {
                    return Err(invalid("a generation has no end record"));
                }
                if *last_record_seq != summary.records {
                    return Err(VerifyError::RecordSequence {
                        line,
                        expected: summary.records,
                        found: *last_record_seq,
                    });
                }
                if read_line(&mut input, &mut buffer, line + 1)? {
                    return Err(VerifyError::TrailingData(line + 1));
                }
                return Ok(summary);
            }
            Line::GenerationStarted {
                record_seq,
                observed_mono_ns,
                ..
            }
            | Line::Snapshot {
                record_seq,
                observed_mono_ns,
                ..
            }
            | Line::GenerationEnded {
                record_seq,
                observed_mono_ns,
                ..
            } => (*record_seq, *observed_mono_ns),
        };
        if record_seq != summary.records + 1 {
            return Err(VerifyError::RecordSequence {
                line,
                expected: summary.records + 1,
                found: record_seq,
            });
        }
        summary.records = record_seq;
        if observed < last_observed {
            return Err(invalid("local observation time goes backwards"));
        }
        last_observed = observed;
        widen(&mut summary.observed_range_mono_ns, observed);

        match record {
            Line::GenerationStarted { generation, .. } => {
                if open.is_some() {
                    return Err(invalid("the previous generation has not ended"));
                }
                if generation != summary.generations + 1 {
                    return Err(invalid("generation is not the next one"));
                }
                summary.generations = generation;
                open = Some(OpenGeneration {
                    id: generation,
                    next_sequence: 1,
                    last_source_time: 0,
                });
            }
            Line::Snapshot {
                generation,
                instrument_id,
                source_time_unix_ms,
                sequence,
                bids,
                asks,
                ..
            } => {
                let current = open
                    .as_mut()
                    .filter(|current| current.id == generation)
                    .ok_or_else(|| invalid("snapshot is outside its generation"))?;
                if sequence != current.next_sequence {
                    return Err(invalid("snapshot sequence is not contiguous"));
                }
                if source_time_unix_ms < current.last_source_time {
                    return Err(invalid("source time goes backwards in a generation"));
                }
                if instrument_id != summary.header.instrument.instrument_id {
                    return Err(invalid("instrument differs from the header"));
                }
                check_book(&bids, &asks, summary.header.config.max_depth).map_err(&invalid)?;
                current.next_sequence += 1;
                current.last_source_time = source_time_unix_ms;
                summary.snapshots += 1;
                summary.one_sided_snapshots += u64::from(bids.is_empty() || asks.is_empty());
                for depth in [bids.len(), asks.len()] {
                    let (low, high) = summary.depth_range.unwrap_or((depth, depth));
                    summary.depth_range = Some((low.min(depth), high.max(depth)));
                }
                widen(&mut summary.source_time_range_unix_ms, source_time_unix_ms);
            }
            Line::GenerationEnded {
                generation, reason, ..
            } => {
                if open.as_ref().map(|current| current.id) != Some(generation) {
                    return Err(invalid("end record has no matching generation"));
                }
                let reason = GenerationEndReason::parse(&reason)
                    .ok_or_else(|| invalid("unknown end reason"))?;
                *summary.end_reasons.entry(reason.as_str()).or_default() += 1;
                open = None;
            }
            Line::Header(_) | Line::Footer { .. } => {
                return Err(invalid("unexpected record"));
            }
        }
    }
}
