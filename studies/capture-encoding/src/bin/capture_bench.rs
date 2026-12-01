//! End-to-end capture to a real file.
//!
//! `capture_bench saturated <format|production> <directory> <snapshots>`
//!   Fills the bounded channel first, then times the writer: header, every
//!   record, footer, flush, `sync_all` and hard-link publication. Every format
//!   uses the product `CaptureFile`. `production` runs the unmodified product
//!   `CaptureWriter`, as a calibration of the study harness.
//!
//! `capture_bench flushed <format> <directory> <records>`
//!   The live-rate path: the writer is idle between records, so each record is
//!   encoded, written and flushed to the operating system on its own. No sync.

use capture_encoding_study::capture::{DurabilityTimes, TimedSink, run_writer};
use capture_encoding_study::container::Format;
use capture_encoding_study::legacy::CaptureWriter;
use capture_encoding_study::model::Input;
use capture_encoding_study::stats::summarize;
use capture_encoding_study::{dataset, with_format};
use mm_app::capture::{CaptureFile, CaptureStats};
use mm_engine::{CaptureMessage, FeedRecord};
use std::io::Write;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Instant;
use tokio::sync::mpsc;

const DEPTH: usize = 20;
const PER_GENERATION: u64 = 10_000;

fn filled(records: Vec<FeedRecord>) -> mpsc::Receiver<CaptureMessage> {
    let last = records.len() as u64;
    let (sender, receiver) = mpsc::channel(records.len() + 1);
    for record in records {
        sender
            .try_send(CaptureMessage::Record(record))
            .expect("capacity");
    }
    sender
        .try_send(CaptureMessage::Complete {
            last_record_seq: last,
        })
        .expect("capacity");
    receiver
}

fn saturated(format: &str, directory: &Path, snapshots: u64) {
    let records = dataset::stream(snapshots, DEPTH, PER_GENERATION);
    let count = records.len() as u64;
    let path = directory.join(format!("{format}.cap"));
    let _ = std::fs::remove_file(&path);
    let times = Arc::new(DurabilityTimes::default());
    let stats = Arc::new(CaptureStats::default());
    let receiver = filled(records);
    let header = dataset::header();
    let started = Instant::now();
    let file = CaptureFile::create(&path, "bench").expect("create");
    let sink = TimedSink::new(file, Arc::clone(&times));
    if format == "production" {
        CaptureWriter::new(sink, header, Arc::clone(&stats))
            .expect("header")
            .run(receiver)
            .expect("capture");
    } else {
        with_format!(format, F => {
            run_writer::<F, _>(sink, &header, receiver, Arc::clone(&stats)).expect("capture");
        });
    }
    let total = started.elapsed().as_nanos() as u64;
    let sync = times.sync_ns.load(Ordering::Relaxed);
    let publish = times.publish_ns.load(Ordering::Relaxed);
    let bytes = std::fs::metadata(&path).expect("published").len();
    let latency = stats.write_latency.summary();
    // CSV: format,records,snapshots,bytes,total_ns,sync_ns,publish_ns
    println!("{format},{count},{snapshots},{bytes},{total},{sync},{publish}");
    eprintln!("{format} histogram per record: {latency:?}");
}

fn flushed<F: Format>(format: &str, directory: &Path, count: usize) {
    let records = dataset::pool(DEPTH);
    let path = directory.join(format!("{format}.flushed"));
    let _ = std::fs::remove_file(&path);
    let mut file = CaptureFile::create(&path, "bench").expect("create");
    let mut writer = F::default();
    let mut line = Vec::with_capacity(16 * 1_024);
    writer
        .write_header(&dataset::header(), &mut line)
        .expect("header");
    file.write_all(&line).expect("write");
    file.flush().expect("flush");
    let warmup = 2_000;
    let mut samples = Vec::with_capacity(count);
    for i in 0..warmup + count {
        let started = Instant::now();
        line.clear();
        writer
            .write_record(Input::Feed(&records[i % records.len()]), &mut line)
            .expect("encode");
        file.write_all(&line).expect("write");
        file.flush().expect("flush");
        if i >= warmup {
            samples.push(started.elapsed().as_nanos() as u64);
        }
    }
    file.discard().expect("discard");
    let s = summarize(&mut samples);
    // CSV: format,samples,p50,p95,p99,p999,max,mean
    println!(
        "{format},{},{},{},{},{},{},{:.1}",
        s.samples, s.p50, s.p95, s.p99, s.p999, s.max, s.mean
    );
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [mode, format, directory, count] = args.as_slice() else {
        panic!("usage: capture_bench saturated|flushed <format> <directory> <count>");
    };
    let directory = Path::new(directory);
    let count: u64 = count.parse().expect("count");
    match mode.as_str() {
        "saturated" => saturated(format, directory, count),
        "flushed" => with_format!(format.as_str(), F => {
            flushed::<F>(format, directory, count as usize)
        }),
        other => panic!("unknown mode {other}"),
    }
}
