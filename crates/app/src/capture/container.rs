//! The capture container: a 24-byte preamble followed by checksummed frames.
//!
//! ```text
//! preamble  magic "MMCAP\0\r\n"  container_version:u16  codec:u16
//!           schema_id:u16  schema_version:u16  checksum:u32
//!           preamble_crc:u32 (CRC-32C of the 20 bytes before it)
//! frame     length:u32  crc:u32  payload[length]
//!           crc = CRC-32C of the 4 length bytes followed by the payload
//! ```
//!
//! Every integer is little-endian. The first frame holds the JSON run header
//! and each later frame one fixed-layout record. Byte offsets are specified in
//! `docs/specs/02b-binary-capture.md`.

use super::crc32c::{self, Crc32c};
use std::fmt;
use std::io::{self, BufRead};

/// Identifies a capture file. The `\0\r\n` tail exposes text-mode and
/// line-ending conversion.
pub const MAGIC: [u8; 8] = *b"MMCAP\0\r\n";
/// Framing: preamble layout and `length | crc | payload` frames.
pub const CONTAINER_VERSION: u16 = 1;
/// Record payloads use the fixed little-endian layout.
pub const CODEC_FIXED_LAYOUT: u16 = 1;
/// The market data capture schema.
pub const SCHEMA_ID: u16 = 1001;
/// Version 1 was the retired JSON Lines format. Version 2 is this layout.
pub const SCHEMA_VERSION: u16 = 2;
/// Frame and preamble checksums are CRC-32C.
pub const CHECKSUM_CRC32C: u32 = 1;

pub const PREAMBLE_LEN: usize = 24;
pub const FRAME_HEAD_LEN: usize = 8;
/// Largest accepted payload, 1 MiB. Far above the largest record the depth
/// limit allows (2,612 bytes at 64 levels per side).
pub const MAX_PAYLOAD_LEN: usize = 1 << 20;

/// Offsets inside the preamble.
const CONTAINER_AT: usize = 8;
const CODEC_AT: usize = 10;
const SCHEMA_ID_AT: usize = 12;
const SCHEMA_VERSION_AT: usize = 14;
const CHECKSUM_AT: usize = 16;
const PREAMBLE_CRC_AT: usize = 20;

/// The preamble this build writes.
pub fn preamble() -> [u8; PREAMBLE_LEN] {
    let mut bytes = [0_u8; PREAMBLE_LEN];
    bytes[..CONTAINER_AT].copy_from_slice(&MAGIC);
    bytes[CONTAINER_AT..CODEC_AT].copy_from_slice(&CONTAINER_VERSION.to_le_bytes());
    bytes[CODEC_AT..SCHEMA_ID_AT].copy_from_slice(&CODEC_FIXED_LAYOUT.to_le_bytes());
    bytes[SCHEMA_ID_AT..SCHEMA_VERSION_AT].copy_from_slice(&SCHEMA_ID.to_le_bytes());
    bytes[SCHEMA_VERSION_AT..CHECKSUM_AT].copy_from_slice(&SCHEMA_VERSION.to_le_bytes());
    bytes[CHECKSUM_AT..PREAMBLE_CRC_AT].copy_from_slice(&CHECKSUM_CRC32C.to_le_bytes());
    let crc = crc32c::checksum(&bytes[..PREAMBLE_CRC_AT]);
    bytes[PREAMBLE_CRC_AT..].copy_from_slice(&crc.to_le_bytes());
    bytes
}

/// Why a preamble is refused.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PreambleError {
    /// Not a capture file.
    Magic,
    /// The preamble is damaged.
    Checksum,
    /// A capture this reader does not implement.
    Unsupported { field: &'static str, found: u32 },
}

impl fmt::Display for PreambleError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Magic => f.write_str("not a capture file (magic number)"),
            Self::Checksum => f.write_str("preamble checksum mismatch"),
            Self::Unsupported { field, found } => write!(f, "unsupported {field} {found}"),
        }
    }
}

