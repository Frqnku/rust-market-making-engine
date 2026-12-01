//! Heap allocations through `dhat`. Kept apart from the timing binaries so
//! that the instrumented allocator cannot affect them.
//!
//! `alloc codec` counts blocks and bytes per operation after a warm-up.
//! `alloc replay <format> <file>` reports the heap peak of one replay.

use capture_encoding_study::codec::Codec;
use capture_encoding_study::model::{Decoded, Input};
use capture_encoding_study::{dataset, for_each_codec, replay, with_format};
use mm_engine::FeedRecord;
use std::fs::File;
use std::hint::black_box;
use std::io::BufReader;

#[global_allocator]
static ALLOC: dhat::Alloc = dhat::Alloc;

const WARMUP: usize = 4_096;
const OPS: usize = 10_000;

fn count(label: &str, mut op: impl FnMut(usize)) {
    for i in 0..WARMUP {
        op(i);
    }
    let before = dhat::HeapStats::get();
    for i in 0..OPS {
        op(i);
    }
    let after = dhat::HeapStats::get();
    println!(
        "{label},{:.4},{:.1}",
        (after.total_blocks - before.total_blocks) as f64 / OPS as f64,
        (after.total_bytes - before.total_bytes) as f64 / OPS as f64,
    );
}

fn codec<C: Codec>(name: &str, records: &[FeedRecord]) {
    let mut codec = C::default();
    let payloads: Vec<Vec<u8>> = records
        .iter()
        .map(|r| {
            let mut out = Vec::new();
            codec.encode(Input::Feed(r), &mut out).expect("encode");
            out
        })
        .collect();
    let label = |op: &str| format!("{name},{},{op}", C::NAME);
    let mut out = Vec::new();
    count(&label("encode"), |i| {
        out.clear();
        codec
            .encode(Input::Feed(&records[i % records.len()]), &mut out)
            .expect("encode");
        black_box(&out);
    });
    let mut decoded = Decoded::default();
    count(&label("decode"), |i| {
        codec
            .decode(&payloads[i % payloads.len()], &mut decoded)
            .expect("decode");
        black_box(&decoded);
    });
    count(&label("decode_owned"), |i| {
        codec
            .decode(&payloads[i % payloads.len()], &mut decoded)
            .expect("decode");
        black_box(decoded.to_record().expect("record"));
    });
    if C::BORROWS {
        count(&label("borrow"), |i| {
            black_box(codec.fold(&payloads[i % payloads.len()]).expect("fold"));
        });
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("codec") => {
            // Datasets exist before profiling starts.
            let datasets = dataset::codec_datasets();
            let _profiler = dhat::Profiler::builder().testing().build();
            println!("dataset,codec,op,blocks_per_op,bytes_per_op");
            for (name, records) in &datasets {
                for_each_codec!(C => { codec::<C>(name, records) });
            }
        }
        Some("replay") => {
            let (format, path) = (args[1].as_str(), &args[2]);
            let _profiler = dhat::Profiler::builder().testing().build();
            let summary = with_format!(format, F => {
                let file = BufReader::with_capacity(64 * 1_024, File::open(path).expect("open"));
                replay::replay::<F>(file, true).expect("replay").1
            });
            let stats = dhat::HeapStats::get();
            println!(
                "{format},{},{},{},{}",
                summary.records, stats.max_bytes, stats.total_blocks, stats.total_bytes
            );
        }
        _ => panic!("usage: alloc codec | alloc replay <format> <file>"),
    }
}
