//! Order book engine: replacement, indicators, generation and freshness rules
//! under a virtual clock, and deterministic property-style tests against an
//! independent reference model.

use mm_domain::{
    BookLevel, BookSide, CumulativeQuantity, Imbalance, ImbalanceError, InstrumentId,
    MAX_BOOK_DEPTH, MidPrice, Price, Quantity, Spread, UnixMillis, ValidatedBookSnapshot,
};
use mm_engine::book::fill_cumulative_quantities;
use mm_engine::{
    Applied, ApplyError, BookCounters, BookState, Discard, GenerationGate, MarketDataUpdate,
    MonotonicNanos, NonQuotableReason, OrderBook,
};
use std::num::NonZeroU64;
use std::time::Duration;

const MAX_AGE: Duration = Duration::from_nanos(1_000);

fn nonzero(value: u64) -> NonZeroU64 {
    NonZeroU64::new(value).expect("nonzero")
}

fn instrument(id: u32) -> InstrumentId {
    InstrumentId::new(id).expect("nonzero")
}

fn level(price: u64, quantity: u64) -> BookLevel {
    BookLevel {
        price: Price::from_atoms(price).expect("positive"),
        quantity: Quantity::from_atoms(quantity),
        order_count: 1,
    }
}

fn levels(side: &[(u64, u64)]) -> Vec<BookLevel> {
    side.iter()
        .map(|&(price, quantity)| level(price, quantity))
        .collect()
}

/// `depth` bids below 1,000,000 and asks above it, quantities 1, 2, 3, ...
fn ladder(depth: usize) -> (Vec<BookLevel>, Vec<BookLevel>) {
    let bids = (0..depth as u64)
        .map(|i| level(1_000_000 - i, i + 1))
        .collect();
    let asks = (0..depth as u64)
        .map(|i| level(1_000_001 + i, i + 1))
        .collect();
    (bids, asks)
}

fn snapshot_of(id: u32, bids: Vec<BookLevel>, asks: Vec<BookLevel>) -> ValidatedBookSnapshot {
    ValidatedBookSnapshot::new(
        instrument(id),
        UnixMillis::new(1_700_000_000_000),
        bids,
        asks,
    )
    .expect("valid book")
}

fn update(
    generation: u64,
    sequence: u64,
    received: u64,
    bids: Vec<BookLevel>,
    asks: Vec<BookLevel>,
) -> MarketDataUpdate {
    MarketDataUpdate {
        generation: nonzero(generation),
        sequence: nonzero(sequence),
        received_at: MonotonicNanos::new(received),
        snapshot: snapshot_of(1, bids, asks),
    }
}

fn two_sided(generation: u64, sequence: u64, received: u64) -> MarketDataUpdate {
    update(
        generation,
        sequence,
        received,
        levels(&[(99, 5)]),
        levels(&[(101, 3)]),
    )
}

fn at(nanos: u64) -> MonotonicNanos {
    MonotonicNanos::new(nanos)
}

struct Harness {
    gate: GenerationGate,
    book: OrderBook,
}

impl Harness {
    fn new() -> Self {
        Self {
            gate: GenerationGate::new(),
            book: OrderBook::new(instrument(1), MAX_AGE).expect("positive age"),
        }
    }

    fn open(generation: u64) -> Self {
        let harness = Self::new();
        harness.gate.open(nonzero(generation)).expect("open");
        harness
    }

    fn apply(&mut self, update: &MarketDataUpdate) -> Result<Applied, ApplyError> {
        self.book.apply(update, &self.gate)
    }

    fn accept(&mut self, update: &MarketDataUpdate) {
        assert_eq!(self.apply(update), Ok(Applied::Accepted), "{update:?}");
    }

    fn state(&self, now: u64) -> BookState {
        self.book.state(&self.gate, at(now))
    }

    fn reason(&self, now: u64) -> NonQuotableReason {
        match self.state(now) {
            BookState::NonQuotable(reason) => reason,
            other => panic!("expected a non-quotable book, got {other:?}"),
        }
    }

    /// Everything a consumer can observe of the stored book.
    fn observed(&self) -> Option<Observed> {
        self.book.diagnostic_view().map(|view| Observed {
            generation: view.generation().get(),
            sequence: view.sequence().get(),
            received_at: view.received_at().get(),
            bids: view.bids().to_vec(),
            asks: view.asks().to_vec(),
            quantities: (0..=MAX_BOOK_DEPTH + 1)
                .map(|n| {
                    (
                        view.quantity(BookSide::Bids, n).atoms(),
                        view.quantity(BookSide::Asks, n).atoms(),
                    )
                })
                .collect(),
        })
    }
}

