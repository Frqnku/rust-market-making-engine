//! Release-mode measurements of the order book engine.
//!
//! ```text
//! cargo bench -p mm-engine --bench order_book -- [OPS]
//! ```
//!
//! For each depth (5, 20 and 64 levels per side) a pool of 4,096 distinct,
//! preconstructed snapshots is cycled. Each operation is warmed up 20,000
//! times, timed individually `OPS` times (default 100,000) for nearest-rank
//! percentiles, then `OPS` times under one timer for the mean. Individually
//! timed samples include the timer cost, reported in the `timer` row: for
//! operations of a few nanoseconds the mean is the meaningful figure. Output
//! is CSV on stdout with a header line; `memory` rows give `size_of` and
//! `align_of` of the in-memory types. Standard library only.

use mm_domain::{
    BookLevel, BookSide, CumulativeQuantity, InstrumentId, MAX_BOOK_DEPTH, Price, Quantity,
    UnixMillis, ValidatedBookSnapshot, check_book_sides,
};
use mm_engine::book::fill_cumulative_quantities;
use mm_engine::{BookDepth, GenerationGate, MarketDataUpdate, MonotonicNanos, OrderBook};
use std::hint::black_box;
use std::num::NonZeroU64;
use std::time::{Duration, Instant};

const POOL: usize = 4_096;
const WARMUP: usize = 20_000;
const DEPTHS: [usize; 3] = [5, 20, MAX_BOOK_DEPTH];

/// SplitMix64.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn below(&mut self, bound: u64) -> u64 {
        self.next() % bound
    }
}

/// One side walking away from `top` in whole-dollar steps, sizes over seven
/// decades: the generator of the capture benchmarks.
fn side(rng: &mut Rng, top: u64, depth: usize, up: bool) -> Vec<BookLevel> {
    let mut price = top;
    (0..depth)
        .map(|_| {
            let magnitude = 10_u64.pow(1 + rng.below(7) as u32);
            let level = BookLevel {
                price: Price::from_atoms(price).expect("positive"),
                quantity: Quantity::from_atoms(10 * (1 + rng.below(magnitude))),
                order_count: 1 + rng.below(30) as u32,
            };
            let step = (1 + rng.below(5)) * 1_000_000;
            price = if up { price + step } else { price - step };
            level
        })
        .collect()
}

/// Distinct two-sided updates of generation 1, sequence 2, received at 2 s.
fn pool(depth: usize) -> Vec<MarketDataUpdate> {
    let mut rng = Rng(0x0b00_0000 + depth as u64);
    (0..POOL as u64)
        .map(|i| {
            let mid = 60_000_000_000 + rng.below(40_000) * 1_000_000;
            MarketDataUpdate {
                generation: NonZeroU64::MIN,
                sequence: NonZeroU64::new(2).expect("nonzero"),
                received_at: MonotonicNanos::new(2_000_000_000),
                snapshot: ValidatedBookSnapshot::new(
                    InstrumentId::new(1).expect("nonzero"),
                    UnixMillis::new(1_800_000_000_000 + i),
                    side(&mut rng, mid - 1_000_000, depth, false),
                    side(&mut rng, mid + 1_000_000, depth, true),
                )
                .expect("valid"),
            }
        })
        .collect()
}

/// Nearest-rank percentile of sorted samples.
fn percentile(sorted: &[u64], fraction: f64) -> u64 {
    let rank = ((fraction * sorted.len() as f64).ceil() as usize).clamp(1, sorted.len());
    sorted[rank - 1]
}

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
        "book,{name},{depth},{ops},{},{},{},{},{mean:.2},{:.2}",
        percentile(&samples, 0.50),
        percentile(&samples, 0.95),
        percentile(&samples, 0.99),
        percentile(&samples, 0.999),
        1_000.0 / mean
    );
}

fn memory() {
    for (name, size, align) in [
        ("BookLevel", size_of::<BookLevel>(), align_of::<BookLevel>()),
        (
            "CumulativeQuantity",
            size_of::<CumulativeQuantity>(),
            align_of::<CumulativeQuantity>(),
        ),
        ("BookDepth", size_of::<BookDepth>(), align_of::<BookDepth>()),
        ("OrderBook", size_of::<OrderBook>(), align_of::<OrderBook>()),
        (
            "MarketDataUpdate",
            size_of::<MarketDataUpdate>(),
            align_of::<MarketDataUpdate>(),
        ),
    ] {
        println!("memory,{name},{size},{align}");
    }
    println!("memory,serialized level (capture format),20,1");
}

