//! Consumer eligibility under virtual time.

mod common;

use common::{level, update, update_with};
use mm_app::capture::CaptureStats;
use mm_app::clock::SessionClock;
use mm_app::consumer::{ConsumerReport, Diagnostics, ReportSettings, consume};
use mm_domain::InstrumentId;
use mm_engine::{BookState, Clock, MarketDataUpdate, NonQuotableReason, OrderBook};
use mm_hyperliquid::{FeedGate, FeedStats, LatencyHistogram, SourceStatus};
use std::num::NonZeroU64;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;
use tokio::time::{Instant, timeout};

const SECOND: Duration = Duration::from_secs(1);

struct Running {
    updates: mpsc::Sender<Arc<MarketDataUpdate>>,
    gate: FeedGate,
    clock: SessionClock,
    view: watch::Receiver<BookState>,
    task: JoinHandle<ConsumerReport>,
}

impl Running {
    fn start(capacity: usize) -> Self {
        let (updates, receiver) = mpsc::channel(capacity);
        let gate = FeedGate::new();
        let clock = SessionClock::start();
        let view_sender = watch::Sender::new(BookState::Unavailable);
        let view = view_sender.subscribe();
        let diagnostics = Diagnostics {
            feed: Arc::new(FeedStats::default()),
            capture: Arc::new(CaptureStats::default()),
            source: watch::Sender::new(SourceStatus::default()).subscribe(),
            ingress_latency: Arc::new(LatencyHistogram::default()),
            book: view_sender,
        };
        let task = tokio::spawn(consume(
            receiver,
            gate.clone(),
            OrderBook::new(InstrumentId::new(1).expect("nonzero"), 10 * SECOND).expect("nonzero"),
            clock,
            diagnostics,
            ReportSettings {
                status_interval: 3 * SECOND,
                imbalance_levels: 5,
            },
        ));
        Self {
            updates,
            gate,
            clock,
            view,
            task,
        }
    }

    fn open(&self, generation: u64) {
        self.gate
            .open(NonZeroU64::new(generation).expect("nonzero"))
            .expect("open");
    }

    async fn send(&self, generation: u64, sequence: u64) {
        let received = self.clock.now().get();
        self.updates
            .send(update(generation, sequence, received))
            .await
            .expect("consumer alive");
    }

    async fn becomes(&mut self, status: BookState) {
        timeout(
            60 * SECOND,
            self.view.wait_for(|current| *current == status),
        )
        .await
        .unwrap_or_else(|_| panic!("view never became {status:?}"))
        .expect("consumer alive");
    }
}

#[tokio::test(start_paused = true)]
async fn the_view_expires_on_a_timer_without_traffic() {
    let mut consumer = Running::start(4);
    consumer.open(1);
    // A candidate generation alone gives no book.
    consumer.becomes(BookState::Unavailable).await;
    let received = Instant::now();
    consumer.send(1, 1).await;
    consumer.becomes(BookState::Quotable).await;
    consumer
        .becomes(BookState::NonQuotable(NonQuotableReason::Stale))
        .await;
    assert!(received.elapsed() >= 10 * SECOND);
    assert!(received.elapsed() < 10 * SECOND + Duration::from_millis(5));
}

#[tokio::test(start_paused = true)]
async fn revocation_is_observed_while_old_updates_remain_queued() {
    let mut consumer = Running::start(64);
    consumer.open(1);
    consumer.send(1, 1).await;
    consumer.becomes(BookState::Quotable).await;
    // Queue a backlog, then revoke before the consumer runs again.
    for sequence in 2..=50 {
        consumer.send(1, sequence).await;
    }
    consumer.gate.revoke();
    consumer
        .becomes(BookState::NonQuotable(NonQuotableReason::GateRevoked))
        .await;
    consumer.open(2);
    consumer
        .becomes(BookState::NonQuotable(
            NonQuotableReason::GenerationNotCurrent,
        ))
        .await;
    consumer.send(1, 51).await;
    consumer.send(2, 1).await;
    consumer.becomes(BookState::Quotable).await;
    drop(consumer.updates);
    let report = consumer.task.await.expect("consumer");
    assert_eq!(report.accepted, 2);
    assert_eq!(report.discarded, 50);
    assert_eq!(report.became_quotable, 2);
}

#[tokio::test(start_paused = true)]
async fn a_latched_gate_ends_eligibility() {
    let mut consumer = Running::start(4);
    consumer.open(1);
    consumer.send(1, 1).await;
    consumer.becomes(BookState::Quotable).await;
    consumer.gate.latch_failure();
    consumer
        .becomes(BookState::NonQuotable(NonQuotableReason::GateLatched))
        .await;
}

#[tokio::test(start_paused = true)]
async fn a_sequence_gap_faults_the_generation_until_the_next_one() {
    let mut consumer = Running::start(8);
    consumer.open(1);
    consumer.send(1, 1).await;
    consumer.becomes(BookState::Quotable).await;
    consumer.send(1, 3).await;
    consumer
        .becomes(BookState::NonQuotable(NonQuotableReason::GateRevoked))
        .await;
    assert!(consumer.gate.open(NonZeroU64::MIN).is_err());
    // The faulted generation cannot become quotable again.
    consumer.send(1, 2).await;
    consumer.gate.revoke();
    consumer.open(2);
    consumer.send(2, 1).await;
    consumer.becomes(BookState::Quotable).await;
    drop(consumer.updates);
    let report = consumer.task.await.expect("consumer");
    assert_eq!(
        (report.accepted, report.rejected, report.discarded),
        (2, 1, 1)
    );
    assert_eq!(report.became_quotable, 2);
}

#[tokio::test(start_paused = true)]
async fn the_report_carries_the_last_book_and_its_indicators() {
    let mut consumer = Running::start(4);
    consumer.open(1);
    let received = consumer.clock.now().get();
    consumer
        .updates
        .send(update_with(
            1,
            1,
            received,
            vec![level(100_000_000, 3_000_000), level(99_000_000, 1_000_000)],
            vec![level(100_000_001, 2_000_000)],
        ))
        .await
        .expect("consumer alive");
    consumer.becomes(BookState::Quotable).await;
    drop(consumer.updates);
    let report = consumer.task.await.expect("consumer");
    let book = report.final_book.expect("book");
    assert_eq!((book.generation, book.sequence), (1, 1));
    assert_eq!((book.bid_depth, book.ask_depth), (2, 1));
    assert_eq!(book.spread.map(|spread| spread.atoms()), Some(1));
    assert_eq!(book.mid.map(|mid| mid.twice_atoms()), Some(200_000_001));
    let imbalance = book.imbalance.expect("liquidity");
    assert_eq!(
        (imbalance.numerator(), imbalance.denominator()),
        (2_000_000, 6_000_000)
    );
    let text = book.to_string();
    for expected in [
        "state=quotable",
        "best_bid=100 ",
        "best_ask=100.000001 ",
        "spread=0.000001 ",
        "mid=100.0000005 ",
        "bid_qty=4 ",
        "ask_qty=2 ",
        "imbalance=+0.333333 ",
        "imbalance_exact=2000000/6000000 ",
    ] {
        assert!(text.contains(expected), "{expected} in {text}");
    }
}