#[derive(Debug, Eq, PartialEq)]
struct Observed {
    generation: u64,
    sequence: u64,
    received_at: u64,
    bids: Vec<BookLevel>,
    asks: Vec<BookLevel>,
    quantities: Vec<(u128, u128)>,
}

/// Independent running sum of the first `n` quantities.
fn naive_quantity(side: &[BookLevel], n: usize) -> u128 {
    side.iter()
        .take(n)
        .map(|level| u128::from(level.quantity.atoms()))
        .sum()
}

// ----- construction and memory -----

#[test]
fn zero_freshness_is_refused_and_the_book_starts_unavailable() {
    assert!(OrderBook::new(instrument(1), Duration::ZERO).is_none());
    let harness = Harness::open(1);
    assert_eq!(harness.state(0), BookState::Unavailable);
    assert!(harness.book.diagnostic_view().is_none());
    assert!(harness.book.quotable_view(&harness.gate, at(0)).is_none());
    assert_eq!(harness.book.expires_at(), None);
    assert_eq!(harness.book.counters(), BookCounters::default());
}

#[test]
fn memory_layout_is_fixed_and_measured() {
    // In memory a level is 24 bytes (8 + 8 + 4, padded to the 8-byte
    // alignment); the capture format serializes it in 20 bytes.
    assert_eq!(size_of::<BookLevel>(), 24);
    assert_eq!(align_of::<BookLevel>(), 8);
    assert_eq!(size_of::<CumulativeQuantity>(), 16);
    let book = size_of::<OrderBook>();
    let storage = 2 * MAX_BOOK_DEPTH * (size_of::<BookLevel>() + size_of::<CumulativeQuantity>());
    assert!(book >= storage && book <= storage + 256, "{book} bytes");
    println!(
        "OrderBook {book} bytes, align {}; level storage {} bytes, prefix storage {} bytes",
        align_of::<OrderBook>(),
        2 * MAX_BOOK_DEPTH * size_of::<BookLevel>(),
        2 * MAX_BOOK_DEPTH * size_of::<CumulativeQuantity>()
    );
}

// ----- replacement -----

#[test]
fn first_valid_snapshot_is_quotable_with_its_indicators() {
    let mut harness = Harness::open(1);
    harness.accept(&update(
        1,
        1,
        100,
        levels(&[(60_475_000_000, 13_600), (60_471_000_000, 590)]),
        levels(&[(60_480_500_000, 1_500_000)]),
    ));
    assert_eq!(harness.state(100), BookState::Quotable);
    let view = harness
        .book
        .quotable_view(&harness.gate, at(150))
        .expect("quotable");
    assert_eq!(view.best_bid().price.atoms(), 60_475_000_000);
    assert_eq!(view.best_ask().price.atoms(), 60_480_500_000);
    assert_eq!(view.spread().atoms(), 5_500_000);
    assert_eq!(view.mid().twice_atoms(), 120_955_500_000);
    assert!(!view.mid().has_half_atom());
    assert_eq!(view.book().generation().get(), 1);
    assert_eq!(view.book().sequence().get(), 1);
    assert_eq!(view.book().age(at(150)), Some(Duration::from_nanos(50)));
    assert_eq!(view.quantity(BookSide::Bids, 2).atoms(), 14_190);
    let imbalance = view.imbalance(1).expect("liquidity");
    assert_eq!(
        (imbalance.numerator(), imbalance.denominator()),
        (13_600 - 1_500_000, 13_600 + 1_500_000)
    );
    assert_eq!(harness.book.counters().accepted, 1);
}

#[test]
fn snapshots_replace_the_whole_book_whatever_their_depth() {
    let mut harness = Harness::open(1);
    for (sequence, depth) in [(1, 64), (2, 5), (3, 20), (4, 1), (5, 64), (6, 0)] {
        let (bids, asks) = ladder(depth);
        harness.accept(&update(
            1,
            sequence,
            sequence * 10,
            bids.clone(),
            asks.clone(),
        ));
        let view = harness.book.diagnostic_view().expect("book");
        assert_eq!(view.bids(), bids.as_slice(), "depth {depth}");
        assert_eq!(view.asks(), asks.as_slice(), "depth {depth}");
        for n in [0, 1, depth, depth + 1, MAX_BOOK_DEPTH, usize::MAX] {
            assert_eq!(
                view.quantity(BookSide::Bids, n).atoms(),
                naive_quantity(&bids, n),
                "depth {depth}, n {n}"
            );
            assert_eq!(
                view.quantity(BookSide::Asks, n).atoms(),
                naive_quantity(&asks, n)
            );
        }
    }
}

