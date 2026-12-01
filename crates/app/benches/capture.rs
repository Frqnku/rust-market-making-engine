//! Release-mode measurements of the production capture format.
//!
//! ```text
//! cargo bench -p mm-app --bench capture -- codec [OPS]
//! cargo bench -p mm-app --bench capture -- capture <DIR> [SNAPSHOTS]
//! cargo bench -p mm-app --bench capture -- flushed <DIR> [RECORDS]
//! cargo bench -p mm-app --bench capture -- replay <FILE> [PASSES]
//! ```
//!
//! `codec` times single operations on 4,096 distinct snapshots per depth (the
//! same generator and seeds as the capture encoding study). `capture` writes
//! the study's high-frequency stream (20 levels, a generation every 10,000
//! snapshots) through the production writer and file with a saturated queue.
//! `flushed` times the live path, one record encoded, written and flushed at a
//! time. `replay` reads a capture with a warm page cache. Output is CSV on
//! stdout with a header line.

#[path = "../tests/common/mod.rs"]
mod common;

use common::{Rng, header, stream, walk_side};
use mm_app::capture::container::{append_frame, read_frame};
use mm_app::capture::crc32c;
use mm_app::capture::layout::{decode_record, encode_feed_record};
use mm_app::capture::{
    CaptureFile, CaptureReader, CaptureSink, CaptureStats, CaptureWriter, Publication, Record,
};
use mm_domain::{InstrumentId, UnixMillis, ValidatedBookSnapshot};
use mm_engine::{CaptureMessage, FeedEvent, FeedRecord, MarketDataUpdate, MonotonicNanos};
use mm_hyperliquid::FeedGate;
use std::hint::black_box;
use std::io::{self, Write};
use std::num::NonZeroU64;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

const POOL: usize = 4_096;
const WARMUP: usize = 20_000;
const MAX_DEPTH: usize = 64;

fn nonzero(value: u64) -> NonZeroU64 {
    NonZeroU64::new(value).expect("nonzero")
}

/// The study's codec dataset: distinct snapshots of one depth.
fn pool(depth: usize) -> Vec<FeedRecord> {
    let mut rng = Rng(0x5eed_0000 + depth as u64);
    (0..POOL as u64)
        .map(|i| {
            let mid = 60_000_000_000 + rng.below(40_000) * 1_000_000;
            let bids = walk_side(&mut rng, mid - 1_000_000, depth, false);
            let asks = walk_side(&mut rng, mid + 1_000_000, depth, true);
            FeedRecord {
                record_seq: nonzero(i + 2),
                event: FeedEvent::Snapshot(Arc::new(MarketDataUpdate {
                    generation: nonzero(1),
                    sequence: nonzero(i + 1),
                    received_at: MonotonicNanos::new(1_000_000_000 + i * 500_123_457),
                    snapshot: ValidatedBookSnapshot::new(
                        InstrumentId::new(1).expect("nonzero"),
                        UnixMillis::new(1_800_000_000_000 + i * 500),
                        bids,
                        asks,
                    )
                    .expect("valid book"),
                })),
            }
        })
        .collect()
}

/// Nearest-rank percentile of sorted samples.
fn percentile(sorted: &[u64], fraction: f64) -> u64 {
    let rank = ((fraction * sorted.len() as f64).ceil() as usize).clamp(1, sorted.len());
    sorted[rank - 1]
}

/// Times `operation(i)` individually for percentiles, then `ops` operations
/// under one timer for the mean.
fn measure(name: &str, depth: usize, ops: usize, mut operation: impl FnMut(usize)) {
    for i in 0..WARMUP {
        operation(i % POOL);
    }
    let mut samples = Vec::with_capacity(ops);
    for i in 0..ops {
        let started = Instant::now();
        operation(i % POOL);
        samples.push(started.elapsed().as_nanos() as u64);
    }
    samples.sort_unstable();
    let started = Instant::now();
    for i in 0..ops {
        operation(i % POOL);
    }
    let mean = started.elapsed().as_nanos() as f64 / ops as f64;
    println!(
        "codec,{},{name},{depth},{},{},{},{},{},{mean:.1},{:.2}",
        crc32c::IMPLEMENTATION,
        ops,
        percentile(&samples, 0.50),
        percentile(&samples, 0.95),
        percentile(&samples, 0.99),
        percentile(&samples, 0.999),
        1_000.0 / mean
    );
}

