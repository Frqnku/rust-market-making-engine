//! Guards the allocation behavior of the decode and publication path.
//!
//! This binary holds a single test so that no other thread allocates while
//! counting.

use mm_domain::InstrumentId;
use mm_engine::MarketDataUpdate;
use mm_hyperliquid::book::{BookBuffer, decode_book, validate_book};
use mm_hyperliquid::wire::{Inbound, decode_envelope};
use std::hint::black_box;
use std::num::NonZeroU64;
use std::sync::Arc;

#[global_allocator]
static ALLOCATOR: dhat::Alloc = dhat::Alloc;

const BOOK: &str = include_str!("fixtures/book_standard_btc.json");
const ITERATIONS: u64 = 1_000;

/// Heap blocks and bytes allocated by `work`.
fn count(work: impl FnOnce()) -> (u64, u64) {
    let before = dhat::HeapStats::get();
    work();
    let after = dhat::HeapStats::get();
    (
        after.total_blocks - before.total_blocks,
        after.total_bytes - before.total_bytes,
    )
}

fn envelope() -> &'static str {
    let Ok(Inbound::L2Book(data)) = decode_envelope(black_box(BOOK)) else {
        panic!("book");
    };
    data
}

fn decode(data: &str, buffer: &mut BookBuffer) {
    let header = decode_book(black_box(data), buffer).expect("decode");
    black_box(&header);
    validate_book(buffer, 10).expect("valid");
}

#[test]
fn the_book_path_allocates_only_where_documented() {
    let _profiler = dhat::Profiler::builder().testing().build();
    let mut buffer = BookBuffer::with_depth(64);
    let data = envelope();
    decode(data, &mut buffer);

    // serde_json keeps a nesting stack while it skips over `data`. Since
    // 1.0.157 (RUSTSEC advisories on unvalidated `RawValue`) a borrowed
    // `RawValue` is parsed again to validate it, so the stack is allocated
    // twice per envelope.
    let splitting = count(|| {
        for _ in 0..ITERATIONS {
            black_box(envelope());
        }
    });
    assert_eq!(splitting, (2 * ITERATIONS, 16 * ITERATIONS));

    let decoding = count(|| {
        for _ in 0..ITERATIONS {
            decode(data, &mut buffer);
        }
    });
    assert_eq!(decoding, (0, 0), "decode and validate allocate nothing");

    let instrument = InstrumentId::new(1).expect("nonzero");
    let publication = count(|| {
        for _ in 0..ITERATIONS {
            black_box(Arc::new(MarketDataUpdate {
                generation: NonZeroU64::MIN,
                sequence: NonZeroU64::MIN,
                received_at: mm_engine::MonotonicNanos::new(1),
                snapshot: buffer.to_snapshot(instrument).expect("validated"),
            }));
        }
    });
    // One shared update and one exactly sized vector per side. The domain
    // check on the copy allocates nothing.
    assert_eq!(publication.0, 3 * ITERATIONS);
    let level_bytes = 40 * size_of::<mm_domain::BookLevel>() as u64;
    let per_update = publication.1 / ITERATIONS;
    assert!(
        per_update >= level_bytes && per_update <= level_bytes + 192,
        "{per_update} bytes for {level_bytes} level bytes"
    );
    println!("publication: {per_update} bytes per update, {level_bytes} bytes of levels");
}
