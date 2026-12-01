//! Source behavior under a controlled transport and virtual time.

mod support;

use mm_domain::InstrumentId;
use mm_engine::{
    Applied, BookState, CaptureMessage, Clock, Discard, FeedEvent,
    GenerationEndReason as EndReason, NonQuotableReason, OrderBook,
};
use mm_hyperliquid::{BookProfile, Frame, SourceError, SourceState, TransportError};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;
use support::{Behavior, Harness, PONG, Peer, Setup, ack, book, book_for, btc_config};
use tokio::time::{Instant, advance, sleep};

const SECOND: Duration = Duration::from_secs(1);
/// Slack for the timer granularity of paused time.
const TICK: Duration = Duration::from_millis(5);
const DISCARDED: Applied = Applied::Discarded(Discard::GenerationNotCurrent);

/// The engine order book a consumer of the BTC test configuration owns.
fn order_book() -> OrderBook {
    OrderBook::new(InstrumentId::new(1).expect("nonzero"), 10 * SECOND).expect("positive")
}

fn non_quotable(reason: NonQuotableReason) -> BookState {
    BookState::NonQuotable(reason)
}

fn assert_elapsed(since: Instant, expected: Duration) {
    let elapsed = since.elapsed();
    assert!(
        elapsed >= expected && elapsed <= expected + TICK,
        "expected {expected:?}, elapsed {elapsed:?}"
    );
}

/// Waits for the end of the current generation and checks it fired on time.
async fn expect_end(harness: &mut Harness, generation: u64, reason: EndReason) {
    assert_eq!(harness.ended().await, (generation, reason));
    assert_eq!(harness.generation(), None, "the gate must be revoked");
}

async fn live(setup: Setup) -> (Harness, Peer) {
    let mut harness = Harness::start(setup);
    let mut peer = harness.subscribed().await;
    peer.text(book(harness.now_ms(), 1));
    harness.update().await;
    (harness, peer)
}

#[tokio::test(start_paused = true)]
async fn publishes_only_after_the_matching_acknowledgement() {
    let mut harness = Harness::start(Setup::default());
    let mut peer = harness.peer().await;
    let (_, request) = peer.expect_sent().await;
    assert_eq!(
        request,
        r#"{"method":"subscribe","subscription":{"type":"l2Book","coin":"BTC"}}"#
    );
    assert_eq!(harness.status.borrow().state, SourceState::Subscribing);

    // A valid book before the acknowledgement is never accepted.
    peer.text(book(harness.now_ms(), 1));
    harness.settle().await;
    assert_eq!(harness.generation(), None);
    assert!(harness.market.try_recv().is_err());
    assert_eq!(harness.stats.pre_ack_books.get(), 1);

    peer.text(ack("BTC", false));
    harness.settle().await;
    assert_eq!(harness.generation(), Some(1));
    assert_eq!(harness.status.borrow().state, SourceState::AwaitingSnapshot);

    let time = harness.now_ms();
    peer.text(book(time, 7));
    let update = harness.update().await;
    assert_eq!((update.generation.get(), update.sequence.get()), (1, 1));
    assert_eq!(update.snapshot.instrument().get(), 1);
    assert_eq!(update.snapshot.exchange_time().get(), time);
    assert_eq!(update.snapshot.bids()[0].price.atoms(), 100_000_000);
    assert_eq!(update.snapshot.bids()[0].quantity.atoms(), 1_500_000);
    assert_eq!(update.snapshot.bids()[0].order_count, 7);
    assert!(update.received_at <= harness.clock.now());
    harness.wait_state(SourceState::Live).await;

    let started = harness.record().await;
    assert_eq!(started.record_seq.get(), 1);
    assert!(matches!(
        started.event,
        FeedEvent::GenerationStarted { generation, .. } if generation.get() == 1
    ));
    let captured = harness.record().await;
    assert_eq!(captured.record_seq.get(), 2);
    // Capture and market share one immutable update.
    assert!(matches!(
        &captured.event,
        FeedEvent::Snapshot(shared) if Arc::ptr_eq(shared, &update)
    ));
}

#[tokio::test(start_paused = true)]
async fn clean_shutdown_ends_the_generation_and_completes_the_stream() {
    let (mut harness, peer) = live(Setup::default()).await;
    let summary = harness.shutdown().await.expect("clean");
    assert_eq!((summary.generations, summary.last_record_seq), (1, 3));
    assert_eq!(harness.generation(), None);
    assert!(peer.closed.load(Ordering::SeqCst), "close handshake");
    assert_eq!(harness.status.borrow().state, SourceState::Disconnected);

    let messages = harness.drain_capture();
    let kinds: Vec<_> = messages
        .iter()
        .map(|message| match message {
            CaptureMessage::Record(record) => {
                let kind = match &record.event {
                    FeedEvent::GenerationStarted { .. } => "start",
                    FeedEvent::Snapshot(_) => "snapshot",
                    FeedEvent::GenerationEnded { reason, .. } => reason.as_str(),
                };
                format!("{}:{kind}", record.record_seq)
            }
            CaptureMessage::Complete { last_record_seq } => format!("complete:{last_record_seq}"),
        })
        .collect();
    assert_eq!(kinds, ["1:start", "2:snapshot", "3:shutdown", "complete:3"]);
}

