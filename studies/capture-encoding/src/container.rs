//! Capture file formats: a header, framed records and a footer record.
//!
//! The binary container is shared by the custom layout and by SBE, which
//! defines a message encoding and no file format.
//!
//! ```text
//! preamble (24 bytes)
//!   magic "MMCAP\0\r\n"   container:u16  codec:u16  schema:u16  version:u16
//!   checksum:u32          crc:u32 over the previous 20 bytes
//! frame (repeated)
//!   length:u32  crc:u32 over length and payload  payload[length]
//! ```
//!
//! The first frame carries the run header as the JSON object that JSON Lines
//! writes, so both formats share one header schema. Later frames carry one
//! record each. The last record is the footer.

use crate::codec::Codec;
use crate::crc::Checksum;
use crate::legacy::{ENVIRONMENT, Header, LevelRecord, Line, SCHEMA_VERSION};
use crate::model::{DecodeError, Decoded, Input};
use std::fmt;
use std::io::{self, BufRead, Read, Write};
use std::marker::PhantomData;

pub const MAGIC: &[u8; 8] = b"MMCAP\0\r\n";
pub const CONTAINER_VERSION: u16 = 1;
pub const SCHEMA_ID: u16 = 1001;
pub const PREAMBLE: usize = 24;
pub const FRAME_HEAD: usize = 8;
/// Same budget as the product reader's line limit.
pub const MAX_RECORD: usize = 1_024 * 1_024;

#[derive(Debug)]
pub enum FormatError {
    Io(io::Error),
    /// The stream ends inside a record.
    Truncated,
    /// A checksum or a length bound failed.
    Corrupt(&'static str),
    /// The container is not one this reader supports.
    Unsupported(&'static str),
    Invalid(&'static str),
    Decode(DecodeError),
}

impl fmt::Display for FormatError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => write!(f, "I/O: {error}"),
            Self::Truncated => f.write_str("truncated record"),
            Self::Corrupt(what) => write!(f, "corrupt: {what}"),
            Self::Unsupported(what) => write!(f, "unsupported: {what}"),
            Self::Invalid(what) => write!(f, "invalid: {what}"),
            Self::Decode(error) => write!(f, "decode: {error}"),
        }
    }
}

impl std::error::Error for FormatError {}

impl From<io::Error> for FormatError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<DecodeError> for FormatError {
    fn from(error: DecodeError) -> Self {
        Self::Decode(error)
    }
}

/// One capture format: writing appends to a reused buffer, reading pulls one
/// record at a time through another.
pub trait Format: Default + Send {
    fn name() -> String;

    fn write_header(&mut self, header: &Header, out: &mut Vec<u8>) -> Result<(), FormatError>;

    fn write_record(&mut self, input: Input<'_>, out: &mut Vec<u8>) -> Result<(), FormatError>;

    /// Reads and checks everything before the first record. Returns the header
    /// and the bytes consumed.
    fn read_header(
        &mut self,
        input: &mut impl BufRead,
        buffer: &mut Vec<u8>,
    ) -> Result<(Header, u64), FormatError>;

    /// Returns the bytes consumed, or `None` at a clean end of stream.
    fn read_record(
        &mut self,
        input: &mut impl BufRead,
        buffer: &mut Vec<u8>,
        out: &mut Decoded,
    ) -> Result<Option<u64>, FormatError>;
}

/// JSON Lines. With a checksum other than none, each line ends with a tab and
/// eight hex digits: a candidate shape for a checksummed JSON schema.
#[derive(Default)]
pub struct Lines<C, K> {
    codec: C,
    checksum: PhantomData<K>,
}

fn read_line(input: &mut impl BufRead, buffer: &mut Vec<u8>) -> Result<bool, FormatError> {
    buffer.clear();
    let read = input
        .by_ref()
        .take(MAX_RECORD as u64 + 1)
        .read_until(b'\n', buffer)?;
    if read == 0 {
        return Ok(false);
    }
    if read > MAX_RECORD {
        return Err(FormatError::Corrupt("line too long"));
    }
    if buffer.last() != Some(&b'\n') {
        return Err(FormatError::Truncated);
    }
    Ok(true)
}

impl<C: Codec, K: Checksum> Lines<C, K> {
    /// Appends the checksum of `out[start..]`, which ends with a newline.
    fn seal(out: &mut Vec<u8>, start: usize) {
        if K::ID == 0 {
            return;
        }
        out.pop();
        let crc = K::of(&[&out[start..]]);
        out.push(b'\t');
        let mut hex = [0_u8; 8];
        for (i, digit) in hex.iter_mut().enumerate() {
            *digit = b"0123456789abcdef"[((crc >> (28 - 4 * i)) & 0xf) as usize];
        }
        out.extend_from_slice(&hex);
        out.push(b'\n');
    }

