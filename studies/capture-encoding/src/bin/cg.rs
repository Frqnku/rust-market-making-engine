//! Fixed-work driver for `valgrind --tool=cachegrind`.
//!
//! `cg <codec> <op> <depth> <operations>` prepares the inputs, then performs
//! exactly `operations` operations. The cost of one operation is the difference
//! between a run with N operations and a run with none, divided by N.

use capture_encoding_study::codec::Codec;
use capture_encoding_study::crc::{Checksum, Crc32Fast, Crc32c, Crc32cTable};
use capture_encoding_study::model::{Decoded, Input};
use capture_encoding_study::{dataset, for_each_codec};
use std::hint::black_box;

fn run<C: Codec>(op: &str, depth: usize, operations: usize) {
    let records = dataset::pool(depth);
    let mut codec = C::default();
    let payloads: Vec<Vec<u8>> = records
        .iter()
        .map(|r| {
            let mut out = Vec::new();
            codec.encode(Input::Feed(r), &mut out).expect("encode");
            out
        })
        .collect();
    let mut out = Vec::with_capacity(16 * 1_024);
    let mut decoded = Decoded::default();
    for i in 0..operations {
        let at = i % records.len();
        match op {
            "encode" => {
                out.clear();
                codec
                    .encode(Input::Feed(black_box(&records[at])), &mut out)
                    .expect("encode");
                black_box(&out);
            }
            "decode" => {
                codec
                    .decode(black_box(&payloads[at]), &mut decoded)
                    .expect("decode");
                black_box(&decoded);
            }
            "borrow" => {
                black_box(codec.fold(black_box(&payloads[at])).expect("fold"));
            }
            other => panic!("unknown operation {other}"),
        }
    }
}

fn checksum<K: Checksum>(depth: usize, operations: usize) {
    let mut codec = capture_encoding_study::codec::custom::Custom;
    let payloads: Vec<Vec<u8>> = dataset::pool(depth)
        .iter()
        .map(|r| {
            let mut out = Vec::new();
            codec.encode(Input::Feed(r), &mut out).expect("encode");
            out
        })
        .collect();
    // Builds any lazy table outside the counted loop.
    black_box(K::of(&[b"warm"]));
    for i in 0..operations {
        black_box(K::of(&[black_box(&payloads[i % payloads.len()])]));
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [name, op, depth, operations] = args.as_slice() else {
        panic!("usage: cg <codec> <op> <depth> <operations>");
    };
    let depth: usize = depth.parse().expect("depth");
    let operations: usize = operations.parse().expect("operations");
    match name.as_str() {
        "crc32c" => return checksum::<Crc32c>(depth, operations),
        "crc32fast" => return checksum::<Crc32Fast>(depth, operations),
        "crc32c-table" => return checksum::<Crc32cTable>(depth, operations),
        _ => {}
    }
    let mut found = false;
    for_each_codec!(C => {
        if C::NAME == name {
            found = true;
            run::<C>(op, depth, operations);
        }
    });
    assert!(found, "unknown codec {name}");
}