fn codec(ops: usize) {
    println!("kind,crc,operation,depth,ops,p50_ns,p95_ns,p99_ns,p99_9_ns,mean_ns,m_ops_per_s");
    let mut sink = 0_u64;
    measure("timer", 0, ops, |i| {
        sink = sink.wrapping_add(black_box(i) as u64)
    });
    for depth in [5, 20, 64] {
        let records = pool(depth);
        let payloads: Vec<Vec<u8>> = records
            .iter()
            .map(|record| {
                let mut payload = Vec::new();
                encode_feed_record(record, MAX_DEPTH, &mut payload).expect("encode");
                payload
            })
            .collect();
        let frames: Vec<Vec<u8>> = payloads
            .iter()
            .map(|payload| {
                let mut frame = Vec::new();
                append_frame(&mut frame, |out| {
                    out.extend_from_slice(payload);
                    Ok::<(), mm_app::capture::EncodeError>(())
                })
                .expect("frame");
                frame
            })
            .collect();
        println!("size,payload_bytes,{depth},{},,,,,,", payloads[0].len());
        let mut out = Vec::with_capacity(64 * 1_024);
        let mut payload = Vec::with_capacity(64 * 1_024);
        let (mut bids, mut asks) = (Vec::with_capacity(MAX_DEPTH), Vec::with_capacity(MAX_DEPTH));
        measure("encode", depth, ops, |i| {
            out.clear();
            encode_feed_record(black_box(&records[i]), MAX_DEPTH, &mut out).expect("encode");
            black_box(&out);
        });
        measure("crc32c", depth, ops, |i| {
            black_box(crc32c::checksum(black_box(&payloads[i])));
        });
        measure("encode_framed", depth, ops, |i| {
            out.clear();
            append_frame(&mut out, |out| {
                encode_feed_record(black_box(&records[i]), MAX_DEPTH, out)
            })
            .expect("encode");
            black_box(&out);
        });
        measure("decode", depth, ops, |i| {
            let record = decode_record(black_box(&payloads[i]), MAX_DEPTH, &mut bids, &mut asks)
                .expect("decode");
            black_box(record);
        });
        measure("decode_framed", depth, ops, |i| {
            let mut input = black_box(frames[i].as_slice());
            let length = read_frame(&mut input, &mut payload)
                .expect("frame")
                .expect("present");
            let record =
                decode_record(&payload[..length], MAX_DEPTH, &mut bids, &mut asks).expect("decode");
            black_box(record);
        });
        measure("decode_owned", depth, ops, |i| {
            let record = decode_record(black_box(&payloads[i]), MAX_DEPTH, &mut bids, &mut asks)
                .expect("decode");
            black_box(record.to_feed_record());
        });
        measure("decode_framed_owned", depth, ops, |i| {
            let mut input = black_box(frames[i].as_slice());
            let length = read_frame(&mut input, &mut payload)
                .expect("frame")
                .expect("present");
            let record =
                decode_record(&payload[..length], MAX_DEPTH, &mut bids, &mut asks).expect("decode");
            black_box(record.to_feed_record());
        });
    }
    black_box(sink);
}

/// Times the durability steps of the wrapped file.
struct TimedFile {
    inner: CaptureFile,
    sync_ns: Arc<AtomicU64>,
    publish_ns: Arc<AtomicU64>,
}