    /// Checks the suffix and returns the JSON part of a line.
    fn open(line: &[u8]) -> Result<&[u8], FormatError> {
        if K::ID == 0 {
            return Ok(line);
        }
        let cut = line
            .len()
            .checked_sub(10)
            .ok_or(FormatError::Corrupt("short line"))?;
        let (json, suffix) = line.split_at(cut);
        let stored = suffix
            .strip_prefix(b"\t")
            .and_then(|s| s.strip_suffix(b"\n"))
            .and_then(|s| std::str::from_utf8(s).ok())
            .filter(|s| s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')))
            .and_then(|s| u32::from_str_radix(s, 16).ok())
            .ok_or(FormatError::Corrupt("checksum suffix"))?;
        if K::of(&[json]) != stored {
            return Err(FormatError::Corrupt("checksum"));
        }
        Ok(json)
    }
}

/// The product reader's header checks: kind, version, environment.
fn parse_header(bytes: &[u8]) -> Result<Header, FormatError> {
    let value: serde_json::Value =
        serde_json::from_slice(bytes).map_err(|_| FormatError::Invalid("header JSON"))?;
    if value.get("schema_version").and_then(|v| v.as_u64()) != Some(SCHEMA_VERSION.into()) {
        return Err(FormatError::Unsupported("header schema version"));
    }
    match serde_json::from_value::<Line<Vec<LevelRecord>>>(value) {
        Ok(Line::Header(header)) if header.environment == ENVIRONMENT => Ok(*header),
        _ => Err(FormatError::Invalid("header")),
    }
}

fn write_header_json(header: &Header, out: &mut Vec<u8>) -> Result<(), FormatError> {
    let line: Line<Vec<LevelRecord>> = Line::Header(Box::new(header.clone()));
    serde_json::to_writer(out, &line).map_err(|_| FormatError::Invalid("header serialization"))
}

impl<C: Codec, K: Checksum> Format for Lines<C, K> {
    fn name() -> String {
        match K::ID {
            0 => C::NAME.to_owned(),
            _ => format!("{}+{}", C::NAME, K::NAME),
        }
    }

    fn write_header(&mut self, header: &Header, out: &mut Vec<u8>) -> Result<(), FormatError> {
        let start = out.len();
        write_header_json(header, out)?;
        out.push(b'\n');
        Self::seal(out, start);
        Ok(())
    }

    fn write_record(&mut self, input: Input<'_>, out: &mut Vec<u8>) -> Result<(), FormatError> {
        let start = out.len();
        self.codec.encode(input, out)?;
        Self::seal(out, start);
        Ok(())
    }

    fn read_header(
        &mut self,
        input: &mut impl BufRead,
        buffer: &mut Vec<u8>,
    ) -> Result<(Header, u64), FormatError> {
        if !read_line(input, buffer)? {
            return Err(FormatError::Truncated);
        }
        Ok((parse_header(Self::open(buffer)?)?, buffer.len() as u64))
    }