fn u16_at(bytes: &[u8; PREAMBLE_LEN], at: usize) -> u16 {
    let mut word = [0_u8; 2];
    word.copy_from_slice(&bytes[at..at + 2]);
    u16::from_le_bytes(word)
}

fn u32_at(bytes: &[u8; PREAMBLE_LEN], at: usize) -> u32 {
    let mut word = [0_u8; 4];
    word.copy_from_slice(&bytes[at..at + 4]);
    u32::from_le_bytes(word)
}

/// Accepts exactly the preamble this build writes. The magic is checked
/// first, then integrity, then each identifier.
pub fn check_preamble(bytes: &[u8; PREAMBLE_LEN]) -> Result<(), PreambleError> {
    if bytes[..CONTAINER_AT] != MAGIC {
        return Err(PreambleError::Magic);
    }
    if crc32c::checksum(&bytes[..PREAMBLE_CRC_AT]) != u32_at(bytes, PREAMBLE_CRC_AT) {
        return Err(PreambleError::Checksum);
    }
    let fields = [
        (
            "container version",
            CONTAINER_AT,
            u32::from(CONTAINER_VERSION),
        ),
        ("codec", CODEC_AT, u32::from(CODEC_FIXED_LAYOUT)),
        ("schema ID", SCHEMA_ID_AT, u32::from(SCHEMA_ID)),
        (
            "schema version",
            SCHEMA_VERSION_AT,
            u32::from(SCHEMA_VERSION),
        ),
    ];
    for (field, at, expected) in fields {
        let found = u32::from(u16_at(bytes, at));
        if found != expected {
            return Err(PreambleError::Unsupported { field, found });
        }
    }
    let checksum = u32_at(bytes, CHECKSUM_AT);
    if checksum != CHECKSUM_CRC32C {
        return Err(PreambleError::Unsupported {
            field: "checksum algorithm",
            found: checksum,
        });
    }
    Ok(())
}

/// A payload that cannot be framed.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct OversizePayload(pub usize);

impl fmt::Display for OversizePayload {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "payload of {} bytes exceeds {MAX_PAYLOAD_LEN}", self.0)
    }
}

/// Appends one frame whose payload `encode` appends to the same buffer. The
/// checksum covers the length bytes and the payload, fed incrementally.
///
/// Transactional: if `encode` fails or the payload exceeds
/// [`MAX_PAYLOAD_LEN`], `out` is truncated back to its original length, so
/// the bytes before the frame are unchanged and no partial frame remains.
/// Truncation neither allocates nor copies.
pub fn append_frame<E: From<OversizePayload>>(
    out: &mut Vec<u8>,
    encode: impl FnOnce(&mut Vec<u8>) -> Result<(), E>,
) -> Result<(), E> {
    let start = out.len();
    out.extend_from_slice(&[0; FRAME_HEAD_LEN]);
    if let Err(error) = encode(out) {
        out.truncate(start);
        return Err(error);
    }
    let payload_start = start + FRAME_HEAD_LEN;
    let payload_len = out.len() - payload_start;
    let Some(length) = u32::try_from(payload_len)
        .ok()
        .filter(|_| payload_len <= MAX_PAYLOAD_LEN)
    else {
        out.truncate(start);
        return Err(OversizePayload(payload_len).into());
    };
    let length = length.to_le_bytes();
    let mut crc = Crc32c::new();
    crc.update(&length);
    crc.update(&out[payload_start..]);
    out[start..start + 4].copy_from_slice(&length);
    out[start + 4..payload_start].copy_from_slice(&crc.finish().to_le_bytes());
    Ok(())
}

/// Why a frame cannot be read.
#[derive(Debug)]
pub enum FrameError {
    Io(io::Error),
    /// The stream ends inside the frame.
    Truncated,
    /// The declared length exceeds [`MAX_PAYLOAD_LEN`]. Checked before any
    /// payload byte is read or any buffer grows.
    Length(u32),
    Checksum,
}

