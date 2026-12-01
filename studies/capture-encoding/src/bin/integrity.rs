//! Damage injection. Deterministic; prints counts, not timings.
//!
//! File level, on one recorded Testnet capture re-encoded in each format:
//! every truncation length, every single-bit flip, random 16-byte overwrites,
//! and removal, duplication and swap of whole records. A mutated file is either
//! rejected, accepted with identical content, or accepted with ALTERED content
//! (silent corruption). `jsonl-product` is the product `verify_stream`.
//!
//! Codec level, without any container check: truncated, extended, bit-flipped
//! and random payloads against each decoder, counting panics.

use capture_encoding_study::codec::Codec;
use capture_encoding_study::container::Format;
use capture_encoding_study::dataset::{self, Rng};
use capture_encoding_study::generated::sbe_gen_v0;
use capture_encoding_study::legacy::verify_stream;
use capture_encoding_study::model::{Decoded, Input};
use capture_encoding_study::{FORMATS, JsonlV1, for_each_codec, replay, with_format};
use mm_engine::FeedRecord;
use std::panic::{AssertUnwindSafe, catch_unwind};

const CAPTURE: &str = "std-run2.jsonl";
const BURSTS: u64 = 20_000;

/// The capture as header and one chunk per record.
fn chunks<F: Format>() -> Vec<Vec<u8>> {
    let (header, records) = dataset::recorded(CAPTURE);
    let mut format = F::default();
    let mut head = Vec::new();
    format.write_header(&header, &mut head).expect("header");
    let mut chunks = vec![head];
    let footer = Input::Footer {
        last_record_seq: records.len() as u64,
    };
    for input in records.iter().map(Input::Feed).chain([footer]) {
        let mut chunk = Vec::new();
        format.write_record(input, &mut chunk).expect("record");
        chunks.push(chunk);
    }
    chunks
}

#[derive(Default)]
struct Tally {
    rejected: u64,
    identical: u64,
    altered: u64,
    /// Altered cases in which a market record differs, not only the header.
    altered_records: u64,
}

impl Tally {
    fn row(&self, format: &str, kind: &str) {
        println!(
            "file,{format},{kind},{},{},{},{},{}",
            self.rejected + self.identical + self.altered,
            self.rejected,
            self.identical,
            self.altered,
            self.altered_records
        );
    }
}

/// `None` when the capture is rejected; otherwise a key of its content.
fn content<F: Format>(bytes: &[u8]) -> Option<(String, u64, u64)> {
    let (header, summary) = replay::replay::<F>(bytes, true).ok()?;
    Some((format!("{header:?}"), summary.records, summary.digest))
}

fn file_level<F: Format>(name: &str, accepts: &dyn Fn(&[u8]) -> bool) {
    let chunks = chunks::<F>();
    let original = chunks.concat();
    let expected = content::<F>(&original).expect("the original replays");
    assert!(accepts(&original), "{name}: the original is accepted");
    println!("size,{name},{}", original.len());
    let judge = |tally: &mut Tally, bytes: &[u8]| {
        if !accepts(bytes) {
            tally.rejected += 1;
        } else {
            let found = content::<F>(bytes).expect("both readers accept the same files");
            if found == expected {
                tally.identical += 1;
            } else {
                tally.altered += 1;
                tally.altered_records += u64::from((found.1, found.2) != (expected.1, expected.2));
            }
        }
    };

    let mut truncation = Tally::default();
    for length in 0..original.len() {
        judge(&mut truncation, &original[..length]);
    }
    truncation.row(name, "truncation");

    let mut flips = Tally::default();
    let mut bytes = original.clone();
    for bit in 0..original.len() * 8 {
        bytes[bit / 8] ^= 1 << (bit % 8);
        judge(&mut flips, &bytes);
        bytes[bit / 8] ^= 1 << (bit % 8);
    }
    flips.row(name, "bit-flip");

    let mut bursts = Tally::default();
    let mut rng = Rng::new(0xb0a7);
    for _ in 0..BURSTS {
        let mut bytes = original.clone();
        let at = rng.below(original.len() as u64 - 16) as usize;
        for byte in &mut bytes[at..at + 16] {
            *byte = rng.draw() as u8;
        }
        judge(&mut bursts, &bytes);
    }
    bursts.row(name, "burst-16");

    let (mut removed, mut duplicated, mut swapped) =
        (Tally::default(), Tally::default(), Tally::default());
    for i in 1..chunks.len() {
        let mut copy = chunks.clone();
        copy.remove(i);
        judge(&mut removed, &copy.concat());
        let mut copy = chunks.clone();
        copy.insert(i, chunks[i].clone());
        judge(&mut duplicated, &copy.concat());
        if i + 1 < chunks.len() {
            let mut copy = chunks.clone();
            copy.swap(i, i + 1);
            judge(&mut swapped, &copy.concat());
        }
    }
    removed.row(name, "record-removed");
    duplicated.row(name, "record-duplicated");
    swapped.row(name, "records-swapped");
}