    fn read_record(
        &mut self,
        input: &mut impl BufRead,
        buffer: &mut Vec<u8>,
        out: &mut Decoded,
    ) -> Result<Option<u64>, FormatError> {
        if !read_line(input, buffer)? {
            return Ok(None);
        }
        self.codec.decode(Self::open(buffer)?, out)?;
        Ok(Some(buffer.len() as u64))
    }
}

/// The binary container around a record codec.
#[derive(Default)]
pub struct Binary<C, K> {
    codec: C,
    checksum: PhantomData<K>,
}

impl<C: Codec, K: Checksum> Binary<C, K> {
    fn frame(
        out: &mut Vec<u8>,
        payload: impl FnOnce(&mut Vec<u8>) -> Result<(), FormatError>,
    ) -> Result<(), FormatError> {
        let start = out.len();
        out.extend_from_slice(&[0; FRAME_HEAD]);
        payload(out)?;
        let length = out.len() - start - FRAME_HEAD;
        if length > MAX_RECORD {
            return Err(FormatError::Invalid("record exceeds the frame budget"));
        }
        let length = (length as u32).to_le_bytes();
        let crc = K::of(&[&length, &out[start + FRAME_HEAD..]]);
        out[start..start + 4].copy_from_slice(&length);
        out[start + 4..start + 8].copy_from_slice(&crc.to_le_bytes());
        Ok(())
    }

    /// Reads one checked frame payload into `buffer`.
    fn next_frame(input: &mut impl BufRead, buffer: &mut Vec<u8>) -> Result<bool, FormatError> {
        if input.fill_buf()?.is_empty() {
            return Ok(false);
        }
        let mut head = [0_u8; FRAME_HEAD];
        exact(input, &mut head)?;
        let length_bytes: [u8; 4] = *head.first_chunk().expect("frame head");
        let crc = u32::from_le_bytes(*head[4..].first_chunk().expect("frame head"));
        let length = u32::from_le_bytes(length_bytes) as usize;
        if length > MAX_RECORD {
            return Err(FormatError::Corrupt("frame length"));
        }
        buffer.resize(length, 0);
        exact(input, buffer)?;
        if K::of(&[&length_bytes, buffer]) != crc {
            return Err(FormatError::Corrupt("checksum"));
        }
        Ok(true)
    }
}

fn exact(input: &mut impl BufRead, out: &mut [u8]) -> Result<(), FormatError> {
    input.read_exact(out).map_err(|error| match error.kind() {
        io::ErrorKind::UnexpectedEof => FormatError::Truncated,
        _ => FormatError::Io(error),
    })
}

impl<C: Codec, K: Checksum> Format for Binary<C, K> {
    fn name() -> String {
        format!("{}+{}", C::NAME, K::NAME)
    }

    fn write_header(&mut self, header: &Header, out: &mut Vec<u8>) -> Result<(), FormatError> {
        let start = out.len();
        out.extend_from_slice(MAGIC);
        for value in [CONTAINER_VERSION, C::ID, SCHEMA_ID, 0] {
            out.extend_from_slice(&value.to_le_bytes());
        }
        out.extend_from_slice(&K::ID.to_le_bytes());
        let crc = K::of(&[&out[start..]]);
        out.extend_from_slice(&crc.to_le_bytes());
        Self::frame(out, |out| write_header_json(header, out))
    }

    fn write_record(&mut self, input: Input<'_>, out: &mut Vec<u8>) -> Result<(), FormatError> {
        let codec = &mut self.codec;
        Self::frame(out, |out| Ok(codec.encode(input, out)?))
    }