impl From<io::Error> for FrameError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

/// Fills `out` completely, mapping a short stream to [`FrameError::Truncated`].
pub fn read_exact(input: &mut impl BufRead, out: &mut [u8]) -> Result<(), FrameError> {
    input.read_exact(out).map_err(|error| match error.kind() {
        io::ErrorKind::UnexpectedEof => FrameError::Truncated,
        _ => FrameError::Io(error),
    })
}

/// Reads one frame into `payload` and returns the payload length, or `None`
/// at a clean end of stream. `payload` keeps its largest size, so a reader at
/// steady state does not allocate.
pub fn read_frame(
    input: &mut impl BufRead,
    payload: &mut Vec<u8>,
) -> Result<Option<usize>, FrameError> {
    if input.fill_buf()?.is_empty() {
        return Ok(None);
    }
    let mut head = [0_u8; FRAME_HEAD_LEN];
    read_exact(input, &mut head)?;
    let mut length_bytes = [0_u8; 4];
    length_bytes.copy_from_slice(&head[..4]);
    let mut crc_bytes = [0_u8; 4];
    crc_bytes.copy_from_slice(&head[4..]);
    let length = u32::from_le_bytes(length_bytes);
    let payload_len = usize::try_from(length)
        .ok()
        .filter(|&len| len <= MAX_PAYLOAD_LEN)
        .ok_or(FrameError::Length(length))?;
    if payload.len() < payload_len {
        payload.resize(payload_len, 0);
    }
    let body = &mut payload[..payload_len];
    read_exact(input, body)?;
    let mut crc = Crc32c::new();
    crc.update(&length_bytes);
    crc.update(body);
    if crc.finish() != u32::from_le_bytes(crc_bytes) {
        return Err(FrameError::Checksum);
    }
    Ok(Some(payload_len))
}

#[cfg(test)]
mod tests {
    use super::{FRAME_HEAD_LEN, MAX_PAYLOAD_LEN, OversizePayload, append_frame};

    #[derive(Debug, Eq, PartialEq)]
    enum Failure {
        Encode,
        Oversize(usize),
    }

    impl From<OversizePayload> for Failure {
        fn from(error: OversizePayload) -> Self {
            Self::Oversize(error.0)
        }
    }

    #[test]
    fn a_failed_frame_leaves_the_buffer_unchanged() {
        let mut out = b"earlier frames".to_vec();
        let before = out.clone();
        // The encoder fails after writing part of its payload.
        let result = append_frame(&mut out, |out| {
            out.extend_from_slice(b"partial payload");
            Err(Failure::Encode)
        });
        assert_eq!(result, Err(Failure::Encode));
        assert_eq!(out, before);

        out.reserve(MAX_PAYLOAD_LEN + 2 * FRAME_HEAD_LEN);
        let capacity = out.capacity();
        let result = append_frame(&mut out, |out| {
            out.resize(out.len() + MAX_PAYLOAD_LEN + 1, 0xAB);
            Ok::<(), Failure>(())
        });
        assert_eq!(result, Err(Failure::Oversize(MAX_PAYLOAD_LEN + 1)));
        assert_eq!(out, before);
        assert_eq!(out.capacity(), capacity, "no reallocation");

        // The largest payload still frames, after the earlier bytes.
        append_frame(&mut out, |out| {
            out.resize(out.len() + MAX_PAYLOAD_LEN, 0xCD);
            Ok::<(), Failure>(())
        })
        .expect("bound is inclusive");
        assert_eq!(&out[..before.len()], before.as_slice());
        assert_eq!(out.len(), before.len() + FRAME_HEAD_LEN + MAX_PAYLOAD_LEN);
        assert_eq!(out.capacity(), capacity, "no reallocation");
    }
}