#[derive(Default)]
struct Robustness {
    cases: u64,
    rejected: u64,
    identical: u64,
    altered: u64,
    panics: u64,
}

fn robustness<C: Codec>(records: &[FeedRecord]) {
    let mut codec = C::default();
    let mut kinds: [(&str, Robustness); 4] = [
        ("truncated", Robustness::default()),
        ("extended", Robustness::default()),
        ("bit-flip", Robustness::default()),
        ("random", Robustness::default()),
    ];
    let mut decoded = Decoded::default();
    let mut rng = Rng::new(0xdec0de);
    for record in records {
        let mut payload = Vec::new();
        codec
            .encode(Input::Feed(record), &mut payload)
            .expect("encode");
        let mut try_one = |slot: usize, bytes: &[u8]| {
            let tally = &mut kinds[slot].1;
            tally.cases += 1;
            // An exact allocation, so that any over-read leaves the slice.
            let bytes = bytes.to_vec().into_boxed_slice();
            let outcome = catch_unwind(AssertUnwindSafe(|| {
                codec
                    .decode(&bytes, &mut decoded)
                    .map(|()| decoded.matches(Input::Feed(record)))
            }));
            match outcome {
                Err(_) => tally.panics += 1,
                Ok(Err(_)) => tally.rejected += 1,
                Ok(Ok(true)) => tally.identical += 1,
                Ok(Ok(false)) => tally.altered += 1,
            }
        };
        for length in 0..payload.len() {
            try_one(0, &payload[..length]);
        }
        for extra in 1..=32 {
            let mut longer = payload.clone();
            longer.extend((0..extra).map(|_| rng.draw() as u8));
            try_one(1, &longer);
        }
        let mut flipped = payload.clone();
        for bit in 0..payload.len() * 8 {
            flipped[bit / 8] ^= 1 << (bit % 8);
            try_one(2, &flipped);
            flipped[bit / 8] ^= 1 << (bit % 8);
        }
        for _ in 0..2_000 {
            // Random bytes after a valid prefix, to get past the first checks.
            let keep = rng.below(12) as usize;
            let length = rng.below(payload.len() as u64 + 64) as usize;
            let mut noise: Vec<u8> = (0..length).map(|_| rng.draw() as u8).collect();
            let keep = keep.min(length).min(payload.len());
            noise[..keep].copy_from_slice(&payload[..keep]);
            try_one(3, &noise);
        }
    }
    for (kind, t) in &kinds {
        println!(
            "codec,{},{kind},{},{},{},{},{}",
            C::NAME,
            t.cases,
            t.rejected,
            t.identical,
            t.altered,
            t.panics
        );
    }
}

/// What the `sbe_gen` iterators accept from truncated input when the caller
/// adds no check of its own.
fn sbe_gen_unchecked() {
    use capture_encoding_study::codec::sbe_sbegen::SbeGen;
    let record = dataset::pool(20).into_iter().next().expect("pool");
    let mut payload = Vec::new();
    SbeGen
        .encode(Input::Feed(&record), &mut payload)
        .expect("encode");
    let (mut cases, mut silently_short) = (0, 0);
    for length in 0..payload.len() {
        let Some((head, body)) = sbe_gen_v0::MessageHeader::parse_prefix(&payload[..length]) else {
            continue;
        };
        let Some((_, rest)) = sbe_gen_v0::snapshot::parse_with_header(body, head) else {
            continue;
        };
        let Some(bids) = sbe_gen_v0::snapshot::parse_bids(rest) else {
            continue;
        };
        cases += 1;
        // The iterator ends without an error when entries are missing.
        if bids.iter().count() < bids.count() {
            silently_short += 1;
        }
    }
    println!(
        "sbe_gen-unchecked,payload={},parsed={cases},silently-short={silently_short}",
        payload.len()
    );
}

fn main() {
    println!(
        "file,format,damage,cases,rejected,accepted_identical,accepted_altered,altered_records"
    );
    file_level::<JsonlV1>("jsonl-product", &|bytes| verify_stream(bytes).is_ok());
    for format in FORMATS {
        with_format!(format, F => {
            file_level::<F>(format, &|bytes| replay::replay::<F>(bytes, false).is_ok());
        });
    }
    println!("codec,codec,damage,cases,rejected,accepted_identical,accepted_altered,panics");
    std::panic::set_hook(Box::new(|_| {}));
    let mut records = dataset::pool(0).into_iter().take(1).collect::<Vec<_>>();
    records.extend(dataset::pool(3).into_iter().take(2));
    records.extend(dataset::pool(20).into_iter().take(2));
    for_each_codec!(C => { robustness::<C>(&records) });
    sbe_gen_unchecked();
}