fn main() {
    let ops = std::env::args()
        .skip(1)
        .find(|argument| !argument.starts_with('-'))
        .and_then(|argument| argument.parse().ok())
        .unwrap_or(100_000);
    println!("kind,operation,depth,ops,p50_ns,p95_ns,p99_ns,p99_9_ns,mean_ns,m_ops_per_s");
    memory();
    let mut sink = 0_u64;
    measure("timer", 0, ops, |i| {
        sink = sink.wrapping_add(black_box(i) as u64)
    });
    black_box(sink);

    let instrument = InstrumentId::new(1).expect("nonzero");
    let gate = GenerationGate::new();
    gate.open(NonZeroU64::MIN).expect("open");
    let max_age = Duration::from_secs(10);
    let now = MonotonicNanos::new(2_000_000_001);

    for depth in DEPTHS {
        let mut updates = pool(depth);

        // 1. Structural validation of a snapshot's two sides.
        measure("structural_validation", depth, ops, |i| {
            let snapshot = &updates[i].snapshot;
            black_box(check_book_sides(
                black_box(snapshot.bids()),
                snapshot.asks(),
            ))
            .ok();
        });

        // 2. Contextual validation against a stored book (sequence 1).
        let mut book = OrderBook::new(instrument, max_age).expect("positive");
        let mut first = pool(depth).swap_remove(0);
        first.sequence = NonZeroU64::MIN;
        first.received_at = MonotonicNanos::new(1_000_000_000);
        book.apply(&first, &gate).expect("accepted");
        measure("contextual_validation", depth, ops, |i| {
            black_box(book.admit(black_box(&updates[i]), &gate)).ok();
        });

        // 3. Snapshot application: copy into the fixed arrays and rebuild the
        // prefix sums.
        let mut storage = BookDepth::EMPTY;
        measure("snapshot_application", depth, ops, |i| {
            storage.replace(black_box(&updates[i].snapshot)).ok();
            black_box(&storage);
        });

        // 4. Prefix sums of both sides alone.
        let mut bid_sums = [CumulativeQuantity::ZERO; MAX_BOOK_DEPTH];
        let mut ask_sums = [CumulativeQuantity::ZERO; MAX_BOOK_DEPTH];
        measure("prefix_sums", depth, ops, |i| {
            let snapshot = &updates[i].snapshot;
            fill_cumulative_quantities(black_box(snapshot.bids()), &mut bid_sums).ok();
            fill_cumulative_quantities(snapshot.asks(), &mut ask_sums).ok();
            black_box((&bid_sums, &ask_sums));
        });

        // 5 and 6. Queries on a quotable view of a stored book.
        let mut queried = OrderBook::new(instrument, max_age).expect("positive");
        queried.apply(&first, &gate).expect("accepted");
        {
            let view = queried.quotable_view(&gate, now).expect("quotable");
            let levels = |i: usize| black_box(1 + i % depth);
            measure("query_best_bid", depth, ops, |_| {
                black_box(black_box(&view).best_bid());
            });
            measure("query_best_ask", depth, ops, |_| {
                black_box(black_box(&view).best_ask());
            });
            measure("query_spread", depth, ops, |_| {
                black_box(black_box(&view).spread());
            });
            measure("query_mid", depth, ops, |_| {
                black_box(black_box(&view).mid());
            });
            measure("query_cumulative_quantity", depth, ops, |i| {
                black_box(black_box(&view).quantity(BookSide::Bids, levels(i)));
            });
            measure("query_imbalance", depth, ops, |i| {
                black_box(black_box(&view).imbalance(levels(i))).ok();
            });
            measure("queries_combined", depth, ops, |i| {
                let view = black_box(&view);
                let levels = levels(i);
                black_box((
                    view.best_bid(),
                    view.best_ask(),
                    view.spread(),
                    view.mid(),
                    view.quantity(BookSide::Bids, levels),
                    view.quantity(BookSide::Asks, levels),
                    view.imbalance(levels).ok(),
                ));
            });
        }

        // 7. Quotable view acquisition: gate, freshness and sides checked.
        measure("quotable_view", depth, ops, |_| {
            black_box(
                queried
                    .quotable_view(&gate, black_box(now))
                    .map(|v| v.spread()),
            );
        });

        // 8. Complete engine processing of a preconstructed update. The
        // closure sets the next sequence and receipt time on the pooled
        // update (two stores) so every call is accepted.
        let mut engine = OrderBook::new(instrument, max_age).expect("positive");
        let mut sequence = 0_u64;
        measure("engine_apply", depth, ops, |i| {
            sequence += 1;
            let update = &mut updates[i];
            update.sequence = NonZeroU64::new(sequence).expect("nonzero");
            update.received_at = MonotonicNanos::new(sequence);
            black_box(engine.apply(black_box(update), &gate)).ok();
        });
        assert_eq!(engine.counters().rejected, 0, "every update accepted");
        assert_eq!(engine.counters().accepted, sequence);
    }
}
