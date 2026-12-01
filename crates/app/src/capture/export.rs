//! Offline diagnostic export of a binary capture to JSON Lines.
//!
//! The export is for people: it is not a capture format, no reader in this
//! crate accepts it, and it cannot be converted back. It reads the source
//! through [`CaptureReader`], so every exported record has passed the same
//! checks as a verification, and it publishes the output only after the whole
//! source qualified.
//!
//! Lines, in order: one `export` line naming the source format, the `header`
//! object exactly as stored, one line per record, and the `footer`. Every
//! `u64` is a decimal string and every `u32` a JSON integer, so no value loses
//! precision in a reader limited to double precision.

use super::container::{CODEC_FIXED_LAYOUT, CONTAINER_VERSION, SCHEMA_ID};
use super::header::text_u64;
use super::layout::{Record, SnapshotRecord};
use super::qualify::CaptureSummary;
use super::reader::{CaptureReader, VerifyError};
use super::writer::{CaptureError, CaptureFile, CaptureSink, Publication};
use mm_domain::BookLevel;
use serde::ser::SerializeSeq;
use serde::{Serialize, Serializer};
use std::fmt;
use std::io::{self, BufRead, Write};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Serialize)]
struct LevelLine {
    #[serde(serialize_with = "text_u64::serialize")]
    price_atoms: u64,
    #[serde(serialize_with = "text_u64::serialize")]
    quantity_atoms: u64,
    order_count: u32,
}

/// Writes levels without collecting them.
struct Levels<'a>(&'a [BookLevel]);

impl Serialize for Levels<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut sequence = serializer.serialize_seq(Some(self.0.len()))?;
        for level in self.0 {
            sequence.serialize_element(&LevelLine {
                price_atoms: level.price.atoms(),
                quantity_atoms: level.quantity.atoms(),
                order_count: level.order_count,
            })?;
        }
        sequence.end()
    }
}

#[derive(Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum Line<'a> {
    Export {
        purpose: &'static str,
        container_version: u16,
        codec: u16,
        schema_id: u16,
        schema_version: u16,
        checksum: &'static str,
    },
    GenerationStarted {
        #[serde(serialize_with = "text_u64::serialize")]
        record_seq: u64,
        #[serde(serialize_with = "text_u64::serialize")]
        generation: u64,
        #[serde(serialize_with = "text_u64::serialize")]
        observed_mono_ns: u64,
    },
    Snapshot {
        #[serde(serialize_with = "text_u64::serialize")]
        record_seq: u64,
        #[serde(serialize_with = "text_u64::serialize")]
        generation: u64,
        #[serde(serialize_with = "text_u64::serialize")]
        observed_mono_ns: u64,
        instrument_id: u32,
        #[serde(serialize_with = "text_u64::serialize")]
        source_time_unix_ms: u64,
        #[serde(serialize_with = "text_u64::serialize")]
        sequence: u64,
        bids: Levels<'a>,
        asks: Levels<'a>,
    },
    GenerationEnded {
        #[serde(serialize_with = "text_u64::serialize")]
        record_seq: u64,
        #[serde(serialize_with = "text_u64::serialize")]
        generation: u64,
        #[serde(serialize_with = "text_u64::serialize")]
        observed_mono_ns: u64,
        reason: &'static str,
    },
    Footer {
        #[serde(serialize_with = "text_u64::serialize")]
        last_record_seq: u64,
    },
}

impl<'a> From<Record<'a>> for Line<'a> {
    fn from(record: Record<'a>) -> Self {
        match record {
            Record::GenerationStarted {
                record_seq,
                generation,
                observed_mono_ns,
            } => Self::GenerationStarted {
                record_seq,
                generation,
                observed_mono_ns,
            },
            Record::Snapshot(SnapshotRecord {
                record_seq,
                generation,
                observed_mono_ns,
                source_time_unix_ms,
                sequence,
                instrument_id,
                bids,
                asks,
            }) => Self::Snapshot {
                record_seq,
                generation,
                observed_mono_ns,
                instrument_id,
                source_time_unix_ms,
                sequence,
                bids: Levels(bids),
                asks: Levels(asks),
            },
            Record::GenerationEnded {
                record_seq,
                generation,
                observed_mono_ns,
                reason,
            } => Self::GenerationEnded {
                record_seq,
                generation,
                observed_mono_ns,
                reason: reason.as_str(),
            },
            Record::Footer { last_record_seq } => Self::Footer { last_record_seq },
        }
    }
}

#[derive(Debug)]
pub enum ExportError {
    /// The source does not qualify. Nothing was published.
    Source(VerifyError),
    /// The destination cannot hold a new export.
    Destination(CaptureError),
    Write(io::Error),
}

impl fmt::Display for ExportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Source(error) => write!(f, "source capture does not qualify: {error}"),
            Self::Destination(error) => error.fmt(f),
            Self::Write(error) => write!(f, "export write failed: {error}"),
        }
    }
}

impl std::error::Error for ExportError {}

impl From<VerifyError> for ExportError {
    fn from(error: VerifyError) -> Self {
        Self::Source(error)
    }
}

impl From<io::Error> for ExportError {
    fn from(error: io::Error) -> Self {
        Self::Write(error)
    }
}

fn write_line(output: &mut impl Write, line: &impl Serialize) -> Result<(), ExportError> {
    serde_json::to_writer(&mut *output, line).map_err(io::Error::from)?;
    output.write_all(b"\n")?;
    Ok(())
}

/// Writes the JSON Lines rendering of a capture while qualifying it. On error
/// `output` holds an incomplete rendering that the caller must not publish.
pub fn export_stream<R: BufRead>(
    mut reader: CaptureReader<R>,
    output: &mut impl Write,
) -> Result<CaptureSummary, ExportError> {
    write_line(
        output,
        &Line::Export {
            purpose: "diagnostic export; not a capture or replay input",
            container_version: CONTAINER_VERSION,
            codec: CODEC_FIXED_LAYOUT,
            schema_id: SCHEMA_ID,
            schema_version: reader.header().schema_version,
            checksum: "crc32c",
        },
    )?;
    reader
        .header()
        .to_writer(&mut *output)
        .map_err(io::Error::from)?;
    output.write_all(b"\n")?;
    while let Some(record) = reader.next_record()? {
        write_line(output, &Line::from(record))?;
    }
    output.flush()?;
    Ok(reader.summary().clone())
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ExportReport {
    pub summary: CaptureSummary,
    pub bytes: u64,
    /// How durable the published name is.
    pub publication: Publication,
}

/// Exports the capture at `source` to a new file at `destination`. The output
/// goes to a unique `.partial` file that is removed on any failure, and appears
/// under `destination` only once the whole source qualified. An existing
/// destination is never overwritten.
pub fn export_capture(source: &Path, destination: &Path) -> Result<ExportReport, ExportError> {
    let reader = CaptureReader::open(source)?;
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_nanos());
    let token = format!("export-{}-{nanos}", std::process::id());
    let mut file = CaptureFile::create(destination, &token).map_err(ExportError::Destination)?;
    let result = export_stream(reader, &mut file).and_then(|summary| {
        file.sync()?;
        let publication = file.publish()?;
        Ok((summary, publication))
    });
    match result {
        Ok((summary, publication)) => Ok(ExportReport {
            summary,
            bytes: std::fs::metadata(destination)?.len(),
            publication,
        }),
        Err(error) => {
            let partial = file.partial_path().to_owned();
            if let Err(cleanup) = file.discard() {
                tracing::warn!(
                    error = %cleanup,
                    path = %partial.display(),
                    "incomplete export could not be removed"
                );
            }
            Err(error)
        }
    }
}
