//! The capture owner: one thread that encodes every record and performs every
//! blocking file operation.
//!
//! # Trusted producer invariants and persistence-boundary checks
//!
//! The source (`mm-hyperliquid`) validates venue input before it publishes a
//! snapshot: exact decimal parsing, side order, crossing, depth, nonzero
//! levels, source-time tolerances, deduplication and freshness. The live view
//! trusts those invariants. Some of them (decimal text, wall-clock tolerance,
//! deduplication, freshness) leave no trace in a record and cannot be checked
//! here; they remain producer invariants.
//!
//! The persistence boundary does not rely on trust. Before a frame reaches
//! the file, the writer decodes the bytes it has just encoded with the
//! reader's layout decoder and applies the reader's qualification rules
//! ([`Qualifier`]): contiguous record sequence, generation lifecycle,
//! snapshot sequence and source-time order, instrument, depth, nonzero
//! levels, side order and crossing, and at completion the footer count with
//! no open generation. A violation fails the run before the record is written,
//! and the capture is never published. Hence every published capture
//! qualifies, whatever the producer did. The rules exist once, in
//! `qualify.rs`; the writer reuses buffers sized at start and allocates
//! nothing per record.
//!
//! # Publication states
//!
//! - **Unpublished**: the destination name was not created by this run. Only
//!   the unique `.partial` file exists. Every failure before the hard link
//!   leaves this state.
//! - **Published, durable**: the hard link exists and the parent directory
//!   was synced after it ([`DirectorySync::Synced`]).
//! - **Published, directory durability uncertain**: the hard link exists and
//!   the file contents are synced, but the directory entry was not confirmed
//!   durable, because the sync failed ([`DirectorySync::Failed`]) or the
//!   platform offers no directory sync through the standard library
//!   ([`DirectorySync::Unsupported`], Windows). A crash may lose the name.
//!   This is reported, never presented as durable.

use super::container::{self, FRAME_HEAD_LEN, OversizePayload};
use super::header::{Header, HeaderError};
use super::layout::{self, EncodeError};
use super::qualify::{CaptureSummary, Qualifier};
use super::reader::VerifyError;
use mm_domain::BookLevel;
use mm_engine::{CaptureMessage, FeedRecord};
use mm_hyperliquid::{FeedGate, LatencyHistogram, stats::Counter};
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;
use tokio::sync::mpsc::{self, error::TryRecvError};

const FILE_BUFFER_BYTES: usize = 64 * 1_024;

/// Durability of the published name.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum DirectorySync {
    /// The parent directory was synced after the link: the name survives a
    /// crash.
    Synced,
    /// The standard library offers no directory sync on this platform
    /// (Windows). The name's durability is not established.
    Unsupported,
    /// Syncing the parent directory failed. The name's durability is not
    /// established.
    Failed(String),
}

/// A capture that is visible under its final name.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Publication {
    pub directory: DirectorySync,
    /// The `.partial` name could not be removed and still links to the same
    /// bytes. It never qualifies.
    pub partial_left: bool,
}

impl Publication {
    /// True only when the directory entry was confirmed durable.
    pub fn is_durable(&self) -> bool {
        self.directory == DirectorySync::Synced
    }
}

/// Destination of a capture stream.
pub trait CaptureSink: Write + Send {
    /// Makes every written byte durable.
    fn sync(&mut self) -> io::Result<()>;

    /// Exposes the synced capture under its final name. An error means the
    /// capture is unpublished; `Ok` reports how durable the name is.
    fn publish(&mut self) -> io::Result<Publication>;
}

#[derive(Debug)]
pub enum CaptureError {
    /// The requested output path cannot hold a new capture.
    Destination(String),
    Io(io::Error),
    /// The run header cannot be carried by a capture.
    Header(HeaderError),
    /// A record breaks a bound of the format or of the header.
    Encode(EncodeError),
    /// A record is missing or repeated in the incoming stream, or the
    /// completion count differs from the records written.
    Sequence {
        expected: u64,
        found: u64,
    },
    /// A record breaks a qualification rule; it was not written.
    Rejected(VerifyError),
    /// The source stopped without declaring the stream complete.
    Abandoned,
}

impl fmt::Display for CaptureError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Destination(detail) => write!(f, "unusable capture path: {detail}"),
            Self::Io(error) => write!(f, "capture I/O failed: {error}"),
            Self::Header(error) => write!(f, "capture header refused: {error}"),
            Self::Encode(error) => write!(f, "capture encoding failed: {error}"),
            Self::Sequence { expected, found } => {
                write!(f, "capture expected record {expected} and received {found}")
            }
            Self::Rejected(error) => write!(f, "capture record rejected: {error}"),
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