    fn read_header(
        &mut self,
        input: &mut impl BufRead,
        buffer: &mut Vec<u8>,
    ) -> Result<(Header, u64), FormatError> {
        let mut preamble = [0_u8; PREAMBLE];
        exact(input, &mut preamble)?;
        if !preamble.starts_with(MAGIC) {
            return Err(FormatError::Unsupported("magic"));
        }
        let word = |at: usize| u16::from_le_bytes(*preamble[at..].first_chunk().expect("word"));
        let long = |at: usize| u32::from_le_bytes(*preamble[at..].first_chunk().expect("long"));
        if K::of(&[&preamble[..20]]) != long(20) {
            return Err(FormatError::Corrupt("preamble checksum"));
        }
        if word(8) != CONTAINER_VERSION
            || word(10) != C::ID
            || word(12) != SCHEMA_ID
            || word(14) != 0
            || long(16) != K::ID
        {
            return Err(FormatError::Unsupported(
                "container, codec or schema version",
            ));
        }
        if !Self::next_frame(input, buffer)? {
            return Err(FormatError::Truncated);
        }
        let consumed = (PREAMBLE + FRAME_HEAD + buffer.len()) as u64;
        Ok((parse_header(buffer)?, consumed))
    }

    fn read_record(
        &mut self,
        input: &mut impl BufRead,
        buffer: &mut Vec<u8>,
        out: &mut Decoded,
    ) -> Result<Option<u64>, FormatError> {
        if !Self::next_frame(input, buffer)? {
            return Ok(None);
        }
        self.codec.decode(buffer, out)?;
        Ok(Some((FRAME_HEAD + buffer.len()) as u64))
    }
}

/// Converts a capture in any format to JSON Lines v1 for inspection. The
/// output is byte identical to what the product writer produces for the same
/// records. It fails on the first invalid record and requires a footer.
pub fn export_jsonl<F: Format>(
    mut input: impl BufRead,
    mut output: impl Write,
) -> Result<u64, FormatError> {
    let mut format = F::default();
    let mut json = Lines::<crate::codec::jsonl::Jsonl, crate::crc::NoChecksum>::default();
    let (mut buffer, mut line, mut decoded) = (Vec::new(), Vec::new(), Decoded::default());
    let (header, _) = format.read_header(&mut input, &mut buffer)?;
    json.write_header(&header, &mut line)?;
    output.write_all(&line)?;
    let mut records = 0;
    loop {
        if format
            .read_record(&mut input, &mut buffer, &mut decoded)?
            .is_none()
        {
            return Err(FormatError::Invalid("no footer"));
        }
        line.clear();
        if decoded.kind == crate::model::Kind::Footer {
            let footer = Input::Footer {
                last_record_seq: decoded.record_seq,
            };
            json.write_record(footer, &mut line)?;
            output.write_all(&line)?;
            if format
                .read_record(&mut input, &mut buffer, &mut decoded)?
                .is_some()
            {
                return Err(FormatError::Invalid("data after the footer"));
            }
            output.flush()?;
            return Ok(records);
        }
        let record = decoded.to_record()?;
        json.write_record(Input::Feed(&record), &mut line)?;
        output.write_all(&line)?;
        records += 1;
    }
}

/// Converts a JSON Lines v1 capture to another format. The input must qualify
/// as a complete capture. Returns the number of records written.
pub fn import_jsonl<F: Format>(
    mut input: impl BufRead,
    mut output: impl Write,
) -> Result<u64, FormatError> {
    let mut json = Lines::<crate::codec::jsonl::Jsonl, crate::crc::NoChecksum>::default();
    let mut format = F::default();
    let (mut buffer, mut line, mut decoded) = (Vec::new(), Vec::new(), Decoded::default());
    let (header, _) = json.read_header(&mut input, &mut buffer)?;
    format.write_header(&header, &mut line)?;
    output.write_all(&line)?;
    let mut records = 0;
    loop {
        if json
            .read_record(&mut input, &mut buffer, &mut decoded)?
            .is_none()
        {
            return Err(FormatError::Invalid("no footer"));
        }
        line.clear();
        if decoded.kind == crate::model::Kind::Footer {
            let footer = Input::Footer {
                last_record_seq: decoded.record_seq,
            };
            format.write_record(footer, &mut line)?;
            output.write_all(&line)?;
            output.flush()?;
            return Ok(records);
        }
        let record = decoded.to_record()?;
        format.write_record(Input::Feed(&record), &mut line)?;
        output.write_all(&line)?;
        records += 1;
    }
}
