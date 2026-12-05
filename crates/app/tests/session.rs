//! A whole session over the controlled transport, with a real capture thread.
//!
//! The runtime clock is real here: virtual time would advance while the capture
//! thread works. Every wait is on an observable condition, and the only
//! deadlines that elapse belong to a deliberately stalled writer.

mod common;
#[path = "../../hyperliquid/tests/support/mod.rs"]
mod support;

use common::{Fault, TempDir, TestSink, header};
use mm_app::capture::{
    CaptureError, CaptureFile, CaptureSink, CaptureStats, CaptureWriter, verify_capture,
};
use mm_app::session::{Outcome, SessionConfig, SessionError, SessionReport, run_session};
use mm_hyperliquid::{SourceError, SystemWallClock, WallClock};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;
use support::{FakeConnector, FixedJitter, Peer, Venue, ack, book, btc_config, btc_metadata};
use tokio::sync::oneshot;
use tokio::task::JoinHandle;
use tokio::time::{sleep, timeout};

const PATIENCE: Duration = Duration::from_secs(20);

fn config(capture_queue: usize) -> SessionConfig {
    SessionConfig {
        feed: btc_config(),
        market_queue: 256,
        capture_queue,
        status_interval: Duration::from_secs(60),
        imbalance_levels: 5,
    }
}

struct Session {
    venue: Venue,
    stop: oneshot::Sender<()>,
    task: JoinHandle<Result<SessionReport, SessionError>>,
}

impl Session {
    fn start<S: CaptureSink + 'static>(config: SessionConfig, sink: S) -> Self {
        let (connector, venue) = FakeConnector::new([]);
        let writer =
            CaptureWriter::new(sink, header(), Arc::new(CaptureStats::default())).expect("header");
        let (stop, stopped) = oneshot::channel::<()>();
        let task = tokio::spawn(run_session(
            config,
            btc_metadata(),
            connector,
            SystemWallClock,
            FixedJitter { high: false },
            writer,
            async move {
                // A dropped sender leaves the session running.
                if stopped.await.is_err() {
                    std::future::pending::<()>().await;
                }
            },
        ));
        Self { venue, stop, task }
    }

    async fn live(&mut self, books: u32) -> Peer {
        let mut peer = timeout(PATIENCE, self.venue.peers.recv())
            .await
            .expect("connection")
            .expect("connector");
        peer.expect_sent().await;
        peer.text(ack("BTC", false));
        for variant in 1..=books {
            let now = SystemWallClock.unix_millis().expect("clock").get();
            peer.text(book(now, variant));
        }
        peer
    }

    async fn report(self) -> SessionReport {
        timeout(PATIENCE, self.task)
            .await
            .expect("session ends")
            .expect("no panic")
            .expect("session ran")
    }
}

