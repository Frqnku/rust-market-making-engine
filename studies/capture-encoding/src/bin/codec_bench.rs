//! Codec-only latency and throughput. No file, no channel, no checksum except
//! in the separate checksum rows.
//!
//! One invocation is one run. Each measurement does `warmup` operations, then
//! three passes over a pool of distinct inputs:
//! - `latency`: every operation timed on its own. Percentiles include the cost
//!   of two clock reads, reported by the `timer` row.
//! - `batch64`: batches of 64 operations timed together and divided by 64. The
//!   percentiles are of batch means, which hides single-operation tails.
//! - `throughput`: one timer around all operations.
//!
//! Output is CSV on stdout.

use capture_encoding_study::codec::Codec;
use capture_encoding_study::crc::{Checksum, Crc32Fast, Crc32c, Crc32cTable};
use capture_encoding_study::model::{Decoded, Input};
use capture_encoding_study::stats::summarize;
use capture_encoding_study::{dataset, for_each_codec};
use mm_engine::FeedRecord;
use std::hint::black_box;
use std::time::Instant;

#[derive(Clone, Copy)]
struct Plan {
    warmup: usize,
    samples: usize,
}

const BATCH: usize = 64;

fn measure(plan: Plan, label: &str, bytes: f64, mut op: impl FnMut(usize)) {
    for i in 0..plan.warmup {
        op(i);
    }
    let mut samples = vec![0_u64; plan.samples];
    for (i, sample) in samples.iter_mut().enumerate() {
        let started = Instant::now();
        op(i);
        *sample = started.elapsed().as_nanos() as u64;
    }
    let each = summarize(&mut samples);
    let mut batches = vec![0_u64; plan.samples / BATCH];
    for (b, sample) in batches.iter_mut().enumerate() {
        let started = Instant::now();
        for i in 0..BATCH {
            op(b * BATCH + i);
        }
        // Tenths of a nanosecond per operation.
        *sample = started.elapsed().as_nanos() as u64 * 10 / BATCH as u64;
    }
    let batch = summarize(&mut batches);
    let started = Instant::now();
    for i in 0..plan.samples {
        op(i);
    }
    let per_op = started.elapsed().as_nanos() as f64 / plan.samples as f64;
    println!(
        "{label},{bytes:.1},{},{},{},{},{},{},{:.1},{:.1},{:.1},{:.1},{per_op:.2}",
        each.samples,
        each.p50,
        each.p95,
        each.p99,
        each.p999,
        each.max,
        batch.p50 as f64 / 10.0,
        batch.p95 as f64 / 10.0,
        batch.p99 as f64 / 10.0,
        batch.p999 as f64 / 10.0,
    );
}

/// Payloads laid out back to back, as in a file.
struct Payloads {
    bytes: Vec<u8>,
    ends: Vec<usize>,
}

impl Payloads {
    fn new<C: Codec>(records: &[FeedRecord]) -> Self {
        let (mut codec, mut bytes, mut ends) = (C::default(), Vec::new(), Vec::new());
        for record in records {
            codec
                .encode(Input::Feed(record), &mut bytes)
                .expect("encode");
            ends.push(bytes.len());
        }
        Self { bytes, ends }
    }

    #[inline]
    fn get(&self, i: usize) -> &[u8] {
        let i = i % self.ends.len();
        let start = if i == 0 { 0 } else { self.ends[i - 1] };
        &self.bytes[start..self.ends[i]]
    }

    fn mean_len(&self) -> f64 {
        self.bytes.len() as f64 / self.ends.len() as f64
    }
}

fn codec<C: Codec>(plan: Plan, name: &str, records: &[FeedRecord]) {
    let payloads = Payloads::new::<C>(records);
    let mean = payloads.mean_len();
    let label = |op: &str| format!("{name},{},{op}", C::NAME);

    let mut codec = C::default();
    let mut out = Vec::with_capacity(16 * 1_024);
    measure(plan, &label("encode"), mean, |i| {
        out.clear();
        codec
            .encode(
                Input::Feed(black_box(&records[i % records.len()])),
                &mut out,
            )
            .expect("encode");
        black_box(out.as_slice());
    });

    let mut decoded = Decoded::default();
    measure(plan, &label("decode"), mean, |i| {
        codec
            .decode(black_box(payloads.get(i)), &mut decoded)
            .expect("decode");
        black_box(&decoded);
    });

    measure(plan, &label("decode_owned"), mean, |i| {
        codec
            .decode(black_box(payloads.get(i)), &mut decoded)
            .expect("decode");
        // Includes releasing the previous event.
        black_box(decoded.to_record().expect("record"));
    });

    if C::BORROWS {
        measure(plan, &label("borrow"), mean, |i| {
            black_box(
                codec
                    .fold(black_box(payloads.get(i)))
                    .expect("borrowed access"),
            );
        });
    }
}

fn checksum<K: Checksum>(plan: Plan, name: &str, payloads: &Payloads) {
    measure(
        plan,
        &format!("{name},{},checksum", K::NAME),
        payloads.mean_len(),
        |i| {
            black_box(K::of(&[black_box(payloads.get(i))]));
        },
    );
}

fn main() {
    let mut args = std::env::args().skip(1);
    let mut plan = Plan {
        warmup: 20_000,
        samples: 100_000,
    };
    // Rotates the codec order between runs, against drift bias.
    let mut rotation = 0_usize;
    while let Some(flag) = args.next() {
        let value: usize = args
            .next()
            .and_then(|v| v.parse().ok())
            .expect("a number after the flag");
        match flag.as_str() {
            "--warmup" => plan.warmup = value,
            "--samples" => plan.samples = value,
            "--rotation" => rotation = value,
            other => panic!("unknown flag {other}"),
        }
    }
    println!("dataset,codec,op,bytes,samples,p50,p95,p99,p999,max,b50,b95,b99,b999,tput_ns");
    measure(plan, "none,timer,empty", 0.0, |i| {
        black_box(i);
    });
    for (name, records) in dataset::codec_datasets() {
        let mut jobs: Vec<Box<dyn FnOnce() + '_>> = Vec::new();
        for_each_codec!(C => {
            let records = &records;
            jobs.push(Box::new(move || codec::<C>(plan, name, records)));
        });
        let count = jobs.len();
        jobs.rotate_left(rotation % count);
        for job in jobs {
            job();
        }
        // The checksum candidates over binary-sized records.
        let binary = Payloads::new::<capture_encoding_study::codec::custom::Custom>(&records);
        checksum::<Crc32c>(plan, name, &binary);
        checksum::<Crc32Fast>(plan, name, &binary);
        checksum::<Crc32cTable>(plan, name, &binary);
    }
}
