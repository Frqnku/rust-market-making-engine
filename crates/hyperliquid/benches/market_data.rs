//! Decode, normalization and publication cost of one `l2Book` message.
//!
//! Run with `cargo bench -p mm-hyperliquid --locked`. The fixture is the
//! Testnet BTC standard book captured on 2026-12-01.

use criterion::{Criterion, Throughput, criterion_group, criterion_main};
use mm_domain::InstrumentId;
use mm_hyperliquid::book::{BookBuffer, decode_book, validate_book};
use mm_hyperliquid::wire::{Inbound, decode_envelope};
use std::hint::black_box;

const MESSAGE: &str = include_str!("../tests/fixtures/book_standard_btc.json");
const STEP_ATOMS: u64 = 10;

fn data() -> &'static str {
    match decode_envelope(MESSAGE) {
        Ok(Inbound::L2Book(data)) => data,
        _ => panic!("fixture is not an l2Book message"),
    }
}

fn benches(criterion: &mut Criterion) {
    let data = data();
    let instrument = InstrumentId::new(1).expect("nonzero");
    let mut group = criterion.benchmark_group("market_data");
    group.throughput(Throughput::Bytes(MESSAGE.len() as u64));

    group.bench_function("envelope_split", |bench| {
        bench.iter(|| decode_envelope(black_box(MESSAGE)).is_ok());
    });

    let mut buffer = BookBuffer::with_depth(64);
    group.bench_function("decode_and_validate", |bench| {
        bench.iter(|| {
            decode_book(black_box(data), &mut buffer).expect("valid");
            validate_book(&buffer, STEP_ATOMS).expect("valid");
        });
    });

    group.bench_function("publish_copy", |bench| {
        decode_book(data, &mut buffer).expect("valid");
        bench.iter(|| black_box(buffer.to_snapshot(instrument).expect("valid")));
    });

    group.finish();
}

criterion_group!(market_data, benches);
criterion_main!(market_data);
