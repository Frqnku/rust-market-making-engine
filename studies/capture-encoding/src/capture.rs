//! The capture owner thread, generic over the format.
//!
//! This is the loop of the Lot 02 JSON Lines `CaptureWriter`, kept in
//! `legacy`: the same channel, the same flush when idle, one reused buffer and
//! one `write_all` per record, the same counters and per-record timing, and the
//! same footer, flush, sync and publication through the product `CaptureFile`.
//! A calibration run compares it with that writer on JSON Lines.

use crate::container::{Format, FormatError};
use crate::legacy::Header;
use crate::model::Input;
use mm_app::capture::{CaptureSink, CaptureStats};
use mm_engine::CaptureMessage;
use std::io::{self, Write};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;
use tokio::sync::mpsc::{self, error::TryRecvError};

pub fn run_writer<F: Format, S: CaptureSink>(
    mut sink: S,
    header: &Header,
    mut messages: mpsc::Receiver<CaptureMessage>,
    stats: Arc<CaptureStats>,
) -> Result<u64, FormatError> {
    let mut format = F::default();
    let mut line = Vec::with_capacity(16 * 1_024);
    let backlog = AtomicU64::new(0);
    format.write_header(header, &mut line)?;
    sink.write_all(&line)?;
    stats.bytes.add(line.len() as u64);
    sink.flush()?;
    let mut next = 1_u64;
    loop {
        let message = match messages.try_recv() {
            Ok(message) => message,
            Err(TryRecvError::Empty) => {
                sink.flush()?;
                messages
                    .blocking_recv()
                    .ok_or(FormatError::Invalid("abandoned"))?
            }
            Err(TryRecvError::Disconnected) => return Err(FormatError::Invalid("abandoned")),
        };
        backlog.fetch_max(messages.len() as u64 + 1, Ordering::Relaxed);
        match message {
            CaptureMessage::Record(record) => {
                let started = Instant::now();
                if record.record_seq.get() != next {
                    return Err(FormatError::Invalid("record gap"));
                }
                line.clear();
                format.write_record(Input::Feed(&record), &mut line)?;
                sink.write_all(&line)?;
                stats.bytes.add(line.len() as u64);
                next += 1;
                stats.records.increment();
                stats.write_latency.record(started.elapsed());
            }
            CaptureMessage::Complete { last_record_seq } => {
                if last_record_seq != next - 1 {
                    return Err(FormatError::Invalid("completion count"));
                }
                line.clear();
                format.write_record(Input::Footer { last_record_seq }, &mut line)?;
                sink.write_all(&line)?;
                stats.bytes.add(line.len() as u64);
                sink.flush()?;
                sink.sync()?;
                sink.publish()?;
                return Ok(last_record_seq);
            }
        }
    }
}

/// Durations of the durability steps, in nanoseconds.
#[derive(Default)]
pub struct DurabilityTimes {
    pub sync_ns: AtomicU64,
    pub publish_ns: AtomicU64,
}

/// Times `sync` and `publish` of the wrapped sink.
pub struct TimedSink<S> {
    inner: S,
    times: Arc<DurabilityTimes>,
}

impl<S> TimedSink<S> {
    pub fn new(inner: S, times: Arc<DurabilityTimes>) -> Self {
        Self { inner, times }
    }
}

impl<S: CaptureSink> Write for TimedSink<S> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.inner.write(bytes)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

impl<S: CaptureSink> CaptureSink for TimedSink<S> {
    fn sync(&mut self) -> io::Result<()> {
        let started = Instant::now();
        let result = self.inner.sync();
        self.times
            .sync_ns
            .store(started.elapsed().as_nanos() as u64, Ordering::Relaxed);
        result
    }
    fn publish(&mut self) -> io::Result<mm_app::capture::Publication> {
        let started = Instant::now();
        let result = self.inner.publish();
        self.times
            .publish_ns
            .store(started.elapsed().as_nanos() as u64, Ordering::Relaxed);
        result
    }
}
