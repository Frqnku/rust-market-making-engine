//! Run header: the JSON payload of the first frame of a capture.
//!
//! The header is written once per run and read once per replay, so it keeps a
//! self-describing JSON object. Every `u64` is a decimal string, so a reader
//! limited to double precision keeps it exact. Unknown fields are rejected:
//! any change to the header is a new schema version.

use super::container::SCHEMA_VERSION;
use mm_domain::{MAX_BOOK_DEPTH, Price, Quantity};
use serde::{Deserialize, Serialize};
use std::fmt;
use std::io::Write;
use std::ops::RangeInclusive;

/// The only venue environment a capture may record.
pub const ENVIRONMENT: &str = "testnet";

/// Per-side depth a header may declare. Captures declaring more than the
/// shared book depth are no longer supported (Lot 03).
pub const DEPTH_RANGE: RangeInclusive<usize> = 1..=MAX_BOOK_DEPTH;

/// Decimal string encoding of `u64` header values.
pub(crate) mod text_u64 {
    use serde::de::Error as _;
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(value: &u64, serializer: S) -> Result<S::Ok, S::Error> {
        // Formats into the output buffer without an intermediate string.
        serializer.collect_str(value)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<u64, D::Error> {
        let text = <&str>::deserialize(deserializer)?;
        text.bytes()
            .all(|byte| byte.is_ascii_digit())
            .then(|| text.parse().ok())
            .flatten()
            .ok_or_else(|| D::Error::custom("expected a u64 decimal string"))
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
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

/// Version of the venue metadata the run resolved its instrument from.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct MetadataRecord {
    pub source: String,
    #[serde(with = "text_u64")]
    pub fetched_at_unix_ms: u64,
    pub universe_len: u32,
    #[serde(with = "text_u64")]
    pub response_bytes: u64,
    /// FNV-1a 64 of the response body.
    #[serde(with = "text_u64")]
    pub response_fingerprint: u64,
}

/// Effective configuration of the run.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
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
    /// Levels accepted per side. Bounds every snapshot of the capture.
    pub max_depth: u32,
    pub max_message_bytes: u32,
    pub market_queue: u32,
    pub capture_queue: u32,
}

/// Serialized as `{"kind":"header","schema_version":2,...}`.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Header {
    /// Equal to the schema version of the preamble.
    pub schema_version: u16,
    pub run_id: String,
    pub environment: String,
    #[serde(with = "text_u64")]
    pub started_at_unix_ms: u64,
    pub instrument: InstrumentRecord,
    pub metadata: MetadataRecord,
    pub config: ConfigRecord,
}

/// A header that a capture cannot carry.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum HeaderError {
    Json(String),
    SchemaVersion(u16),
    Environment,
    InstrumentId,
    PriceScale(u64),
    QuantityScale(u64),
    MaxDepth(u32),
}

impl fmt::Display for HeaderError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Json(detail) => write!(f, "header is not valid: {detail}"),
            Self::SchemaVersion(version) => write!(
                f,
                "header schema version {version} differs from {SCHEMA_VERSION}"
            ),
            Self::Environment => write!(f, "header environment is not {ENVIRONMENT}"),
            Self::InstrumentId => f.write_str("header instrument ID is zero"),
            Self::PriceScale(scale) => {
                write!(f, "price scale {scale} differs from {}", Price::SCALE)
            }
            Self::QuantityScale(scale) => {
                write!(f, "quantity scale {scale} differs from {}", Quantity::SCALE)
            }
            Self::MaxDepth(depth) => {
                write!(f, "max depth {depth} is outside {DEPTH_RANGE:?}")
            }
        }
    }
}

impl std::error::Error for HeaderError {}

impl Header {
    /// Checks every rule a reader relies on: schema version, environment, a
    /// nonzero instrument, the domain unit scales and a bounded depth.
    pub fn validate(&self) -> Result<(), HeaderError> {
        if self.schema_version != SCHEMA_VERSION {
            return Err(HeaderError::SchemaVersion(self.schema_version));
        }
        if self.environment != ENVIRONMENT {
            return Err(HeaderError::Environment);
        }
        if self.instrument.instrument_id == 0 {
            return Err(HeaderError::InstrumentId);
        }
        if self.instrument.price_scale != Price::SCALE {
            return Err(HeaderError::PriceScale(self.instrument.price_scale));
        }
        if self.instrument.quantity_scale != Quantity::SCALE {
            return Err(HeaderError::QuantityScale(self.instrument.quantity_scale));
        }
        self.max_depth()?;
        Ok(())
    }

    /// The validated per-side depth limit.
    pub fn max_depth(&self) -> Result<usize, HeaderError> {
        let depth = self.config.max_depth;
        usize::try_from(depth)
            .ok()
            .filter(|depth| DEPTH_RANGE.contains(depth))
            .ok_or(HeaderError::MaxDepth(depth))
    }

    /// Writes the tagged JSON object.
    pub(crate) fn to_writer(&self, writer: impl Write) -> serde_json::Result<()> {
        serde_json::to_writer(writer, &TaggedRef::Header(self))
    }

    /// Appends the JSON payload.
    pub fn encode(&self, out: &mut Vec<u8>) -> Result<(), HeaderError> {
        self.to_writer(out)
            .map_err(|error| HeaderError::Json(error.to_string()))
    }

    /// Parses and validates a JSON payload.
    pub fn decode(payload: &[u8]) -> Result<Self, HeaderError> {
        let Tagged::Header(header) = serde_json::from_slice(payload)
            .map_err(|error| HeaderError::Json(error.to_string()))?;
        header.validate()?;
        Ok(header)
    }
}

/// The `kind` tag. An internally tagged enum hands the remaining fields to
/// the struct, which keeps rejecting unknown ones.
#[derive(Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum TaggedRef<'a> {
    Header(&'a Header),
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum Tagged {
    Header(Header),
}