#[test]
fn a_shorter_snapshot_hides_every_previously_used_slot() {
    let mut harness = Harness::open(1);
    let (bids, asks) = ladder(MAX_BOOK_DEPTH);
    harness.accept(&update(1, 1, 1, bids, asks));
    harness.accept(&update(1, 2, 2, levels(&[(10, 7)]), levels(&[(20, 9)])));
    let view = harness.book.diagnostic_view().expect("book");
    assert_eq!(view.bids(), levels(&[(10, 7)]).as_slice());
    assert_eq!(view.asks(), levels(&[(20, 9)]).as_slice());
    for n in [2, 3, 63, 64, 65] {
        assert_eq!(view.quantity(BookSide::Bids, n).atoms(), 7);
        assert_eq!(view.quantity(BookSide::Asks, n).atoms(), 9);
    }
}

#[test]
fn an_empty_snapshot_replaces_a_populated_book() {
    let mut harness = Harness::open(1);
    let (bids, asks) = ladder(20);
    harness.accept(&update(1, 1, 1, bids, asks));
    harness.accept(&update(1, 2, 2, vec![], vec![]));
    assert_eq!(harness.reason(2), NonQuotableReason::EmptyBook);
    let view = harness.book.diagnostic_view().expect("retained");
    assert!(view.bids().is_empty() && view.asks().is_empty());
    assert_eq!(view.best_bid(), None);
    assert_eq!(view.spread(), None);
    assert_eq!(view.mid(), None);
    assert_eq!(view.imbalance(5), Err(ImbalanceError::NoLiquidity));
    assert!(harness.book.quotable_view(&harness.gate, at(2)).is_none());
}

#[test]
fn a_one_sided_snapshot_never_falls_back_to_the_older_two_sided_book() {
    let mut harness = Harness::open(1);
    harness.accept(&two_sided(1, 1, 1));
    assert!(harness.state(1).is_quotable());
    harness.accept(&update(1, 2, 2, levels(&[(98, 4)]), vec![]));
    assert_eq!(harness.reason(2), NonQuotableReason::MissingAsks);
    assert!(harness.book.quotable_view(&harness.gate, at(2)).is_none());
    let view = harness.book.diagnostic_view().expect("retained");
    assert_eq!(view.best_bid().map(|l| l.price.atoms()), Some(98));
    assert_eq!(view.best_ask(), None);
    let all_bids = view.imbalance(10).expect("bid liquidity");
    assert!(all_bids.is_bid_only());
    harness.accept(&update(1, 3, 3, vec![], levels(&[(102, 4)])));
    assert_eq!(harness.reason(3), NonQuotableReason::MissingBids);
    assert!(
        harness
            .book
            .diagnostic_view()
            .expect("book")
            .imbalance(1)
            .expect("ask liquidity")
            .is_ask_only()
    );
}

#[test]
fn rejected_updates_leave_the_committed_book_untouched() {
    let mut harness = Harness::open(1);
    let (bids, asks) = ladder(20);
    harness.accept(&update(1, 1, 50, bids, asks));
    let before = harness.observed();
    let (deep_bids, deep_asks) = ladder(64);
    let rejected = [
        update(1, 3, 60, deep_bids.clone(), deep_asks.clone()),
        update(1, 1, 60, deep_bids.clone(), deep_asks.clone()),
        update(1, 2, 49, deep_bids.clone(), deep_asks.clone()),
    ];
    for (index, bad) in rejected.iter().enumerate() {
        // A fresh book per case, so every rule is reached.
        let mut case = Harness::open(1);
        let (bids, asks) = ladder(20);
        case.accept(&update(1, 1, 50, bids, asks));
        assert!(case.apply(bad).is_err(), "case {index}");
        assert_eq!(case.observed(), before, "case {index}");
        assert_eq!(case.book.counters().rejected, 1);
    }
    let mut foreign = update(1, 2, 60, deep_bids, deep_asks);
    foreign.snapshot = snapshot_of(2, ladder(3).0, ladder(3).1);
    assert_eq!(
        harness.apply(&foreign),
        Err(ApplyError::InstrumentMismatch {
            expected: instrument(1),
            found: instrument(2)
        })
    );
    assert_eq!(harness.observed(), before);
}

// ----- indicators -----

#[test]
fn spread_and_midpoint_keep_exact_atoms() {
    let mut harness = Harness::open(1);
    harness.accept(&update(1, 1, 1, levels(&[(100, 1)]), levels(&[(103, 1)])));
    let view = harness
        .book
        .quotable_view(&harness.gate, at(1))
        .expect("quotable");
    assert_eq!(view.spread().atoms(), 3);
    assert_eq!(view.mid().twice_atoms(), 203);
    assert_eq!(view.mid().integer_atoms(), 101);
    assert!(view.mid().has_half_atom());
    harness.accept(&update(1, 2, 2, levels(&[(100, 1)]), levels(&[(102, 1)])));
    let view = harness
        .book
        .quotable_view(&harness.gate, at(2))
        .expect("quotable");
    assert_eq!(view.mid().twice_atoms(), 202);
    assert!(!view.mid().has_half_atom());
    assert_eq!(view.spread().atoms(), 2);
}