#[tokio::test(start_paused = true)]
async fn a_dropped_shutdown_sender_stops_the_source() {
    let (mut harness, _peer) = live(Setup::default()).await;
    let (replacement, _) = tokio::sync::watch::channel(false);
    drop(std::mem::replace(&mut harness.stop, replacement));
    assert!(harness.finished().await.is_ok());
}

#[tokio::test(start_paused = true)]
async fn shutdown_interrupts_connect_subscribe_and_backoff() {
    for behaviors in [vec![Behavior::Hang], vec![Behavior::Accept]] {
        let mut harness = Harness::start(Setup {
            behaviors: behaviors.clone(),
            ..Setup::default()
        });
        harness.attempt().await;
        harness.settle().await;
        let requested = Instant::now();
        let summary = harness.shutdown().await.expect("clean");
        assert_elapsed(requested, Duration::ZERO);
        assert_eq!(summary.last_record_seq, 2, "{behaviors:?}");
        assert_eq!(harness.ended().await, (1, EndReason::Shutdown));
    }

    let mut harness = Harness::start(Setup {
        behaviors: vec![Behavior::Refuse],
        ..Setup::default()
    });
    assert_eq!(harness.ended().await, (1, EndReason::ConnectFailed));
    let requested = Instant::now();
    let summary = harness.shutdown().await.expect("clean");
    assert_elapsed(requested, Duration::ZERO);
    // The ended generation is not ended twice and no new one starts.
    assert_eq!((summary.generations, summary.last_record_seq), (1, 2));
    assert!(matches!(
        harness.drain_capture().as_slice(),
        [CaptureMessage::Complete { last_record_seq: 2 }]
    ));
}

#[tokio::test(start_paused = true)]
async fn refused_and_hanging_connections_fail_on_deadline() {
    let mut harness = Harness::start(Setup {
        behaviors: vec![Behavior::Refuse, Behavior::Hang],
        ..Setup::default()
    });
    expect_end(&mut harness, 1, EndReason::ConnectFailed).await;
    harness.attempt().await;
    let second = harness.attempt().await;
    expect_end(&mut harness, 2, EndReason::ConnectFailed).await;
    assert_elapsed(second, 5 * SECOND);
    assert_eq!(harness.stats.connect_failures.get(), 2);
    harness.subscribed().await;
    assert_eq!(harness.generation(), Some(3));
}

