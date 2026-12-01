//! Streaming reader and qualification of a capture.
//!
//! Every consumer (verification, diagnostic export, replay) reads through
//! [`CaptureReader`], so none can see a record that has not passed the frame
//! checksum, the layout checks and the qualification rules up to that point.
//! A capture qualifies only when the reader reaches a valid footer followed by
//! the end of the stream. Memory is bounded by the largest frame (1 MiB) and
//! the header's per-side depth.
//!
//! A record returned by [`CaptureReader::next_record`] has passed every rule
//! that can be checked so far, but the file as a whole is not proven complete
//! until the footer and the end of the stream have been validated: a later
//! frame may still be damaged, truncated or missing. A consumer that derives
//! results (replay, backtests) must discard them unless the reader reached the
//! footer, as [`CaptureReader::finish`] and [`verify_capture`] do.

use super::container::{self, FrameError, PREAMBLE_LEN, PreambleError};
use super::header::{Header, HeaderError};
use super::layout::{self, DecodeError, Record};
use super::qualify::{CaptureSummary, Qualifier};
use mm_domain::BookLevel;

use std::fmt;
use std::fs::File;
use std::io::{self, BufRead, BufReader};
use std::path::Path;

/// Read buffer of a capture file.
const READ_BUFFER_BYTES: usize = 64 * 1_024;
/// Initial payload buffer. It grows once to the largest frame of the file.
const PAYLOAD_BUFFER_BYTES: usize = 4 * 1_024;

#[derive(Debug)]
pub enum VerifyError {
    /// The path still carries the unpublished extension.
    Partial,
    Io(io::Error),
    Preamble(PreambleError),
    /// The stream ends inside the preamble or a frame.
    Truncated {
        offset: u64,
    },
    /// The declared frame length exceeds the 1 MiB bound.
    FrameLength {
        frame: u64,
        offset: u64,
        length: u32,
    },
    /// The frame checksum does not match its length and payload.
    FrameChecksum {
        frame: u64,
        offset: u64,
    },
    MissingHeader,
    Header(HeaderError),
    /// The payload does not follow the record layout.
    Decode {
        frame: u64,
        offset: u64,
        error: DecodeError,
    },
    /// The record breaks a qualification rule.
    Invalid {
        frame: u64,
        detail: &'static str,
    },
    RecordSequence {
        frame: u64,
        expected: u64,
        found: u64,
    },
    MissingFooter,
    /// Bytes follow the footer.
    TrailingData {
        offset: u64,
    },
    /// Reading stopped at an earlier error.
    Stopped,
}

impl fmt::Display for VerifyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Partial => f.write_str("partial captures cannot qualify"),
            Self::Io(error) => write!(f, "capture cannot be read: {error}"),
            Self::Preamble(error) => error.fmt(f),
            Self::Truncated { offset: 0 } => f.write_str("the stream ends inside the preamble"),
            Self::Truncated { offset } => {
                write!(f, "the stream ends inside the frame at byte {offset}")
            }
            Self::FrameLength {
                frame,
                offset,
                length,
            } => write!(
                f,
                "frame {frame} at byte {offset} declares {length} bytes, above {}",
                container::MAX_PAYLOAD_LEN
            ),
            Self::FrameChecksum { frame, offset } => {
                write!(f, "frame {frame} at byte {offset} fails its checksum")
            }
            Self::MissingHeader => f.write_str("capture has no header"),
            Self::Header(error) => error.fmt(f),
            Self::Decode {
                frame,
                offset,
                error,
            } => write!(f, "frame {frame} at byte {offset}: {error}"),
            Self::Invalid { frame, detail } => write!(f, "frame {frame}: {detail}"),
            Self::RecordSequence {
                frame,
                expected,
                found,
            } => write!(
                f,
                "frame {frame}: expected record {expected}, found {found}"
            ),
            Self::MissingFooter => f.write_str("capture has no footer and is incomplete"),
            Self::TrailingData { offset } => write!(f, "data follows the footer at byte {offset}"),
            Self::Stopped => f.write_str("reading stopped at an earlier error"),
        }
    }
}

impl std::error::Error for VerifyError {}

impl From<io::Error> for VerifyError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

/// Reads a capture one validated record at a time.
pub struct CaptureReader<R> {
    input: R,
    payload: Vec<u8>,
    bids: Vec<BookLevel>,
    asks: Vec<BookLevel>,
    max_depth: usize,
    /// Frames read, the header frame being 1.
    frames: u64,
    qualifier: Qualifier,
    summary: CaptureSummary,
    finished: bool,
    /// A record failed a check; reading cannot continue.
    failed: bool,
}