impl Write for TimedFile {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.inner.write(bytes)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

impl CaptureSink for TimedFile {
    fn sync(&mut self) -> io::Result<()> {
        let started = Instant::now();
        let result = self.inner.sync();
        self.sync_ns
            .store(started.elapsed().as_nanos() as u64, Ordering::Relaxed);
        result
    }
    fn publish(&mut self) -> io::Result<Publication> {
        let started = Instant::now();
        let result = self.inner.publish();
        self.publish_ns
            .store(started.elapsed().as_nanos() as u64, Ordering::Relaxed);
        result
    }
}

fn capture(directory: &Path, snapshots: u64) -> PathBuf {
    let records = stream(snapshots, 20, 10_000);
    let count = records.len() as u64;
    let path = directory.join("bench-capture.mmcap");
    let _ = std::fs::remove_file(&path);
    let (sender, receiver) = tokio::sync::mpsc::channel(records.len() + 1);
    for record in records {
        sender
            .try_send(CaptureMessage::Record(record))
            .expect("capacity");
    }
    sender
        .try_send(CaptureMessage::Complete {
            last_record_seq: count,
        })
        .expect("capacity");
    drop(sender);
    let (sync_ns, publish_ns) = (Arc::new(AtomicU64::new(0)), Arc::new(AtomicU64::new(0)));
    let stats = Arc::new(CaptureStats::default());
    let started = Instant::now();
    let file = TimedFile {
        inner: CaptureFile::create(&path, "bench").expect("create"),
        sync_ns: Arc::clone(&sync_ns),
        publish_ns: Arc::clone(&publish_ns),
    };
    let report = CaptureWriter::new(file, header(), Arc::clone(&stats))
        .expect("header")
        .run(receiver, &FeedGate::new())
        .expect("capture");
    let total = started.elapsed().as_nanos() as u64;
    let bytes = std::fs::metadata(&path).expect("published").len();
    assert_eq!(report.bytes, bytes);
    let (sync, publish) = (
        sync_ns.load(Ordering::Relaxed),
        publish_ns.load(Ordering::Relaxed),
    );
    println!(
        "kind,crc,records,snapshots,bytes,total_ns,sync_ns,publish_ns,records_per_s,bytes_per_snapshot_record"
    );
    println!(
        "capture,{},{count},{snapshots},{bytes},{total},{sync},{publish},{:.0},{:.1}",
        crc32c::IMPLEMENTATION,
        count as f64 / (total as f64 / 1e9),
        bytes as f64 / count as f64
    );
    path
}

/// The live path: each record is encoded, written and flushed on its own.
fn flushed(directory: &Path, count: usize) {
    let records = pool(20);
    let path = directory.join("bench-flushed.mmcap");
    let _ = std::fs::remove_file(&path);
    let mut file = CaptureFile::create(&path, "bench").expect("create");
    let mut frame = Vec::with_capacity(64 * 1_024);
    let mut samples = Vec::with_capacity(count);
    for i in 0..WARMUP + count {
        let started = Instant::now();
        frame.clear();
        append_frame(&mut frame, |out| {
            encode_feed_record(&records[i % POOL], MAX_DEPTH, out)
        })
        .expect("encode");
        file.write_all(&frame).expect("write");
        file.flush().expect("flush");
        if i >= WARMUP {
            samples.push(started.elapsed().as_nanos() as u64);
        }
    }
    file.discard().expect("discard");
    samples.sort_unstable();
    let mean = samples.iter().sum::<u64>() as f64 / count as f64;
    println!("kind,crc,records,p50_ns,p95_ns,p99_ns,p99_9_ns,mean_ns");
    println!(
        "flushed,{},{count},{},{},{},{},{mean:.0}",
        crc32c::IMPLEMENTATION,
        percentile(&samples, 0.50),
        percentile(&samples, 0.95),
        percentile(&samples, 0.99),
        percentile(&samples, 0.999)
    );
}

/// Linux peak resident set size in kibibytes.
fn peak_rss_kib() -> Option<u64> {
    std::fs::read_to_string("/proc/self/status")
        .ok()?
        .lines()
        .find_map(|line| line.strip_prefix("VmHWM:"))?
        .split_whitespace()
        .next()?
        .parse()
        .ok()
}

/// Order-sensitive digest of the owned events, so the work is not elided.
fn digest(state: u64, record: &FeedRecord) -> u64 {
    let mut state = state ^ record.record_seq.get();
    if let FeedEvent::Snapshot(update) = &record.event {
        for level in update.snapshot.bids().iter().chain(update.snapshot.asks()) {
            state = (state ^ level.price.atoms() ^ level.quantity.atoms())
                .wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
    state
}

fn replay_pass(path: &Path, mode: &str) -> (u64, u64) {
    match mode {
        "read" => {
            use std::io::Read;
            let mut file = std::fs::File::open(path).expect("open");
            let mut buffer = vec![0_u8; 64 * 1_024];
            let mut total = 0;
            loop {
                let read = file.read(&mut buffer).expect("read");
                if read == 0 {
                    break;
                }
                total += read as u64;
                black_box(&buffer);
            }
            (0, total)
        }
        "validate" => {
            let summary = CaptureReader::open(path)
                .expect("open")
                .finish()
                .expect("qualified");
            (summary.records, summary.bytes)
        }
        "owned" => {
            let mut reader = CaptureReader::open(path).expect("open");
            let mut state = 0;
            while let Some(record) = reader.next_record().expect("valid") {
                if !matches!(record, Record::Footer { .. }) {
                    let event = record.to_feed_record().expect("event");
                    state = digest(state, &event);
                }
            }
            black_box(state);
            (reader.summary().records, reader.summary().bytes)
        }
        other => panic!("unknown replay mode {other}"),
    }
}

fn replay(path: &Path, passes: u32) {
    println!("kind,crc,mode,pass,records,bytes,ns,records_per_s,mb_per_s,peak_rss_kib");
    for mode in ["read", "validate", "owned"] {
        replay_pass(path, mode);
        for pass in 0..passes {
            let started = Instant::now();
            let (records, bytes) = replay_pass(path, mode);
            let ns = started.elapsed().as_nanos() as u64;
            println!(
                "replay,{},{mode},{pass},{records},{bytes},{ns},{:.0},{:.1},{}",
                crc32c::IMPLEMENTATION,
                records as f64 / (ns as f64 / 1e9),
                bytes as f64 / 1e6 / (ns as f64 / 1e9),
                peak_rss_kib().map_or_else(|| "n/a".to_owned(), |kib| kib.to_string())
            );
        }
    }
}

fn main() {
    let arguments: Vec<String> = std::env::args()
        .skip(1)
        .filter(|argument| argument != "--bench")
        .collect();
    let number = |index: usize, default: u64| {
        arguments
            .get(index)
            .map_or(default, |text| text.parse().expect("number"))
    };
    match arguments.first().map(String::as_str) {
        Some("codec") => codec(number(1, 100_000) as usize),
        Some("capture") => {
            let directory = PathBuf::from(arguments.get(1).expect("directory"));
            capture(&directory, number(2, 200_000));
        }
        Some("flushed") => {
            let directory = PathBuf::from(arguments.get(1).expect("directory"));
            flushed(&directory, number(2, 100_000) as usize);
        }
        Some("replay") => {
            let path = PathBuf::from(arguments.get(1).expect("file"));
            replay(&path, number(2, 5) as u32);
        }
        // `cargo test --benches` and a bare `cargo bench` run nothing.
        _ => eprintln!("usage: capture codec|capture|flushed|replay ..."),
    }
}