impl From<OversizePayload> for CaptureError {
    fn from(error: OversizePayload) -> Self {
        Self::Encode(error.into())
    }
}

impl From<VerifyError> for CaptureError {
    fn from(error: VerifyError) -> Self {
        match error {
            VerifyError::RecordSequence {
                expected, found, ..
            } => Self::Sequence { expected, found },
            other => Self::Rejected(other),
        }
    }
}

/// A new output file, a capture or a diagnostic export. Bytes go to a unique
/// `.partial` file; the requested name appears only after a clean close.
#[derive(Debug)]
pub struct CaptureFile {
    writer: BufWriter<File>,
    partial: PathBuf,
    destination: PathBuf,
}

impl CaptureFile {
    /// Proves the location is writable and the final name is free.
    pub fn create(destination: &Path, run_id: &str) -> Result<Self, CaptureError> {
        let unusable = |detail: &str| {
            CaptureError::Destination(format!("{}: {detail}", destination.display()))
        };
        let name = destination
            .file_name()
            .ok_or_else(|| unusable("no file name"))?;
        if destination.extension().is_some_and(|ext| ext == "partial") {
            return Err(unusable("the .partial extension is reserved"));
        }
        // `symlink_metadata` also reports a dangling link as occupied.
        match fs::symlink_metadata(destination) {
            Ok(_) => return Err(unusable("already exists")),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(unusable(&error.to_string())),
        }
        let mut partial_name = name.to_os_string();
        partial_name.push(format!(".{run_id}.partial"));
        let partial = destination.with_file_name(partial_name);
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&partial)
            .map_err(|error| unusable(&error.to_string()))?;
        Ok(Self {
            writer: BufWriter::with_capacity(FILE_BUFFER_BYTES, file),
            partial,
            destination: destination.to_owned(),
        })
    }

    pub fn partial_path(&self) -> &Path {
        &self.partial
    }

    /// Removes the partial file of a run that never started.
    pub fn discard(self) -> io::Result<()> {
        let Self {
            writer, partial, ..
        } = self;
        drop(writer);
        fs::remove_file(partial)
    }
}

impl Write for CaptureFile {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.writer.write(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.writer.flush()
    }
}

impl CaptureSink for CaptureFile {
    fn sync(&mut self) -> io::Result<()> {
        self.writer.flush()?;
        self.writer.get_ref().sync_all()
    }

    fn publish(&mut self) -> io::Result<Publication> {
        publish_with(&FileSystem, &self.partial, &self.destination)
    }
}

/// The file system operations of publication, replaceable in tests.
trait PublishSteps {
    fn hard_link(&self, from: &Path, to: &Path) -> io::Result<()>;
    fn remove_file(&self, path: &Path) -> io::Result<()>;
    fn sync_directory(&self, directory: &Path) -> DirectorySync;
}

struct FileSystem;

impl PublishSteps for FileSystem {
    fn hard_link(&self, from: &Path, to: &Path) -> io::Result<()> {
        fs::hard_link(from, to)
    }

    fn remove_file(&self, path: &Path) -> io::Result<()> {
        fs::remove_file(path)
    }

    fn sync_directory(&self, directory: &Path) -> DirectorySync {
        if cfg!(unix) {
            match File::open(directory).and_then(|handle| handle.sync_all()) {
                Ok(()) => DirectorySync::Synced,
                Err(error) => DirectorySync::Failed(error.to_string()),
            }
        } else {
            DirectorySync::Unsupported
        }
    }
}

/// Link, then remove the partial name, then sync the directory.
///
/// A hard link fails when the destination exists, so publication never
/// overwrites a file, even one created during the run. Before the link the
/// capture is unpublished and an error is returned. After the link it is
/// published whatever happens next, so later failures are reported in the
/// [`Publication`] instead of as an error that would deny the visible file.
fn publish_with(
    steps: &impl PublishSteps,
    partial: &Path,
    destination: &Path,
) -> io::Result<Publication> {
    steps.hard_link(partial, destination)?;
    let partial_left = match steps.remove_file(partial) {
        Ok(()) => false,
        Err(error) => {
            tracing::warn!(%error, "published capture keeps its partial name too");
            true
        }
    };
    let parent = destination
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let directory = steps.sync_directory(parent);
    if let DirectorySync::Failed(error) = &directory {
        tracing::warn!(%error, "published capture; directory durability not established");
    }
    Ok(Publication {
        directory,
        partial_left,
    })
}

