//! A qualified capture replayed through the order book: every accepted
//! snapshot gives the indicators an independent computation over the decoded
//! record gives. Generations change during the run, so the gate and sequence
//! rules are exercised on recorded data.

mod common;

use common::{capture_with, completed, header, stream};
use mm_app::capture::{CaptureReader, Record};
use mm_domain::{BookLevel, BookSide, MAX_BOOK_DEPTH};
use mm_engine::{Applied, FeedEvent, GenerationGate, MonotonicNanos, OrderBook};
use std::time::Duration;

fn naive_quantity(side: &[BookLevel], levels: usize) -> u128 {
    side.iter()
        .take(levels)
        .map(|level| u128::from(level.quantity.atoms()))
        .sum()
}

#[test]
fn replayed_snapshots_match_an_independent_computation() {
    for depth in [5, 20, MAX_BOOK_DEPTH] {
        let bytes = capture_with(header(), completed(&stream(3_000, depth, 700)));
        let mut reader = CaptureReader::new(bytes.as_slice()).expect("header");
        let gate = GenerationGate::new();
        let mut book = OrderBook::new(
            mm_domain::InstrumentId::new(1).expect("nonzero"),
            Duration::from_secs(10),
        )
        .expect("positive");
        let mut checked = 0;
        while let Some(record) = reader.next_record().expect("qualified") {
            // The replay driver applies the recorded gate transitions.
            let event = record.to_feed_record().map(|feed| feed.event);
            match event {
                Some(FeedEvent::GenerationStarted { generation, .. }) => {
                    gate.open(generation).expect("open");
                }
                Some(FeedEvent::GenerationEnded { .. }) => gate.revoke(),
                Some(FeedEvent::Snapshot(update)) => {
                    assert_eq!(book.apply(&update, &gate), Ok(Applied::Accepted));
                    let Record::Snapshot(decoded) = record else {
                        panic!("snapshot");
                    };
                    let now = MonotonicNanos::new(decoded.observed_mono_ns);
                    let view = book.quotable_view(&gate, now).expect("quotable");
                    let (bid, ask) = (&decoded.bids[0], &decoded.asks[0]);
                    assert_eq!(view.best_bid(), *bid);
                    assert_eq!(view.best_ask(), *ask);
                    assert_eq!(
                        u128::from(view.spread().atoms()),
                        u128::from(ask.price.atoms()) - u128::from(bid.price.atoms())
                    );
                    assert_eq!(
                        view.mid().twice_atoms(),
                        u128::from(bid.price.atoms()) + u128::from(ask.price.atoms())
                    );
                    for levels in [1, 5, 20, 64] {
                        let bids = naive_quantity(decoded.bids, levels);
                        let asks = naive_quantity(decoded.asks, levels);
                        assert_eq!(view.quantity(BookSide::Bids, levels).atoms(), bids);
                        assert_eq!(view.quantity(BookSide::Asks, levels).atoms(), asks);
                        let imbalance = view.imbalance(levels).expect("liquidity");
                        assert_eq!(imbalance.numerator(), bids as i128 - asks as i128);
                        assert_eq!(imbalance.denominator(), bids + asks);
                    }
                    assert_eq!(view.book().bids(), decoded.bids);
                    assert_eq!(view.book().asks(), decoded.asks);
                    checked += 1;
                }
                None => {}
            }
        }
        assert_eq!(checked, 3_000, "depth {depth}");
        assert_eq!(book.counters().accepted, 3_000);
        assert_eq!(book.counters().rejected, 0);
    }
}