#[test]
fn indicators_hold_at_the_largest_integer_values() {
    let mut harness = Harness::open(1);
    let bids: Vec<_> = (0..MAX_BOOK_DEPTH as u64)
        .map(|i| level(u64::MAX - 1 - i, u64::MAX))
        .collect();
    let asks = vec![level(u64::MAX, u64::MAX)];
    harness.accept(&update(1, 1, 1, bids, asks));
    let view = harness
        .book
        .quotable_view(&harness.gate, at(1))
        .expect("quotable");
    assert_eq!(view.spread().atoms(), 1);
    assert_eq!(view.mid().twice_atoms(), 2 * u128::from(u64::MAX) - 1);
    assert!(view.mid().has_half_atom());
    let full = MAX_BOOK_DEPTH as u128 * u128::from(u64::MAX);
    assert_eq!(view.quantity(BookSide::Bids, usize::MAX).atoms(), full);
    let imbalance = view.imbalance(MAX_BOOK_DEPTH).expect("defined");
    assert_eq!(imbalance.numerator(), (full - u128::from(u64::MAX)) as i128);
    assert_eq!(imbalance.denominator(), full + u128::from(u64::MAX));
    assert_eq!(
        view.mid(),
        MidPrice::between(
            Price::from_atoms(u64::MAX - 1).expect("positive"),
            Price::from_atoms(u64::MAX).expect("positive")
        )
    );
}

#[test]
fn imbalance_is_exact_balanced_skewed_and_at_both_bounds() {
    let mut harness = Harness::open(1);
    harness.accept(&update(
        1,
        1,
        1,
        levels(&[(100, 4), (99, 6), (98, 10)]),
        levels(&[(101, 4), (102, 2)]),
    ));
    let view = harness
        .book
        .quotable_view(&harness.gate, at(1))
        .expect("quotable");
    let exact = |n| {
        let imbalance = view.imbalance(n).expect("liquidity");
        (imbalance.numerator(), imbalance.denominator())
    };
    assert_eq!(exact(1), (0, 8));
    assert!(view.imbalance(1).expect("liquidity").is_balanced());
    assert_eq!(exact(2), (4, 16));
    assert_eq!(exact(3), (14, 26));
    assert_eq!(exact(64), (14, 26));
    assert_eq!(view.imbalance(0), Err(ImbalanceError::NoLiquidity));
    assert_eq!(
        view.imbalance(2),
        Imbalance::from_quantities(
            CumulativeQuantity::from_atoms(10),
            CumulativeQuantity::from_atoms(6)
        )
    );
}

#[test]
fn prefix_sums_refuse_a_side_longer_than_the_storage() {
    let mut storage = [CumulativeQuantity::ZERO; MAX_BOOK_DEPTH];
    let (bids, _) = ladder(MAX_BOOK_DEPTH);
    assert!(fill_cumulative_quantities(&bids, &mut storage).is_ok());
    assert_eq!(storage[63].atoms(), naive_quantity(&bids, 64));
    let mut small = [CumulativeQuantity::ZERO; 3];
    assert!(fill_cumulative_quantities(&bids, &mut small).is_err());
    assert_eq!(small, [CumulativeQuantity::ZERO; 3], "nothing written");
}

// ----- generation, sequence, instrument and time -----

#[test]
fn updates_before_the_gate_opens_are_discarded() {
    let mut harness = Harness::new();
    assert_eq!(
        harness.apply(&two_sided(1, 1, 1)),
        Ok(Applied::Discarded(Discard::GenerationNotCurrent))
    );
    assert_eq!(harness.state(1), BookState::Unavailable);
    assert_eq!(harness.book.counters().discarded, 1);
}

#[test]
fn invalidation_retains_the_book_for_diagnostics_only() {
    let mut harness = Harness::open(1);
    harness.accept(&two_sided(1, 1, 1));
    harness.gate.revoke();
    assert_eq!(harness.reason(2), NonQuotableReason::GateRevoked);
    assert!(harness.book.quotable_view(&harness.gate, at(2)).is_none());
    assert_eq!(
        harness.book.diagnostic_view().map(|v| v.sequence().get()),
        Some(1)
    );
    harness.gate.latch_failure();
    assert_eq!(harness.reason(2), NonQuotableReason::GateLatched);
}