#[tokio::test(start_paused = true)]
async fn a_missing_acknowledgement_fails_at_the_deadline() {
    let mut harness = Harness::start(Setup::default());
    let mut peer = harness.peer().await;
    let (sent, _) = peer.expect_sent().await;
    // Unrelated traffic does not extend the deadline.
    sleep(3 * SECOND).await;
    peer.text(r#"{"channel":"trades","data":[]}"#);
    peer.text(PONG);
    expect_end(&mut harness, 1, EndReason::SubscribeFailed).await;
    assert_elapsed(sent, 5 * SECOND);
    assert_eq!(harness.stats.subscribe_failures.get(), 1);
}

#[tokio::test(start_paused = true)]
async fn a_delayed_acknowledgement_inside_the_deadline_is_accepted() {
    let mut harness = Harness::start(Setup::default());
    let mut peer = harness.peer().await;
    peer.expect_sent().await;
    sleep(Duration::from_millis(4_990)).await;
    peer.text(ack("BTC", false));
    harness.settle().await;
    assert_eq!(harness.generation(), Some(1));
}

#[tokio::test(start_paused = true)]
async fn mismatched_acknowledgements_and_errors_fail_the_subscription() {
    for response in [
        ack("ETH", false),
        ack("BTC", true),
        r#"{"channel":"subscriptionResponse","data":{"method":"subscribe","subscription":{"type":"l2Book","coin":"BTC","nSigFigs":5}}}"#.to_owned(),
        r#"{"channel":"error","data":"Invalid subscription"}"#.to_owned(),
    ] {
        let mut harness = Harness::start(Setup::default());
        let mut peer = harness.peer().await;
        peer.expect_sent().await;
        peer.text(response.clone());
        expect_end(&mut harness, 1, EndReason::SubscribeFailed).await;
        assert_eq!(
            harness.stats.ack_mismatches.get() + harness.stats.venue_errors.get(),
            1,
            "{response}"
        );
    }
}

#[tokio::test(start_paused = true)]
async fn transport_end_before_acknowledgement_is_reported_as_closed() {
    let mut harness = Harness::start(Setup::default());
    let mut peer = harness.peer().await;
    peer.expect_sent().await;
    peer.frame(Ok(Frame::Close));
    expect_end(&mut harness, 1, EndReason::TransportClosed).await;
}

#[tokio::test(start_paused = true)]
async fn the_first_snapshot_has_a_deadline() {
    let mut harness = Harness::start(Setup::default());
    let _peer = harness.subscribed().await;
    let acknowledged = Instant::now();
    assert_eq!(harness.generation(), Some(1));
    expect_end(&mut harness, 1, EndReason::Stale).await;
    // `settle` consumed one millisecond of the deadline.
    assert_elapsed(acknowledged, 10 * SECOND - Duration::from_millis(1));
    assert_eq!(harness.stats.freshness_expired.get(), 1);
}

#[tokio::test(start_paused = true)]
async fn only_accepted_updates_extend_freshness() {
    let (mut harness, mut peer) = live(Setup::default()).await;
    let first = harness.now_ms();
    sleep(6 * SECOND).await;
    // Same time and levels: dropped, freshness unchanged.
    peer.text(book(first, 1));
    harness.settle().await;
    assert_eq!(harness.stats.duplicates.get(), 1);
    // A newer time with identical levels is a new observation.
    let second = harness.now_ms();
    peer.text(book(second, 1));
    let refreshed = Instant::now();
    assert_eq!(harness.update().await.sequence.get(), 2);
    sleep(6 * SECOND).await;
    assert_eq!(harness.generation(), Some(1), "refreshed past 10 s");
    // A duplicate and an older time, both inside the source window.
    peer.text(book(second, 1));
    peer.text(book(second - 1, 1));
    expect_end(&mut harness, 1, EndReason::Stale).await;
    assert_elapsed(refreshed, 10 * SECOND);
}

#[tokio::test(start_paused = true)]
async fn equal_and_older_source_times_are_ordered_explicitly() {
    let mut harness = Harness::start(Setup::default());
    let mut peer = harness.subscribed().await;
    let time = harness.now_ms();
    for (message, expected_sequence) in [
        (book(time, 1), Some(1)),
        // Equal time, identical payload.
        (book(time, 1), None),
        // Equal time, changed order count: receive order is preserved.
        (book(time, 2), Some(2)),
        // Equal time, back to an earlier payload: still a change.
        (book(time, 1), Some(3)),
        // Older time, even with a new payload.
        (book(time - 1, 9), None),
        // Newer time, identical payload.
        (book(time + 1, 1), Some(4)),
    ] {
        peer.text(message);
        harness.settle().await;
        let update = harness.market.try_recv().ok();
        assert_eq!(update.map(|u| u.sequence.get()), expected_sequence);
    }
    assert_eq!(harness.stats.duplicates.get(), 1);
    assert_eq!(harness.stats.reordered.get(), 1);
    assert_eq!(harness.stats.accepted.get(), 4);
}

#[tokio::test(start_paused = true)]
async fn stale_source_time_invalidates_the_feed() {
    let (mut harness, mut peer) = live(Setup::default()).await;
    peer.text(book(harness.now_ms() - 10_001, 2));
    expect_end(&mut harness, 1, EndReason::Stale).await;
    assert_eq!(harness.stats.source_stale.get(), 1);
    assert_eq!(harness.stats.accepted.get(), 1);
}

#[tokio::test(start_paused = true)]
async fn source_time_is_accepted_at_both_tolerance_limits() {
    let mut harness = Harness::start(Setup::default());
    let mut peer = harness.subscribed().await;
    peer.text(book(harness.now_ms() - 10_000, 1));
    assert_eq!(harness.update().await.sequence.get(), 1);
    peer.text(book(harness.now_ms() + 2_000, 2));
    assert_eq!(harness.update().await.sequence.get(), 2);
    peer.text(book(harness.now_ms() + 2_001, 3));
    expect_end(&mut harness, 1, EndReason::InvalidInput).await;
    assert_eq!(harness.stats.source_future.get(), 1);
}

#[tokio::test(start_paused = true)]
async fn wall_clock_faults_invalidate_and_a_new_generation_recovers() {
    let (mut harness, mut peer) = live(Setup::default()).await;
    harness.wall.state.unavailable.store(true, Ordering::SeqCst);
    peer.text(PONG);
    expect_end(&mut harness, 1, EndReason::InvalidInput).await;
    harness
        .wall
        .state
        .unavailable
        .store(false, Ordering::SeqCst);

    let mut peer = harness.subscribed().await;
    peer.text(book(harness.now_ms(), 1));
    assert_eq!(harness.update().await.generation.get(), 2);
    // The host clock jumps forward by more than the tolerance.
    harness.wall.state.offset_ms.store(5_000, Ordering::SeqCst);
    peer.text(PONG);
    expect_end(&mut harness, 2, EndReason::InvalidInput).await;
    assert_eq!(harness.stats.clock_faults.get(), 2);

    let mut peer = harness.subscribed().await;
    peer.text(book(harness.now_ms() + 5_000, 1));
    assert_eq!(harness.update().await.generation.get(), 3);
    assert_eq!(harness.generation(), Some(3));
}

#[tokio::test(start_paused = true)]
async fn invalid_input_revokes_without_publishing() {
    let crossed = book_for("BTC", 0, &[("102", "1", 1)], &[("101", "1", 1)], false);
    let locked = book_for("BTC", 0, &[("101", "1", 1)], &[("101", "1", 1)], false);
    let deep: Vec<(String, &str, u32)> = (0..65)
        .map(|index| ((1_000 - index).to_string(), "1", 1))
        .collect();
    let deep: Vec<_> = deep.iter().map(|(p, s, n)| (p.as_str(), *s, *n)).collect();
    let cases: Vec<(&str, Result<Frame, TransportError>)> = {
        let text = |t: String| Ok(Frame::Text(t.into()));
        let patched =
            |t: &str, now: u64| text(t.replace(r#""time":0"#, &format!(r#""time":{now}"#)));
        let now = support::WALL_EPOCH_MS;
        vec![
            ("crossed", patched(&crossed, now)),
            ("locked", patched(&locked, now)),
            ("over depth", text(book_for("BTC", now, &deep, &[], false))),
            (
                "zero size",
                text(book_for("BTC", now, &[("1", "0", 1)], &[], false)),
            ),
            (
                "bad decimal",
                text(book_for("BTC", now, &[("1e2", "1", 1)], &[], false)),
            ),
            (
                "overflow",
                text(book_for(
                    "BTC",
                    now,
                    &[("99999999999999999999", "1", 1)],
                    &[],
                    false,
                )),
            ),
            (
                "zero count",
                text(book_for("BTC", now, &[("1", "1", 0)], &[], false)),
            ),
            ("fast marker", text(book_for("BTC", now, &[], &[], true))),
            ("bad json", text("{\"channel\":\"l2Book\",\"data\":".into())),
            ("no data", text(r#"{"channel":"l2Book"}"#.into())),
            (
                "venue error",
                text(r#"{"channel":"error","data":"x"}"#.into()),
            ),
            ("mismatched ack", text(ack("ETH", false))),
            ("binary", Ok(Frame::Binary)),
            ("oversize", Err(TransportError::TooLarge)),
            ("protocol", Err(TransportError::Protocol("x".into()))),
        ]
    };
    for (name, frame) in cases {
        // The book sees the generation from its first snapshot: it refuses
        // to join a generation mid-stream.
        let mut harness = Harness::start(Setup::default());
        let mut peer = harness.subscribed().await;
        let mut view = order_book();
        peer.text(book(harness.now_ms(), 2));
        let valid = harness.update().await;
        assert_eq!(
            view.apply(&valid, harness.gate.state()),
            Ok(Applied::Accepted)
        );
        assert_eq!(
            view.state(harness.gate.state(), harness.clock.now()),
            BookState::Quotable
        );

        peer.frame(frame);
        assert_eq!(
            harness.ended().await,
            (1, EndReason::InvalidInput),
            "{name}"
        );
        assert_eq!(harness.generation(), None, "{name}");
        assert!(harness.market.try_recv().is_err(), "{name} was published");
        // The consumer keeps its last valid snapshot, now ineligible.
        let retained = view.diagnostic_view().expect("retained");
        assert_eq!(retained.sequence(), valid.sequence, "{name}");
        assert_eq!(retained.bids(), valid.snapshot.bids(), "{name}");
        assert_eq!(retained.asks(), valid.snapshot.asks(), "{name}");
        assert_eq!(
            view.state(harness.gate.state(), harness.clock.now()),
            non_quotable(NonQuotableReason::GateRevoked),
            "{name}"
        );
        assert!(
            view.quotable_view(harness.gate.state(), harness.clock.now())
                .is_none()
        );
        harness.shutdown().await.expect("clean");
    }
}

#[tokio::test(start_paused = true)]
async fn excess_size_precision_ends_the_run_for_a_metadata_reload() {
    let (mut harness, mut peer) = live(Setup::default()).await;
    peer.text(book_for(
        "BTC",
        harness.now_ms(),
        &[("1", "0.000001", 1)],
        &[],
        false,
    ));
    assert_eq!(
        harness.finished().await,
        Err(SourceError::PrecisionMismatch)
    );
    assert_eq!(harness.generation(), None);
    assert_eq!(harness.ended().await, (1, EndReason::InvalidInput));
    // No completion marker: the capture stays incomplete.
    assert!(harness.capture.recv().await.is_none());
}

#[tokio::test(start_paused = true)]
async fn unrelated_traffic_and_other_symbols_are_ignored() {
    let (mut harness, mut peer) = live(Setup::default()).await;
    peer.text(r#"{"channel":"trades","data":[{"coin":"BTC"}]}"#);
    peer.text(book_for(
        "ETH",
        harness.now_ms(),
        &[("1", "0.000001", 1)],
        &[],
        false,
    ));
    peer.text(ack("BTC", false));
    peer.text(PONG);
    peer.frame(Ok(Frame::Ping));
    peer.frame(Ok(Frame::Pong));
    harness.settle().await;
    let stats = harness.stats.snapshot();
    assert_eq!(stats.unrelated_messages, 2);
    assert_eq!(stats.other_symbol, 1);
    assert_eq!(stats.unsolicited_pongs, 1);
    assert_eq!((stats.control_pings, stats.control_pongs), (1, 1));
    assert_eq!(stats.malformed, 0);
    assert_eq!(harness.generation(), Some(1));
    assert!(harness.market.try_recv().is_err());
}

#[tokio::test(start_paused = true)]
async fn empty_sides_are_published_as_ineligible() {
    let mut harness = Harness::start(Setup::default());
    let mut peer = harness.subscribed().await;
    let mut view = order_book();
    let variants: [(&[_], &[_], BookState); 4] = [
        (&[("1", "1", 1)], &[("2", "1", 1)], BookState::Quotable),
        (
            &[],
            &[("2", "1", 1)],
            non_quotable(NonQuotableReason::MissingBids),
        ),
        (
            &[("1", "1", 1)],
            &[],
            non_quotable(NonQuotableReason::MissingAsks),
        ),
        (&[], &[], non_quotable(NonQuotableReason::EmptyBook)),
    ];
    for (bids, asks, expected) in variants {
        sleep(SECOND).await;
        peer.text(book_for("BTC", harness.now_ms(), bids, asks, false));
        let update = harness.update().await;
        assert_eq!(
            view.apply(&update, harness.gate.state()),
            Ok(Applied::Accepted)
        );
        assert_eq!(
            view.state(harness.gate.state(), harness.clock.now()),
            expected
        );
    }
    assert_eq!(harness.stats.accepted_one_sided.get(), 3);
}

#[tokio::test(start_paused = true)]
async fn fast_profile_never_falls_back_to_standard() {
    let mut config = btc_config();
    config.profile = BookProfile::Fast;
    config.freshness = BookProfile::Fast.default_freshness();
    let mut harness = Harness::start(Setup {
        config,
        ..Setup::default()
    });
    let requested =
        r#"{"method":"subscribe","subscription":{"type":"l2Book","coin":"BTC","fast":true}}"#;

    // A venue that ignores `fast` fails the subscription.
    let mut peer = harness.peer().await;
    assert_eq!(peer.expect_sent().await.1, requested);
    peer.text(ack("BTC", false));
    expect_end(&mut harness, 1, EndReason::SubscribeFailed).await;

    // The retry asks for the same profile, and unmarked books are rejected.
    let mut peer = harness.peer().await;
    assert_eq!(peer.expect_sent().await.1, requested);
    peer.text(ack("BTC", true));
    peer.text(book(harness.now_ms(), 1));
    expect_end(&mut harness, 2, EndReason::InvalidInput).await;
    assert_eq!(harness.stats.profile_mismatches.get(), 1);

    let mut peer = harness.peer().await;
    assert_eq!(peer.expect_sent().await.1, requested);
    peer.text(ack("BTC", true));
    let marked = book_for(
        "BTC",
        harness.now_ms(),
        &[("1", "1", 1)],
        &[("2", "1", 1)],
        true,
    );
    peer.text(marked);
    assert_eq!(harness.update().await.generation.get(), 3);
    let accepted = Instant::now();
    expect_end(&mut harness, 3, EndReason::Stale).await;
    assert_elapsed(accepted, 3 * SECOND);
}

/// Keeps freshness satisfied while a heartbeat scenario runs.
async fn feed_for(harness: &mut Harness, peer: &mut Peer, seconds: u32) {
    for _ in 0..seconds {
        sleep(SECOND).await;
        peer.text(book(harness.now_ms(), 1));
        harness.update().await;
    }
}

#[tokio::test(start_paused = true)]
async fn heartbeat_expects_one_pong_per_ping() {
    let mut harness = Harness::start(Setup::default());
    let mut peer = harness.subscribed().await;
    peer.expect_nothing_sent();
    let acknowledged = Instant::now() - Duration::from_millis(1);
    peer.text(book(harness.now_ms(), 1));
    harness.update().await;

    feed_for(&mut harness, &mut peer, 20).await;
    let (first, ping) = peer.expect_sent().await;
    assert_eq!(ping, r#"{"method":"ping"}"#);
    assert!(first - acknowledged >= 20 * SECOND);
    assert!(first - acknowledged <= 20 * SECOND + TICK);
    peer.text(PONG);

    feed_for(&mut harness, &mut peer, 20).await;
    let (second, _) = peer.expect_sent().await;
    assert!(second - first >= 20 * SECOND && second - first <= 20 * SECOND + TICK);
    // Control frames do not answer the application heartbeat.
    peer.frame(Ok(Frame::Pong));
    peer.frame(Ok(Frame::Ping));
    feed_for(&mut harness, &mut peer, 4).await;
    assert_eq!(harness.generation(), Some(1));
    sleep(SECOND).await;
    peer.text(book(harness.now_ms(), 1));
    expect_end(&mut harness, 1, EndReason::HeartbeatTimeout).await;
    assert_elapsed(second, 5 * SECOND);
    let stats = harness.stats.snapshot();
    assert_eq!((stats.pings_sent, stats.pongs_received), (2, 1));
    assert_eq!(stats.heartbeat_timeouts, 1);
}

#[tokio::test(start_paused = true)]
async fn a_silent_peer_hits_the_pong_deadline() {
    let mut config = btc_config();
    config.freshness = 60 * SECOND;
    let mut harness = Harness::start(Setup {
        config,
        ..Setup::default()
    });
    let mut peer = harness.subscribed().await;
    let acknowledged = Instant::now() - Duration::from_millis(1);
    expect_end(&mut harness, 1, EndReason::HeartbeatTimeout).await;
    assert_elapsed(acknowledged, 25 * SECOND);
    assert_eq!(peer.expect_sent().await.1, r#"{"method":"ping"}"#);
    assert!(peer.sent.try_recv().is_err(), "one outstanding ping");
}

#[tokio::test(start_paused = true)]
async fn a_busy_peer_cannot_postpone_deadlines() {
    let (mut harness, mut peer) = live(Setup::default()).await;
    let accepted = Instant::now();
    // Frequent unrelated traffic keeps a frame ready at every poll.
    for _ in 0..1_200 {
        peer.text(r#"{"channel":"trades","data":[]}"#);
        sleep(Duration::from_millis(10)).await;
    }
    expect_end(&mut harness, 1, EndReason::Stale).await;
    assert!(accepted.elapsed() < 13 * SECOND);
}

#[tokio::test(start_paused = true)]
async fn shutdown_revocation_does_not_send_a_book_fault_signal() {
    let (mut harness, mut peer) = live(Setup::default()).await;
    harness.attempt().await;
    peer.text(book(harness.now_ms(), 2));
    harness.update().await;
    // The session supervisor closes eligibility before notifying shutdown.
    harness.gate.revoke();
    harness.settle().await;
    harness.stop.send(true).expect("source receives shutdown");
    expect_end(&mut harness, 1, EndReason::Shutdown).await;
}

#[tokio::test(start_paused = true)]
async fn consumer_revocation_reconnects_an_idle_source() {
    let (mut harness, mut peer) = live(Setup::default()).await;
    harness.attempt().await;
    peer.text(book(harness.now_ms(), 2));
    let first = harness.update().await;
    assert!(harness.gate.revoke_generation(first.generation));
    expect_end(&mut harness, 1, EndReason::InvalidInput).await;
    let mut peer = harness.subscribed().await;
    peer.text(book(harness.now_ms(), 3));
    let second = harness.update().await;
    assert_eq!(second.generation.get(), 2);
    assert!(!harness.gate.revoke_generation(first.generation));
    assert_eq!(harness.generation(), Some(2));
}

#[tokio::test(start_paused = true)]
async fn remote_close_reconnects_with_a_new_generation() {
    let (mut harness, mut peer) = live(Setup::default()).await;
    harness.attempt().await;
    let mut view = order_book();
    for variant in [2, 3] {
        peer.text(book(harness.now_ms(), variant));
    }
    harness.settle().await;
    // Both updates of generation 1 stay queued while the connection drops.
    peer.frame(Ok(Frame::Close));
    let closed = Instant::now();
    expect_end(&mut harness, 1, EndReason::TransportClosed).await;

    // Traffic after the close is never read.
    peer.text(book(harness.now_ms(), 9));

    let retried = harness.attempt().await;
    assert_eq!(retried - closed, SECOND);
    let mut peer = harness.peer().await;
    peer.expect_sent().await;
    // A new generation needs its own acknowledgement.
    peer.text(book(harness.now_ms(), 4));
    harness.settle().await;
    assert_eq!(harness.generation(), None);
    peer.text(ack("BTC", false));
    harness.settle().await;
    assert_eq!(harness.generation(), Some(2));
    // Queued old updates cannot restore eligibility.
    for _ in 0..2 {
        let old = harness.update().await;
        assert_eq!(old.generation.get(), 1);
        assert_eq!(view.apply(&old, harness.gate.state()), Ok(DISCARDED));
    }
    assert_eq!(
        view.state(harness.gate.state(), harness.clock.now()),
        BookState::Unavailable
    );
    peer.text(book(harness.now_ms(), 5));
    let fresh = harness.update().await;
    assert_eq!((fresh.generation.get(), fresh.sequence.get()), (2, 1));
    assert_eq!(
        view.apply(&fresh, harness.gate.state()),
        Ok(Applied::Accepted)
    );
    assert_eq!(
        view.state(harness.gate.state(), harness.clock.now()),
        BookState::Quotable
    );
    assert_eq!(harness.stats.reconnects.get(), 1);
}

/// Delays between consecutive attempts when every connection is refused.
async fn refused_delays(high_jitter: bool, attempts: usize) -> Vec<u64> {
    let mut harness = Harness::start(Setup {
        behaviors: vec![Behavior::Refuse; attempts],
        high_jitter,
        ..Setup::default()
    });
    let mut previous = harness.attempt().await;
    let mut delays = Vec::new();
    for _ in 1..attempts {
        let next = harness.attempt().await;
        delays.push((next - previous).as_secs_f64().round() as u64 * 1_000);
        previous = next;
    }
    delays
}

#[tokio::test(start_paused = true)]
async fn backoff_grows_to_its_cap_with_injected_jitter() {
    assert_eq!(
        refused_delays(false, 8).await,
        [1_000, 1_000, 2_000, 4_000, 8_000, 15_000, 15_000]
    );
    assert_eq!(
        refused_delays(true, 7).await,
        // 1.5 s rounds to 2 s in this comparison.
        [2_000, 3_000, 6_000, 12_000, 24_000, 30_000]
    );
}

#[tokio::test(start_paused = true)]
async fn backoff_resets_only_after_a_healthy_interval() {
    for (live_seconds, expected_delay) in [(29, 4), (30, 1)] {
        let mut harness = Harness::start(Setup {
            behaviors: vec![Behavior::Refuse; 3],
            ..Setup::default()
        });
        for _ in 0..3 {
            harness.attempt().await;
        }
        let mut peer = harness.subscribed().await;
        harness.attempt().await;
        peer.text(book(harness.now_ms(), 1));
        harness.update().await;
        for second in 1..=live_seconds {
            sleep(SECOND).await;
            if second % 20 == 0 {
                peer.text(PONG);
            }
            peer.text(book(harness.now_ms(), 1));
            harness.update().await;
        }
        peer.frame(Ok(Frame::Close));
        let closed = Instant::now();
        let retried = harness.attempt().await;
        assert_eq!(
            (retried - closed).as_secs(),
            expected_delay,
            "{live_seconds} s"
        );
    }
}

#[tokio::test(start_paused = true)]
async fn market_overflow_revokes_immediately_and_reconnects() {
    let mut harness = Harness::start(Setup {
        market_capacity: 2,
        ..Setup::default()
    });
    let mut peer = harness.subscribed().await;
    for variant in 1..=2 {
        peer.text(book(harness.now_ms(), variant));
    }
    harness.settle().await;
    assert_eq!(harness.generation(), Some(1));
    peer.text(book(harness.now_ms(), 3));
    harness.settle().await;
    // The consumer is paused: the gate alone carries the invalidation.
    assert_eq!(harness.generation(), None);
    assert_eq!(harness.market.len(), 2, "bounded");
    assert_eq!(harness.stats.market_overflows.get(), 1);

    let mut records = Vec::new();
    for _ in 0..4 {
        records.push(harness.record().await);
    }
    // The rejected snapshot reaches neither queue; the end marker follows.
    assert!(matches!(records[2].event, FeedEvent::Snapshot(_)));
    assert!(matches!(
        records[3].event,
        FeedEvent::GenerationEnded {
            reason: EndReason::MarketOverflow,
            ..
        }
    ));
    assert_eq!(records[3].record_seq.get(), 4);

    let mut view = order_book();
    let mut peer = harness.subscribed().await;
    for _ in 0..2 {
        let old = harness.update().await;
        assert_eq!(view.apply(&old, harness.gate.state()), Ok(DISCARDED));
    }
    peer.text(book(harness.now_ms(), 4));
    let fresh = harness.update().await;
    assert_eq!((fresh.generation.get(), fresh.sequence.get()), (2, 1));
}

#[tokio::test(start_paused = true)]
async fn capture_overflow_is_terminal_and_bounded() {
    let mut harness = Harness::start(Setup {
        capture_capacity: 3,
        ..Setup::default()
    });
    let mut peer = harness.subscribed().await;
    for variant in 1..=3 {
        peer.text(book(harness.now_ms(), variant));
    }
    assert_eq!(harness.finished().await, Err(SourceError::CaptureOverflow));
    assert!(harness.gate.state().is_latched());
    assert_eq!(harness.stats.capture_overflows.get(), 1);
    assert_eq!(harness.capture.len(), 3);
    // The third snapshot is offered to neither consumer.
    assert_eq!(harness.market.len(), 2);
    assert!(
        harness
            .drain_capture()
            .iter()
            .all(|m| !matches!(m, CaptureMessage::Complete { .. }))
    );
}

#[tokio::test(start_paused = true)]
async fn a_full_capture_queue_at_a_generation_boundary_is_terminal() {
    // Room for the start record and one snapshot, none for the end marker.
    let mut harness = Harness::start(Setup {
        capture_capacity: 2,
        ..Setup::default()
    });
    let mut peer = harness.subscribed().await;
    peer.text(book(harness.now_ms(), 1));
    harness.settle().await;
    peer.frame(Ok(Frame::Close));
    assert_eq!(harness.finished().await, Err(SourceError::CaptureOverflow));
    assert!(harness.gate.state().is_latched());
}

#[tokio::test(start_paused = true)]
async fn a_closed_capture_owner_stops_an_idle_source_at_once() {
    let (mut harness, _peer) = live(Setup::default()).await;
    let (_, placeholder) = tokio::sync::mpsc::channel(1);
    let started = Instant::now();
    drop(std::mem::replace(&mut harness.capture, placeholder));
    assert_eq!(harness.finished().await, Err(SourceError::CaptureClosed));
    assert_elapsed(started, Duration::ZERO);
    assert!(harness.gate.state().is_latched());
}

#[tokio::test(start_paused = true)]
async fn a_latched_gate_cannot_be_reopened_by_a_new_connection() {
    let mut harness = Harness::start(Setup::default());
    let mut peer = harness.peer().await;
    peer.expect_sent().await;
    // The capture owner reports a failure while the subscription is pending.
    harness.gate.latch_failure();
    peer.text(ack("BTC", false));
    assert_eq!(harness.finished().await, Err(SourceError::CaptureClosed));
    assert_eq!(harness.generation(), None);
    assert!(harness.gate.state().is_latched());
}

#[tokio::test(start_paused = true)]
async fn a_closed_consumer_is_terminal() {
    let (mut harness, _peer) = live(Setup::default()).await;
    let (_, placeholder) = tokio::sync::mpsc::channel(1);
    drop(std::mem::replace(&mut harness.market, placeholder));
    assert_eq!(harness.finished().await, Err(SourceError::ConsumerClosed));
    assert_eq!(harness.generation(), None);
    assert_eq!(harness.ended().await, (1, EndReason::Shutdown));
}

#[tokio::test(start_paused = true)]
async fn shutdown_with_a_stalled_capture_reports_the_deadline() {
    // The queue is exactly full when shutdown starts.
    let mut harness = Harness::start(Setup {
        capture_capacity: 2,
        ..Setup::default()
    });
    let mut peer = harness.subscribed().await;
    peer.text(book(harness.now_ms(), 1));
    harness.settle().await;
    let requested = Instant::now();
    assert_eq!(harness.shutdown().await, Err(SourceError::ShutdownTimeout));
    assert_elapsed(requested, 5 * SECOND);
    assert_eq!(harness.generation(), None);
}

#[tokio::test(start_paused = true)]
async fn record_sequence_stays_contiguous_across_generations() {
    let (mut harness, mut peer) = live(Setup::default()).await;
    peer.frame(Err(TransportError::Closed));
    let mut peer = harness.subscribed().await;
    peer.text(book(harness.now_ms(), 1));
    harness.update().await;
    advance(SECOND).await;
    let summary = harness.shutdown().await.expect("clean");
    let sequences: Vec<_> = harness
        .drain_capture()
        .into_iter()
        .filter_map(|message| match message {
            CaptureMessage::Record(record) => Some(record.record_seq.get()),
            CaptureMessage::Complete { .. } => None,
        })
        .collect();
    assert_eq!(sequences, (1..=summary.last_record_seq).collect::<Vec<_>>());
    assert_eq!(summary.generations, 2);
}

impl Peer {
    fn expect_nothing_sent(&mut self) {
        assert!(self.sent.try_recv().is_err());
    }
}