#[derive(Debug, Default)]
pub struct CaptureStats {
    pub records: Counter,
    pub bytes: Counter,
    /// Encoding, persistence-boundary qualification and buffered write of one
    /// record.
    pub write_latency: LatencyHistogram,
    backlog_peak: AtomicU64,
}

impl CaptureStats {
    /// Highest number of queued messages seen by the writer.
    pub fn backlog_peak(&self) -> u64 {
        self.backlog_peak.load(Ordering::Relaxed)
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CaptureReport {
    pub records: u64,
    pub snapshots: u64,
    pub bytes: u64,
    pub publication: Publication,
}

pub struct CaptureWriter<S> {
    sink: S,
    /// Reused for every frame. Sized for the largest snapshot the header
    /// allows, so steady-state encoding does not allocate.
    frame: Vec<u8>,
    /// Decoded sides of the frame being checked, reserved at `max_depth`.
    bids: Vec<BookLevel>,
    asks: Vec<BookLevel>,
    /// Per-side level limit declared by the header.
    max_depth: usize,
    qualifier: Qualifier,
    /// Totals of the records written; holds the header.
    summary: CaptureSummary,
    stats: Arc<CaptureStats>,
}

/// Frame bytes of a snapshot with `max_depth` levels on both sides.
fn max_snapshot_frame(max_depth: usize) -> usize {
    container::FRAME_HEAD_LEN
        + layout::PREFIX_LEN
        + usize::from(layout::SNAPSHOT_BLOCK_LEN)
        + 2 * max_depth * layout::LEVEL_LEN
}

impl<S: CaptureSink> CaptureWriter<S> {
    /// Validates the header, then writes and flushes the preamble and the
    /// header frame.
    pub fn new(
        mut sink: S,
        header: Header,
        stats: Arc<CaptureStats>,
    ) -> Result<Self, CaptureError> {
        header.validate().map_err(CaptureError::Header)?;
        let max_depth = header.max_depth().map_err(CaptureError::Header)?;
        let mut frame = Vec::with_capacity(max_snapshot_frame(max_depth));
        frame.extend_from_slice(&container::preamble());
        container::append_frame(&mut frame, |out| {
            header.encode(out).map_err(CaptureError::Header)
        })?;
        sink.write_all(&frame)?;
        sink.flush()?;
        stats.bytes.add(frame.len() as u64);
        let bytes = frame.len() as u64;
        Ok(Self {
            sink,
            frame,
            bids: Vec::with_capacity(max_depth),
            asks: Vec::with_capacity(max_depth),
            max_depth,
            qualifier: Qualifier::default(),
            summary: CaptureSummary::new(header, bytes),
            stats,
        })
    }

    /// Counters that stay readable while the writer runs on its thread.
    pub fn stats(&self) -> Arc<CaptureStats> {
        Arc::clone(&self.stats)
    }

    /// Consumes the stream until completion, on a thread that may block.
    ///
    /// Any failure latches the gate before the queue closes, so the source
    /// cannot reopen it.
    pub fn run(
        mut self,
        mut messages: mpsc::Receiver<CaptureMessage>,
        gate: &FeedGate,
    ) -> Result<CaptureReport, CaptureError> {
        let result = self.drain(&mut messages);
        if let Err(error) = &result {
            gate.latch_failure();
            tracing::error!(%error, "capture failed; the run is incomplete");
        }
        result
    }

    fn drain(
        &mut self,
        messages: &mut mpsc::Receiver<CaptureMessage>,
    ) -> Result<CaptureReport, CaptureError> {
        loop {
            let message = match messages.try_recv() {
                Ok(message) => message,
                Err(TryRecvError::Empty) => {
                    // Idle: hand buffered bytes to the OS before sleeping.
                    self.sink.flush()?;
                    messages.blocking_recv().ok_or(CaptureError::Abandoned)?
                }
                Err(TryRecvError::Disconnected) => return Err(CaptureError::Abandoned),
            };
            self.stats
                .backlog_peak
                .fetch_max(messages.len() as u64 + 1, Ordering::Relaxed);
            match message {
                CaptureMessage::Record(record) => self.append(&record)?,
                CaptureMessage::Complete { last_record_seq } => {
                    return self.finish(last_record_seq);
                }
            }
        }
    }

    /// Decodes the frame in `self.frame` with the reader's decoder and
    /// applies the qualification rules. The summary changes only on success.
    fn qualify_frame(&mut self) -> Result<(), CaptureError> {
        let frame_number = self.summary.records + 2;
        let record = layout::decode_record(
            &self.frame[FRAME_HEAD_LEN..],
            self.max_depth,
            &mut self.bids,
            &mut self.asks,
        )
        .map_err(|error| {
            CaptureError::Rejected(VerifyError::Decode {
                frame: frame_number,
                offset: self.summary.bytes,
                error,
            })
        })?;
        self.qualifier
            .apply(&record, frame_number, &mut self.summary)?;
        self.summary.bytes += self.frame.len() as u64;
        Ok(())
    }

    fn append(&mut self, record: &FeedRecord) -> Result<(), CaptureError> {
        let started = Instant::now();
        self.frame.clear();
        let max_depth = self.max_depth;
        container::append_frame(&mut self.frame, |out| {
            layout::encode_feed_record(record, max_depth, out)
        })
        .map_err(CaptureError::Encode)?;
        self.qualify_frame()?;
        self.write_frame()?;
        self.stats.records.increment();
        self.stats.write_latency.record(started.elapsed());
        Ok(())
    }

    fn finish(&mut self, last_record_seq: u64) -> Result<CaptureReport, CaptureError> {
        self.frame.clear();
        container::append_frame(&mut self.frame, |out| {
            layout::encode_footer(last_record_seq, out);
            Ok::<(), EncodeError>(())
        })
        .map_err(CaptureError::Encode)?;
        // Refuses a wrong count or an open generation.
        self.qualify_frame()?;
        self.write_frame()?;
        self.sink.flush()?;
        self.sink.sync()?;
        let publication = self.sink.publish()?;
        Ok(CaptureReport {
            records: self.summary.records,
            snapshots: self.summary.snapshots,
            bytes: self.stats.bytes.get(),
            publication,
        })
    }

    fn write_frame(&mut self) -> Result<(), CaptureError> {
        self.sink.write_all(&self.frame)?;
        self.stats.bytes.add(self.frame.len() as u64);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::{DirectorySync, PublishSteps, publish_with};
    use std::cell::RefCell;
    use std::io;
    use std::path::Path;

    /// Records each step and fails the ones it is told to.
    #[derive(Default)]
    struct Steps {
        fail_link: bool,
        fail_remove: bool,
        directory: Option<DirectorySync>,
        calls: RefCell<Vec<&'static str>>,
    }

    impl PublishSteps for Steps {
        fn hard_link(&self, _: &Path, _: &Path) -> io::Result<()> {
            self.calls.borrow_mut().push("link");
            if self.fail_link {
                return Err(io::Error::from(io::ErrorKind::AlreadyExists));
            }
            Ok(())
        }

        fn remove_file(&self, _: &Path) -> io::Result<()> {
            self.calls.borrow_mut().push("remove");
            if self.fail_remove {
                return Err(io::Error::other("injected remove failure"));
            }
            Ok(())
        }

        fn sync_directory(&self, directory: &Path) -> DirectorySync {
            assert_eq!(directory, Path::new("dir"));
            self.calls.borrow_mut().push("sync");
            self.directory.clone().unwrap_or(DirectorySync::Synced)
        }
    }

    fn publish(steps: &Steps) -> io::Result<super::Publication> {
        publish_with(
            steps,
            Path::new("dir/a.mmcap.run.partial"),
            Path::new("dir/a.mmcap"),
        )
    }

    #[test]
    fn a_failed_link_leaves_the_capture_unpublished() {
        let steps = Steps {
            fail_link: true,
            ..Steps::default()
        };
        assert!(publish(&steps).is_err());
        assert_eq!(*steps.calls.borrow(), ["link"]);
    }

    #[test]
    fn every_stage_after_the_link_is_reported_not_hidden() {
        let steps = Steps::default();
        let publication = publish(&steps).expect("published");
        assert!(publication.is_durable());
        assert!(!publication.partial_left);
        assert_eq!(*steps.calls.borrow(), ["link", "remove", "sync"]);

        let steps = Steps {
            fail_remove: true,
            ..Steps::default()
        };
        let publication = publish(&steps).expect("published");
        assert!(publication.partial_left);
        assert!(publication.is_durable(), "the directory was still synced");

        for directory in [
            DirectorySync::Failed("injected".into()),
            DirectorySync::Unsupported,
        ] {
            let steps = Steps {
                directory: Some(directory.clone()),
                ..Steps::default()
            };
            let publication = publish(&steps).expect("published");
            assert_eq!(publication.directory, directory);
            assert!(!publication.is_durable());
        }
    }
}