#[test]
fn a_reconnection_needs_a_snapshot_of_the_new_generation() {
    let mut harness = Harness::open(1);
    harness.accept(&two_sided(1, 1, 1));
    harness.accept(&two_sided(1, 2, 2));
    harness.gate.revoke();
    harness.gate.open(nonzero(2)).expect("open");
    assert_eq!(harness.reason(3), NonQuotableReason::GenerationNotCurrent);
    // Delayed snapshots of the old generation cannot restore eligibility.
    assert_eq!(
        harness.apply(&two_sided(1, 3, 3)),
        Ok(Applied::Discarded(Discard::GenerationNotCurrent))
    );
    assert_eq!(harness.reason(3), NonQuotableReason::GenerationNotCurrent);
    harness.accept(&update(2, 1, 4, levels(&[(50, 1)]), levels(&[(60, 1)])));
    assert!(harness.state(4).is_quotable());
    let view = harness
        .book
        .quotable_view(&harness.gate, at(4))
        .expect("quotable");
    assert_eq!(view.book().generation().get(), 2);
    assert_eq!(view.best_bid().price.atoms(), 50);
    // And the old generation stays out after the new one is live.
    assert_eq!(
        harness.apply(&two_sided(1, 4, 5)),
        Ok(Applied::Discarded(Discard::GenerationNotCurrent))
    );
}

