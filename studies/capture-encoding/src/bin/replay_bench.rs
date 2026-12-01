//! Sequential replay of a capture file, with a warm page cache.
//!
//! `replay_bench <format> <file> <mode> <repetitions>`
//!
//! Modes: `materialize` (check, decode, validate, build engine events),
//! `validate` (the same without building events), `production` (the product
//! `verify_capture`, JSON Lines only) and `read` (file reading alone).
//! One unrecorded pass precedes the repetitions. Peak resident memory is the
//! process high-water mark, so each invocation measures one format.

use capture_encoding_study::{replay, with_format};
use std::fs::File;
use std::hint::black_box;
use std::io::{BufRead, BufReader};
use std::path::Path;
use std::time::Instant;

const BUFFER: usize = 64 * 1_024;

fn open(path: &Path) -> BufReader<File> {
    BufReader::with_capacity(BUFFER, File::open(path).expect("open"))
}

/// `(records, digest)` of one pass.
fn pass(format: &str, path: &Path, mode: &str) -> (u64, u64) {
    match mode {
        "production" => {
            let summary = capture_encoding_study::legacy::verify_capture(path).expect("qualified");
            (summary.records, 0)
        }
        "read" => {
            let mut input = open(path);
            let mut sum = 0_u64;
            loop {
                let chunk = input.fill_buf().expect("read");
                if chunk.is_empty() {
                    break;
                }
                sum = sum.wrapping_add(u64::from(black_box(chunk)[0]));
                let length = chunk.len();
                input.consume(length);
            }
            black_box(sum);
            (0, 0)
        }
        "materialize" | "validate" => with_format!(format, F => {
            let (_, s) = replay::replay::<F>(open(path), mode == "materialize").expect("replay");
            (s.records, s.digest)
        }),
        other => panic!("unknown mode {other}"),
    }
}

/// Linux peak resident set size in kibibytes.
fn peak_rss_kib() -> Option<u64> {
    std::fs::read_to_string("/proc/self/status")
        .ok()?
        .lines()
        .find_map(|l| l.strip_prefix("VmHWM:"))?
        .split_whitespace()
        .next()?
        .parse()
        .ok()
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [format, file, mode, repetitions] = args.as_slice() else {
        panic!("usage: replay_bench <format> <file> <mode> <repetitions>");
    };
    let path = Path::new(file);
    let bytes = std::fs::metadata(path).expect("metadata").len();
    pass(format, path, mode);
    for repetition in 0..repetitions.parse::<u32>().expect("repetitions") {
        let started = Instant::now();
        let (records, digest) = pass(format, path, mode);
        let elapsed = started.elapsed().as_nanos() as u64;
        // CSV: format,mode,repetition,records,bytes,ns,peak_rss_kib,digest
        println!(
            "{format},{mode},{repetition},{records},{bytes},{elapsed},{},{digest:016x}",
            peak_rss_kib().unwrap_or(0)
        );
    }
}
