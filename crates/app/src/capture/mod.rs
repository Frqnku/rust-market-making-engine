//! Normalized market capture: binary container, schema version 2.
//!
//! A capture holds the observations this process accepted and the connection
//! discontinuities it detected. It cannot recover venue updates that were never
//! received, nor queue priority. The byte layout is specified in
//! `docs/specs/02b-binary-capture.md`.

pub mod container;
pub mod crc32c;
mod export;
mod header;
pub mod layout;
mod qualify;
mod reader;
mod writer;

pub use container::SCHEMA_VERSION;
pub use export::{ExportError, ExportReport, export_capture, export_stream};
pub use header::{
    ConfigRecord, ENVIRONMENT, Header, HeaderError, InstrumentRecord, MetadataRecord,
};
pub use layout::{BookSide, DecodeError, EncodeError, Record, SnapshotRecord};
pub use qualify::{CaptureSummary, EndReasonCounts};
pub use reader::{CaptureReader, VerifyError, verify_capture, verify_stream};
pub use writer::{
    CaptureError, CaptureFile, CaptureReport, CaptureSink, CaptureStats, CaptureWriter,
    DirectorySync, Publication,
};