#[test]
fn sequences_are_contiguous_and_start_at_one() {
    // (accepted (generation, sequence) pairs, offered update, expected error)
    type Case = (&'static [(u64, u64)], (u64, u64), ApplyError);
    let cases: [Case; 4] = [
        (
            &[(1, 1)],
            (1, 3),
            ApplyError::SequenceGap {
                expected: 2,
                found: 3,
            },
        ),
        (
            &[(1, 1)],
            (1, 1),
            ApplyError::SequenceGap {
                expected: 2,
                found: 1,
            },
        ),
        (
            &[],
            (1, 2),
            ApplyError::SequenceGap {
                expected: 1,
                found: 2,
            },
        ),
        (
            &[(1, 1), (1, 2)],
            (2, 2),
            ApplyError::SequenceGap {
                expected: 1,
                found: 2,
            },
        ),
    ];
    for (accepted, (generation, sequence), expected) in cases {
        let mut harness = Harness::open(1);
        for &(generation, sequence) in accepted {
            harness.accept(&two_sided(generation, sequence, sequence));
        }
        if generation == 2 {
            harness.gate.open(nonzero(2)).expect("open");
        }
        assert_eq!(
            harness.apply(&two_sided(generation, sequence, 10)),
            Err(expected)
        );
        assert_eq!(harness.book.fault(), Some((nonzero(generation), expected)));
    }
}

#[test]
fn a_faulted_generation_stays_non_quotable_until_a_new_generation() {
    let mut harness = Harness::open(1);
    harness.accept(&two_sided(1, 1, 1));
    let gap = ApplyError::SequenceGap {
        expected: 2,
        found: 3,
    };
    assert_eq!(harness.apply(&two_sided(1, 3, 2)), Err(gap));
    assert_eq!(harness.reason(2), NonQuotableReason::GenerationFaulted(gap));
    // A later, otherwise valid update of the faulted generation is refused.
    assert_eq!(
        harness.apply(&two_sided(1, 2, 3)),
        Ok(Applied::Discarded(Discard::GenerationFaulted))
    );
    assert_eq!(harness.reason(3), NonQuotableReason::GenerationFaulted(gap));
    assert!(harness.book.quotable_view(&harness.gate, at(3)).is_none());
    harness.gate.revoke();
    harness.gate.open(nonzero(2)).expect("open");
    assert_eq!(harness.reason(4), NonQuotableReason::GenerationNotCurrent);
    harness.accept(&two_sided(2, 1, 5));
    assert_eq!(harness.book.fault(), None);
    assert!(harness.state(5).is_quotable());
    assert_eq!(
        harness.book.counters(),
        BookCounters {
            accepted: 2,
            discarded: 1,
            rejected: 1
        }
    );
}

#[test]
fn a_rejected_first_snapshot_of_a_new_generation_is_reported() {
    let mut harness = Harness::open(1);
    harness.accept(&two_sided(1, 1, 10));
    harness.gate.open(nonzero(2)).expect("open");
    let regression = ApplyError::ObservationTimeRegression {
        last: at(10),
        found: at(9),
    };
    assert_eq!(harness.apply(&two_sided(2, 1, 9)), Err(regression));
    assert_eq!(
        harness.reason(11),
        NonQuotableReason::GenerationFaulted(regression)
    );
}

#[test]
fn instrument_mismatch_faults_the_generation() {
    let mut harness = Harness::open(1);
    let mut foreign = two_sided(1, 1, 1);
    foreign.snapshot = snapshot_of(7, levels(&[(1, 1)]), vec![]);
    let error = ApplyError::InstrumentMismatch {
        expected: instrument(1),
        found: instrument(7),
    };
    assert_eq!(harness.apply(&foreign), Err(error));
    // No book was ever accepted: unavailable, with the fault on record.
    assert_eq!(harness.state(1), BookState::Unavailable);
    assert_eq!(harness.book.fault(), Some((nonzero(1), error)));
    assert_eq!(
        harness.apply(&two_sided(1, 1, 2)),
        Ok(Applied::Discarded(Discard::GenerationFaulted))
    );
}

#[test]
fn receipt_time_may_repeat_but_never_go_backwards() {
    let mut harness = Harness::open(1);
    harness.accept(&two_sided(1, 1, 100));
    harness.accept(&two_sided(1, 2, 100));
    assert_eq!(
        harness.apply(&two_sided(1, 3, 99)),
        Err(ApplyError::ObservationTimeRegression {
            last: at(100),
            found: at(99)
        })
    );
}

#[test]
fn a_gate_regression_is_refused() {
    let mut harness = Harness::open(3);
    harness.accept(&two_sided(3, 1, 1));
    assert_eq!(
        harness.gate.open(nonzero(2)),
        Err(mm_engine::GateError::OldGeneration)
    );
    let foreign_gate = GenerationGate::new();
    foreign_gate.open(nonzero(2)).expect("open unrelated gate");
    assert_eq!(
        harness.book.apply(&two_sided(2, 1, 2), &foreign_gate),
        Err(ApplyError::GenerationRegression {
            stored: nonzero(3),
            found: nonzero(2)
        })
    );
}

// ----- freshness under a virtual clock -----

#[test]
fn freshness_expires_exactly_at_the_limit_and_recovers_with_new_data() {
    let mut harness = Harness::open(1);
    harness.accept(&two_sided(1, 1, 1_000));
    assert_eq!(harness.book.expires_at(), Some(at(2_000)));
    assert!(harness.state(1_999).is_quotable());
    assert!(
        harness
            .book
            .quotable_view(&harness.gate, at(1_999))
            .is_some()
    );
    assert_eq!(harness.reason(2_000), NonQuotableReason::Stale);
    assert!(
        harness
            .book
            .quotable_view(&harness.gate, at(2_000))
            .is_none()
    );
    // Stale data stays visible for diagnostics.
    let view = harness.book.diagnostic_view().expect("retained");
    assert_eq!(view.age(at(5_000)), Some(Duration::from_nanos(4_000)));
    // A snapshot already stale on arrival is stored but not quotable.
    harness.accept(&two_sided(1, 2, 3_000));
    assert_eq!(harness.reason(4_000), NonQuotableReason::Stale);
    assert!(harness.state(3_500).is_quotable());
    // Recovery with a fresh snapshot in the same generation.
    harness.accept(&two_sided(1, 3, 6_000));
    assert!(harness.state(6_000).is_quotable());
}

#[test]
fn a_clock_behind_the_receipt_time_is_a_fault() {
    let mut harness = Harness::open(1);
    harness.accept(&two_sided(1, 1, 500));
    assert_eq!(harness.reason(499), NonQuotableReason::ClockFault);
    assert!(
        harness
            .book
            .diagnostic_view()
            .expect("book")
            .age(at(499))
            .is_none()
    );
}

#[test]
fn precedence_of_reasons_is_fixed() {
    let mut harness = Harness::open(1);
    harness.accept(&update(1, 1, 1_000, vec![], vec![]));
    // Stale and empty: stale wins.
    assert_eq!(harness.reason(5_000), NonQuotableReason::Stale);
    // Revoked, stale and empty: the gate wins.
    harness.gate.revoke();
    assert_eq!(harness.reason(5_000), NonQuotableReason::GateRevoked);
    harness.gate.latch_failure();
    assert_eq!(harness.reason(5_000), NonQuotableReason::GateLatched);
}

// ----- determinism and property-style tests -----

/// SplitMix64: a small, fixed, seedable generator.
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

/// A random valid book: up to 64 levels per side, random gaps, quantities
/// up to `u64::MAX`, one side possibly empty.
fn random_book(rng: &mut Rng) -> (Vec<BookLevel>, Vec<BookLevel>) {
    let mid = 1_000_000_000 + rng.below(1_000_000_000);
    let quantity = |rng: &mut Rng| match rng.below(10) {
        0 => u64::MAX - rng.below(1_000),
        _ => 1 + rng.below(10_000_000),
    };
    let depth = |rng: &mut Rng| match rng.below(8) {
        0 => 0,
        1 => MAX_BOOK_DEPTH,
        _ => rng.below(MAX_BOOK_DEPTH as u64 + 1) as usize,
    };
    let (bid_depth, ask_depth) = (depth(rng), depth(rng));
    let mut price = mid;
    let mut bids = Vec::with_capacity(bid_depth);
    for _ in 0..bid_depth {
        price -= 1 + rng.below(1_000);
        bids.push(level(price, quantity(rng)));
    }
    let mut price = mid;
    let mut asks = Vec::with_capacity(ask_depth);
    for _ in 0..ask_depth {
        price += 1 + rng.below(1_000);
        asks.push(level(price, quantity(rng)));
    }
    (bids, asks)
}

#[test]
fn indicators_match_an_independent_computation_on_random_books() {
    let mut rng = Rng(0x0b00_c0de);
    let mut harness = Harness::open(1);
    for sequence in 1..=2_000 {
        let (bids, asks) = random_book(&mut rng);
        harness.accept(&update(1, sequence, sequence, bids.clone(), asks.clone()));
        let view = harness.book.diagnostic_view().expect("book");
        assert_eq!(view.bids(), bids.as_slice());
        assert_eq!(view.asks(), asks.as_slice());
        let expected_spread = match (bids.first(), asks.first()) {
            (Some(bid), Some(ask)) => Some(ask.price.atoms() - bid.price.atoms()),
            _ => None,
        };
        assert_eq!(view.spread().map(Spread::atoms), expected_spread);
        let expected_mid = match (bids.first(), asks.first()) {
            (Some(bid), Some(ask)) => {
                Some(u128::from(bid.price.atoms()) + u128::from(ask.price.atoms()))
            }
            _ => None,
        };
        assert_eq!(view.mid().map(MidPrice::twice_atoms), expected_mid);
        for n in [0, 1, 2, 5, 20, 63, 64, 65, rng.below(70) as usize] {
            let (bid, ask) = (naive_quantity(&bids, n), naive_quantity(&asks, n));
            assert_eq!(view.quantity(BookSide::Bids, n).atoms(), bid);
            assert_eq!(view.quantity(BookSide::Asks, n).atoms(), ask);
            match view.imbalance(n) {
                Ok(imbalance) => {
                    assert_eq!(imbalance.numerator(), bid as i128 - ask as i128);
                    assert_eq!(imbalance.denominator(), bid + ask);
                }
                Err(error) => {
                    assert_eq!(error, ImbalanceError::NoLiquidity);
                    assert_eq!(bid + ask, 0);
                }
            }
        }
        assert_eq!(
            harness.state(sequence).is_quotable(),
            !bids.is_empty() && !asks.is_empty()
        );
    }
}

/// (generation, sequence, received, two-sided, bids, asks) of the model's book.
type Stored = (u64, u64, u64, bool, Vec<BookLevel>, Vec<BookLevel>);

/// The eligibility rules, restated independently of the engine.
#[derive(Default)]
struct Model {
    stored: Option<Stored>,
    faulted: Option<u64>,
}

#[derive(Clone, Copy, Debug)]
enum Kind {
    Next,
    Gap,
    OldGeneration,
    Foreign,
    TimeBack,
}

impl Model {
    fn apply(&mut self, gate: Option<u64>, update: &MarketDataUpdate, kind: Kind) -> &'static str {
        let generation = update.generation.get();
        if gate != Some(generation) {
            return "discarded";
        }
        if self.faulted == Some(generation) {
            return "discarded";
        }
        let valid = match &self.stored {
            _ if matches!(kind, Kind::Foreign) => false,
            Some((g, s, r, ..)) => {
                let next = if *g == generation { s + 1 } else { 1 };
                generation >= *g && update.sequence.get() == next && update.received_at.get() >= *r
            }
            None => update.sequence.get() == 1,
        };
        if !valid {
            self.faulted = Some(generation);
            return "rejected";
        }
        let snapshot = &update.snapshot;
        self.stored = Some((
            generation,
            update.sequence.get(),
            update.received_at.get(),
            snapshot.is_two_sided(),
            snapshot.bids().to_vec(),
            snapshot.asks().to_vec(),
        ));
        self.faulted = None;
        "accepted"
    }

    fn quotable(&self, gate: Option<u64>, now: u64) -> bool {
        let Some((generation, _, received, two_sided, ..)) = &self.stored else {
            return false;
        };
        gate == Some(*generation)
            && self.faulted != Some(*generation)
            && now >= *received
            && now - received < MAX_AGE.as_nanos() as u64
            && *two_sided
    }
}

