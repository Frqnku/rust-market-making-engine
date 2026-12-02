//! Allocation behavior of the order book, separated by origin: owned-event
//! construction, engine initialization, steady-state application, queries,
//! view acquisition and diagnostic formatting.
//!
//! This binary holds a single test so that no other thread allocates while
//! counting. Run with `--nocapture` to print the measured figures.

mod common;

use common::{Rng, walk_side};
use mm_app::consumer::BookSummary;
use mm_domain::{BookSide, InstrumentId, MAX_BOOK_DEPTH, UnixMillis, ValidatedBookSnapshot};
use mm_engine::{GenerationGate, MarketDataUpdate, MonotonicNanos, OrderBook};
use std::hint::black_box;
use std::num::NonZeroU64;
use std::sync::Arc;
use std::time::Duration;

#[global_allocator]
static ALLOCATOR: dhat::Alloc = dhat::Alloc;

const UPDATES: u64 = 2_000;

/// Heap blocks and bytes allocated by `work`.
fn count<T>(work: impl FnOnce() -> T) -> ((u64, u64), T) {
    let before = dhat::HeapStats::get();
    let value = work();
    let after = dhat::HeapStats::get();
    (
        (
            after.total_blocks - before.total_blocks,
            after.total_bytes - before.total_bytes,
        ),
        value,
    )
}

fn updates(depth: usize) -> Vec<Arc<MarketDataUpdate>> {
    let mut rng = Rng(0xb00c + depth as u64);
    (1..=UPDATES)
        .map(|sequence| {
            let mid = 60_000_000_000 + rng.below(1_000) * 1_000_000;
            Arc::new(MarketDataUpdate {
                generation: NonZeroU64::MIN,
                sequence: NonZeroU64::new(sequence).expect("nonzero"),
                received_at: MonotonicNanos::new(sequence * 1_000),
                snapshot: ValidatedBookSnapshot::new(
                    InstrumentId::new(1).expect("nonzero"),
                    UnixMillis::new(1_800_000_000_000 + sequence),
                    walk_side(&mut rng, mid - 1_000_000, depth, false),
                    walk_side(&mut rng, mid + 1_000_000, depth, true),
                )
                .expect("valid"),
            })
        })
        .collect()
}

#[test]
fn steady_state_book_paths_do_not_allocate() {
    let _profiler = dhat::Profiler::builder().testing().build();
    let instrument = InstrumentId::new(1).expect("nonzero");
    let gate = GenerationGate::new();
    gate.open(NonZeroU64::MIN).expect("open");

    for depth in [5, 20, MAX_BOOK_DEPTH] {
        // Owned event construction, on the feed thread: not the engine.
        let source = updates(depth);
        let template = &source[0].snapshot;
        let (event, _) = count(|| {
            black_box(Arc::new(MarketDataUpdate {
                generation: NonZeroU64::MIN,
                sequence: NonZeroU64::MIN,
                received_at: MonotonicNanos::new(1),
                snapshot: ValidatedBookSnapshot::from_slices(
                    instrument,
                    UnixMillis::new(1),
                    template.bids(),
                    template.asks(),
                )
                .expect("valid"),
            }))
        });
        assert_eq!(event.0, 3, "one shared update and one vector per side");
        println!(
            "depth {depth}: owned event {} blocks, {} bytes",
            event.0, event.1
        );

        // Engine initialization: the book is inline storage.
        let (init, mut book) =
            count(|| OrderBook::new(instrument, Duration::from_secs(10)).expect("positive"));
        assert_eq!(init, (0, 0), "the book holds no heap storage");
        // Its owner places it once; boxing stands for that placement.
        let (placed, boxed) = count(|| Box::new(book.clone()));
        drop(boxed);
        println!(
            "depth {depth}: OrderBook::new {} blocks; placing it on the heap once {} blocks, {} bytes",
            init.0, placed.0, placed.1
        );

        let (applying, ()) = count(|| {
            for update in &source {
                book.apply(black_box(update), &gate).expect("accepted");
            }
        });
        assert_eq!(applying, (0, 0), "application allocates nothing");

        let now = MonotonicNanos::new(UPDATES * 1_000 + 1);
        let (querying, ()) = count(|| {
            for levels in 0..=MAX_BOOK_DEPTH + 1 {
                let view = book.quotable_view(&gate, now).expect("quotable");
                black_box(view.best_bid());
                black_box(view.best_ask());
                black_box(view.spread());
                black_box(view.mid());
                black_box(view.quantity(BookSide::Bids, levels));
                black_box(view.quantity(BookSide::Asks, levels));
                black_box(view.imbalance(levels).ok());
                black_box(book.state(&gate, now));
                black_box(book.diagnostic_view().map(|view| view.bids().len()));
            }
        });
        assert_eq!(querying, (0, 0), "queries and views allocate nothing");

        let (summarizing, summary) = count(|| BookSummary::of(&book, &gate, now, 5).expect("book"));
        assert_eq!(summarizing, (0, 0), "the summary copies values only");
        let (formatting, text) = count(|| summary.to_string());
        assert!(formatting.0 > 0);
        black_box(text);
        println!(
            "depth {depth}: {UPDATES} applications {} blocks; queries {} blocks; \
             diagnostic formatting {} blocks, {} bytes per line",
            applying.0, querying.0, formatting.0, formatting.1
        );
    }
}