impl CaptureReader<BufReader<File>> {
    /// Opens a published capture. Partial files are refused.
    pub fn open(path: &Path) -> Result<Self, VerifyError> {
        if path.extension().is_some_and(|ext| ext == "partial") {
            return Err(VerifyError::Partial);
        }
        let file = File::open(path)?;
        Self::new(BufReader::with_capacity(READ_BUFFER_BYTES, file))
    }
}

impl<R: BufRead> CaptureReader<R> {
    /// Reads and checks the preamble and the header. Buffers for the header's
    /// depth are reserved here, so later records do not allocate.
    pub fn new(mut input: R) -> Result<Self, VerifyError> {
        let mut preamble = [0_u8; PREAMBLE_LEN];
        container::read_exact(&mut input, &mut preamble).map_err(|error| match error {
            FrameError::Truncated => VerifyError::Truncated { offset: 0 },
            other => frame_error(other, 1, 0),
        })?;
        container::check_preamble(&preamble).map_err(VerifyError::Preamble)?;
        let offset = PREAMBLE_LEN as u64;
        let mut payload = Vec::with_capacity(PAYLOAD_BUFFER_BYTES);
        let length = container::read_frame(&mut input, &mut payload)
            .map_err(|error| frame_error(error, 1, offset))?
            .ok_or(VerifyError::MissingHeader)?;
        let header = Header::decode(&payload[..length]).map_err(VerifyError::Header)?;
        let max_depth = header.max_depth().map_err(VerifyError::Header)?;
        Ok(Self {
            input,
            payload,
            bids: Vec::with_capacity(max_depth),
            asks: Vec::with_capacity(max_depth),
            max_depth,
            frames: 1,
            qualifier: Qualifier::default(),
            summary: CaptureSummary::new(header, offset + frame_len(length)),
            finished: false,
            failed: false,
        })
    }

    pub fn header(&self) -> &Header {
        &self.summary.header
    }

    /// Totals of the records read so far.
    pub fn summary(&self) -> &CaptureSummary {
        &self.summary
    }

    /// The next record that passed every check. The footer is returned once
    /// the end of the stream behind it is confirmed; `None` follows it.
    ///
    /// The first error is final: later calls return [`VerifyError::Stopped`],
    /// so a caller cannot skip a rejected record and read on.
    pub fn next_record(&mut self) -> Result<Option<Record<'_>>, VerifyError> {
        if self.failed {
            return Err(VerifyError::Stopped);
        }
        if self.finished {
            return Ok(None);
        }
        // Cleared only once the record has passed every check.
        self.failed = true;
        let frame = self.frames + 1;
        let offset = self.summary.bytes;
        let length = container::read_frame(&mut self.input, &mut self.payload)
            .map_err(|error| frame_error(error, frame, offset))?
            .ok_or(VerifyError::MissingFooter)?;
        self.frames = frame;
        self.summary.bytes = offset + frame_len(length);
        let record = layout::decode_record(
            &self.payload[..length],
            self.max_depth,
            &mut self.bids,
            &mut self.asks,
        )
        .map_err(|error| VerifyError::Decode {
            frame,
            offset,
            error,
        })?;
        self.qualifier.apply(&record, frame, &mut self.summary)?;
        if let Record::Footer { .. } = record {
            if !self.input.fill_buf()?.is_empty() {
                return Err(VerifyError::TrailingData {
                    offset: self.summary.bytes,
                });
            }
            self.finished = true;
        }
        self.failed = false;
        Ok(Some(record))
    }

    /// Reads to the end and returns the summary of a qualified capture.
    pub fn finish(mut self) -> Result<CaptureSummary, VerifyError> {
        while self.next_record()?.is_some() {}
        Ok(self.summary)
    }
}

fn frame_len(payload_len: usize) -> u64 {
    (container::FRAME_HEAD_LEN + payload_len) as u64
}

fn frame_error(error: FrameError, frame: u64, offset: u64) -> VerifyError {
    match error {
        FrameError::Io(error) => VerifyError::Io(error),
        FrameError::Truncated => VerifyError::Truncated { offset },
        FrameError::Length(length) => VerifyError::FrameLength {
            frame,
            offset,
            length,
        },
        FrameError::Checksum => VerifyError::FrameChecksum { frame, offset },
    }
}

/// Qualifies a published capture file.
pub fn verify_capture(path: &Path) -> Result<CaptureSummary, VerifyError> {
    CaptureReader::open(path)?.finish()
}

/// Qualifies a complete capture stream.
pub fn verify_stream(input: impl BufRead) -> Result<CaptureSummary, VerifyError> {
    CaptureReader::new(input)?.finish()
}