#[test]
fn random_event_sequences_follow_the_reference_model() {
    for seed in 0..40 {
        let mut rng = Rng(0x5eed_0000 + seed);
        let mut harness = Harness::new();
        let mut model = Model::default();
        let mut gate: Option<u64> = None;
        let mut latest_generation = 0;
        let mut now = 0_u64;
        // Next sequence the source would assign, per generation.
        let mut next_sequence = std::collections::HashMap::<u64, u64>::new();
        for step in 0..600 {
            now += rng.below(600);
            match rng.below(20) {
                0 => {
                    harness.gate.revoke();
                    gate = None;
                }
                1 | 2 => {
                    latest_generation += 1;
                    harness.gate.open(nonzero(latest_generation)).expect("open");
                    gate = Some(latest_generation);
                }
                _ => {
                    let kind = match rng.below(12) {
                        0 => Kind::Gap,
                        1 => Kind::OldGeneration,
                        2 => Kind::Foreign,
                        3 => Kind::TimeBack,
                        _ => Kind::Next,
                    };
                    let generation = match kind {
                        Kind::OldGeneration if latest_generation > 1 => {
                            1 + rng.below(latest_generation - 1)
                        }
                        _ => latest_generation.max(1),
                    };
                    let next = next_sequence.entry(generation).or_insert(1);
                    let sequence = match kind {
                        Kind::Gap => *next + 1 + rng.below(3),
                        _ => *next,
                    };
                    let received = match kind {
                        Kind::TimeBack if now > 0 => now - 1 - rng.below(now.min(50)),
                        _ => now,
                    };
                    let (bids, asks) = random_book(&mut rng);
                    let mut candidate = update(generation, sequence, received, bids, asks);
                    if matches!(kind, Kind::Foreign) {
                        candidate.snapshot = snapshot_of(9, vec![], vec![]);
                    }
                    let before = harness.observed();
                    let expected = model.apply(gate, &candidate, kind);
                    let outcome = match harness.apply(&candidate) {
                        Ok(Applied::Accepted) => "accepted",
                        Ok(Applied::Discarded(_)) => "discarded",
                        Err(_) => "rejected",
                    };
                    assert_eq!(outcome, expected, "seed {seed} step {step} {kind:?}");
                    if outcome == "accepted" {
                        *next = sequence + 1;
                    } else {
                        assert_eq!(harness.observed(), before, "seed {seed} step {step}");
                    }
                }
            }
            let probe = now + rng.below(1_200);
            assert_eq!(
                harness.state(probe).is_quotable(),
                model.quotable(gate, probe),
                "seed {seed} step {step}"
            );
            assert_eq!(
                harness
                    .book
                    .quotable_view(&harness.gate, at(probe))
                    .is_some(),
                model.quotable(gate, probe)
            );
            if let Some((generation, sequence, received, _, bids, asks)) = &model.stored {
                let view = harness.book.diagnostic_view().expect("stored book");
                assert_eq!(view.generation().get(), *generation);
                assert_eq!(view.sequence().get(), *sequence);
                assert_eq!(view.received_at().get(), *received);
                assert_eq!(view.bids(), bids.as_slice());
                assert_eq!(view.asks(), asks.as_slice());
            } else {
                assert!(harness.book.diagnostic_view().is_none());
            }
        }
    }
}