/// Waits until the source has asked for more than every delivered frame.
async fn processed(peer: &Peer) {
    timeout(PATIENCE, async {
        while peer.polls.load(Ordering::SeqCst) <= peer.delivered {
            sleep(Duration::from_millis(1)).await;
        }
    })
    .await
    .expect("frames processed");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_requested_stop_publishes_a_qualified_capture() {
    let directory = TempDir::new("session");
    let path = directory.join("btc.mmcap");
    let file = CaptureFile::create(&path, "run").expect("create");
    let mut session = Session::start(config(1_024), file);
    let peer = session.live(3).await;
    processed(&peer).await;
    session.stop.send(()).expect("running");
    let report = timeout(PATIENCE, session.task)
        .await
        .expect("session ends")
        .expect("no panic")
        .expect("session ran");

    assert!(report.is_complete(), "{report:?}");
    let source = report.source.success().expect("source");
    assert_eq!((source.generations, source.last_record_seq), (1, 5));
    assert_eq!(report.capture.success().expect("capture").snapshots, 3);
    assert_eq!(report.feed.accepted, 3);
    let consumer = report.consumer.expect("consumer");
    assert_eq!(consumer.accepted + consumer.discarded, 3);
    assert!(report.drain < Duration::from_secs(5));
    assert_eq!(directory.files(), ["btc.mmcap"]);
    let summary = verify_capture(&path).expect("qualified");
    assert_eq!((summary.records, summary.snapshots), (5, 3));
    assert_eq!(
        summary
            .end_reasons
            .get(mm_engine::GenerationEndReason::Shutdown),
        1
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_writer_failure_ends_the_run_without_a_stop_request() {
    // The start record and one snapshot are written; the next write fails.
    let mut sink = TestSink::failing(Fault::Write);
    sink.healthy_records = 2;
    let state = Arc::clone(&sink.state);
    let mut session = Session::start(config(1_024), sink);
    let _peer = session.live(3).await;
    let report = session.report().await;
    assert!(!report.is_complete());
    assert!(
        matches!(
            report.source,
            Outcome::Finished(Err(SourceError::CaptureClosed))
        ),
        "{:?}",
        report.source
    );
    assert!(matches!(
        report.capture,
        Outcome::Finished(Err(CaptureError::Io(_)))
    ));
    let state = state.lock().expect("state");
    assert!(!state.published);
    // Whole frames only: the header, the start record and one snapshot.
    let (_, frames) = common::split(&state.bytes);
    assert_eq!(frames.len(), 3);
    assert_eq!((frames[1][0], frames[2][0]), (1, 2), "record kinds");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_writer_failing_at_start_never_leaves_the_gate_usable() {
    let sink = TestSink::failing(Fault::Write);
    let state = Arc::clone(&sink.state);
    // The source may or may not reach the connector before it sees the fault.
    let report = Session::start(config(1_024), sink).report().await;
    assert!(!report.is_complete());
    assert!(matches!(
        report.source,
        Outcome::Finished(Err(SourceError::CaptureClosed))
    ));
    assert_eq!(report.feed.accepted, 0);
    assert!(!state.lock().expect("state").published);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_final_sync_makes_a_stopped_run_incomplete() {
    let sink = TestSink::failing(Fault::Sync);
    let state = Arc::clone(&sink.state);
    let mut session = Session::start(config(1_024), sink);
    let peer = session.live(1).await;
    processed(&peer).await;
    session.stop.send(()).expect("running");
    let report = timeout(PATIENCE, session.task)
        .await
        .expect("session ends")
        .expect("no panic")
        .expect("session ran");
    assert!(report.source.success().is_some());
    assert!(!report.is_complete());
    assert!(!state.lock().expect("state").published);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stalled_writer_overflows_the_bounded_capture_queue() {
    let (sink, release) = TestSink::stalled();
    let state = Arc::clone(&sink.state);
    let mut config = config(4);
    config.feed.shutdown_timeout = Duration::from_millis(300);
    let mut session = Session::start(config, sink);
    // Far more books than the queue and the writer can hold.
    let _peer = session.live(50).await;
    let report = session.report().await;
    assert!(!report.is_complete());
    assert!(matches!(
        report.source,
        Outcome::Finished(Err(SourceError::CaptureOverflow))
    ));
    assert!(matches!(report.capture, Outcome::DeadlineExceeded));
    assert_eq!(report.feed.capture_overflows, 1);
    // The queue plus the record held by the writer bound what was accepted.
    assert!(report.feed.accepted <= 5, "{}", report.feed.accepted);
    assert!(!state.lock().expect("state").published);
    drop(release);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_writer_stalled_at_shutdown_misses_the_drain_deadline() {
    let (sink, release) = TestSink::stalled();
    let state = Arc::clone(&sink.state);
    let mut config = config(1_024);
    config.feed.shutdown_timeout = Duration::from_millis(300);
    let mut session = Session::start(config, sink);
    let peer = session.live(2).await;
    processed(&peer).await;
    session.stop.send(()).expect("running");
    let report = timeout(PATIENCE, session.task)
        .await
        .expect("session ends")
        .expect("no panic")
        .expect("session ran");
    assert!(!report.is_complete());
    assert!(report.source.success().is_some());
    assert!(matches!(report.capture, Outcome::DeadlineExceeded));
    assert!(report.drain >= Duration::from_millis(300));
    assert!(!state.lock().expect("state").published);
    drop(release);
}

#[tokio::test]
async fn invalid_settings_are_rejected_before_any_connection() {
    for mutate in [
        |c: &mut SessionConfig| c.market_queue = 0,
        |c: &mut SessionConfig| c.capture_queue = 65_537,
        |c: &mut SessionConfig| c.status_interval = Duration::ZERO,
        |c: &mut SessionConfig| c.feed.freshness = Duration::ZERO,
        |c: &mut SessionConfig| c.feed.symbol = "ETH".into(),
    ] {
        let mut config = config(16);
        mutate(&mut config);
        let mut session = Session::start(config, TestSink::default());
        assert!(
            timeout(PATIENCE, &mut session.task)
                .await
                .expect("immediate")
                .expect("no panic")
                .is_err()
        );
        assert!(session.venue.attempts.try_recv().is_err());
    }
}