#[test]
fn identical_inputs_give_identical_state_traces() {
    let trace = || {
        let mut rng = Rng(42);
        let mut harness = Harness::open(1);
        let mut states = Vec::new();
        let mut now = 0;
        for sequence in 1..=300 {
            now += rng.below(900);
            let (bids, asks) = random_book(&mut rng);
            let _ = harness.apply(&update(1, sequence, now, bids, asks));
            let probe = now + rng.below(1_500);
            let view = harness.book.diagnostic_view().map(|view| {
                (
                    view.spread(),
                    view.mid(),
                    view.imbalance(5),
                    view.quantity(BookSide::Asks, 20),
                )
            });
            states.push((harness.state(probe), view));
        }
        states
    };
    assert_eq!(trace(), trace());
}

#[test]
fn book_depth_storage_replaces_both_sides_and_their_prefix_sums() {
    let mut depth = mm_engine::BookDepth::default();
    assert!(depth.bids().is_empty() && depth.asks().is_empty());
    let (bids, asks) = ladder(MAX_BOOK_DEPTH);
    depth
        .replace(&snapshot_of(1, bids.clone(), asks.clone()))
        .expect("fits");
    assert_eq!(depth.bids(), bids.as_slice());
    assert_eq!(
        depth.quantity(BookSide::Asks, 64).atoms(),
        naive_quantity(&asks, 64)
    );
    depth
        .replace(&snapshot_of(1, vec![], levels(&[(5, 2)])))
        .expect("fits");
    assert!(depth.bids().is_empty());
    assert_eq!(depth.quantity(BookSide::Bids, 64).atoms(), 0);
    assert_eq!(depth.quantity(BookSide::Asks, 64).atoms(), 2);
}
